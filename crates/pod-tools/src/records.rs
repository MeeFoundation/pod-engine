//! The record store as a pod-tool sees it: one identity's view of one pod.

use std::future::Future;

use pdn_types::{PdnId, RecordKind, RecordRef};

/// One operation of a mergeable-document, with the member that wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Operation {
    pub writer: PdnId,
    pub payload: Vec<u8>,
}

/// A failure of the record store, as the host words it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct RecordsError(pub String);

/// One identity's access to one pod's record store, which the host provides: over the runtime's
/// pods service in a product build. Every record is written under the identity's own name.
pub trait Records: Send + Sync {
    /// The identity this view writes as.
    fn identity(&self) -> PdnId;

    /// Places a record of `kind`; a mergeable-document's payload is its first operation.
    fn place(
        &self,
        kind: RecordKind,
        payload: &[u8],
    ) -> impl Future<Output = Result<RecordRef, RecordsError>> + Send;

    /// Appends an operation to a mergeable-document.
    fn append(
        &self,
        record: &RecordRef,
        operation: &[u8],
    ) -> impl Future<Output = Result<(), RecordsError>> + Send;

    /// A claim's or an immutable-document's payload; `None` where the pod holds none.
    fn read(
        &self,
        record: &RecordRef,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, RecordsError>> + Send;

    /// A mergeable-document's operations, in the store's order: the same on every reader holding
    /// the same operations.
    fn operations(
        &self,
        record: &RecordRef,
    ) -> impl Future<Output = Result<Vec<Operation>, RecordsError>> + Send;

    /// Every record the pod holds, of every kind and member.
    fn list(&self) -> impl Future<Output = Result<Vec<RecordRef>, RecordsError>> + Send;
}
