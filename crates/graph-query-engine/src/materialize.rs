//! The materialization interface's types: a client's registration ([`ToolOntology`]), what it
//! writes under a key ([`KeyWrite`]), and what the engine reports it left out ([`Report`]). Spec:
//! the materialization-interface capability of pod-docs' `graph-query-engine`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;

/// The node a claim is about, in the claim's partition, named by its client, key and name. The
/// engine keeps no subject of its own: a subject is a node its client writes and removes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct About {
    /// The client whose zone the subject is in. `None`: the writer's own.
    pub kind: Option<String>,
    /// The key the subject is under. `None`: the write's own.
    pub key: Option<String>,
    /// The subject node, by name.
    pub name: String,
}

impl About {
    /// A subject written in the same write.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            kind: None,
            key: None,
            name: name.into(),
        }
    }

    /// A subject under another key of the writer's own zone.
    pub fn under(key: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            key: Some(key.into()),
            ..Self::new(name)
        }
    }

    /// A subject in another client's zone.
    pub fn in_zone(
        kind: impl Into<String>,
        key: impl Into<String>,
        name: impl Into<String>,
    ) -> Self {
        Self {
            kind: Some(kind.into()),
            ..Self::under(key, name)
        }
    }
}

/// One node a client writes. The engine gives it its id.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    /// The client's name for the node, unique within its key.
    pub name: String,
    /// A type the client's ontology declares.
    pub type_id: String,
    /// A value of the type's shape.
    pub value: Value,
    /// What a reader calls the node, stored as given: a subject's name.
    pub label: Option<String>,
    /// The subject node a claim is about. A node that names none is no claim; one whose subject
    /// is not written reads as about nothing until it is.
    pub about: Option<About>,
    /// The member the client attributes the node to, stored as given.
    pub author: String,
    pub at: OffsetDateTime,
    pub device: Option<String>,
}

impl Node {
    /// A node about no subject, with no label, on no named device.
    pub fn new(
        name: impl Into<String>,
        type_id: impl Into<String>,
        value: Value,
        author: impl Into<String>,
        at: OffsetDateTime,
    ) -> Self {
        Self {
            name: name.into(),
            type_id: type_id.into(),
            value,
            label: None,
            about: None,
            author: author.into(),
            at,
            device: None,
        }
    }

    /// The same node, about `subject`: a claim.
    #[must_use]
    pub fn about(mut self, subject: About) -> Self {
        self.about = Some(subject);
        self
    }

    /// The same node, called `label` by its readers.
    #[must_use]
    pub fn labelled(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// The same node, written on `device`.
    #[must_use]
    pub fn on(mut self, device: impl Into<String>) -> Self {
        self.device = Some(device.into());
        self
    }
}

/// A relation from a node of the same write to a node of the same partition, named by its client,
/// key and name, in the writer's own zone or another client's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Relation {
    /// A name the client's ontology declares.
    pub name: String,
    /// A node of the same write, by name.
    pub from: String,
    /// The client whose zone the target is in. `None`: the writer's own.
    pub to_kind: Option<String>,
    /// The key the target is under. `None`: the write's own.
    pub to_key: Option<String>,
    /// The target node, by name.
    pub to: String,
}

impl Relation {
    /// A relation to a node of the same write.
    pub fn new(name: impl Into<String>, from: impl Into<String>, to: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            from: from.into(),
            to_kind: None,
            to_key: None,
            to: to.into(),
        }
    }

    /// A relation to a node under another key of the writer's own zone.
    pub fn into_key(
        name: impl Into<String>,
        from: impl Into<String>,
        key: impl Into<String>,
        to: impl Into<String>,
    ) -> Self {
        Self {
            to_key: Some(key.into()),
            ..Self::new(name, from, to)
        }
    }

    /// A relation to a node of another client's zone.
    pub fn into_zone(
        name: impl Into<String>,
        from: impl Into<String>,
        kind: impl Into<String>,
        key: impl Into<String>,
        to: impl Into<String>,
    ) -> Self {
        Self {
            to_kind: Some(kind.into()),
            ..Self::into_key(name, from, key, to)
        }
    }
}

/// Everything one key holds after the write, in one partition.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct KeyWrite {
    pub partition: String,
    pub key: String,
    /// The client's own, stored as given and read back with the key ([`KeyState`]).
    pub revision: Option<String>,
    pub nodes: Vec<Node>,
    pub relations: Vec<Relation>,
}

impl KeyWrite {
    pub fn new(partition: impl Into<String>, key: impl Into<String>) -> Self {
        Self {
            partition: partition.into(),
            key: key.into(),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn node(mut self, node: Node) -> Self {
        self.nodes.push(node);
        self
    }

    #[must_use]
    pub fn relation(mut self, relation: Relation) -> Self {
        self.relations.push(relation);
        self
    }

    #[must_use]
    pub fn revision(mut self, revision: impl Into<String>) -> Self {
        self.revision = Some(revision.into());
        self
    }
}

/// A key a client's zone holds, with the revision it was written with.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct KeyState {
    pub key: String,
    pub revision: Option<String>,
}

/// Something a write left out of the graph, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftOut {
    pub partition: String,
    pub key: String,
    /// The node left out, or the node the relation left out leads from, by name.
    pub node: String,
    /// The relation's name, where a relation was left out.
    pub relation: Option<String>,
    pub reason: String,
}

/// What a write did.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Report {
    /// Nodes that went in through a bulk load.
    pub bulk: usize,
    /// Nodes written key by key.
    pub appended: usize,
    /// Keys that held something and were written again.
    pub replaced: usize,
    /// Keys taken out.
    pub removed: usize,
    /// Keys written with the nodes and relations they held.
    pub unchanged: usize,
    pub left_out: Vec<LeftOut>,
}

impl Report {
    pub(crate) fn add(&mut self, other: Report) {
        self.bulk += other.bulk;
        self.appended += other.appended;
        self.replaced += other.replaced;
        self.removed += other.removed;
        self.unchanged += other.unchanged;
        self.left_out.extend(other.left_out);
    }
}

/// One type a client's zones hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolType {
    pub type_id: String,
    /// For a custom type, the platform type it extends, where it extends one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extends: Option<String>,
    /// Worth embedding, so the app can search it by meaning.
    #[serde(default)]
    pub embeddable: bool,
}

/// One relation a client's zones hold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolRelation {
    pub name: String,
    /// The type it leads from, one of the client's own.
    pub from_type: String,
    /// The type it leads to, or one that extends it.
    pub to_type: String,
}

/// A client's registration: its kind, which names its zone in every partition, its version and its
/// ontology. A kind already registered takes no other version or ontology until it is
/// unregistered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOntology {
    pub kind: String,
    #[serde(default)]
    pub version: String,
    pub types: Vec<ToolType>,
    #[serde(default)]
    pub relations: Vec<ToolRelation>,
}

impl ToolOntology {
    pub fn embeddable(&self, type_id: &str) -> bool {
        self.types
            .iter()
            .any(|t| t.type_id == type_id && t.embeddable)
    }

    pub fn declares_type(&self, type_id: &str) -> bool {
        self.types.iter().any(|t| t.type_id == type_id)
    }

    pub fn relation(&self, name: &str) -> Option<&ToolRelation> {
        self.relations.iter().find(|r| r.name == name)
    }
}
