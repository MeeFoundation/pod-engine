//! The graph query engine, the only way to the graph database (ADR-0019): registered clients write
//! into it ([`graph::Graph`], [`materialize`]), it calls their materializations on the events it is
//! given ([`Materializer`]), readers query it through handles held to their partitions
//! ([`graph::Handle`], [`Client`]), and that keeps the graph
//! and its vector indexes ([`vector::VectorIndex`]) in the directory its library client names
//! ([`storage`]). `LadybugDB`, its query language and its schema stay behind these interfaces. Spec:
//! pod-docs, `components/mee-pdn/graph-query-engine`.

mod client;
pub mod conform;
mod db;
pub mod graph;
pub mod materialize;
pub mod ontology;
pub mod query;
pub mod shape;
mod storage;
pub mod vector;

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub use client::{Client, Delivery, Event, Materializer, Materializing};
pub use conform::{check, conform};
pub use graph::{Graph, Handle};
pub use ontology::Ontology;
pub use query::EntityQuery;
pub use shape::{
    Cardinality, FieldId, FieldInfo, FilterCondition, FilterOp, Primitive, ShapeError, ShapeNode,
    TypeId, TypeInfo, TypeKind, ValueId,
};

/// One entity, as a document: its fields, nested as its shape nests them, under its type's name
/// and value id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entity {
    pub type_name: String,
    pub value_id: ValueId,
    pub fields: Map<String, Value>,
}

impl Entity {
    pub fn document(&self) -> Value {
        let mut out = Map::new();
        out.insert("@type".into(), Value::String(self.type_name.clone()));
        out.insert("@value_id".into(), Value::String(self.value_id.0.clone()));
        for (key, value) in &self.fields {
            out.insert(key.clone(), value.clone());
        }
        Value::Object(out)
    }
}

/// What can go wrong. Every variant names what the caller would need to
/// change, because a refusal that only says no is a refusal the agent
/// cannot act on and the person cannot debug.
#[derive(Debug, Clone, PartialEq)]
pub enum GraphError {
    UnknownType(TypeId),
    UnknownTypeName {
        name: String,
        available: Vec<String>,
    },
    /// The shape could not be walked, or a filter did not fit the field.
    Shape(ShapeError),
    /// A write did not conform to the type's shape.
    NonConformant {
        path: String,
        reason: String,
    },
    /// A type whose shape refers back to itself: its shape tree would not end.
    RecursiveType(String),
    /// The storage underneath could not be reached or read. Says nothing
    /// about the query, which may be perfectly good.
    Unavailable(String),
    /// Another open graph holds the directory.
    DirectoryHeld,
    /// The vector index of this name is open.
    IndexHeld(String),
    /// No vector index of this name is open.
    NoIndex(String),
    /// An argument the call cannot take, such as entries and vectors of different counts.
    InvalidArgument(String),
    /// A registry that does not load: not its JSON form, or a type or field defined twice or
    /// named without being defined.
    InvalidRegistry(String),
    /// A write from a kind no client registered with this graph.
    UnregisteredClient(String),
    /// A registration of a kind already registered with another version or ontology.
    Registered {
        kind: String,
        version: String,
    },
    /// A partition the client is not granted.
    NotGranted {
        client: String,
        partition: String,
    },
    /// An event delivered by the client a materialization was given.
    DeliveryInMaterialization(String),
    /// A zone that is not the client's own.
    NotItsZone {
        client: String,
        kind: String,
    },
    /// A name the engine cannot use for a file, such as an index's.
    InvalidName(String),
    /// An index opened with vectors of another dimension than it was made for.
    DimensionMismatch {
        index: usize,
        given: usize,
    },
}

impl fmt::Display for GraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownType(id) => write!(f, "no entity type with id '{id}'"),
            Self::UnknownTypeName { name, available } => {
                write!(
                    f,
                    "no entity type named '{name}' — available: {}",
                    available.join(", ")
                )
            }
            Self::Shape(err) => write!(f, "{err}"),
            Self::NonConformant { path, reason } => {
                write!(f, "{path} does not conform to the type's shape: {reason}")
            }
            Self::RecursiveType(name) => write!(
                f,
                "type '{name}' refers to itself, which this shape model does not support"
            ),
            Self::Unavailable(reason) => write!(f, "the store could not be read: {reason}"),
            Self::DirectoryHeld => write!(f, "another open graph holds the directory"),
            Self::IndexHeld(name) => write!(f, "the vector index '{name}' is open"),
            Self::NoIndex(name) => write!(f, "no vector index '{name}' is open"),
            Self::InvalidArgument(reason) => write!(f, "invalid argument: {reason}"),
            Self::InvalidRegistry(reason) => write!(f, "the registry does not load: {reason}"),
            Self::UnregisteredClient(kind) => {
                write!(
                    f,
                    "no client of kind '{kind}' is registered with this graph"
                )
            }
            Self::Registered { kind, version } => write!(
                f,
                "'{kind}' is registered at version '{version}'; it has to leave before another \
                 version or ontology registers"
            ),
            Self::NotGranted { client, partition } => {
                write!(f, "'{client}' is not granted the partition '{partition}'")
            }
            Self::DeliveryInMaterialization(client) => {
                write!(f, "the materialization of '{client}' delivers no events")
            }
            Self::NotItsZone { client, kind } => {
                write!(f, "the zone '{kind}' is not '{client}'s own")
            }
            Self::InvalidName(name) => write!(
                f,
                "'{name}' is not a name the engine can use: 1 to 64 letters, digits, '-' or '_'"
            ),
            Self::DimensionMismatch { index, given } => {
                write!(f, "vectors of {given} dimensions, for an index of {index}")
            }
        }
    }
}

impl std::error::Error for GraphError {}

impl From<ShapeError> for GraphError {
    fn from(err: ShapeError) -> Self {
        Self::Shape(err)
    }
}

pub type GraphResult<T> = Result<T, GraphError>;

/// The node a claim is about, as read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubjectRef {
    /// The subject node's id.
    pub id: String,
    /// The client whose zone the subject is in.
    pub kind: String,
    pub key: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub type_id: String,
}

/// One node, as a handle returns it: where it is from (partition, client, author, time, device),
/// what it is about where it is a claim, and its value as a document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeView {
    /// Given by the engine: random, kept while its key holds the node, and not kept when the graph
    /// is made again. Unique in the graph.
    pub node_id: String,
    /// The key the node is under.
    pub key: String,
    /// Its client's name for it, unique within its key.
    pub name: String,
    /// What its client calls it for readers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The subject, for a claim whose subject is written; `None` for any other node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<SubjectRef>,
    pub type_id: String,
    pub type_name: String,
    /// The root value's id, as the graph's callers address it: `<node id>/value`.
    pub root_value_id: String,
    pub value: Value,
    /// As its client named it.
    pub author: String,
    /// RFC 3339, UTC.
    pub at: String,
    pub partition: String,
    /// The client that wrote it: the zone it is in.
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
}

impl NodeView {
    /// The subject's id, for a claim.
    pub fn subject_id(&self) -> Option<&str> {
        self.subject.as_ref().map(|s| s.id.as_str())
    }

    pub fn is_claim(&self) -> bool {
        self.subject.is_some()
    }

    /// The node as an [`Entity`]: its value's fields, with `@node_id`, the `@key` and `@name` it is
    /// found again by, and, for a claim, `@subject_id`.
    pub fn entity(&self) -> Entity {
        let mut fields = self.value.as_object().cloned().unwrap_or_default();
        if let Some(subject) = &self.subject {
            fields.insert("@subject_id".into(), Value::String(subject.id.clone()));
        }
        fields.insert("@node_id".into(), Value::String(self.node_id.clone()));
        fields.insert("@key".into(), Value::String(self.key.clone()));
        fields.insert("@name".into(), Value::String(self.name.clone()));
        Entity {
            type_name: self.type_name.clone(),
            value_id: ValueId::new(self.root_value_id.clone()),
            fields,
        }
    }
}

/// Which way a relation is followed from a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Direction {
    /// To the nodes its relations lead to.
    Out,
    /// To the nodes whose relations lead to it.
    In,
}

/// What a find or a count narrows to, within a handle's partitions: a query's type and filters,
/// claims about some subjects, one client's zone. Nothing set: every node in scope.
#[derive(Debug, Clone, Copy, Default)]
pub struct Find<'a> {
    pub query: Option<&'a EntityQuery>,
    /// Claims about these subject nodes, by node id.
    pub subjects: Option<&'a [String]>,
    pub kind: Option<&'a str>,
}

/// One page of a long list.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PageRequest {
    /// One client's zone, or every zone in scope.
    pub kind: Option<String>,
    pub type_id: Option<TypeId>,
    pub newest_first: bool,
    /// How many to pass over before the page.
    pub offset: usize,
    pub limit: usize,
}

/// A page, and how many there are in all.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Page {
    pub nodes: Vec<NodeView>,
    pub total: usize,
}

/// A node some claims in scope are about.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubjectView {
    /// The subject node's id.
    pub subject_id: String,
    /// The client whose zone the subject is in.
    pub kind: String,
    pub key: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub type_id: String,
    pub partition: String,
    pub claims: usize,
    /// The names of the types claimed about them, in the order of each type's oldest claim.
    pub types: Vec<String>,
}

/// A type the nodes in scope are of, with how many each partition holds, by partition.
pub type PresentType = (TypeInfo, Vec<(String, usize)>);
