//! What the pod-tools share in reflecting records into the graph: a record as a key, and a
//! writer's clock as an instant.

use pdn_types::{RecordKind, RecordRef};
use time::OffsetDateTime;

/// A record as a key of the graph, and as a host names it to a pod-tool: its member and its id,
/// `<member>/<id>`, each in hex.
pub fn key_of(record: &RecordRef) -> String {
    format!("{}/{}", record.member, record.id)
}

/// The record of `kind` that [`key_of`] gave `key`; `None` where `key` is not one.
pub fn record_of(key: &str, kind: RecordKind) -> Option<RecordRef> {
    let (member, id) = key.split_once('/')?;
    Some(RecordRef {
        member: member.parse().ok()?,
        kind,
        id: id.parse().ok()?,
    })
}

/// Milliseconds since 1970 as an instant; the epoch where they are out of range.
pub(crate) fn instant(at: u64) -> OffsetDateTime {
    i128::from(at)
        .checked_mul(1_000_000)
        .and_then(|nanos| OffsetDateTime::from_unix_timestamp_nanos(nanos).ok())
        .unwrap_or(OffsetDateTime::UNIX_EPOCH)
}

/// An instant as the graph returns it, RFC 3339, in milliseconds since 1970; 0 where it is not
/// one.
pub(crate) fn millis(rfc3339: &str) -> u64 {
    OffsetDateTime::parse(rfc3339, &time::format_description::well_known::Rfc3339)
        .ok()
        .and_then(|t| u64::try_from(t.unix_timestamp_nanos() / 1_000_000).ok())
        .unwrap_or(0)
}
