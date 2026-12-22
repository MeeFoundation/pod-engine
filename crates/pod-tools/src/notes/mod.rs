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
use graph_query_engine::{Find, Graph, GraphError, Handle, NodeView};
use pdn_types::{PdnId, RecordKind, RecordRef};
use serde::Serialize;
use serde_json::json;

use crate::mergeable::{documents, Document};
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

    /// The note from its document.
    pub fn from_document(document: Document<Header, Batch>) -> Self {
        let batches: Vec<Batch> = document.ops.into_iter().map(|(_, batch)| batch).collect();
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
            malformed: document.malformed,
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
    Ok(records
        .place(RecordKind::MergeableDocument, &header)
        .await?)
}

/// Writes a batch of edits to a note.
///
/// # Errors
///
/// A batch that does not encode or is over [`MAX_ENTRY_PAYLOAD`], or the record store failing.
pub async fn write(
    records: &impl Records,
    note: &RecordRef,
    batch: &Batch,
) -> Result<(), NoteError> {
    let payload = encode_batch(batch).ok_or(NoteError::NotABatch)?;
    if payload.len() > MAX_ENTRY_PAYLOAD {
        return Err(NoteError::TooLarge(payload.len()));
    }
    Ok(records.append(note, &payload).await?)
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

/// Registers notes with `graph`, each note one node of `note_type`, a type of the host's
/// ontology with `title` and `content` fields.
///
/// # Errors
///
/// Where the graph refuses the registration.
pub fn register(graph: &Graph, note_type: &str) -> Result<(), GraphError> {
    graph.register(ToolOntology {
        kind: KIND.to_owned(),
        types: vec![ToolType {
            type_id: note_type.to_owned(),
            extends: None,
            embeddable: true,
        }],
        relations: Vec::new(),
    })
}

/// A note as the graph holds it: its text folded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NoteView {
    /// The note's document, as a key.
    pub key: String,
    pub title: String,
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
    #[error(transparent)]
    Note(#[from] NoteError),
    #[error(transparent)]
    Graph(#[from] GraphError),
    #[error(transparent)]
    Records(#[from] RecordsError),
}

/// Notes in one pod: written through `records`, reflected into the pod's partition of `graph`
/// and read back from there.
pub struct Notes<'a, R> {
    records: &'a R,
    graph: Arc<Graph>,
    handle: Handle,
    partition: String,
    note_type: String,
}

impl<'a, R: Records> Notes<'a, R> {
    pub fn new(
        records: &'a R,
        graph: Arc<Graph>,
        partition: impl Into<String>,
        note_type: impl Into<String>,
    ) -> Self {
        let partition = partition.into();
        let handle = graph.handle([partition.clone()]);
        Self {
            records,
            graph,
            handle,
            partition,
            note_type: note_type.into(),
        }
    }

    /// Brings notes' zone of the pod's partition in line with every note the pod holds: a note
    /// whose operations grew is folded and written again.
    ///
    /// # Errors
    ///
    /// Where the record store or the graph fails.
    pub async fn catch_up(&self) -> Result<Report, NotesError> {
        let held: HashMap<String, Option<String>> = self
            .graph
            .keys(KIND, &self.partition)?
            .into_iter()
            .map(|k| (k.key, k.revision))
            .collect();
        let notes = list(self.records).await?;
        let standing: HashSet<String> = notes.iter().map(|n| key_of(&n.record)).collect();
        let mut removed = 0;
        for key in held.keys().filter(|k| !standing.contains(*k)) {
            removed += self.graph.remove(KIND, &self.partition, key)?.removed;
        }
        let writes: Vec<KeyWrite> = notes
            .iter()
            .filter(|n| held.get(&key_of(&n.record)) != Some(&Some(revision(n))))
            .map(|n| self.write_of(n))
            .collect();
        let mut report = if writes.is_empty() {
            Report::default()
        } else {
            self.graph.write_many(KIND, writes)?
        };
        report.removed += removed;
        Ok(report)
    }

    fn write_of(&self, note: &Note) -> KeyWrite {
        let text = note.text([]).as_string();
        KeyWrite::new(&self.partition, key_of(&note.record))
            .revision(revision(note))
            .node(
                Node::new(
                    NODE,
                    &self.note_type,
                    json!({ "title": note.title, "content": text }),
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

    /// Places a note titled `title`, created `at` milliseconds since 1970, and reads it back
    /// from the graph.
    ///
    /// # Errors
    ///
    /// A title that is not one, or the record store or the graph failing.
    pub async fn create(&self, title: &str, at: u64) -> Result<NoteView, NotesError> {
        let record = create(self.records, title, at).await?;
        self.read_back(&key_of(&record)).await
    }

    /// Makes the note under `key` read `text`: the change from the note as its records fold now
    /// written as one batch, stamped `at`; then read back from the graph.
    ///
    /// # Errors
    ///
    /// A key that names no note the pod holds, a batch that is not written, or the record store
    /// or the graph failing.
    pub async fn set_text(&self, key: &str, text: &str, at: u64) -> Result<NoteView, NotesError> {
        let unknown = || NotesError::Unknown(key.to_owned());
        let record = record_of(key, RecordKind::MergeableDocument).ok_or_else(unknown)?;
        let operations = self.records.operations(&record).await?;
        let note = Document::read::<NoteFormat>(record, &operations)
            .map(Note::from_document)
            .ok_or_else(unknown)?;
        let shown = note.text([]);
        if let Some(change) = Change::between(&shown, text) {
            let mut typing = Typing::default();
            typing.change(&shown, &change, BatchId::random);
            if let Some(batch) = typing.take(at) {
                write(self.records, &record, &batch).await?;
            }
        }
        self.read_back(key).await
    }

    async fn read_back(&self, key: &str) -> Result<NoteView, NotesError> {
        self.catch_up().await?;
        self.get(key)?.ok_or_else(|| {
            NotesError::Graph(GraphError::Unavailable(format!(
                "note {key} was written and could not be read back"
            )))
        })
    }
}

/// What a note's key stands on: how many batches and malformed operations it holds, which only
/// grow.
fn revision(note: &Note) -> String {
    format!("{}+{}", note.batches.len(), note.malformed)
}
