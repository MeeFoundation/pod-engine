//! Info: claims, each about a subject and carrying one value of an ontology type. Info writes a
//! claim as a record of the platform's claim kind and reflects every claim the pod holds into
//! its zone of the graph, its subjects into a zone of their own. Spec: pod-docs,
//! `components/mee-pdn/pod-tools/info`.

mod form;
mod record;

pub use form::{label, value_from_inputs, Form, FormField, Input};
pub use record::{ClaimRecord, SubjectRecord, FORMAT};

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use graph_query_engine::materialize::{About, KeyWrite, Node, Report, ToolOntology, ToolType};
use graph_query_engine::{
    check, EntityQuery, Graph, GraphError, Handle, ShapeNode, TypeId, TypeInfo,
};
use graph_query_engine::{Find, NodeView, SubjectView};
use pdn_types::{RecordKind, RecordRef};
use serde::Serialize;
use serde_json::Value;
use time::OffsetDateTime;

use crate::records::{Records, RecordsError};
use crate::reflect::{instant, key_of};
use crate::MAX_ENTRY_PAYLOAD;

/// Info's client kind in the graph: its zone holds its claims alone.
pub const KIND: &str = "info";
/// The client kind Info's subjects are written under, apart from its claims.
pub const SUBJECTS_KIND: &str = "info:subjects";

/// The types of the host's ontology Info uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Types {
    /// The types a claim's value can be of: entity types with fields.
    pub claims: Vec<String>,
    /// A subject's type where the claim names none, or names one that is no subject type.
    pub default_subject: String,
}

impl Types {
    /// The entity types with fields of `graph`'s ontology that `keep` keeps, and
    /// `default_subject`.
    ///
    /// # Errors
    ///
    /// Where the graph cannot be read.
    pub fn of(
        graph: &Graph,
        keep: impl Fn(&str) -> bool,
        default_subject: impl Into<String>,
    ) -> Result<Self, GraphError> {
        Ok(Self {
            claims: graph
                .entity_types()?
                .into_iter()
                .map(|t| t.type_id.0)
                .filter(|t| keep(t))
                .collect(),
            default_subject: default_subject.into(),
        })
    }
}

/// Registers Info's two clients with `graph`: its claims, each type embeddable, and its subjects,
/// of every subject type.
///
/// # Errors
///
/// Where the graph refuses the registration.
pub fn register(graph: &Graph, types: &Types) -> Result<(), GraphError> {
    graph.register(ToolOntology {
        kind: KIND.to_owned(),
        types: types
            .claims
            .iter()
            .map(|type_id| ToolType {
                type_id: type_id.clone(),
                extends: None,
                embeddable: true,
            })
            .collect(),
        relations: Vec::new(),
    })?;
    graph.register(ToolOntology {
        kind: SUBJECTS_KIND.to_owned(),
        types: graph
            .subject_types()?
            .into_iter()
            .map(|t| ToolType {
                type_id: t.type_id.0,
                extends: None,
                embeddable: false,
            })
            .collect(),
        relations: Vec::new(),
    })
}

/// Why Info did not do what it was asked.
#[derive(Debug, thiserror::Error)]
pub enum InfoError {
    /// The request itself: a value that does not fit its type, an id already taken, an empty
    /// subject.
    #[error("{0}")]
    Refused(String),
    #[error(transparent)]
    Graph(#[from] GraphError),
    #[error(transparent)]
    Records(#[from] RecordsError),
}

/// Who or what a claim is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Subject {
    pub subject_id: String,
    pub display_name: String,
    pub type_id: String,
}

/// A claim to make.
#[derive(Debug, Clone, PartialEq)]
pub struct NewClaim {
    /// A random one where `None`.
    pub claim_id: Option<String>,
    pub subject: Subject,
    pub type_id: String,
    pub value: Value,
    /// Milliseconds since 1970 by the writer's clock.
    pub at: u64,
    pub device: Option<String>,
}

/// One claim, read back from the graph.
#[derive(Debug, Clone, PartialEq)]
pub struct Claim {
    pub claim_id: String,
    pub subject: Subject,
    pub type_id: String,
    pub type_name: String,
    pub value: Value,
    /// The member that wrote it, as the store recorded.
    pub issued_by: String,
    pub issued_at: OffsetDateTime,
}

impl From<NodeView> for Claim {
    fn from(view: NodeView) -> Self {
        let subject = view.subject.map_or_else(
            || Subject {
                subject_id: String::new(),
                display_name: String::new(),
                type_id: String::new(),
            },
            |s| Subject {
                display_name: s.label.unwrap_or_else(|| s.name.clone()),
                subject_id: s.name,
                type_id: s.type_id,
            },
        );
        Self {
            claim_id: view.name,
            subject,
            type_id: view.type_id,
            type_name: view.type_name,
            value: view.value,
            issued_by: view.author,
            issued_at: OffsetDateTime::parse(
                &view.at,
                &time::format_description::well_known::Rfc3339,
            )
            .unwrap_or(OffsetDateTime::UNIX_EPOCH),
        }
    }
}

/// Who or what claims are about, and what is claimed about each.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SubjectSummary {
    pub subject_id: String,
    pub name: String,
    pub claims: usize,
    pub types: Vec<String>,
}

/// Info in one pod: its claims written through `records`, read through the pod's partition of
/// `graph`.
pub struct Info<'a, R> {
    records: &'a R,
    graph: Arc<Graph>,
    handle: Handle,
    partition: String,
    types: &'a Types,
}

impl<'a, R: Records> Info<'a, R> {
    pub fn new(
        records: &'a R,
        graph: Arc<Graph>,
        partition: impl Into<String>,
        types: &'a Types,
    ) -> Self {
        let partition = partition.into();
        let handle = graph.handle([partition.clone()]);
        Self {
            records,
            graph,
            handle,
            partition,
            types,
        }
    }

    /// Brings Info's zones of the pod's partition in line with every claim of Info's the pod
    /// holds: a claim not written yet is written, and a subject as its newest claim names it.
    ///
    /// # Errors
    ///
    /// Where the record store or the graph fails.
    pub async fn catch_up(&self) -> Result<Report, InfoError> {
        let mut standing: BTreeMap<String, (RecordRef, ClaimRecord)> = BTreeMap::new();
        for record in self.records.list().await? {
            if record.kind != RecordKind::Claim {
                continue;
            }
            let Some(claim) = self
                .records
                .read(&record)
                .await?
                .as_deref()
                .and_then(ClaimRecord::decode)
            else {
                continue;
            };
            let newer = standing
                .get(&claim.claim_id)
                .is_none_or(|(held, stored)| (claim.at, record) > (stored.at, *held));
            if newer {
                standing.insert(claim.claim_id.clone(), (record, claim));
            }
        }
        let mut report = self.write_claims(&standing)?;
        let subjects = self.write_subjects(&standing)?;
        report.left_out.extend(subjects.left_out);
        Ok(report)
    }

    fn write_claims(
        &self,
        standing: &BTreeMap<String, (RecordRef, ClaimRecord)>,
    ) -> Result<Report, InfoError> {
        let held = self.held(KIND)?;
        let mut report = Report::default();
        for key in held.keys().filter(|k| !standing.contains_key(*k)) {
            report.removed += self.graph.remove(KIND, &self.partition, key)?.removed;
        }
        let writes: Vec<KeyWrite> = standing
            .iter()
            .filter(|(key, (record, _))| held.get(*key) != Some(&Some(revision(record))))
            .map(|(_, (record, claim))| self.claim_write(record, claim))
            .collect();
        if !writes.is_empty() {
            let written = self.graph.write_many(KIND, writes)?;
            report = Report {
                removed: report.removed,
                ..written
            };
        }
        Ok(report)
    }

    fn write_subjects(
        &self,
        standing: &BTreeMap<String, (RecordRef, ClaimRecord)>,
    ) -> Result<Report, InfoError> {
        let mut named: BTreeMap<&str, (&RecordRef, &ClaimRecord)> = BTreeMap::new();
        for (record, claim) in standing.values() {
            let newer = named
                .get(claim.subject.subject_id.as_str())
                .is_none_or(|(held, stored)| (claim.at, record) > (stored.at, *held));
            if newer {
                named.insert(&claim.subject.subject_id, (record, claim));
            }
        }
        let subject_types: HashSet<String> = self
            .graph
            .subject_types()?
            .into_iter()
            .map(|t| t.type_id.0)
            .collect();
        let held = self.held(SUBJECTS_KIND)?;
        for key in held.keys().filter(|k| !named.contains_key(k.as_str())) {
            self.graph.remove(SUBJECTS_KIND, &self.partition, key)?;
        }
        let writes: Vec<KeyWrite> = named
            .values()
            .map(|(record, claim)| self.subject_write(record, claim, &subject_types))
            .filter(|w| held.get(&w.key) != Some(&w.revision))
            .collect();
        if writes.is_empty() {
            return Ok(Report::default());
        }
        Ok(self.graph.write_many(SUBJECTS_KIND, writes)?)
    }

    fn held(&self, kind: &str) -> Result<HashMap<String, Option<String>>, GraphError> {
        Ok(self
            .graph
            .keys(kind, &self.partition)?
            .into_iter()
            .map(|k| (k.key, k.revision))
            .collect())
    }

    fn claim_write(&self, record: &RecordRef, claim: &ClaimRecord) -> KeyWrite {
        let subject = &claim.subject.subject_id;
        let mut node = Node::new(
            &claim.claim_id,
            &claim.type_id,
            claim.value.clone(),
            record.member.to_string(),
            instant(claim.at),
        )
        .about(About::in_zone(SUBJECTS_KIND, subject, subject));
        if let Some(device) = &claim.device {
            node = node.on(device);
        }
        KeyWrite::new(&self.partition, &claim.claim_id)
            .revision(revision(record))
            .node(node)
    }

    fn subject_write(
        &self,
        record: &RecordRef,
        claim: &ClaimRecord,
        subject_types: &HashSet<String>,
    ) -> KeyWrite {
        let subject = &claim.subject;
        let type_id = if subject_types.contains(&subject.type_id) {
            subject.type_id.as_str()
        } else {
            self.types.default_subject.as_str()
        };
        let mut node = Node::new(
            &subject.subject_id,
            type_id,
            Value::Object(serde_json::Map::new()),
            record.member.to_string(),
            instant(claim.at),
        )
        .labelled(&subject.display_name);
        if let Some(device) = &claim.device {
            node = node.on(device);
        }
        KeyWrite::new(&self.partition, &subject.subject_id)
            .revision(format!(
                "{type_id}\n{}\n{}",
                subject.display_name,
                revision(record)
            ))
            .node(node)
    }

    /// Makes a claim: its value checked against its type's shape, refused where its id is taken,
    /// placed as a record and read back from the graph, so the writer reads its own write.
    ///
    /// # Errors
    ///
    /// [`InfoError::Refused`] for a type Info does not carry, a value that does not fit it or an
    /// id already taken; otherwise where the record store or the graph fails.
    pub async fn make(&self, claim: NewClaim) -> Result<Claim, InfoError> {
        if !self.types.claims.contains(&claim.type_id) {
            return Err(InfoError::Refused(format!(
                "'{}' is not a type a claim can carry",
                claim.type_id
            )));
        }
        let shape = self.graph.shape(&TypeId::new(&claim.type_id))?;
        let value = check(&shape, &claim.value).map_err(|e| InfoError::Refused(e.to_string()))?;
        let claim_id = claim.claim_id.unwrap_or_else(short_id);
        if self.get(&claim_id)?.is_some() {
            return Err(InfoError::Refused(format!(
                "claim already exists: {claim_id}"
            )));
        }
        let stored = ClaimRecord {
            format: FORMAT.to_owned(),
            claim_id: claim_id.clone(),
            subject: SubjectRecord {
                subject_id: claim.subject.subject_id,
                display_name: claim.subject.display_name,
                type_id: claim.subject.type_id,
            },
            type_id: claim.type_id,
            value,
            at: claim.at,
            device: claim.device,
        };
        let payload = stored
            .encode()
            .map_err(|e| InfoError::Refused(e.to_string()))?;
        if payload.len() > MAX_ENTRY_PAYLOAD {
            return Err(InfoError::Refused(format!(
                "a claim of {} bytes is over the {MAX_ENTRY_PAYLOAD} one record takes",
                payload.len()
            )));
        }
        self.records.place(RecordKind::Claim, &payload).await?;
        self.catch_up().await?;
        self.get(&claim_id)?.ok_or_else(|| {
            InfoError::Graph(GraphError::Unavailable(format!(
                "claim {claim_id} was written and could not be read back"
            )))
        })
    }

    /// The types a claim can carry, by name.
    ///
    /// # Errors
    ///
    /// Where the graph cannot be read.
    pub fn types(&self) -> Result<Vec<TypeInfo>, GraphError> {
        Ok(self
            .graph
            .entity_types()?
            .into_iter()
            .filter(|t| self.types.claims.contains(&t.type_id.0))
            .collect())
    }

    /// A type by id or by name.
    ///
    /// # Errors
    ///
    /// A type the ontology does not hold, or the graph failing.
    pub fn resolve(&self, named: &str) -> Result<TypeInfo, GraphError> {
        self.graph.resolve_type(named)
    }

    /// A type's shape.
    ///
    /// # Errors
    ///
    /// A type the ontology does not hold, or the graph failing.
    pub fn shape(&self, type_id: &str) -> Result<ShapeNode, GraphError> {
        self.graph.shape(&TypeId::new(type_id))
    }

    /// A type, named by id or by name, as a form.
    ///
    /// # Errors
    ///
    /// A type the ontology does not hold, or the graph failing.
    pub fn form(&self, named: &str) -> Result<Form, GraphError> {
        let type_info = self.resolve(named)?;
        Ok(Form::derive(&self.graph.shape(&type_info.type_id)?))
    }

    /// The claims matching `query`, where one is given, and about `about`, by a subject's id or
    /// name, where that is given; oldest first.
    ///
    /// # Errors
    ///
    /// Where the graph cannot be read.
    pub fn find(
        &self,
        query: Option<&EntityQuery>,
        about: Option<&str>,
    ) -> Result<Vec<Claim>, GraphError> {
        let subjects =
            about.map(|about| subjects_about(&self.subject_views().unwrap_or_default(), about));
        let found = self.handle.find(&Find {
            query,
            subjects: subjects.as_deref(),
            kind: Some(KIND),
        })?;
        Ok(found.into_iter().map(Claim::from).collect())
    }

    /// The claim `claim_id`, where the pod holds it.
    ///
    /// # Errors
    ///
    /// Where the graph cannot be read.
    pub fn get(&self, claim_id: &str) -> Result<Option<Claim>, GraphError> {
        Ok(self
            .handle
            .named(&self.partition, KIND, claim_id, claim_id)?
            .map(Claim::from))
    }

    /// Everyone and everything claims are about, by name.
    ///
    /// # Errors
    ///
    /// Where the graph cannot be read.
    pub fn subjects(&self) -> Result<Vec<SubjectSummary>, GraphError> {
        let mut out: Vec<SubjectSummary> = self
            .subject_views()?
            .into_iter()
            .map(|s| SubjectSummary {
                name: subject_label(&s).to_owned(),
                subject_id: s.name,
                claims: s.claims,
                types: s.types,
            })
            .collect();
        out.sort_by_key(|s| s.name.to_lowercase());
        Ok(out)
    }

    /// The subject `about` names: one claims are already about, by id or by name as a person
    /// says it, so a second claim about Ginger is about the same Ginger; otherwise a new one, of
    /// `type_id` or the default subject type.
    ///
    /// # Errors
    ///
    /// [`InfoError::Refused`] for an empty `about`; a type the ontology does not hold, or the
    /// graph failing.
    pub fn subject_for(&self, about: &str, type_id: Option<&str>) -> Result<Subject, InfoError> {
        let about = about.trim();
        if about.is_empty() {
            return Err(InfoError::Refused(
                "a claim has to be about someone or something: 'about' is empty".to_owned(),
            ));
        }
        for subject in self.subject_views()? {
            if subject.name == about || same_name(subject_label(&subject), about) {
                return Ok(Subject {
                    display_name: subject_label(&subject).to_owned(),
                    subject_id: subject.name,
                    type_id: subject.type_id,
                });
            }
        }
        let type_id = type_id.unwrap_or(&self.types.default_subject).to_owned();
        self.graph.get_type(&TypeId::new(&type_id))?;
        Ok(Subject {
            subject_id: format!("subject-{}", short_id()),
            display_name: about.to_owned(),
            type_id,
        })
    }

    fn subject_views(&self) -> Result<Vec<SubjectView>, GraphError> {
        Ok(self
            .handle
            .subjects()?
            .into_iter()
            .filter(|s| s.kind == SUBJECTS_KIND)
            .collect())
    }
}

/// What a key's revision is: the record its claim stands on.
fn revision(record: &RecordRef) -> String {
    key_of(record)
}

fn short_id() -> String {
    format!("{:08x}", rand::random::<u32>())
}

fn normalized(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn same_name(a: &str, b: &str) -> bool {
    normalized(a) == normalized(b)
}

/// What a subject is called: its label, or its name where it has none.
pub fn subject_label(subject: &SubjectView) -> &str {
    subject.label.as_deref().unwrap_or(&subject.name)
}

/// The graph's node ids of the subjects `about` means, by id or by name: an exact name wins;
/// where there is none, a name of three characters or more that contains the other, or is
/// contained in it, so "Ginger" finds "Ginger the cat".
pub fn subjects_about(subjects: &[SubjectView], about: &str) -> Vec<String> {
    let exact: Vec<String> = subjects
        .iter()
        .filter(|s| s.name == about || same_name(subject_label(s), about))
        .map(|s| s.subject_id.clone())
        .collect();
    if !exact.is_empty() {
        return exact;
    }
    let wanted = normalized(about);
    if wanted.chars().count() < 3 {
        return Vec::new();
    }
    subjects
        .iter()
        .filter(|s| {
            let name = normalized(subject_label(s));
            name.contains(&wanted) || wanted.contains(&name)
        })
        .map(|s| s.subject_id.clone())
        .collect()
}
