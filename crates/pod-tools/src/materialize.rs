//! How the pod-tools are materialized: the engine calls each one's materialization when an event
//! of a pod arrives (ADR-0019, DR-2), and the pod-tool reaches that pod's record store through
//! [`Pods`], which the host implements. A record written by a newer version of a pod-tool is
//! counted, not dropped, so the host can tell the member (ADR-0020, DR-4).

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use graph_query_engine::{Delivery, Event};

use crate::records::Records;

/// Records of a pod arrived or changed; which of its pod-tools' they are is not said.
pub const RECORDS_CHANGED: &str = "records-changed";

/// The pods one identity holds, as the materializations reach their record stores.
pub trait Pods: Send + Sync + 'static {
    type Records: Records + 'static;

    /// The record store of the pod the graph partition `partition` stands for; `None` where this
    /// identity holds none.
    fn records(&self, partition: &str) -> Option<Self::Records>;
}

/// For each partition, how many records or operations a pod-tool's last materialization found
/// written by a newer version than it reads. Kept in memory and counted again by each
/// materialization.
#[derive(Debug, Default)]
pub struct Newer(Mutex<HashMap<String, usize>>);

impl Newer {
    pub fn count(&self, partition: &str) -> usize {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(partition)
            .copied()
            .unwrap_or(0)
    }

    pub(crate) fn set(&self, partition: &str, count: usize) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(partition.to_owned(), count);
    }
}

/// An event of `event_type` in `partition`.
pub(crate) fn event(event_type: &str, partition: &str) -> Event {
    Event {
        event_type: event_type.to_owned(),
        partition: partition.to_owned(),
    }
}

/// The first failure among `deliveries`; and a failure where no materialization of `kind` ran.
pub(crate) fn delivered(kind: &str, deliveries: Vec<Delivery>) -> Result<(), String> {
    let mut ran = false;
    for delivery in deliveries {
        if delivery.kind == kind {
            ran = true;
            delivery.result?;
        }
    }
    if ran {
        Ok(())
    } else {
        Err(format!("no materialization of {kind} is registered"))
    }
}

/// `text` cut to at most `bytes`, at a character boundary.
pub(crate) fn bounded(text: &str, bytes: usize) -> &str {
    if text.len() <= bytes {
        return text;
    }
    let mut end = bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}
