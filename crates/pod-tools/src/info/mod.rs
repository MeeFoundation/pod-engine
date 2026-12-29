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

use graph_query_engine::materialize::{
    About, KeyWrite, LeftOut, Node, Report, ToolOntology, ToolType,
};
use graph_query_engine::{
    check, Client, EntityQuery, Event, Graph, GraphError, Handle, Materializer, Materializing,
    ShapeNode, TypeId, TypeInfo,
};
use graph_query_engine::{Find, NodeView, SubjectView};
use pdn_types::RecordRef;
use serde::Serialize;
use serde_json::Value;
use time::OffsetDateTime;

use crate::access::DataAccess;
use crate::materialize::{delivered, event, Newer, Pods, RECORDS_CHANGED};
use crate::records::{Records, RecordsError};
use crate::reflect::{instant, key_of};

/// Info's client kind in the graph: its zone holds its claims alone.
pub const KIND: &str = "info";
/// The client kind Info's subjects are written under, apart from its claims.
pub const SUBJECTS_KIND: &str = "info:subjects";
/// Info's version, registered with the graph.
pub const VERSION: &str = "1.0.0";
/// The event Info announces after a claim of its own.
pub const CHANGED: &str = "info-changed";
/// The largest value a claim carries, in bytes of its JSON.
pub const MAX_VALUE: usize = 65_536;
/// The largest record of a claim the graph takes: its value and what names it.
const MAX_CLAIM: usize = MAX_VALUE + 4096;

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

/// Registers Info with `graph`: its claims, each type embeddable, and its subjects, of every
/// subject type; and its materialization, which the engine calls on [`CHANGED`] and
/// [`RECORDS_CHANGED`] of the partitions Info is granted, reading the records through `pods`.
/// Returns the count of newer claims each materialization found.
///
/// # Errors
///
/// Where the graph refuses the registration.
pub fn register<P: Pods>(
    graph: &Graph,
    types: &Types,
    pods: Arc<P>,
) -> Result<Arc<Newer>, GraphError> {
    graph.register(claims_ontology(types))?;
    graph.register(subjects_ontology(
        graph
            .subject_types()?
            .into_iter()
            .map(|t| t.type_id.0)
            .collect(),
    ))?;
    let newer = Arc::new(Newer::default());
    graph.register_materializer(
        KIND,
        &[CHANGED, RECORDS_CHANGED],
        Arc::new(Materialization {
            pods,
            types: types.clone(),
            newer: Arc::clone(&newer),
        }),
    )?;
    Ok(newer)
}

/// What a claim's key is in the graph: its issuer, as the store recorded, and its id,
/// `<member>/<claim id>`, so one member's claim never stands for another's.
fn claim_key(issuer: &str, claim_id: &str) -> String {
    format!("{issuer}/{claim_id}")
}

/// What Info registers for its claims, the host's `types`, for a host that writes its graph
/// itself and has to register the same.
pub fn claims_ontology(types: &Types) -> ToolOntology {
    ontology(KIND, types.claims.clone(), true)
}

/// What Info registers for its subjects, of the graph's `subject_types`.
pub fn subjects_ontology(subject_types: Vec<String>) -> ToolOntology {
    ontology(SUBJECTS_KIND, subject_types, false)
}

/// The registration of one of Info's kinds. Its version names the types too, so an app that
/// adds a type registers another version and takes the kind over.
fn ontology(kind: &str, mut types: Vec<String>, embeddable: bool) -> ToolOntology {
    types.sort_unstable();
    types.dedup();
    let mut digest = blake3::Hasher::new();
    for type_id in &types {
        digest.update(&type_id.len().to_be_bytes());
        digest.update(type_id.as_bytes());
    }
    let digest: String = digest.finalize().to_hex().chars().take(16).collect();
    ToolOntology {
        kind: kind.to_owned(),
        version: format!("{VERSION}+{digest}"),
        types: types
            .into_iter()
            .map(|type_id| ToolType {
                type_id,
                extends: None,
                embeddable,
            })
            .collect(),
        relations: Vec::new(),
    }
}

struct Materialization<P> {
    pods: Arc<P>,
    types: Types,
    newer: Arc<Newer>,
}

impl<P: Pods> Materializer for Materialization<P> {
    fn materialize<'a>(
        &'a self,
        client: &'a Client,
        partition: &'a str,
        _events: &'a [Event],
    ) -> Materializing<'a> {
        Box::pin(async move {
            let Some(records) = self.pods.records(partition) else {
                return Ok(Report::default());
            };
            let info = Info::new(&records, client.clone(), partition, &self.types)
                .map_err(|e| e.to_string())?;
            let (report, newer) = info.materialize().await.map_err(|e| e.to_string())?;
            self.newer.set(partition, newer);
            Ok(report)
        })
    }
}

/// Why Info did not do what it was asked.
#[derive(Debug, thiserror::Error)]
pub enum InfoError {
    /// The request itself: a value that does not fit its type, an id already taken, an empty
    /// subject.
    #[error("{0}")]
    Refused(String),
    /// Written, and the graph does not show it yet: the host does not make it again.
    #[error("claim '{claim_id}' was written and is not shown yet: {error}")]
    Unshown {
        claim_id: String,
        #[source]
        error: GraphError,
    },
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
    client: Client,
    handle: Handle,
    partition: String,
    types: &'a Types,
}

impl<'a, R: Records> Info<'a, R> {
    /// Info in the pod of `partition`, through `client`, Info's way into the graph.
    ///
    /// # Errors
    ///
    /// Where Info is not granted the partition.
    pub fn new(
        records: &'a R,
        client: Client,
        partition: impl Into<String>,
        types: &'a Types,
    ) -> Result<Self, GraphError> {
        let partition = partition.into();
        let client = client.within(partition.clone())?;
        let handle = client.handle();
        Ok(Self {
            records,
            client,
            handle,
            partition,
            types,
        })
    }

    /// Brings Info's zones of the pod's partition in line with every claim of Info's the pod
    /// holds: a claim not written yet is written, and a subject as its newest claim names it.
    ///
    /// # Errors
    ///
    /// Where the record store or the graph fails.
    pub async fn catch_up(&self) -> Result<Report, InfoError> {
        Ok(self.materialize().await?.0)
    }

    /// [`Info::catch_up`], and the count of claims a newer version wrote.
    async fn materialize(&self) -> Result<(Report, usize), InfoError> {
        // Keys before records: a claim made in between is then in neither, and is kept.
        let held_claims = self.held(KIND)?;
        let held_subjects = self.held(SUBJECTS_KIND)?;
        let mut newer_claims = 0;
        let mut oversized = Vec::new();
        let mut standing: BTreeMap<String, (RecordRef, ClaimRecord)> = BTreeMap::new();
        let data = DataAccess::new(self.records);
        for record in data.values().await? {
            let Some(payload) = data.read_value(&record).await? else {
                continue;
            };
            let Some(claim) = ClaimRecord::decode(&payload) else {
                newer_claims += usize::from(ClaimRecord::is_newer(&payload));
                continue;
            };
            // Another member's record is bounded here, whatever its writer checked.
            if payload.len() > MAX_CLAIM || claim.value.to_string().len() > MAX_VALUE {
                oversized.push(LeftOut {
                    partition: self.partition.clone(),
                    key: key_of(&record),
                    node: String::new(),
                    relation: None,
                    reason: format!(
                        "a claim of {} bytes is over what the graph takes",
                        payload.len()
                    ),
                });
                continue;
            }
            // A claim is not updated: of one member's records under one id, the first stands.
            let key = claim_key(&record.member.to_string(), &claim.claim_id);
            let first = standing
                .get(&key)
                .is_none_or(|(held, stored)| (claim.at, record) < (stored.at, *held));
            if first {
                standing.insert(key, (record, claim));
            }
        }
        let mut report = self.write_claims(&standing, &held_claims)?;
        let subjects = self.write_subjects(&standing, &held_subjects)?;
        report.left_out.extend(subjects.left_out);
        report.left_out.extend(oversized);
        Ok((report, newer_claims))
    }

    fn write_claims(
        &self,
        standing: &BTreeMap<String, (RecordRef, ClaimRecord)>,
        held: &HashMap<String, Option<String>>,
    ) -> Result<Report, InfoError> {
        let mut report = Report::default();
        for key in held.keys().filter(|k| !standing.contains_key(*k)) {
            report.removed += self.client.remove(KIND, &self.partition, key)?.removed;
        }
        let writes: Vec<KeyWrite> = standing
            .iter()
            .filter(|(key, (record, _))| held.get(*key) != Some(&Some(revision(record))))
            .map(|(key, (record, claim))| self.claim_write(key, record, claim))
            .collect();
        if !writes.is_empty() {
            let written = self.client.write_many(KIND, writes)?;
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
        held: &HashMap<String, Option<String>>,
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
            .handle
            .subject_types()?
            .into_iter()
            .map(|t| t.type_id.0)
            .collect();
        for key in held.keys().filter(|k| !named.contains_key(k.as_str())) {
            self.client.remove(SUBJECTS_KIND, &self.partition, key)?;
        }
        let writes: Vec<KeyWrite> = named
            .values()
            .map(|(record, claim)| self.subject_write(record, claim, &subject_types))
            .filter(|w| held.get(&w.key) != Some(&w.revision))
            .collect();
        if writes.is_empty() {
            return Ok(Report::default());
        }
        Ok(self.client.write_many(SUBJECTS_KIND, writes)?)
    }

    fn held(&self, kind: &str) -> Result<HashMap<String, Option<String>>, GraphError> {
        Ok(self
            .client
            .keys(kind, &self.partition)?
            .into_iter()
            .map(|k| (k.key, k.revision))
            .collect())
    }

    fn claim_write(&self, key: &str, record: &RecordRef, claim: &ClaimRecord) -> KeyWrite {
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
        KeyWrite::new(&self.partition, key)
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
    /// id already taken; [`InfoError::Unshown`] where the claim is placed and the graph fails;
    /// otherwise where the record store or the graph fails.
    pub async fn make(&self, claim: NewClaim) -> Result<Claim, InfoError> {
        if !self.types.claims.contains(&claim.type_id) {
            return Err(InfoError::Refused(format!(
                "'{}' is not a type a claim can carry",
                claim.type_id
            )));
        }
        let shape = self.handle.shape(&TypeId::new(&claim.type_id))?;
        let value = check(&shape, &claim.value).map_err(|e| InfoError::Refused(e.to_string()))?;
        let claim_id = claim.claim_id.unwrap_or_else(short_id);
        if !self.get(&claim_id)?.is_empty() {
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
        let size = stored.value.to_string().len();
        if size > MAX_VALUE {
            return Err(InfoError::Refused(format!(
                "a value of {size} bytes is over the {MAX_VALUE} a claim carries"
            )));
        }
        let payload = stored
            .encode()
            .map_err(|e| InfoError::Refused(e.to_string()))?;
        if payload.len() > MAX_CLAIM {
            return Err(InfoError::Refused(format!(
                "a claim of {} bytes is over the {MAX_CLAIM} one claim takes",
                payload.len()
            )));
        }
        DataAccess::new(self.records).place_value(&payload).await?;
        self.read_back(&claim_id)
            .await
            .map_err(|error| InfoError::Unshown { claim_id, error })
    }

    async fn read_back(&self, claim_id: &str) -> Result<Claim, GraphError> {
        let deliveries = self
            .client
            .deliver(&[event(CHANGED, &self.partition)])
            .await?;
        delivered(KIND, deliveries).map_err(GraphError::Unavailable)?;
        let key = claim_key(&self.records.identity().to_string(), claim_id);
        let made = self.handle.named(&self.partition, KIND, &key, claim_id)?;
        made.map(Claim::from).ok_or_else(|| {
            GraphError::Unavailable(format!("claim {claim_id} could not be read back"))
        })
    }

    /// The types a claim can carry, by name.
    ///
    /// # Errors
    ///
    /// Where the graph cannot be read.
    pub fn types(&self) -> Result<Vec<TypeInfo>, GraphError> {
        Ok(self
            .handle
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
        self.handle.resolve_type(named)
    }

    /// A type's shape.
    ///
    /// # Errors
    ///
    /// A type the ontology does not hold, or the graph failing.
    pub fn shape(&self, type_id: &str) -> Result<ShapeNode, GraphError> {
        self.handle.shape(&TypeId::new(type_id))
    }

    /// A type, named by id or by name, as a form.
    ///
    /// # Errors
    ///
    /// A type the ontology does not hold, or the graph failing.
    pub fn form(&self, named: &str) -> Result<Form, GraphError> {
        let type_info = self.resolve(named)?;
        Ok(Form::derive(&self.handle.shape(&type_info.type_id)?))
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

    /// The claims the pod holds under `claim_id`, one for each member that issued one: an id
    /// names a claim only together with its issuer.
    ///
    /// # Errors
    ///
    /// Where the graph cannot be read.
    pub fn get(&self, claim_id: &str) -> Result<Vec<Claim>, GraphError> {
        let mut keys: Vec<String> = self
            .client
            .keys(KIND, &self.partition)?
            .into_iter()
            .map(|k| k.key)
            .filter(|key| key.split_once('/').is_some_and(|(_, id)| id == claim_id))
            .collect();
        keys.sort_unstable();
        let mut found = Vec::new();
        for key in keys {
            let held = self.handle.named(&self.partition, KIND, &key, claim_id)?;
            found.extend(held.map(Claim::from));
        }
        Ok(found)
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

    /// The subject a claim about `about` takes: the one with that id, which is how a writer
    /// picks any member's subject; else the writer's own of that name, case and spacing
    /// ignored; else a new one, of `type_id` or the default subject type. A subject is the
    /// member's whose claim about it is the oldest.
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
        if let Some(subject) = self.standing_subject(about)? {
            return Ok(Subject {
                display_name: subject_label(&subject).to_owned(),
                subject_id: subject.name,
                type_id: subject.type_id,
            });
        }
        let type_id = type_id.unwrap_or(&self.types.default_subject).to_owned();
        self.handle.get_type(&TypeId::new(&type_id))?;
        Ok(Subject {
            subject_id: format!("subject-{}", short_id()),
            display_name: about.to_owned(),
            type_id,
        })
    }

    /// The subject whose id is `about`, else the writer's own that `about` names.
    fn standing_subject(&self, about: &str) -> Result<Option<SubjectView>, GraphError> {
        let mut subjects = self.subject_views()?;
        if let Some(picked) = subjects.iter().position(|s| s.name == about) {
            return Ok(Some(subjects.swap_remove(picked)));
        }
        let writer = self.records.identity().to_string();
        for subject in subjects {
            if same_name(subject_label(&subject), about)
                && self.namer(&subject)?.as_ref() == Some(&writer)
            {
                return Ok(Some(subject));
            }
        }
        Ok(None)
    }

    /// The member whose claim about the subject is the oldest.
    fn namer(&self, subject: &SubjectView) -> Result<Option<String>, GraphError> {
        let claims = self.handle.find(&Find {
            query: None,
            subjects: Some(std::slice::from_ref(&subject.subject_id)),
            kind: Some(KIND),
        })?;
        Ok(claims.into_iter().next().map(|c| c.author))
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

/// 64 random bits: two claims of a pod do not meet by chance.
fn short_id() -> String {
    format!("{:016x}", rand::random::<u64>())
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
