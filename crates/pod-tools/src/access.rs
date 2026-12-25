//! The data access layer (ADR-0022), standing in for the real one: a pod-tool hands its data to
//! this layer in the layer's terms and never calls the record store. It passes each call to
//! [`Records`] in today's layout, so it adds the level of indirection and nothing else: no
//! compression, no batching, no tombstones, and no pod-tool version beyond what a format's own
//! bytes carry. Spec: pod-docs, `components/mee-pdn/pod-tools/mergeable-documents`.

use pdn_types::{RecordKind, RecordRef};

use crate::records::{Operation, Records, RecordsError};

/// One pod's data, as a pod-tool reaches it.
#[derive(Debug)]
pub struct DataAccess<'a, R> {
    records: &'a R,
}

impl<R> Clone for DataAccess<'_, R> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<R> Copy for DataAccess<'_, R> {}

impl<'a, R: Records> DataAccess<'a, R> {
    pub fn new(records: &'a R) -> Self {
        Self { records }
    }

    /// Starts a document that grows item by item, its first item `header`.
    ///
    /// # Errors
    ///
    /// Where the record store fails.
    pub async fn start_document(&self, header: &[u8]) -> Result<RecordRef, RecordsError> {
        self.records
            .place(RecordKind::MergeableDocument, header)
            .await
    }

    /// Adds `item` to a document.
    ///
    /// # Errors
    ///
    /// Where the record store fails.
    pub async fn add_to_document(
        &self,
        document: &RecordRef,
        item: &[u8],
    ) -> Result<(), RecordsError> {
        self.records.append(document, item).await
    }

    /// A document's items with their writers, in the store's order.
    ///
    /// # Errors
    ///
    /// Where the record store fails.
    pub async fn read_document(
        &self,
        document: &RecordRef,
    ) -> Result<Vec<Operation>, RecordsError> {
        self.records.operations(document).await
    }

    /// Every document the pod holds.
    ///
    /// # Errors
    ///
    /// Where the record store fails.
    pub async fn documents(&self) -> Result<Vec<RecordRef>, RecordsError> {
        self.all(RecordKind::MergeableDocument).await
    }

    /// Places a value that does not change, such as a claim.
    ///
    /// # Errors
    ///
    /// Where the record store fails.
    pub async fn place_value(&self, bytes: &[u8]) -> Result<RecordRef, RecordsError> {
        self.records.place(RecordKind::Claim, bytes).await
    }

    /// A value; `None` where the pod holds none.
    ///
    /// # Errors
    ///
    /// Where the record store fails.
    pub async fn read_value(&self, value: &RecordRef) -> Result<Option<Vec<u8>>, RecordsError> {
        self.records.read(value).await
    }

    /// Every value the pod holds.
    ///
    /// # Errors
    ///
    /// Where the record store fails.
    pub async fn values(&self) -> Result<Vec<RecordRef>, RecordsError> {
        self.all(RecordKind::Claim).await
    }

    async fn all(&self, kind: RecordKind) -> Result<Vec<RecordRef>, RecordsError> {
        let mut records = self.records.list().await?;
        records.retain(|r| r.kind == kind);
        Ok(records)
    }

    /// Starts a chat archive, its first item `header`. A type of the layer's own, so that a real
    /// layer can keep messages in batches with no change to the chat pod-tool; here an archive
    /// is a document and a message one item of it.
    ///
    /// # Errors
    ///
    /// Where the record store fails.
    pub async fn start_chat_archive(&self, header: &[u8]) -> Result<RecordRef, RecordsError> {
        self.start_document(header).await
    }

    /// Adds a message to a chat archive.
    ///
    /// # Errors
    ///
    /// Where the record store fails.
    pub async fn archive_message(
        &self,
        archive: &RecordRef,
        message: &[u8],
    ) -> Result<(), RecordsError> {
        self.add_to_document(archive, message).await
    }
}
