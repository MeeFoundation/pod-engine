//! The record store of a real pod, through the runtime's pods service, as a host gives it to
//! the pod-tools.
// Each test binary uses its own subset of the helpers.
#![allow(dead_code)]

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use pdn_node::{IdentityService as _, PodId, PodsService as _, Runtime, SpawnOptions};
use pod_tools::{Operation, PdnId, Pods, RecordKind, RecordRef, Records, RecordsError};

/// One identity's access to one pod of a runtime.
pub struct PodRecords {
    pub runtime: Arc<Runtime>,
    pub identity: PdnId,
    pub pod: PodId,
}

/// The one pod an identity of the runtime holds, as the materializations reach it.
pub struct MemberPods {
    pub runtime: Arc<Runtime>,
    pub identity: PdnId,
    pub pod: PodId,
}

impl Pods for MemberPods {
    type Records = PodRecords;

    fn records(&self, partition: &str) -> Option<PodRecords> {
        (partition == self.pod.to_string()).then(|| PodRecords {
            runtime: Arc::clone(&self.runtime),
            identity: self.identity,
            pod: self.pod,
        })
    }
}

fn failed(error: impl std::fmt::Display) -> RecordsError {
    RecordsError(error.to_string())
}

impl Records for PodRecords {
    fn identity(&self) -> PdnId {
        self.identity
    }

    async fn place(&self, kind: RecordKind, payload: &[u8]) -> Result<RecordRef, RecordsError> {
        self.runtime
            .pods()
            .put_record(self.identity, self.pod, kind, payload)
            .await
            .map_err(failed)
    }

    async fn append(&self, record: &RecordRef, operation: &[u8]) -> Result<(), RecordsError> {
        self.runtime
            .pods()
            .append_op(self.identity, self.pod, *record, operation)
            .await
            .map_err(failed)
    }

    async fn read(&self, record: &RecordRef) -> Result<Option<Vec<u8>>, RecordsError> {
        self.runtime
            .pods()
            .read(self.identity, self.pod, *record)
            .await
            .map_err(failed)
    }

    async fn operations(&self, record: &RecordRef) -> Result<Vec<Operation>, RecordsError> {
        Ok(self
            .runtime
            .pods()
            .read_ops(self.identity, self.pod, *record)
            .await
            .map_err(failed)?
            .into_iter()
            .map(|op| Operation {
                writer: op.id.writer,
                payload: op.payload,
            })
            .collect())
    }

    async fn list(&self) -> Result<Vec<RecordRef>, RecordsError> {
        self.runtime
            .pods()
            .list_records(self.identity, self.pod)
            .await
            .map_err(failed)
    }
}

/// A runtime hosting two members of one pod: the owner and a joined member.
pub struct TwoMembers {
    pub runtime: Arc<Runtime>,
    _storage: tempfile::TempDir,
    pub owner: PdnId,
    pub member: PdnId,
    pub pod: PodId,
}

impl TwoMembers {
    pub async fn new() -> Result<Self> {
        let storage = tempfile::tempdir()?;
        let runtime = Arc::new(Runtime::spawn(SpawnOptions::on_directory(storage.path())).await?);
        let owner = runtime.identity().create().await?;
        let member = runtime.identity().create().await?;
        let pod = runtime.pods().create(owner).await?;
        let invite = runtime.pods().invite(owner, pod, None).await?;
        runtime.pods().join(member, invite).await?;
        Ok(Self {
            runtime,
            _storage: storage,
            owner,
            member,
            pod,
        })
    }

    pub fn records(&self, identity: PdnId) -> PodRecords {
        PodRecords {
            runtime: Arc::clone(&self.runtime),
            identity,
            pod: self.pod,
        }
    }

    pub fn pods(&self, identity: PdnId) -> Arc<MemberPods> {
        Arc::new(MemberPods {
            runtime: Arc::clone(&self.runtime),
            identity,
            pod: self.pod,
        })
    }
}

/// What runs in the middle of a read.
pub type Meanwhile = Pin<Box<dyn Future<Output = ()> + Send>>;

/// A record store that runs `meanwhile` once, right after the first payload or operations read
/// through it: what happens while a materialization is reading.
pub struct Interrupted {
    pub records: PodRecords,
    meanwhile: Mutex<Option<Meanwhile>>,
}

impl Interrupted {
    pub fn new(records: PodRecords, meanwhile: Meanwhile) -> Self {
        Self {
            records,
            meanwhile: Mutex::new(Some(meanwhile)),
        }
    }

    pub fn happened(&self) -> bool {
        self.meanwhile.lock().is_ok_and(|m| m.is_none())
    }

    async fn interrupt(&self) {
        let meanwhile = self.meanwhile.lock().ok().and_then(|mut m| m.take());
        if let Some(meanwhile) = meanwhile {
            meanwhile.await;
        }
    }
}

impl Records for Interrupted {
    fn identity(&self) -> PdnId {
        self.records.identity
    }

    async fn place(&self, kind: RecordKind, payload: &[u8]) -> Result<RecordRef, RecordsError> {
        self.records.place(kind, payload).await
    }

    async fn append(&self, record: &RecordRef, operation: &[u8]) -> Result<(), RecordsError> {
        self.records.append(record, operation).await
    }

    async fn read(&self, record: &RecordRef) -> Result<Option<Vec<u8>>, RecordsError> {
        let read = self.records.read(record).await;
        self.interrupt().await;
        read
    }

    async fn operations(&self, record: &RecordRef) -> Result<Vec<Operation>, RecordsError> {
        let read = self.records.operations(record).await;
        self.interrupt().await;
        read
    }

    async fn list(&self) -> Result<Vec<RecordRef>, RecordsError> {
        self.records.list().await
    }
}
