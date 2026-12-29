//! What the crate's tests share: a graph in a directory of its own, the clients of the tests' own,
//! and the nodes they write, so no test needs an application.

#![allow(dead_code)]

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use graph_query_engine::materialize::{
    About, KeyWrite, Node, Relation, ToolOntology, ToolRelation, ToolType,
};
use graph_query_engine::{Graph, Ontology};
use serde_json::{json, Value};
use time::OffsetDateTime;

pub const NOTE: &str = "app:Note:v1";
pub const MESSAGE: &str = "app:Message:v1";
pub const EVENT: &str = "app:CalendarEvent:v1";
pub const ATTACHMENT: &str = "app:Attachment:v1";
pub const TEXT: &str = "app:UnstructuredText:v1";
pub const PET_MEDS: &str = "mee:PetMedicationRecord:v1";
pub const NO_SUCH_TYPE: &str = "mee:NoSuchType:v1";
pub const SUBJECT: &str = "mee:Subject:v1";

pub const NOTES: &str = "notes";
pub const MEDS: &str = "meds";
pub const CALENDAR: &str = "calendar";
pub const CHAT: &str = "chat";
pub const PHOTOS: &str = "photos";
pub const OCR: &str = "ocr";
/// Writes the subjects the other clients' claims are about.
pub const PETS: &str = "pets";

pub const GINGER: &str = "ginger";
pub const TRAVEL: &str = "travel";

/// A directory of the test's own, removed with everything in it when dropped.
pub struct Scratch(PathBuf);

impl Scratch {
    pub fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("gqe-test-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).expect("the test's directory is made");
        Self(dir)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A graph open in a directory of its own, every test client registered.
pub struct Opened {
    /// Declared first: the graph closes before its directory goes.
    pub graph: Arc<Graph>,
    pub dir: Scratch,
}

impl Deref for Opened {
    type Target = Arc<Graph>;
    fn deref(&self) -> &Arc<Graph> {
        &self.graph
    }
}

/// A graph in a new directory, every test client registered with it.
pub fn open() -> Opened {
    open_with(|g| g)
}

/// [`open`], the graph set up by `with` before the clients register.
pub fn open_with(with: impl FnOnce(Graph) -> Graph) -> Opened {
    let dir = Scratch::new();
    let graph = Arc::new(with(open_in(dir.path())));
    register_all(&graph);
    Opened { graph, dir }
}

/// elepod-ontologies, from a snapshot.
pub const MEE_REGISTRY: &str = include_str!("../fixtures/mee-registry.json");
/// The application ontology pdn-agent's pod-tools write with, on top of elepod-ontologies.
pub const APP_ONTOLOGY: &str = include_str!("../fixtures/app-ontology.json");

/// elepod-ontologies with the application ontology on top, as the tests' clients write with it.
pub fn platform() -> Arc<Ontology> {
    static PLATFORM: OnceLock<Arc<Ontology>> = OnceLock::new();
    Arc::clone(PLATFORM.get_or_init(|| {
        Arc::new(Ontology::layered(&[MEE_REGISTRY, APP_ONTOLOGY]).expect("the fixtures load"))
    }))
}

/// elepod-ontologies alone: another registry than [`platform`].
pub fn mee() -> Arc<Ontology> {
    static MEE: OnceLock<Arc<Ontology>> = OnceLock::new();
    Arc::clone(MEE.get_or_init(|| {
        Arc::new(Ontology::from_registry_json(MEE_REGISTRY).expect("the fixture loads"))
    }))
}

/// The graph kept in `dir`, opened.
pub fn open_in(dir: &Path) -> Graph {
    Graph::open(dir, &platform()).expect("the graph opens")
}

/// `second` seconds after a fixed start.
pub fn at(second: i64) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(1_790_000_000 + second).expect("a time in range")
}

fn tool_type(type_id: &str) -> ToolType {
    ToolType {
        type_id: type_id.into(),
        extends: None,
        embeddable: true,
    }
}

fn relation(name: &str, from: &str, to: &str) -> ToolRelation {
    ToolRelation {
        name: name.into(),
        from_type: from.into(),
        to_type: to.into(),
    }
}

pub fn ontology(kind: &str) -> ToolOntology {
    let (types, relations) = match kind {
        NOTES => (vec![tool_type(NOTE)], Vec::new()),
        MEDS => (vec![tool_type(PET_MEDS)], Vec::new()),
        CALENDAR => (vec![tool_type(EVENT)], Vec::new()),
        CHAT => (
            vec![tool_type(MESSAGE)],
            vec![relation("follows", MESSAGE, MESSAGE)],
        ),
        PHOTOS => (vec![tool_type(ATTACHMENT)], Vec::new()),
        OCR => (
            vec![tool_type(TEXT)],
            vec![relation("read-from", TEXT, ATTACHMENT)],
        ),
        PETS => (vec![tool_type(SUBJECT)], Vec::new()),
        _ => (Vec::new(), Vec::new()),
    };
    ToolOntology {
        kind: kind.into(),
        version: "1.0".into(),
        types,
        relations,
    }
}

pub fn register_all(graph: &Graph) {
    for kind in [NOTES, MEDS, CALENDAR, CHAT, PHOTOS, OCR, PETS] {
        graph
            .register(ontology(kind))
            .expect("the client registers");
    }
}

/// Ginger, as a claim names her: the subject node `ginger` of the `pets` zone.
pub fn ginger() -> About {
    About::in_zone(PETS, "ginger", "ginger")
}

/// The key `id` of the `pets` zone of `partition`, holding the subject `id`, called `label`.
pub fn pet(partition: &str, id: &str, label: &str) -> KeyWrite {
    KeyWrite::new(partition, id)
        .node(Node::new(id, SUBJECT, json!({}), "alice", at(0)).labelled(label))
}

/// Ginger and the 5 subjects of [`med`], written into `partition`.
pub fn write_pets(graph: &Graph, partition: &str) {
    let mut pets = vec![pet(partition, "ginger", "Ginger")];
    pets.extend((0..5).map(|n| pet(partition, &format!("subject-{n}"), &format!("Cat {n}"))));
    graph
        .write_many(PETS, pets)
        .expect("the subjects are written");
}

/// A note `id` by `author`, written `second` seconds in, on `<author>-phone`, about Ginger.
pub fn note_node(id: &str, author: &str, second: i64, text: &str) -> Node {
    Node::new(id, NOTE, json!({ "content": text }), author, at(second))
        .about(ginger())
        .on(format!("{author}-phone"))
}

/// The key `id` of `partition`, holding the note `id`.
pub fn note(partition: &str, id: &str, author: &str, second: i64, text: &str) -> KeyWrite {
    KeyWrite::new(partition, id).node(note_node(id, author, second, text))
}

/// A medication record, the n-th of a series: half Clavamox, half Amoxil.
pub fn medication(n: usize) -> Value {
    json!({ "medication": [{
        "active_ingredient": ["Amoxicillin", format!("Ingredient {n}")],
        "brand_name": if n.is_multiple_of(2) { "Clavamox" } else { "Amoxil" },
        "dose_form": "tablet",
        "dosage_amount": { "value": format!("{}.5", 60 + n), "unit": "mg" },
        "administration": { "frequency": "twice a day", "start_date": format!("2026-10-{:02}", 1 + n % 28), "end_date": "2026-11-14" }
    }]})
}

/// The n-th medication record of a series, keyed and named `claim<n>`, about one of 5 subjects
/// of the `pets` zone, by Alice or Bob in turn.
pub fn med(partition: &str, n: usize) -> KeyWrite {
    let id = format!("claim{n:03}");
    let subject = format!("subject-{}", n % 5);
    let subject = About::in_zone(PETS, &subject, &subject);
    let author = if n.is_multiple_of(2) { "alice" } else { "bob" };
    KeyWrite::new(partition, &id).node(
        Node::new(
            &id,
            PET_MEDS,
            medication(n),
            author,
            at(i64::try_from(n).expect("a small n")),
        )
        .about(subject)
        .on(format!("{author}-phone")),
    )
}

/// The `n` medication records of a series, from the first.
pub fn meds(partition: &str, n: usize) -> Vec<KeyWrite> {
    (0..n).map(|i| med(partition, i)).collect()
}

/// A chat message `id` by `author`, about no subject, following `follows` where given.
pub fn message(
    partition: &str,
    id: &str,
    author: &str,
    second: i64,
    text: &str,
    follows: Option<&str>,
) -> KeyWrite {
    let write = KeyWrite::new(partition, id).node(Node::new(
        id,
        MESSAGE,
        json!({ "content": text }),
        author,
        at(second),
    ));
    match follows {
        Some(previous) => write.relation(Relation::into_key("follows", id, previous, previous)),
        None => write,
    }
}

/// The directory a child process works in, where this process is one.
pub fn child() -> Option<PathBuf> {
    std::env::var_os("GQE_CHILD").map(PathBuf::from)
}

/// Run the test `name` of this binary again in a child process working in `dir`, with the
/// process's temporary directory at `tmp` where given.
pub fn run_child(name: &str, dir: &Path, tmp: Option<&Path>) -> std::process::ExitStatus {
    let mut command =
        std::process::Command::new(std::env::current_exe().expect("the test's arrangement holds"));
    command
        .args([name, "--exact", "--nocapture", "--test-threads=1"])
        .env("GQE_CHILD", dir);
    if let Some(tmp) = tmp {
        command.env("TMPDIR", tmp);
    }
    command.status().expect("the test's arrangement holds")
}

/// Whether a child process ended at its fault, by `abort`, and not by failing before it.
pub fn aborted(status: std::process::ExitStatus) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status.signal() == Some(6)
    }
    #[cfg(not(unix))]
    {
        !status.success()
    }
}

/// The ids of `nodes`, in order.
pub fn names(nodes: &[graph_query_engine::NodeView]) -> Vec<String> {
    nodes.iter().map(|n| n.name.clone()).collect()
}

/// The id the graph gave the node `name`, under the key of the same name.
pub fn id_of(
    h: &graph_query_engine::graph::Handle,
    partition: &str,
    kind: &str,
    name: &str,
) -> String {
    h.named(partition, kind, name, name)
        .expect("readable")
        .expect("the node is under its key")
        .node_id
}

/// `nodes` with the ids the graph gave them blanked: two graphs written the same hold the same
/// nodes under ids of their own.
pub fn without_ids(nodes: Vec<graph_query_engine::NodeView>) -> Vec<graph_query_engine::NodeView> {
    nodes
        .into_iter()
        .map(|n| graph_query_engine::NodeView {
            node_id: String::new(),
            root_value_id: String::new(),
            subject: n.subject.map(|s| graph_query_engine::SubjectRef {
                id: String::new(),
                ..s
            }),
            ..n
        })
        .collect()
}

/// `subjects` with the ids the graph gave them blanked.
pub fn subjects_without_ids(
    subjects: Vec<graph_query_engine::SubjectView>,
) -> Vec<graph_query_engine::SubjectView> {
    subjects
        .into_iter()
        .map(|s| graph_query_engine::SubjectView {
            subject_id: String::new(),
            ..s
        })
        .collect()
}

/// The names of the subjects in `h`'s scope, in order.
pub fn subject_names(h: &graph_query_engine::graph::Handle) -> Vec<String> {
    h.subjects()
        .expect("readable")
        .into_iter()
        .map(|s| s.name)
        .collect()
}
