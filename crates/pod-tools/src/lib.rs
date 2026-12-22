//! Pod-tools: what a pod's members keep in it, each kind in records of its own and reflected into
//! the graph, where its readers read it. Notes are mergeable-documents folded into one text on
//! every reader ([`notes`]); chat is the messages of a pod's chat documents ([`chat`]); Info keeps
//! claims, typed by the ontology ([`info`]). Each reaches a pod's record store
//! through the data access layer ([`DataAccess`]), over [`Records`], which the host implements.
//! The graph query engine calls each one's
//! materialization on the events of a pod ([`Pods`]). Spec: pod-docs,
//! `components/mee-pdn/pod-tools`.

mod access;
mod bytes;
pub mod chat;
pub mod info;
mod materialize;
pub mod mergeable;
pub mod notes;
mod records;
mod reflect;

pub use access::DataAccess;
pub use materialize::{Newer, Pods, RECORDS_CHANGED};
pub use records::{Operation, Records, RecordsError};
pub use reflect::{key_of, record_of};

pub use pdn_types::{PdnId, RecordKind, RecordRef};

/// The largest payload one record of a claim, or one operation of a mergeable-document, takes:
/// what a phone's host accepts.
pub const MAX_ENTRY_PAYLOAD: usize = 1_048_576;
