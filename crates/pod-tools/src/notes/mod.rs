//! Notes: texts a pod's members edit together, each a mergeable-document whose operations are
//! batches of edits, folded and reflected into notes' zone of the graph. Spec: pod-docs, `components/mee-pdn/pod-tools/notes`.

mod edit;
mod fold;
mod format;

pub use edit::{spans, Change, Typing, DUE_BYTES, DUE_STEPS};
pub use fold::{Char, Text};
pub use format::{
    encode_batch, encode_header, is_title, Batch, BatchId, CharId, Header, NoteFormat, NoteRef,
    Span, Step, Style,
};

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use graph_query_engine::materialize::{KeyWrite, Node, Report, ToolOntology, ToolType};
use graph_query_engine::{
    Client, Event, Find, Graph, GraphError, Handle, Materializer, Materializing, NodeView,
};
use pdn_types::{PdnId, RecordKind, RecordRef};
use serde::Serialize;
use serde_json::json;

use crate::access::DataAccess;
use crate::materialize::{bounded, delivered, event, Newer, Pods, RECORDS_CHANGED};
use crate::mergeable::{documents, placed_newer, Document};
use crate::records::{Records, RecordsError};
use crate::reflect::{instant, key_of, millis, record_of};
use crate::MAX_ENTRY_PAYLOAD;

/// A note, read from its document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub record: RecordRef,
    pub title: String,
    /// Milliseconds since 1970 by the writers' clocks, trusted as they are: the header's, and
    /// the newest of it and the batches'.
    pub created_at: u64,
    pub edited_at: u64,
    /// In the store's order.
    pub batches: Vec<Batch>,
    pub malformed: usize,
}

impl Note {
    pub fn author(&self) -> PdnId {
        self.record.member
    }

    /// The note from its document. A batch under an id its writer cannot have chosen is
    /// malformed, so no member takes another's batch out by reusing its id.
    pub fn from_document(document: Document<Header, Batch>) -> Self {
        let written = document.ops.len();
        let batches: Vec<Batch> = document
            .ops
            .into_iter()
            .filter(|(writer, batch)| batch.id.is_by(*writer))
            .map(|(_, batch)| batch)
            .collect();
        let malformed = document
            .malformed
            .saturating_add(written.saturating_sub(batches.len()));
        let edited_at = batches
            .iter()
            .map(|b| b.at)
            .fold(document.header.at, u64::max);
        Self {
            record: document.record,
            title: document.header.title,
            created_at: document.header.at,
            edited_at,
            batches,
            malformed,
        }
    }

    /// The note's text: its batches folded, then `local`, the batches this writer has not read
    /// back yet. A batch read back counts once, from the store.
    pub fn text<'a>(&'a self, local: impl IntoIterator<Item = &'a Batch>) -> Text {
        Text::fold(self.batches.iter().chain(local))
    }
}

/// Why a note was not written.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NoteError {
    #[error("not a note title: 1 to 200 bytes of UTF-8 on one line")]
    NotATitle,
    #[error("not a batch of edits: no step, an empty text or span, or more than a count holds")]
    NotABatch,
    #[error("a batch under an id this identity did not choose")]
    NotYourBatch,
    #[error("an edit of {0} bytes is over the {MAX_ENTRY_PAYLOAD} one write takes")]
    TooLarge(usize),
    #[error(transparent)]
    Records(#[from] RecordsError),
}

/// Places a note titled `title`, created `at` milliseconds since 1970.
///
/// # Errors
///
/// A title that is not one, or the record store failing.
pub async fn create(records: &impl Records, title: &str, at: u64) -> Result<RecordRef, NoteError> {
    let header = encode_header(&Header {
        title: title.to_owned(),
        at,
    })
    .ok_or(NoteError::NotATitle)?;
    Ok(DataAccess::new(records).start_document(&header).await?)
}

/// Writes a batch of edits to a note.
///
/// # Errors
///
/// A batch that does not encode, is over [`MAX_ENTRY_PAYLOAD`] or has an id that is not the
/// writer's ([`BatchId::by`]), or the record store failing.
pub async fn write(
    records: &impl Records,
    note: &RecordRef,
    batch: &Batch,
) -> Result<(), NoteError> {
    if !batch.id.is_by(records.identity()) {
        return Err(NoteError::NotYourBatch);
    }
    let payload = encode_batch(batch).ok_or(NoteError::NotABatch)?;
    if payload.len() > MAX_ENTRY_PAYLOAD {
        return Err(NoteError::TooLarge(payload.len()));
    }
    Ok(DataAccess::new(records)
        .add_to_document(note, &payload)
        .await?)
}

/// Every note the pod holds, by title and then by record.
///
/// # Errors
///
/// Where the record store fails.
pub async fn list(records: &impl Records) -> Result<Vec<Note>, RecordsError> {
    let mut notes: Vec<Note> = documents::<NoteFormat>(records)
        .await?
        .into_iter()
        .map(Note::from_document)
        .collect();
    notes.sort_by(|a, b| (&a.title, a.record).cmp(&(&b.title, b.record)));
    Ok(notes)
}

/// Notes' client kind in the graph.
pub const KIND: &str = "notes";
/// The name of a note's one node under its key.
const NODE: &str = "note";
/// Notes' version, registered with the graph.
pub const VERSION: &str = "1.0.0";
/// The type notes writes its notes as, which the host's ontology defines with `title` and
/// `content` fields.
pub const NOTE_TYPE: &str = "app:Note:v1";
/// The event notes announces after a write of its own.
pub const CHANGED: &str = "notes-changed";
/// The longest text of a note the graph holds, in bytes; a longer one is cut in the graph.
pub const MAX_TEXT: usize = 262_144;

/// Registers notes with `graph`: its version, its type, and its materialization, which the engine
/// calls on [`CHANGED`] and [`RECORDS_CHANGED`] of the partitions notes is granted, reading the
/// records through `pods`. Returns the count of newer operations each materialization found.
///
/// # Errors
///
/// Where the graph refuses the registration.
pub fn register<P: Pods>(graph: &Graph, pods: Arc<P>) -> Result<Arc<Newer>, GraphError> {
    graph.register(ToolOntology {
        kind: KIND.to_owned(),
        version: VERSION.to_owned(),
        types: vec![ToolType {
            type_id: NOTE_TYPE.to_owned(),
            extends: None,
            embeddable: true,
        }],
        relations: Vec::new(),
    })?;
    let newer = Arc::new(Newer::default());
    graph.register_materializer(
        KIND,
        &[CHANGED, RECORDS_CHANGED],
        Arc::new(Materialization {
            pods,
            newer: Arc::clone(&newer),
        }),
    )?;
    Ok(newer)
}

struct Materialization<P> {
    pods: Arc<P>,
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
            let notes =
                Notes::new(&records, client.clone(), partition).map_err(|e| e.to_string())?;
            let (report, newer) = notes.materialize().await.map_err(|e| e.to_string())?;
            self.newer.set(partition, newer);
            Ok(report)
        })
    }
}

/// A note as the graph holds it: its text folded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NoteView {
    /// The note's document, as a key.
    pub key: String,
    pub title: String,
    /// At most [`MAX_TEXT`] bytes of it; [`Notes::whole_text`] reads all.
    pub text: String,
    /// The member that placed it.
    pub author: String,
    /// Milliseconds since 1970 by the writers' clocks: the newest of its header and batches.
    pub edited_at: u64,
}

impl From<NodeView> for NoteView {
    fn from(view: NodeView) -> Self {
        let field = |name: &str| {
            view.value
                .get(name)
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        Self {
            title: field("title"),
            text: field("content"),
            edited_at: millis(&view.at),
            key: view.key,
            author: view.author,
        }
    }
}

/// Why notes did not do what they were asked.
#[derive(Debug, thiserror::Error)]
pub enum NotesError {
    #[error("no note is held under '{0}'")]
    Unknown(String),
    /// The note no longer reads what the editor started from; nothing was written. Holds the note
    /// as it reads now, for the host to write over it or save a second note.
    #[error("the note changed since it was read")]
    Changed(Box<NoteView>),
    /// Nothing was written: the new text is over [`MAX_TEXT`], or the note is and the editor did
    /// not start from all of it.
    #[error(
        "a note's text of {0} bytes is over the {MAX_TEXT} the graph holds, so it is not saved"
    )]
    TooLong(usize),
    /// Written, and the graph does not show it yet: the host does not write it again.
    #[error("note '{key}' was written and is not shown yet: {error}")]
    Unshown {
        key: String,
        #[source]
        error: GraphError,
    },
    #[error(transparent)]
    Note(#[from] NoteError),
    #[error(transparent)]
    Graph(#[from] GraphError),
    #[error(transparent)]
    Records(#[from] RecordsError),
}

/// Notes in one pod: written through `records`, materialized into the pod's partition of the graph
/// by the engine, and read back from there.
pub struct Notes<'a, R> {
    records: &'a R,
    client: Client,
    handle: Handle,
    partition: String,
}

impl<'a, R: Records> Notes<'a, R> {
    /// Notes in the pod of `partition`, through `client`, notes' way into the graph.
    ///
    /// # Errors
    ///
    /// Where notes is not granted the partition.
    pub fn new(
        records: &'a R,
        client: Client,
        partition: impl Into<String>,
    ) -> Result<Self, GraphError> {
        let partition = partition.into();
        let client = client.within(partition.clone())?;
        let handle = client.handle();
        Ok(Self {
            records,
            client,
            handle,
            partition,
        })
    }

    /// Brings notes' zone of the pod's partition in line with every note the pod holds: a note
    /// whose operations changed is folded and written again. Also how a member's notes are caught up
    /// with no event.
    ///
    /// # Errors
    ///
    /// Where the record store or the graph fails.
    pub async fn catch_up(&self) -> Result<Report, NotesError> {
        Ok(self.materialize().await?.0)
    }

    /// [`Notes::catch_up`], and the count of operations a newer version wrote.
    async fn materialize(&self) -> Result<(Report, usize), NotesError> {
        let held: HashMap<String, Option<String>> = self
            .client
            .keys(KIND, &self.partition)?
            .into_iter()
            .map(|k| (k.key, k.revision))
            .collect();
        let mut newer = 0;
        let mut notes = Vec::new();
        let data = DataAccess::new(self.records);
        for record in data.documents().await? {
            let operations = data.read_document(&record).await?;
            match Document::read::<NoteFormat>(record, &operations) {
                Some(document) => {
                    newer += document.newer;
                    notes.push(Note::from_document(document));
                }
                // A newer header hides every operation of its note.
                None if placed_newer::<NoteFormat>(&record, &operations) => {
                    newer += operations.len();
                }
                None => {}
            }
        }
        let standing: HashSet<String> = notes.iter().map(|n| key_of(&n.record)).collect();
        let mut removed = 0;
        for key in held.keys().filter(|k| !standing.contains(*k)) {
            removed += self.client.remove(KIND, &self.partition, key)?.removed;
        }
        let writes: Vec<KeyWrite> = notes
            .iter()
            .filter(|n| held.get(&key_of(&n.record)) != Some(&Some(revision(n))))
            .map(|n| self.write_of(n))
            .collect();
        let mut report = if writes.is_empty() {
            Report::default()
        } else {
            self.client.write_many(KIND, writes)?
        };
        report.removed += removed;
        Ok((report, newer))
    }

    fn write_of(&self, note: &Note) -> KeyWrite {
        let text = note.text([]).as_string();
        KeyWrite::new(&self.partition, key_of(&note.record))
            .revision(revision(note))
            .node(
                Node::new(
                    NODE,
                    NOTE_TYPE,
                    json!({ "title": note.title, "content": bounded(&text, MAX_TEXT) }),
                    note.author().to_string(),
                    instant(note.edited_at),
                )
                .labelled(&note.title),
            )
    }

    /// Every note the graph holds, by title and then by key.
    ///
    /// # Errors
    ///
    /// Where the graph cannot be read.
    pub fn list(&self) -> Result<Vec<NoteView>, GraphError> {
        let mut notes: Vec<NoteView> = self
            .handle
            .find(&Find {
                query: None,
                subjects: None,
                kind: Some(KIND),
            })?
            .into_iter()
            .map(NoteView::from)
            .collect();
        notes.sort_by(|a, b| (&a.title, &a.key).cmp(&(&b.title, &b.key)));
        Ok(notes)
    }

    /// The note under `key`, where the graph holds it.
    ///
    /// # Errors
    ///
    /// Where the graph cannot be read.
    pub fn get(&self, key: &str) -> Result<Option<NoteView>, GraphError> {
        Ok(self
            .handle
            .named(&self.partition, KIND, key, NODE)?
            .map(NoteView::from))
    }

    /// The whole text of the note under `key`, folded from its records.
    ///
    /// # Errors
    ///
    /// A key that names no note the pod holds, or the record store failing.
    pub async fn whole_text(&self, key: &str) -> Result<String, NotesError> {
        Ok(self.read(key).await?.1.text([]).as_string())
    }

    async fn read(&self, key: &str) -> Result<(RecordRef, Note), NotesError> {
        let unknown = || NotesError::Unknown(key.to_owned());
        let record = record_of(key, RecordKind::MergeableDocument).ok_or_else(unknown)?;
        let operations = DataAccess::new(self.records).read_document(&record).await?;
        let note = Document::read::<NoteFormat>(record, &operations)
            .map(Note::from_document)
            .ok_or_else(unknown)?;
        Ok((record, note))
    }

    /// Places a note titled `title`, created `at` milliseconds since 1970, and reads it back
    /// from the graph.
    ///
    /// # Errors
    ///
    /// A title that is not one, or the record store failing; [`NotesError::Unshown`] where the
    /// note is placed and the graph fails.
    pub async fn create(&self, title: &str, at: u64) -> Result<NoteView, NotesError> {
        let key = key_of(&create(self.records, title, at).await?);
        self.read_back(&key)
            .await
            .map_err(|error| NotesError::Unshown { key, error })
    }

    /// Makes the note under `key` read `text`, where it still reads `seen`, the text the editor
    /// started from: the difference written as one batch, stamped `at`; then read back from the
    /// graph.
    ///
    /// # Errors
    ///
    /// [`NotesError::Changed`] where the note no longer reads `seen`; [`NotesError::TooLong`]
    /// where `text` is over [`MAX_TEXT`], or the note is and `seen` is not all of it
    /// ([`Notes::whole_text`]); [`NotesError::Unshown`] where the batch is written and the graph
    /// fails; a key that names no note the pod holds, a batch that is not written, or the record
    /// store or the graph failing.
    pub async fn set_text(
        &self,
        key: &str,
        seen: &str,
        text: &str,
        at: u64,
    ) -> Result<NoteView, NotesError> {
        if text.len() > MAX_TEXT {
            return Err(NotesError::TooLong(text.len()));
        }
        let (record, note) = self.read(key).await?;
        let shown = note.text([]);
        let current = shown.as_string();
        if current != seen && current != text {
            if current.len() > MAX_TEXT {
                return Err(NotesError::TooLong(current.len()));
            }
            let current = self.read_back(key).await?;
            return Err(NotesError::Changed(Box::new(current)));
        }
        let mut written = false;
        if let Some(change) = Change::between(&shown, text) {
            let mut typing = Typing::default();
            let writer = self.records.identity();
            typing.change(&shown, &change, || BatchId::by(writer));
            if let Some(batch) = typing.take(at) {
                write(self.records, &record, &batch).await?;
                written = true;
            }
        }
        self.read_back(key).await.map_err(|error| {
            if written {
                NotesError::Unshown {
                    key: key.to_owned(),
                    error,
                }
            } else {
                error.into()
            }
        })
    }

    async fn read_back(&self, key: &str) -> Result<NoteView, GraphError> {
        let deliveries = self
            .client
            .deliver(&[event(CHANGED, &self.partition)])
            .await?;
        delivered(KIND, deliveries).map_err(GraphError::Unavailable)?;
        self.get(key)?
            .ok_or_else(|| GraphError::Unavailable(format!("note {key} could not be read back")))
    }
}

/// What a note's key stands on: a digest of everything read of it, so that one operation read in
/// place of another changes it.
fn revision(note: &Note) -> String {
    let mut digest = blake3::Hasher::new();
    let header = Header {
        title: note.title.clone(),
        at: note.created_at,
    };
    let parts =
        std::iter::once(encode_header(&header)).chain(note.batches.iter().map(encode_batch));
    for part in parts.flatten() {
        digest.update(&part.len().to_be_bytes());
        digest.update(&part);
    }
    format!("{}+{}", digest.finalize().to_hex(), note.malformed)
}
