//! Chat: a pod's conversation, the messages of every chat-format mergeable-document the pod
//! holds, reflected into the chat's zone of the graph and read back from there, a window at a
//! time. Spec: pod-docs, `components/mee-pdn/pod-tools/chat`.

mod format;

pub use format::{encode_header, encode_message, ChatFormat, Header, MessageId, Posted};

use std::collections::HashMap;
use std::sync::Arc;

use graph_query_engine::materialize::{KeyWrite, Node, Report, ToolOntology, ToolType};
use graph_query_engine::{
    Client, Event, Graph, GraphError, Handle, Materializer, Materializing, NodeView, PageRequest,
    TypeId,
};
use serde::Serialize;
use serde_json::{json, Value};

use crate::access::DataAccess;
use crate::materialize::{bounded, delivered, event, Newer, Pods, RECORDS_CHANGED};
use crate::mergeable::{placed_newer, Document};
use crate::records::{Records, RecordsError};
use crate::reflect::{instant, key_of, millis};
use crate::MAX_ENTRY_PAYLOAD;

/// Chat's client kind in the graph.
pub const KIND: &str = "chat";
/// Chat's version, registered with the graph.
pub const VERSION: &str = "1.0.0";
/// The type chat writes its messages as, which the host's ontology defines with a `content`
/// field.
pub const MESSAGE_TYPE: &str = "app:Message:v1";
/// The event chat announces after a write of its own.
pub const CHANGED: &str = "chat-changed";
/// The longest text of a message the graph holds, in bytes.
pub const MAX_TEXT: usize = 65_536;

/// A message's key in the graph: its chat document's key ([`key_of`]), its writer and its id,
/// `<member>/<record>/<writer>/<message>`, so one member's message never stands for another's.
fn message_key(chat: &str, writer: &str, id: &str) -> String {
    format!("{chat}/{writer}/{id}")
}

/// Registers chat with `graph`: its version, its type, and its materialization, which the engine
/// calls on [`CHANGED`] and [`RECORDS_CHANGED`] of the partitions chat is granted, reading the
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
            type_id: MESSAGE_TYPE.to_owned(),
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
            let chat = Chat::new(&records, client.clone(), partition).map_err(|e| e.to_string())?;
            let (report, newer) = chat.materialize().await.map_err(|e| e.to_string())?;
            self.newer.set(partition, newer);
            Ok(report)
        })
    }
}

/// Why a message was not sent.
#[derive(Debug, thiserror::Error)]
pub enum ChatError {
    #[error("a message has to say something: its text is blank")]
    Blank,
    #[error("a message of {0} bytes is over the {MAX_TEXT} a message's text takes")]
    TooLarge(usize),
    /// Written, and the graph does not show it yet: the host does not send it again.
    #[error("message {id} was written and is not shown yet: {error}")]
    Unshown {
        chat: String,
        id: String,
        #[source]
        error: GraphError,
    },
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
                .strip_suffix(&format!("/{}/{}", view.author, view.name))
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

/// Chat in one pod: written through `records`, materialized into the pod's partition of the graph
/// by the engine, and read back from there.
pub struct Chat<'a, R> {
    records: &'a R,
    client: Client,
    handle: Handle,
    partition: String,
}

impl<'a, R: Records> Chat<'a, R> {
    /// Chat in the pod of `partition`, through `client`, chat's way into the graph.
    ///
    /// # Errors
    ///
    /// Where chat is not granted the partition.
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

    /// Every chat document the pod holds, and how many operations a newer version wrote.
    async fn documents(&self) -> Result<(Vec<Held>, usize), RecordsError> {
        let mut found = Vec::new();
        let mut newer = 0;
        let data = DataAccess::new(self.records);
        for record in data.documents().await? {
            let operations = data.read_document(&record).await?;
            match Document::read::<ChatFormat>(record, &operations) {
                Some(document) => {
                    newer += document.newer;
                    found.push(Held { document });
                }
                // A newer header hides every operation of its chat.
                None if placed_newer::<ChatFormat>(&record, &operations) => {
                    newer += operations.len();
                }
                None => {}
            }
        }
        Ok((found, newer))
    }

    /// Brings chat's zone of the pod's partition in line with every chat document the pod
    /// holds: each message is a key of its own, its revision a digest of the message, so a
    /// materialization writes only the messages that are new or that another stands in place
    /// of. Also how a member's chat is caught up with no event.
    ///
    /// # Errors
    ///
    /// Where the record store or the graph fails.
    pub async fn catch_up(&self) -> Result<Report, ChatError> {
        Ok(self.materialize().await?.0)
    }

    /// [`Chat::catch_up`], and the count of operations a newer version wrote.
    async fn materialize(&self) -> Result<(Report, usize), ChatError> {
        // Keys before records: a message sent in between is then in neither, and is kept.
        let held: HashMap<String, Option<String>> = self
            .client
            .keys(KIND, &self.partition)?
            .into_iter()
            .map(|k| (k.key, k.revision))
            .collect();
        let (held_documents, newer) = self.documents().await?;
        let standing = Self::messages_of(&held_documents);
        let mut removed = 0;
        for key in held.keys().filter(|k| !standing.contains_key(*k)) {
            removed += self.client.remove(KIND, &self.partition, key)?.removed;
        }
        let writes: Vec<KeyWrite> = standing
            .into_iter()
            .filter(|(key, (revision, _))| held.get(key).and_then(Option::as_ref) != Some(revision))
            .map(|(key, (revision, node))| {
                KeyWrite::new(&self.partition, key)
                    .revision(revision)
                    .node(node)
            })
            .collect();
        let mut report = if writes.is_empty() {
            Report::default()
        } else {
            self.client.write_many(KIND, writes)?
        };
        report.removed += removed;
        Ok((report, newer))
    }

    /// Every message the chat documents hold, as its key, its revision and its node. Of one
    /// writer's messages under one id, the first in the store's order stands.
    fn messages_of(documents: &[Held]) -> HashMap<String, (String, Node)> {
        let mut messages = HashMap::new();
        for held in documents {
            let chat = key_of(&held.document.record);
            for (writer, posted) in &held.document.ops {
                let id = posted.id.to_string();
                let key = message_key(&chat, &writer.to_string(), &id);
                // A message written twice, as a retried append writes it, is shown once.
                if messages.contains_key(&key) {
                    continue;
                }
                let Some(payload) = encode_message(posted) else {
                    continue;
                };
                let revision = blake3::hash(&payload).to_hex().to_string();
                let text = bounded(&posted.text, MAX_TEXT);
                let value = match posted.reply_to {
                    Some(reply_to) => {
                        json!({ "content": text, "reply_to": reply_to.to_string() })
                    }
                    None => json!({ "content": text }),
                };
                let node = Node::new(
                    id,
                    MESSAGE_TYPE,
                    value,
                    writer.to_string(),
                    instant(posted.at),
                );
                messages.insert(key, (revision, node));
            }
        }
        messages
    }

    /// Sends `text` into the pod's chat, written `at` milliseconds since 1970: appended to the
    /// chat document placed first, or to a new one where the pod holds none; announced to the
    /// engine, which materializes it, and read back from the graph, so the writer reads its own
    /// message.
    ///
    /// # Errors
    ///
    /// [`ChatError::Blank`] and [`ChatError::TooLarge`] for a message that is not sent;
    /// [`ChatError::Unshown`] where it is written and the graph fails; otherwise where the record
    /// store or the graph fails.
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
        if text.len() > MAX_TEXT || payload.len() > MAX_ENTRY_PAYLOAD {
            return Err(ChatError::TooLarge(text.len()));
        }
        let data = DataAccess::new(self.records);
        let first = self
            .documents()
            .await?
            .0
            .into_iter()
            .map(|h| (h.document.header.at, h.document.record))
            .min();
        let record = match first {
            Some((_, record)) => record,
            None => {
                data.start_chat_archive(&encode_header(&Header { at }))
                    .await?
            }
        };
        data.archive_message(&record, &payload).await?;
        let (chat, id) = (key_of(&record), posted.id.to_string());
        self.read_back(&chat, &id)
            .await
            .map_err(|error| ChatError::Unshown { chat, id, error })
    }

    async fn read_back(&self, chat: &str, id: &str) -> Result<Message, GraphError> {
        let deliveries = self
            .client
            .deliver(&[event(CHANGED, &self.partition)])
            .await?;
        delivered(KIND, deliveries).map_err(GraphError::Unavailable)?;
        let writer = self.records.identity().to_string();
        self.get(chat, &writer, id)?
            .ok_or_else(|| GraphError::Unavailable(format!("message {id} could not be read back")))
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
            type_id: Some(TypeId::new(MESSAGE_TYPE)),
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

    /// The message `id` that `author` wrote in the chat document `chat`, where the graph holds it.
    ///
    /// # Errors
    ///
    /// Where the graph cannot be read.
    pub fn get(&self, chat: &str, author: &str, id: &str) -> Result<Option<Message>, GraphError> {
        Ok(self
            .handle
            .named(&self.partition, KIND, &message_key(chat, author, id), id)?
            .map(Message::from))
    }
}
