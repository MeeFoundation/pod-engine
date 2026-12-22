//! Mergeable-documents of a format: a document is of a format when its placer's first operation
//! is that format's header, and every reader folds the rest the same way. Spec: pod-docs,
//! `components/mee-pdn/pod-tools/mergeable-documents`.

use pdn_types::{PdnId, RecordKind, RecordRef};

use crate::records::{Operation, Records, RecordsError};

/// One operation of a format, decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decoded<H, O> {
    Header(H),
    Op(O),
}

/// A binary format of mergeable-document operations. An operation that does not decode is
/// malformed.
pub trait Format {
    type Header;
    type Op;

    fn decode(payload: &[u8]) -> Option<Decoded<Self::Header, Self::Op>>;
}

/// A mergeable-document of one format, read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document<H, O> {
    pub record: RecordRef,
    /// The placer's header.
    pub header: H,
    /// Every other operation that decodes, with its writer, in the store's order.
    pub ops: Vec<(PdnId, O)>,
    /// The operations counted for nothing: off the format, a header by anyone but the placer, a
    /// header after the first.
    pub malformed: usize,
}

impl<H, O> Document<H, O> {
    /// The document `operations` make, where the record's placer wrote a header of the format;
    /// `None` where it did not, as for a document of another format.
    pub fn read<F: Format<Header = H, Op = O>>(
        record: RecordRef,
        operations: &[Operation],
    ) -> Option<Self> {
        let mut header = None;
        let mut ops = Vec::new();
        let mut malformed = 0;
        for operation in operations {
            match F::decode(&operation.payload) {
                Some(Decoded::Header(decoded))
                    if header.is_none() && operation.writer == record.member =>
                {
                    header = Some(decoded);
                }
                Some(Decoded::Op(op)) => ops.push((operation.writer, op)),
                Some(Decoded::Header(_)) | None => malformed += 1,
            }
        }
        Some(Self {
            record,
            header: header?,
            ops,
            malformed,
        })
    }
}

/// Every mergeable-document of format `F` the pod holds. Each read costs every operation of
/// every mergeable-document in the pod: the store labels a record by its kind alone.
///
/// # Errors
///
/// Where the record store fails.
pub async fn documents<F: Format>(
    records: &impl Records,
) -> Result<Vec<Document<F::Header, F::Op>>, RecordsError> {
    let mut found = Vec::new();
    for record in records.list().await? {
        if record.kind != RecordKind::MergeableDocument {
            continue;
        }
        let operations = records.operations(&record).await?;
        found.extend(Document::read::<F>(record, &operations));
    }
    Ok(found)
}
