//! Chat: a pod's conversation, the messages of every chat-format mergeable-document the pod
//! holds, reflected into the chat's zone of the graph and read back from there, a window at a
//! time. Spec: pod-docs, `components/mee-pdn/pod-tools/chat`.

mod format;

pub use format::{encode_header, encode_message, ChatFormat, Header, MessageId, Posted};

use std::collections::HashMap;
use std::sync::Arc;

use graph_query_engine::materialize::{KeyWrite, Node, Report, ToolOntology, ToolType};
use graph_query_engine::{Graph, GraphError, Handle, NodeView, PageRequest, TypeId};
use pdn_types::RecordKind;
use serde::Serialize;
use serde_json::{json, Value};

use crate::mergeable::Document;
use crate::records::{Records, RecordsError};
use crate::reflect::{instant, key_of, millis};
use crate::MAX_ENTRY_PAYLOAD;

/// Chat's client kind in the graph.
pub const KIND: &str = "chat";

/// The revision of every message's key: a message, once in its document, never changes.
const REVISION: &str = "1";

/// A message's key in the graph: its chat document's key ([`key_of`]) and its id,
/// `<member>/<record>/<message>`.
fn message_key(chat: &str, id: &str) -> String {
    format!("{chat}/{id}")
}

/// Registers chat with `graph`, its messages of `message_type`, a type of the host's ontology
/// with a `content` field.
///
/// # Errors
///
/// Where the graph refuses the registration.
pub fn register(graph: &Graph, message_type: &str) -> Result<(), GraphError> {
    graph.register(ToolOntology {
        kind: KIND.to_owned(),
        types: vec![ToolType {
            type_id: message_type.to_owned(),
            extends: None,
            embeddable: true,
        }],
        relations: Vec::new(),
    })
}

/// Why a message was not sent.
#[derive(Debug, thiserror::Error)]
pub enum ChatError {
    #[error("a message has to say something: its text is blank")]
    Blank,
    #[error("a message of {0} bytes is over the {MAX_ENTRY_PAYLOAD} one write takes")]
    TooLarge(usize),
    #[error(transparent)]
    Graph(#[from] GraphError),
    #[error(transparent)]
    Records(#[from] RecordsError),
}

/// One message, read back from the graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Message {
    pub id: String,
    /// The chat document it was written in, as a key.
    pub chat: String,
    /// The member that wrote it, as the store recorded.
    pub author: String,
    /// Milliseconds since 1970 by the writer's clock.
    pub at: u64,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
}

impl From<NodeView> for Message {
    fn from(view: NodeView) -> Self {
        let field = |name: &str| {
            view.value
                .get(name)
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        Self {
            text: field("content").unwrap_or_default(),
            reply_to: field("reply_to"),
            at: millis(&view.at),
            chat: view
                .key
                .strip_suffix(&format!("/{}", view.name))
                .unwrap_or(&view.key)
                .to_owned(),
            id: view.name,
            author: view.author,
        }
    }
}

/// Messages of a window, oldest first, and how many the chat holds in all.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Window {
    pub messages: Vec<Message>,
    pub total: usize,
}

/// A chat document as read.
struct Held {
    document: Document<Header, Posted>,
}

/// Chat in one pod: written through `records`, read through the pod's partition of `graph`.
pub struct Chat<'a, R> {
    records: &'a R,
    graph: Arc<Graph>,
    handle: Handle,
    partition: String,
    message_type: String,
}

impl<'a, R: Records> Chat<'a, R> {
    pub fn new(
        records: &'a R,
        graph: Arc<Graph>,
        partition: impl Into<String>,
        message_type: impl Into<String>,
    ) -> Self {
        let partition = partition.into();
        let handle = graph.handle([partition.clone()]);
        Self {
            records,
            graph,
            handle,
            partition,
            message_type: message_type.into(),
        }
    }

    async fn documents(&self) -> Result<Vec<Held>, RecordsError> {
        let mut found = Vec::new();
        for record in self.records.list().await? {
            if record.kind != RecordKind::MergeableDocument {
                continue;
            }
            let operations = self.records.operations(&record).await?;
            if let Some(document) = Document::read::<ChatFormat>(record, &operations) {
                found.push(Held { document });
            }
        }
        Ok(found)
    }

    /// Brings chat's zone of the pod's partition in line with every chat document the pod
    /// holds: each message is a key of its own, written once, when catch-up first finds it, so a
    /// catch-up writes only the messages that are new.
    ///
    /// # Errors
    ///
    /// Where the record store or the graph fails.
    pub async fn catch_up(&self) -> Result<Report, ChatError> {
        let held_documents = self.documents().await?;
        let held: HashMap<String, Option<String>> = self
            .graph
            .keys(KIND, &self.partition)?
            .into_iter()
            .map(|k| (k.key, k.revision))
            .collect();
        let standing = self.messages_of(&held_documents);
        let mut removed = 0;
        for key in held.keys().filter(|k| !standing.contains_key(*k)) {
            removed += self.graph.remove(KIND, &self.partition, key)?.removed;
        }
        let writes: Vec<KeyWrite> = standing
            .into_iter()
            .filter(|(key, _)| held.get(key) != Some(&Some(REVISION.to_owned())))
            .map(|(key, node)| {
                KeyWrite::new(&self.partition, key)
                    .revision(REVISION)
                    .node(node)
            })
            .collect();
        let mut report = if writes.is_empty() {
            Report::default()
        } else {
            self.graph.write_many(KIND, writes)?
        };
        report.removed += removed;
        Ok(report)
    }

    /// Every message the chat documents hold, as its key and its node.
    fn messages_of(&self, documents: &[Held]) -> HashMap<String, Node> {
        let mut messages = HashMap::new();
        for held in documents {
            let chat = key_of(&held.document.record);
            for (writer, posted) in &held.document.ops {
                let id = posted.id.to_string();
                let key = message_key(&chat, &id);
                // A message written twice, as a retried append writes it, is shown once.
                if messages.contains_key(&key) {
                    continue;
                }
                let value = match posted.reply_to {
                    Some(reply_to) => {
                        json!({ "content": posted.text, "reply_to": reply_to.to_string() })
                    }
                    None => json!({ "content": posted.text }),
                };
                let node = Node::new(
                    id,
                    &self.message_type,
                    value,
                    writer.to_string(),
                    instant(posted.at),
                );
                messages.insert(key, node);
            }
        }
        messages
    }

    /// Sends `text` into the pod's chat, written `at` milliseconds since 1970: appended to the
    /// chat document placed first, or to a new one where the pod holds none; then caught up and
    /// read back from the graph, so the writer reads its own message.
    ///
    /// # Errors
    ///
    /// [`ChatError::Blank`] and [`ChatError::TooLarge`] for a message that is not sent; otherwise
    /// where the record store or the graph fails.
    pub async fn send(
        &self,
        text: &str,
        reply_to: Option<MessageId>,
        at: u64,
    ) -> Result<Message, ChatError> {
        let posted = Posted {
            id: MessageId::random(),
            at,
            reply_to,
            text: text.to_owned(),
        };
        let payload = encode_message(&posted).ok_or(ChatError::Blank)?;
        if payload.len() > MAX_ENTRY_PAYLOAD {
            return Err(ChatError::TooLarge(payload.len()));
        }
        let first = self
            .documents()
            .await?
            .into_iter()
            .map(|h| (h.document.header.at, h.document.record))
            .min();
        let record = match first {
            Some((_, record)) => record,
            None => {
                self.records
                    .place(
                        RecordKind::MergeableDocument,
                        &encode_header(&Header { at }),
                    )
                    .await?
            }
        };
        self.records.append(&record, &payload).await?;
        self.catch_up().await?;
        self.get(&key_of(&record), &posted.id.to_string())?
            .ok_or_else(|| {
                ChatError::Graph(GraphError::Unavailable(format!(
                    "message {} was written and could not be read back",
                    posted.id
                )))
            })
    }

    /// The window of `limit` messages that ends `offset` messages before the newest, oldest
    /// first, read from the graph.
    ///
    /// # Errors
    ///
    /// Where the graph cannot be read.
    pub fn window(&self, limit: usize, offset: usize) -> Result<Window, GraphError> {
        let page = self.handle.page(&PageRequest {
            kind: Some(KIND.to_owned()),
            type_id: Some(TypeId::new(&self.message_type)),
            newest_first: true,
            offset,
            limit,
        })?;
        let mut messages: Vec<Message> = page.nodes.into_iter().map(Message::from).collect();
        messages.reverse();
        Ok(Window {
            messages,
            total: page.total,
        })
    }

    /// The message `id` of the chat document `chat`, where the graph holds it.
    ///
    /// # Errors
    ///
    /// Where the graph cannot be read.
    pub fn get(&self, chat: &str, id: &str) -> Result<Option<Message>, GraphError> {
        Ok(self
            .handle
            .named(&self.partition, KIND, &message_key(chat, id), id)?
            .map(Message::from))
    }
}
