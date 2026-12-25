//! Mergeable-documents of a format: a document is of a format when its placer wrote that
//! format's header, the first one standing, and every reader folds the rest the same way. Spec:
//! pod-docs, `components/mee-pdn/pod-tools/mergeable-documents`.

use pdn_types::{PdnId, RecordRef};

use crate::access::DataAccess;

use crate::records::{Operation, Records, RecordsError};

/// One operation of a format, decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decoded<H, O> {
    Header(H),
    Op(O),
    /// An operation of the format written by a newer version than this one reads.
    Newer,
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
    /// The operations written by a newer version of the format.
    pub newer: usize,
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
        let mut newer = 0;
        for operation in operations {
            match F::decode(&operation.payload) {
                Some(Decoded::Header(decoded))
                    if header.is_none() && operation.writer == record.member =>
                {
                    header = Some(decoded);
                }
                Some(Decoded::Op(op)) => ops.push((operation.writer, op)),
                Some(Decoded::Newer) => newer += 1,
                Some(Decoded::Header(_)) | None => malformed += 1,
            }
        }
        Some(Self {
            record,
            header: header?,
            ops,
            malformed,
            newer,
        })
    }
}

/// Whether the placer of `record` started it with an operation of a newer version of format `F`,
/// so it reads as no document here.
pub fn placed_newer<F: Format>(record: &RecordRef, operations: &[Operation]) -> bool {
    operations
        .iter()
        .any(|o| o.writer == record.member && matches!(F::decode(&o.payload), Some(Decoded::Newer)))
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
    let data = DataAccess::new(records);
    let mut found = Vec::new();
    for record in data.documents().await? {
        let operations = data.read_document(&record).await?;
        found.extend(Document::read::<F>(record, &operations));
    }
    Ok(found)
}
