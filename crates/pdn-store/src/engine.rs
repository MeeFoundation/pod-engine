//! The engine and its actors for live syncing replicas.
//!
//! `Replica` is also called documents here.

use std::sync::Arc;

use anyhow::{bail, Result};
use iroh::{Endpoint, PublicKey};
use iroh_blobs::{
    api::{blobs::BlobStatus, Store},
    Hash,
};
use iroh_gossip::Gossip;
use n0_future::{boxed::BoxStream, task::AbortOnDropHandle, Stream, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};
use tracing::{error, error_span, Instrument};

use self::{
    held::HeldPayloads,
    live::{LiveActor, ToLiveActor},
};
pub use self::{
    live::SyncEvent,
    state::{Origin, SyncReason},
};
use crate::{
    actor::SyncHandle, Author, AuthorId, Contact, ContentStatus, ContentStatusCallback, Entry,
    Identity, NamespaceId,
};

mod gossip;
mod held;
mod live;
mod state;

/// What an engine asks of the node it runs in about that node's other
/// identities. iroh refuses a connection to the endpoint's own id, and a
/// node's own gossip broadcast never reaches its other subscribers, so both
/// reach a co-located identity through the node or not at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoLocatedRequest {
    /// An identity of this node wrote to a namespace locally.
    Announce {
        /// The namespace written to.
        namespace: NamespaceId,
        /// The identity whose replica holds the write.
        writer: Identity,
    },
    /// A contact of a namespace names this node's own endpoint: reconcile
    /// it between two identities of this node.
    Dial {
        /// The namespace to reconcile.
        namespace: NamespaceId,
        /// The identity whose engine holds the contact.
        caller: Identity,
        /// The identity the contact names.
        callee: Identity,
    },
}

/// The end of a channel an engine sends its [`CoLocatedRequest`]s into —
/// the only thing of its node an engine holds, so nothing the node owns
/// lives on through an engine the node owns.
pub type CoLocatedRequests = mpsc::Sender<CoLocatedRequest>;

/// Capacity of the channel for the [`ToLiveActor`] messages.
const ACTOR_CHANNEL_CAP: usize = 64;
/// Capacity for the channels for [`Engine::subscribe`].
const SUBSCRIBE_CHANNEL_CAP: usize = 256;
/// Conversions an ordered subscription keeps in flight, each one blob-store
/// status request.
#[cfg(feature = "observation")]
const OBSERVED_CONVERSIONS: usize = 64;

/// The hold [`Engine::hold_next_dial_for_test`] puts on a dial.
#[cfg(feature = "observation")]
#[derive(Debug, Default)]
pub struct DialHold {
    /// Notified once the dial's task runs, before it connects.
    pub reached: tokio::sync::Notify,
    /// Notified to let the dial connect.
    pub release: tokio::sync::Notify,
}

/// The sync engine coordinates actors that manage open documents, set-reconciliation syncs with
/// peers and a gossip swarm for each syncing document.
#[derive(derive_more::Debug)]
pub struct Engine {
    /// [`Endpoint`] used by the engine.
    pub(crate) endpoint: Endpoint,
    /// Handle to the actor thread.
    pub sync: SyncHandle,
    /// The persistent default author for this engine.
    pub(crate) default_author: DefaultAuthor,
    to_live_actor: mpsc::Sender<ToLiveActor>,
    #[allow(dead_code)]
    actor_handle: AbortOnDropHandle<()>,
    #[debug("ContentStatusCallback")]
    content_status_cb: ContentStatusCallback,
    blob_store: iroh_blobs::api::Store,
    /// The identity every replica of this engine is held for.
    identity: Identity,
    /// Sessions opened over the in-process path, so a pass over a quiet
    /// pair of co-located identities can be shown to open none.
    in_process_sessions: Arc<std::sync::atomic::AtomicU64>,
    /// Sessions handed to this engine over the in-process path, per caller,
    /// so a dial can be shown to reach only the identity it named.
    in_process_served: std::sync::Mutex<std::collections::HashMap<Identity, u64>>,
    held_payloads: Arc<HeldPayloads>,
}

impl Engine {
    /// Start the sync engine.
    ///
    /// This spawns a tokio task for the live sync coordination and a thread for the actor
    /// interacting with doc storage; the gossip it is handed runs on its own.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn spawn(
        endpoint: Endpoint,
        gossip: Gossip,
        replica_store: crate::store::Store,
        bao_store: iroh_blobs::api::Store,
        fetches_per_provider: std::num::NonZeroUsize,
        default_author_storage: DefaultAuthorStorage,
        session_access: crate::filter::SessionAccessProvider,
        identity: Identity,
        co_located: Option<CoLocatedRequests>,
    ) -> anyhow::Result<Self> {
        let (live_actor_tx, to_live_actor_recv) = mpsc::channel(ACTOR_CHANNEL_CAP);
        let me = endpoint.id().fmt_short().to_string();

        let content_status_cb: ContentStatusCallback = {
            let blobs = bao_store.blobs().clone();
            Arc::new(move |hash: iroh_blobs::Hash| {
                let blobs = blobs.clone();
                Box::pin(async move {
                    let blob_status = blobs.status(hash).await;
                    entry_to_content_status(blob_status)
                })
            })
        };
        let sync = SyncHandle::spawn(replica_store, Some(content_status_cb.clone()), me.clone());

        let held_payloads = Arc::new(HeldPayloads::default());
        let in_process_sessions = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let actor = LiveActor::new(
            sync.clone(),
            endpoint.clone(),
            gossip.clone(),
            bao_store.clone(),
            Arc::clone(&held_payloads),
            fetches_per_provider,
            to_live_actor_recv,
            live_actor_tx.clone(),
            session_access,
            identity,
            Arc::clone(&in_process_sessions),
            co_located,
        )?;
        // Held from the spawn: the actor holds its node's request channel,
        // so a bare handle dropped by a failed or cancelled spawn would
        // leave the actor running for the rest of the process.
        let actor_handle = AbortOnDropHandle::new(n0_future::task::spawn(
            async move {
                if let Err(err) = actor.run().await {
                    error!("sync actor failed: {err:?}");
                }
            }
            .instrument(error_span!("sync", %me)),
        ));

        let default_author = match DefaultAuthor::load(default_author_storage, &sync).await {
            Ok(author) => author,
            Err(err) => {
                // If loading the default author failed, make sure to shutdown the sync actor before
                // returning.
                let _store = sync.shutdown().await.ok();
                return Err(err);
            }
        };

        Ok(Self {
            endpoint,
            sync,
            to_live_actor: live_actor_tx,
            actor_handle,
            content_status_cb,
            default_author,
            blob_store: bao_store,
            identity,
            in_process_sessions,
            in_process_served: std::sync::Mutex::default(),
            held_payloads,
        })
    }

    /// Every payload hash this engine's replicas reference, for a blob
    /// collection's protect callback; a payload written or fetched since
    /// the previous call stays held until this one, whose read sees its
    /// entry.
    pub async fn collection_hashes(&self) -> Result<Vec<Hash>> {
        collection_hashes(&self.sync, &self.held_payloads).await
    }

    /// Keeps `tag` until the next [`collection_hashes`](Self::collection_hashes),
    /// its entry already in the store.
    pub(crate) fn hold_payload(&self, tag: iroh_blobs::api::TempTag) {
        self.held_payloads.hold(tag);
    }

    /// Get the blob store.
    pub(crate) fn blob_store(&self) -> &Store {
        &self.blob_store
    }

    /// Start to sync a document.
    ///
    /// Joins the document's iroh-gossip swarm, bootstrapped from `peers` and every peer the store
    /// recorded, and does an initial set-reconciliation sync with each of them.
    pub(crate) async fn start_sync(
        &self,
        namespace: NamespaceId,
        peers: Vec<Contact>,
        default_identity: Identity,
    ) -> Result<()> {
        self.sync_with(namespace, peers, None, Some(default_identity), true, None)
            .await
    }

    /// [`Doc::sync_with_peers`](crate::api::Doc::sync_with_peers) with an
    /// ordered subscription attached, as
    /// [`Self::observe`] gives it: registered before the replica is opened
    /// for sync and before its first dial, so it reports that sync from its
    /// first event. For a replica already syncing it is [`Self::observe`].
    #[cfg(feature = "observation")]
    pub async fn sync_with_peers_observed(
        &self,
        namespace: NamespaceId,
        peers: Vec<Contact>,
        recorded: Vec<PublicKey>,
        default_identity: Identity,
        join_gossip: bool,
        capacity: usize,
    ) -> Result<BoxStream<Result<LiveEvent>>> {
        let (s, r) = async_channel::bounded(capacity);
        self.sync_with(
            namespace,
            peers,
            Some(recorded),
            Some(default_identity),
            join_gossip,
            Some(s),
        )
        .await?;
        Ok(self.observed_events(r))
    }

    /// Start to sync a document with no peers of its own, keeping whom an
    /// earlier start said its unnamed peers are dialed as.
    pub(crate) async fn start_sync_keeping_default(&self, namespace: NamespaceId) -> Result<()> {
        self.sync_with(namespace, Vec::new(), None, None, true, None)
            .await
    }

    /// Sync a document with `peers` and the recorded peers in `recorded`
    /// alone, none of the others this engine recorded for it; `join_gossip`
    /// joins the swarm as [`Self::start_sync`] does.
    pub(crate) async fn sync_with_peers(
        &self,
        namespace: NamespaceId,
        peers: Vec<Contact>,
        recorded: Vec<PublicKey>,
        default_identity: Identity,
        join_gossip: bool,
    ) -> Result<()> {
        self.sync_with(
            namespace,
            peers,
            Some(recorded),
            Some(default_identity),
            join_gossip,
            None,
        )
        .await
    }

    /// Whom each peer of `namespace` is dialed as, replacing what contacts
    /// stated for it before: for a consumer that derives the whole list
    /// again whenever it changes. Dials nothing and joins no swarm.
    pub async fn state_contacts(
        &self,
        namespace: NamespaceId,
        contacts: Vec<Contact>,
    ) -> Result<()> {
        let (reply, reply_rx) = oneshot::channel();
        self.to_live_actor
            .send(ToLiveActor::StateContacts {
                namespace,
                contacts,
                reply,
            })
            .await?;
        reply_rx.await?;
        Ok(())
    }

    /// The exchanges of `namespaces` running, held behind another's, or
    /// waiting to redial: `0` once nothing this engine started on them can
    /// still dial.
    pub async fn syncs_in_flight(&self, namespaces: Vec<NamespaceId>) -> Result<usize> {
        let (reply, reply_rx) = oneshot::channel();
        self.to_live_actor
            .send(ToLiveActor::SyncsInFlight { namespaces, reply })
            .await?;
        Ok(reply_rx.await?)
    }

    /// What this engine's payload fetches stand at — per provider the
    /// fetches in flight, the payloads queued and any pause — and the
    /// payloads parked, for a failure message.
    pub async fn fetches_report(&self) -> Result<String> {
        let (reply, reply_rx) = oneshot::channel();
        self.to_live_actor
            .send(ToLiveActor::FetchesReport { reply })
            .await?;
        Ok(reply_rx.await?)
    }

    /// What [`Self::syncs_in_flight`] counts, each exchange, held dial and
    /// due redial named, for a scenario's failure message.
    pub async fn syncs_in_flight_report(&self, namespaces: Vec<NamespaceId>) -> Result<String> {
        let (reply, reply_rx) = oneshot::channel();
        self.to_live_actor
            .send(ToLiveActor::SyncsInFlightReport { namespaces, reply })
            .await?;
        Ok(reply_rx.await?)
    }

    /// Make every later dial of `namespace` follow an exchange of `first`
    /// with the same counterpart — the one this dial starts, or the one
    /// running — so a store that `first` governs is reconciled after it.
    /// `None` lifts the order. An in-process dial waits for the exchange
    /// its consumer opened first rather than opening one.
    pub async fn order_after(
        &self,
        namespace: NamespaceId,
        first: Option<NamespaceId>,
    ) -> Result<()> {
        let (reply, reply_rx) = oneshot::channel();
        self.to_live_actor
            .send(ToLiveActor::OrderAfter {
                namespace,
                first,
                reply,
            })
            .await?;
        reply_rx.await?;
        Ok(())
    }

    async fn sync_with(
        &self,
        namespace: NamespaceId,
        peers: Vec<Contact>,
        recorded: Option<Vec<PublicKey>>,
        default_identity: Option<Identity>,
        join_gossip: bool,
        observer: Option<async_channel::Sender<live::Event>>,
    ) -> Result<()> {
        let (reply, reply_rx) = oneshot::channel();
        self.to_live_actor
            .send(ToLiveActor::StartSync {
                namespace,
                peers,
                recorded,
                default_identity,
                join_gossip,
                observer,
                reply,
            })
            .await?;
        reply_rx.await??;
        Ok(())
    }

    /// Leaves `namespace` and deletes its replica in one step of the live
    /// actor: a start of sync queued behind it finds no replica, where one
    /// taken between the two would reopen the replica and fail the delete.
    pub(crate) async fn drop_replica(&self, namespace: NamespaceId) -> Result<()> {
        let (reply, reply_rx) = oneshot::channel();
        self.to_live_actor
            .send(ToLiveActor::DropReplica { namespace, reply })
            .await?;
        reply_rx.await??;
        Ok(())
    }

    /// Leave a document's gossip swarm without stopping its live sync.
    ///
    /// The narrow inverse of the swarm join that [`Self::start_sync`]
    /// performs, for a replica held out of its swarm: the replica stays
    /// open and syncing — reconciliation keeps accepting and dialing, event
    /// subscribers stay live — while the gossip channel closes in both
    /// directions. Idempotent: leaving a swarm that was never joined does
    /// nothing. A later [`Self::start_sync`], or a
    /// [`Self::sync_with_peers`] that joins the swarm, re-joins.
    pub(crate) async fn leave_gossip(&self, namespace: NamespaceId) -> Result<()> {
        let (reply, reply_rx) = oneshot::channel();
        self.to_live_actor
            .send(ToLiveActor::LeaveGossip { namespace, reply })
            .await?;
        reply_rx.await??;
        Ok(())
    }

    /// Subscribe to replica and sync progress events.
    pub(crate) async fn subscribe(
        &self,
        namespace: NamespaceId,
    ) -> Result<impl Stream<Item = Result<LiveEvent>> + Unpin + 'static> {
        // Create a future that sends channel senders to the respective actors.
        // We clone `self` so that the future does not capture any lifetimes.
        let content_status_cb = self.content_status_cb.clone();

        // Subscribe to insert events from the replica.
        let a = {
            let (s, r) = async_channel::bounded(SUBSCRIBE_CHANNEL_CAP);
            self.sync.subscribe(namespace, s).await?;
            Box::pin(r).then(move |ev| {
                let content_status_cb = content_status_cb.clone();
                Box::pin(async move { LiveEvent::from_replica_event(ev, &content_status_cb).await })
            })
        };

        // Subscribe to events from the [`live::Actor`].
        let b = {
            let (s, r) = async_channel::bounded(SUBSCRIBE_CHANNEL_CAP);
            let (reply, reply_rx) = oneshot::channel();
            self.to_live_actor
                .send(ToLiveActor::Subscribe {
                    namespace,
                    sender: s,
                    reply,
                })
                .await?;
            reply_rx.await??;
            self.live_events(r)
        };

        Ok(a.or(b))
    }

    /// Holds the next dial of `namespace` this engine makes before it
    /// connects, until the hold's `release` is notified; the dial's task
    /// keeps the hold until it ends.
    #[cfg(feature = "observation")]
    pub async fn hold_next_dial_for_test(&self, namespace: NamespaceId) -> Result<Arc<DialHold>> {
        let hold = Arc::new(DialHold::default());
        self.to_live_actor
            .send(ToLiveActor::HoldNextDial {
                namespace,
                hold: Arc::clone(&hold),
            })
            .await?;
        Ok(hold)
    }

    /// Subscribe to a replica's events in the order the live sync handled
    /// them: a session's inserts before its end, a download's completion
    /// after the insert that asked for it. Holds `capacity` events for a
    /// reader that falls behind, then drops behind one [`LiveEvent::Lagged`].
    /// Refused for a replica the live sync does not hold open; ends when the
    /// sync leaves the replica with its subscribers.
    #[cfg(feature = "observation")]
    pub async fn observe(
        &self,
        namespace: NamespaceId,
        capacity: usize,
    ) -> Result<BoxStream<Result<LiveEvent>>> {
        let (s, r) = async_channel::bounded(capacity);
        let (reply, reply_rx) = oneshot::channel();
        self.to_live_actor
            .send(ToLiveActor::Observe {
                namespace,
                sender: s,
                reply,
            })
            .await?;
        reply_rx.await??;
        Ok(self.observed_events(r))
    }

    /// [`Self::live_events`] with up to [`OBSERVED_CONVERSIONS`] in flight,
    /// yielded in order: each waits on the blob store, which a catch-up keeps
    /// busy, and one at a time the reader falls behind the bounded channel.
    #[cfg(feature = "observation")]
    fn observed_events(
        &self,
        r: async_channel::Receiver<live::Event>,
    ) -> BoxStream<Result<LiveEvent>> {
        use n0_future::BufferedStreamExt as _;
        let content_status_cb = self.content_status_cb.clone();
        Box::pin(
            Box::pin(r)
                .map(move |ev| {
                    let content_status_cb = content_status_cb.clone();
                    async move { LiveEvent::from_live_event(ev, &content_status_cb).await }
                })
                .buffered_ordered(OBSERVED_CONVERSIONS),
        )
    }

    fn live_events(&self, r: async_channel::Receiver<live::Event>) -> BoxStream<Result<LiveEvent>> {
        let content_status_cb = self.content_status_cb.clone();
        Box::pin(Box::pin(r).then(move |ev| {
            let content_status_cb = content_status_cb.clone();
            Box::pin(async move { LiveEvent::from_live_event(ev, &content_status_cb).await })
        }))
    }

    /// The identity every replica of this engine is held for.
    pub(crate) fn identity(&self) -> Identity {
        self.identity
    }

    /// Serve a connection dispatched here by the identity its first message
    /// named. The connection travels with the session it carries: dropping
    /// it at the dispatcher would cut the streams mid-exchange.
    pub(crate) async fn handle_session(
        &self,
        conn: iroh::endpoint::Connection,
        opening: crate::net::SessionOpening<iroh::endpoint::RecvStream, iroh::endpoint::SendStream>,
    ) -> anyhow::Result<()> {
        self.to_live_actor
            .send(ToLiveActor::HandleSession { conn, opening })
            .await?;
        Ok(())
    }

    /// Open a session with an identity of this same node, over a pipe: iroh
    /// refuses a connection to its own endpoint id, so co-located identities
    /// meet here or not at all. `serve` is the callee's engine.
    pub async fn sync_in_process(
        &self,
        serve: &Engine,
        namespace: NamespaceId,
        callee: Identity,
    ) -> anyhow::Result<()> {
        let (dialing, serving) = tokio::io::duplex(live::IN_PROCESS_PIPE_BYTES);
        let (dial_recv, dial_send) = tokio::io::split(dialing);
        let (serve_recv, serve_send) = tokio::io::split(serving);
        let peer = self.endpoint.id();
        // The callee reads the first message itself: the caller already
        // resolved which engine holds the replica, so nothing dispatches
        // between the two.
        let opening = live::read_in_process_opening(serve_send, serve_recv, peer);
        let (opening, ()) = tokio::join!(opening, async {
            let _sent = self
                .to_live_actor
                .send(ToLiveActor::SyncInProcess {
                    namespace,
                    callee,
                    peer,
                    send: dial_send,
                    recv: dial_recv,
                })
                .await;
        });
        let opening = opening?;
        if let Ok(mut served) = serve.in_process_served.lock() {
            *served.entry(self.identity).or_default() += 1;
        }
        serve
            .to_live_actor
            .send(ToLiveActor::AcceptInProcess { opening })
            .await?;
        Ok(())
    }

    /// Sessions this engine opened over the in-process path.
    pub fn in_process_sessions(&self) -> u64 {
        self.in_process_sessions
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Sessions handed to this engine over the in-process path by the
    /// engine of `caller`.
    pub fn in_process_sessions_served(&self, caller: Identity) -> u64 {
        self.in_process_served
            .lock()
            .ok()
            .and_then(|served| served.get(&caller).copied())
            .unwrap_or_default()
    }

    /// Shutdown the engine.
    pub async fn shutdown(&self) -> Result<()> {
        let (reply, reply_rx) = oneshot::channel();
        self.to_live_actor
            .send(ToLiveActor::Shutdown { reply })
            .await?;
        reply_rx.await?;
        Ok(())
    }
}

/// Converts an [`BlobStatus`] into a ['ContentStatus'].
fn entry_to_content_status(entry: irpc::Result<BlobStatus>) -> ContentStatus {
    match entry {
        Ok(BlobStatus::Complete { .. }) => ContentStatus::Complete,
        Ok(BlobStatus::Partial { .. }) => ContentStatus::Incomplete,
        Ok(BlobStatus::NotFound) => ContentStatus::Missing,
        Err(cause) => {
            tracing::warn!("Error while checking entry status: {cause:?}");
            ContentStatus::Missing
        }
    }
}

/// Events informing about actions of the live sync progress.
#[derive(Serialize, Deserialize, Debug, Clone, Eq, PartialEq, strum::Display)]
pub enum LiveEvent {
    /// A local insertion.
    InsertLocal {
        /// The inserted entry.
        entry: Entry,
    },
    /// Received a remote insert.
    InsertRemote {
        /// The peer that sent us the entry.
        from: PublicKey,
        /// The inserted entry.
        entry: Entry,
        /// If the content is available at the local node
        content_status: ContentStatus,
    },
    /// The content of an entry was downloaded and is now available at the local node
    ContentReady {
        /// The content hash of the newly available entry content
        hash: Hash,
    },
    /// All pending content is now ready.
    ///
    /// This event signals that all queued content downloads from the last sync run have either
    /// completed or failed.
    ///
    /// It will only be emitted after a [`Self::SyncFinished`] event, never before.
    ///
    /// Receiving this event does not guarantee that all content in the document is available. If
    /// blobs failed to download, this event will still be emitted after all operations completed.
    PendingContentReady,
    /// We have a new neighbor in the swarm.
    NeighborUp(PublicKey),
    /// We lost a neighbor in the swarm.
    NeighborDown(PublicKey),
    /// A set-reconciliation sync finished.
    SyncFinished(SyncEvent),
    /// One of the subscription's two buffers was full and dropped events
    /// since the last one it delivered; each buffer sends a notice of its
    /// own. The entries they reported are in the replica by the time this
    /// arrives; the sessions and downloads they reported are lost. An
    /// ordered subscription has one buffer, and one notice.
    Lagged,
}

impl LiveEvent {
    async fn from_live_event(
        ev: live::Event,
        content_status_cb: &ContentStatusCallback,
    ) -> Result<Self> {
        Ok(match ev {
            live::Event::LocalInsert { entry } => Self::InsertLocal {
                entry: entry.into(),
            },
            live::Event::RemoteInsert { from, entry } => Self::InsertRemote {
                content_status: content_status_cb(entry.content_hash()).await,
                entry: entry.into(),
                from: PublicKey::from_bytes(&from)?,
            },
            live::Event::ContentReady { hash } => Self::ContentReady { hash },
            live::Event::NeighborUp(peer) => Self::NeighborUp(peer),
            live::Event::NeighborDown(peer) => Self::NeighborDown(peer),
            live::Event::SyncFinished(ev) => Self::SyncFinished(ev),
            live::Event::PendingContentReady => Self::PendingContentReady,
            live::Event::Lagged => Self::Lagged,
        })
    }

    async fn from_replica_event(
        ev: crate::Event,
        content_status_cb: &ContentStatusCallback,
    ) -> Result<Self> {
        Ok(match ev {
            crate::Event::LocalInsert { entry, .. } => Self::InsertLocal {
                entry: entry.into(),
            },
            crate::Event::RemoteInsert { entry, from, .. } => Self::InsertRemote {
                content_status: content_status_cb(entry.content_hash()).await,
                entry: entry.into(),
                from: PublicKey::from_bytes(&from)?,
            },
            crate::Event::Lagged { .. } => Self::Lagged,
        })
    }
}

/// Where to persist the default author.
///
/// If set to `Mem`, a new author is created in the docs store at every spawn of the engine.
///
/// If set to `Persistent`, the default author will be loaded from and persisted to the specified
/// path (as hex encoded string of the author's public key).
#[derive(Debug)]
pub(crate) enum DefaultAuthorStorage {
    /// Memory storage.
    Mem,
    /// File based persistent storage.
    Persistent(std::path::PathBuf),
}

impl DefaultAuthorStorage {
    /// Load the default author from the storage.
    ///
    /// Will create and save a new author if the storage is empty.
    ///
    /// Returns an error if the author can't be parsed or if the author does not exist in the docs
    /// store.
    pub async fn load(&self, docs_store: &SyncHandle) -> anyhow::Result<AuthorId> {
        match self {
            Self::Mem => {
                let author = Author::new(&mut rand::rng());
                let author_id = author.id();
                docs_store.import_author(author).await?;
                Ok(author_id)
            }
            Self::Persistent(ref path) => {
                use std::str::FromStr;

                use anyhow::Context;
                if path.exists() {
                    let data = tokio::fs::read_to_string(path).await.with_context(|| {
                        format!(
                            "Failed to read the default author file at `{}`",
                            path.to_string_lossy()
                        )
                    })?;
                    let author_id = AuthorId::from_str(&data).with_context(|| {
                        format!(
                            "Failed to parse the default author from `{}`",
                            path.to_string_lossy()
                        )
                    })?;
                    if docs_store.export_author(author_id).await?.is_none() {
                        bail!(
                            "The default author is missing from the docs store. To recover, delete the file `{}`. Then iroh will create a new default author.",
                            path.to_string_lossy()
                        )
                    }
                    Ok(author_id)
                } else {
                    let author = Author::new(&mut rand::rng());
                    let author_id = author.id();
                    docs_store.import_author(author).await?;
                    // Make sure to write the default author to the store
                    // *before* we write the default author ID file.
                    // Otherwise the default author ID file is effectively a dangling reference.
                    docs_store.flush_store().await?;
                    self.persist(author_id).await?;
                    Ok(author_id)
                }
            }
        }
    }

    /// Save a new default author.
    async fn persist(&self, author_id: AuthorId) -> anyhow::Result<()> {
        match self {
            Self::Mem => {
                // persistence is not possible for the mem storage so this is a noop.
            }
            Self::Persistent(ref path) => {
                use anyhow::Context;
                let path = path.clone();
                let context = format!(
                    "Failed to write the default author to `{}`",
                    path.to_string_lossy()
                );
                tokio::task::spawn_blocking(move || write_whole(&path, author_id.to_string()))
                    .await
                    .context(context.clone())?
                    .context(context)?;
            }
        }
        Ok(())
    }
}

/// Written beside and renamed over, so a crash leaves `path` whole or absent:
/// a torn file fails every later start.
fn write_whole(path: &std::path::Path, contents: String) -> std::io::Result<()> {
    use std::io::Write as _;
    let staged = path.with_extension("tmp");
    {
        let mut file = std::fs::File::create(&staged)?;
        file.write_all(contents.as_bytes())?;
        // A rename can commit before the data reaches the disk.
        file.sync_all()?;
    }
    std::fs::rename(&staged, path)
}

/// Persistent default author for a docs engine.
#[derive(Debug)]
pub(crate) struct DefaultAuthor {
    value: AuthorId,
}

impl DefaultAuthor {
    /// Load the default author from storage.
    ///
    /// If the storage is empty creates a new author and persists it.
    pub async fn load(storage: DefaultAuthorStorage, docs_store: &SyncHandle) -> Result<Self> {
        let value = storage.load(docs_store).await?;
        Ok(Self { value })
    }

    /// Get the current default author.
    pub fn get(&self) -> AuthorId {
        self.value
    }
}

/// The tags held so far are taken before the read and dropped after it, so
/// a payload whose entry the read misses keeps its tag to the next one.
async fn collection_hashes(sync: &SyncHandle, held: &HeldPayloads) -> Result<Vec<Hash>> {
    let taken = held.take();
    let read = sync
        .content_hashes()
        .await
        .and_then(|hashes| hashes.collect::<Result<Vec<Hash>>>());
    if read.is_err() {
        held.restore(taken);
    }
    read
}
