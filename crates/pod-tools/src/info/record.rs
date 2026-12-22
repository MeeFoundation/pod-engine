//! A claim as Info places it: one record of the platform's claim kind. Spec `info`, "A claim is
//! one record".

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What marks a claim record as Info's, and its version.
pub const FORMAT: &str = "info/1";

/// One claim as it is stored. Its writer is the record's member, set by the store, so a claim
/// cannot say another member made it; its time and device are the writer's word.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimRecord {
    pub format: String,
    pub claim_id: String,
    pub subject: SubjectRecord,
    pub type_id: String,
    pub value: Value,
    /// Milliseconds since 1970 by the writer's clock.
    pub at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
}

/// Who or what a claim is about, as the claim names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubjectRecord {
    pub subject_id: String,
    pub display_name: String,
    pub type_id: String,
}

impl ClaimRecord {
    /// Info's claim in `payload`; `None` for any other claim the pod holds.
    pub fn decode(payload: &[u8]) -> Option<Self> {
        serde_json::from_slice::<Self>(payload)
            .ok()
            .filter(|r| r.format == FORMAT)
    }

    /// Whether `payload` is a claim of Info's in a newer version of its format.
    pub fn is_newer(payload: &[u8]) -> bool {
        serde_json::from_slice::<Value>(payload)
            .ok()
            .and_then(|v| {
                v.get("format")?
                    .as_str()?
                    .strip_prefix("info/")?
                    .parse::<u32>()
                    .ok()
            })
            .is_some_and(|version| version > 1)
    }

    /// The record's bytes.
    ///
    /// # Errors
    ///
    /// A value JSON cannot write, which a checked value never is.
    pub fn encode(&self) -> serde_json::Result<Vec<u8>> {
        serde_json::to_vec(self)
    }
}
