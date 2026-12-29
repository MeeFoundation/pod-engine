//! The graph a library client opens in its directory: clients register and write into it, and
//! readers query it through a [`Handle`] made for some of its partitions. It calls no client and
//! reads no record. Spec: the materialization-interface, queries and storage capabilities of
//! pod-docs' `graph-query-engine`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard, Weak};

use lbug::{Connection, Database, SystemConfig};
use serde_json::{json, Value};

use crate::client::Client;
use crate::db::{self, Cache, Faults, KeyRows, LinkRow, NodeRow, Scope};
use crate::materialize::{KeyState, KeyWrite, LeftOut, Report, ToolOntology};
use crate::shape::{ShapeNode, TypeId, TypeInfo};
use crate::storage::{fingerprint, remove_database, Directory};
use crate::vector::{
    remove_partition_closed, Entry, IndexFaults, OpenIndexes, Tables, VectorIndex, SEARCH_BREADTH,
};
use crate::{
    Direction, Find, GraphError, GraphResult, NodeView, Ontology, Page, PageRequest, PresentType,
    SubjectView,
};

/// Many keys written at once into zones that hold nothing yet load in one bulk load from this
/// many nodes; fewer are written key by key, which for a few nodes is quicker than staging files.
pub const BULK_THRESHOLD: usize = 32;

/// Memory `LadybugDB` may use for its buffer pool. Its default is most of the machine's RAM.
const BUFFER_POOL_BYTES: u64 = 512 * 1024 * 1024;
const THREADS: u64 = 4;

/// The address space a database reserves for its data. Left at its default, `LadybugDB` reserves
/// 8 TiB of virtual memory per database, and a process holding a few dozen, a test run, runs out of
/// address space. On Android a process has 512 GiB of address space (39-bit) and a 64 GiB mapping
/// was refused outright on a phone, so there it is 4 GiB.
#[cfg(not(target_os = "android"))]
const MAX_DB_BYTES: u64 = 1 << 36;
#[cfg(target_os = "android")]
const MAX_DB_BYTES: u64 = 1 << 32;

fn unavailable(reason: String) -> GraphError {
    GraphError::Unavailable(reason)
}

/// The graph, kept in the directory it was opened in until it is closed by dropping it.
pub struct Graph {
    /// Declared before `dir`: the database closes before the directory's lock is let go.
    db: Database,
    /// Shared with every vector index open: the directory is held while any of them is.
    dir: Arc<Directory>,
    known_types: HashSet<String>,
    bulk_threshold: usize,
    /// The partitions each client is granted, for as long as the graph is open.
    pub(crate) grants: RwLock<HashMap<String, Vec<String>>>,
    pub(crate) materializers: RwLock<BTreeMap<String, crate::client::Registered>>,
    /// One run at a time of each client's materialization in each partition.
    pub(crate) runs: crate::client::Runs,
    /// How many times each kind has been unregistered since the graph opened.
    departures: RwLock<HashMap<String, u64>>,
    clients: RwLock<BTreeMap<String, ToolOntology>>,
    cache: Mutex<Cache>,
    faults: Faults,
    /// Reads share it; a write holds it alone, so no read sees part of a write.
    gate: RwLock<()>,
    /// The vector indexes open, by name.
    indexes: OpenIndexes,
    index_faults: IndexFaults,
}

/// Open a `LadybugDB` database at `path`, the graph's or a vector index's, within the same caps.
pub(crate) fn database(path: &Path) -> GraphResult<Database> {
    let config = SystemConfig::default()
        .buffer_pool_size(BUFFER_POOL_BYTES)
        .max_num_threads(THREADS)
        .max_db_size(MAX_DB_BYTES);
    Database::new(path, config).map_err(|e| unavailable(db::db_err(e)))
}

/// What a graph found in its directory says of itself: its schema version and its registry's
/// fingerprint. `None`: no graph yet.
fn meta(conn: &Connection<'_>) -> Result<Option<(String, String)>, String> {
    let tables = db::run(conn, "CALL show_tables() RETURN name;", db::no_params())?;
    if !tables.iter().any(|r| db::text(db::col(r, 0)) == "Meta") {
        return Ok(None);
    }
    let rows = db::run(
        conn,
        "MATCH (m:Meta) RETURN m.name, m.value;",
        db::no_params(),
    )?;
    let value = |name: &str| {
        rows.iter()
            .find(|r| db::text(db::col(r, 0)) == name)
            .map(|r| db::text(db::col(r, 1)))
            .unwrap_or_default()
    };
    Ok(Some((value("schema"), value("registry"))))
}

/// The clients registered with the graph at `conn`; none where it has no table for them yet.
fn read_clients(conn: &Connection<'_>) -> Result<BTreeMap<String, ToolOntology>, String> {
    let tables = db::run(conn, "CALL show_tables() RETURN name;", db::no_params())?;
    if !tables.iter().any(|r| db::text(db::col(r, 0)) == "Client") {
        return Ok(BTreeMap::new());
    }
    db::run(conn, "MATCH (c:Client) RETURN c.ontology;", db::no_params())?
        .iter()
        .map(|r| {
            serde_json::from_str::<ToolOntology>(&db::text(db::col(r, 0)))
                .map(|o| (o.kind.clone(), o))
                .map_err(|e| format!("reading a registered client: {e}"))
        })
        .collect()
}

fn write_client(conn: &Connection<'_>, ontology: &ToolOntology) -> Result<(), String> {
    let text = serde_json::to_string(ontology).map_err(|e| e.to_string())?;
    db::run(
        conn,
        "MATCH (c:Client) WHERE c.kind = $kind DELETE c;",
        vec![("kind", db::s(&ontology.kind))],
    )?;
    db::run(
        conn,
        "CREATE (:Client {kind: $kind, ontology: $ontology});",
        vec![("kind", db::s(&ontology.kind)), ("ontology", db::s(&text))],
    )?;
    Ok(())
}

/// A new graph's schema, registry and clients.
fn create(
    db: &Database,
    dir: &Directory,
    ontology: &Ontology,
    clients: &BTreeMap<String, ToolOntology>,
    faults: Faults,
) -> GraphResult<()> {
    let conn = Connection::new(db).map_err(|e| unavailable(db::db_err(e)))?;
    for ddl in db::SCHEMA_DDL {
        conn.query(ddl).map_err(|e| unavailable(db::db_err(e)))?;
    }
    let staging = dir.staging()?;
    db::load_registry(&conn, ontology.tables(), &staging).map_err(unavailable)?;
    faults.after_rebuilt_registry();
    db::in_transaction(&conn, |conn| {
        for (name, value) in [
            ("schema", db::SCHEMA_VERSION),
            ("registry", ontology.fingerprint()),
        ] {
            db::run(
                conn,
                "CREATE (:Meta {name: $name, value: $value});",
                vec![("name", db::s(name)), ("value", db::s(value))],
            )?;
        }
        for client in clients.values() {
            write_client(conn, client)?;
        }
        Ok(())
    })
    .map_err(unavailable)
}

/// Take out every bulk load a process's end cut short: the zones it wrote held nothing before it,
/// so all they hold is its.
fn recover(conn: &Connection<'_>) -> Result<(), String> {
    for db::Pending { id, zones } in db::pending(conn)? {
        tracing::warn!(
            ?zones,
            "a bulk load did not finish; what it wrote is taken out"
        );
        for zone in &zones {
            db::clear_zone(conn, zone)?;
        }
        db::in_transaction(conn, |conn| db::unmark_pending(conn, &id))?;
    }
    Ok(())
}

/// A key's fingerprint: its client's ontology, and the nodes and relations written under it.
fn key_fingerprint(client: &str, write: &KeyWrite) -> String {
    let nodes: Vec<Value> = write
        .nodes
        .iter()
        .map(|n| {
            json!([
                n.name,
                n.type_id,
                n.value,
                n.label,
                n.about.as_ref().map(|a| json!([a.kind, a.key, a.name])),
                n.author,
                db::rfc3339(&n.at),
                n.device
            ])
        })
        .collect();
    let relations: Vec<Value> = write
        .relations
        .iter()
        .map(|r| json!([r.name, r.from, r.to_kind, r.to_key, r.to]))
        .collect();
    fingerprint(json!([client, nodes, relations]).to_string().as_bytes())
}

/// One key of a write, worked out before anything is written.
struct Prepared {
    partition: String,
    key: String,
    zone: String,
    rows: KeyRows,
    replacing: bool,
    fingerprint: String,
    /// Something of the write was left out before it reached the graph.
    partial: bool,
}

impl Prepared {
    /// The key as written. A key holding less than its write is never `unchanged`: it is kept with
    /// a fingerprint no write has, so the same write runs again and lands what now fits, and with no
    /// revision, so a client comparing revisions writes it again.
    fn target<'a>(&'a self, kind: &'a str, whole: bool) -> db::BulkKey<'a> {
        let whole = whole && !self.partial;
        db::BulkKey {
            partition: &self.partition,
            kind,
            record_key: &self.key,
            revision: self.rows.revision.as_deref().filter(|_| whole),
            fingerprint: if whole { &self.fingerprint } else { "" },
        }
    }
}

/// The nodes of `p` left out for `why`, and the relations that lead from them.
fn left_out_nodes(p: &Prepared, why: &BTreeMap<String, String>) -> Vec<LeftOut> {
    let mut out = Vec::new();
    for (node, reason) in why {
        out.push(LeftOut {
            partition: p.partition.clone(),
            key: p.key.clone(),
            node: node.clone(),
            relation: None,
            reason: reason.clone(),
        });
        for link in p.rows.links.iter().filter(|l| &l.from == node) {
            out.push(LeftOut {
                partition: p.partition.clone(),
                key: p.key.clone(),
                node: node.clone(),
                relation: Some(link.name.clone()),
                reason: "it leads from a node that was left out".to_owned(),
            });
        }
    }
    out
}

impl Graph {
    /// The graph kept in `dir`, opened, or made there if `dir` holds none. A graph made with
    /// another registry or another schema is made again, with no nodes and its clients still
    /// registered: its clients write their data into it again.
    pub fn open(dir: impl AsRef<Path>, ontology: &Ontology) -> GraphResult<Self> {
        Self::open_with(dir.as_ref(), ontology, Faults::default())
    }

    /// [`Graph::open`], ending the process in the middle of a rebuild: the old graph gone, the new
    /// one's registry written, its clients not.
    #[cfg(feature = "test-util")]
    pub fn open_aborting_in_rebuild(
        dir: impl AsRef<Path>,
        ontology: &Ontology,
    ) -> GraphResult<Self> {
        let faults = Faults {
            rebuild_aborts: true,
            ..Faults::default()
        };
        Self::open_with(dir.as_ref(), ontology, faults)
    }

    fn open_with(dir: &Path, ontology: &Ontology, faults: Faults) -> GraphResult<Self> {
        let dir = Directory::open(dir)?;
        let path = dir.graph();
        let mut db = database(&path)?;
        let saved: Option<BTreeMap<String, ToolOntology>> = dir
            .saved_clients()?
            .map(|bytes| serde_json::from_slice(&bytes))
            .transpose()
            .map_err(|e| unavailable(format!("reading the saved clients: {e}")))?;
        let found = {
            let conn = Connection::new(&db).map_err(|e| unavailable(db::db_err(e)))?;
            meta(&conn)
                .map_err(unavailable)?
                .map(|(schema, registry)| {
                    let current =
                        schema == db::SCHEMA_VERSION && registry == ontology.fingerprint();
                    read_clients(&conn).map(|clients| (current, clients))
                })
                .transpose()
                .map_err(unavailable)?
        };
        let clients = match found {
            Some((true, clients)) => {
                dir.forget_clients()?;
                clients
            }
            // A rebuild cut short holds its clients in the saved copy alone.
            stale => {
                if stale.is_some() {
                    tracing::warn!(
                        "the graph was made with another registry or schema; it is made again"
                    );
                }
                let clients = saved
                    .or(stale.map(|(_, clients)| clients))
                    .unwrap_or_default();
                dir.save_clients(
                    serde_json::to_string(&clients)
                        .map_err(|e| unavailable(e.to_string()))?
                        .as_bytes(),
                )?;
                drop(db);
                remove_database(&path)
                    .map_err(|e| unavailable(format!("removing the graph: {e}")))?;
                db = database(&path)?;
                create(&db, &dir, ontology, &clients, faults)?;
                dir.forget_clients()?;
                clients
            }
        };
        {
            let conn = Connection::new(&db).map_err(|e| unavailable(db::db_err(e)))?;
            recover(&conn).map_err(unavailable)?;
        }
        Ok(Self {
            db,
            dir: Arc::new(dir),
            known_types: ontology
                .tables()
                .types
                .iter()
                .map(|t| t.type_id.clone())
                .collect(),
            bulk_threshold: BULK_THRESHOLD,
            clients: RwLock::new(clients),
            grants: RwLock::default(),
            departures: RwLock::default(),
            materializers: RwLock::default(),
            runs: Mutex::default(),
            cache: Mutex::new(Cache::default()),
            faults,
            gate: RwLock::new(()),
            indexes: Arc::default(),
            index_faults: IndexFaults::default(),
        })
    }

    /// Load many keys in bulk from this many nodes up, rather than [`BULK_THRESHOLD`].
    #[must_use]
    pub fn with_bulk_threshold(mut self, nodes: usize) -> Self {
        self.bulk_threshold = nodes.max(1);
        self
    }

    /// Fail every bulk load at the `COPY` into `table`, after the tables before it have committed.
    #[cfg(feature = "test-util")]
    #[must_use]
    pub fn with_bulk_failing_at(mut self, table: &'static str) -> Self {
        self.faults.bulk_fails_at = Some(table);
        self
    }

    /// End the process at a bulk load's `COPY` into `table`, the tables before it committed.
    #[cfg(feature = "test-util")]
    #[must_use]
    pub fn with_bulk_aborting_at(mut self, table: &'static str) -> Self {
        self.faults.bulk_aborts_at = Some(table);
        self
    }

    /// End the process in the middle of a key's write, after its first node.
    #[cfg(feature = "test-util")]
    #[must_use]
    pub fn with_key_write_aborting(mut self) -> Self {
        self.faults.key_aborts = true;
        self
    }

    /// Fail a failed bulk load's cleanup too, before it takes anything out, as on a full disk.
    #[cfg(feature = "test-util")]
    #[must_use]
    pub fn with_bulk_cleanup_failing(mut self) -> Self {
        self.faults.bulk_cleanup_fails = true;
        self
    }

    /// End the process in the making of a vector index, once its tables are made.
    #[cfg(feature = "test-util")]
    #[must_use]
    pub fn with_index_making_aborting(mut self) -> Self {
        self.index_faults.make_aborts = true;
        self
    }

    fn conn(&self) -> GraphResult<Connection<'_>> {
        Connection::new(&self.db).map_err(|e| unavailable(db::db_err(e)))
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How many times `kind` has been unregistered since the graph opened.
    pub(crate) fn departures(&self, kind: &str) -> u64 {
        self.departures
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(kind)
            .copied()
            .unwrap_or_default()
    }

    /// The write gate, for a change no write may be under way across.
    pub(crate) fn hold_writes(&self) -> RwLockWriteGuard<'_, ()> {
        self.gate.write().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn hold_reads(&self) -> RwLockReadGuard<'_, ()> {
        self.gate.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Take the graph for a write, alone, with every bulk load left unfinished taken out first, so
    /// none is taken out later over what is written after it.
    fn begin_write(&self) -> GraphResult<(RwLockWriteGuard<'_, ()>, Connection<'_>)> {
        let writing = self.gate.write().unwrap_or_else(PoisonError::into_inner);
        let conn = self.conn()?;
        recover(&conn).map_err(unavailable)?;
        Ok((writing, conn))
    }

    /// Run a read, sharing the graph with other reads and with no write.
    fn read<T>(&self, work: impl FnOnce(&Connection<'_>) -> Result<T, String>) -> GraphResult<T> {
        let _reading = self.gate.read().unwrap_or_else(PoisonError::into_inner);
        let conn = self.conn()?;
        work(&conn).map_err(unavailable)
    }

    // ------------------------------------------------------------ clients

    /// Register a client, kept with the graph. Registering a kind again with the version and
    /// ontology it holds changes nothing; any other registration of it is refused.
    pub fn register(&self, ontology: ToolOntology) -> GraphResult<()> {
        if ontology.kind.is_empty() {
            return Err(GraphError::InvalidName(ontology.kind));
        }
        let _writing = self.gate.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(held) = self
            .clients
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&ontology.kind)
        {
            if held == &ontology {
                return Ok(());
            }
            return Err(GraphError::Registered {
                kind: ontology.kind,
                version: held.version.clone(),
            });
        }
        let conn = self.conn()?;
        db::in_transaction(&conn, |conn| write_client(conn, &ontology)).map_err(unavailable)?;
        self.clients
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(ontology.kind.clone(), ontology);
        Ok(())
    }

    /// Unregister a client: its registration goes, and everything it wrote stays until it is
    /// removed, key by key or with [`Graph::clear_and_unregister`]. A kind not registered changes
    /// nothing.
    pub fn unregister(&self, kind: &str) -> GraphResult<()> {
        self.unregistering(kind, false)
    }

    /// Take out everything a client wrote, in every partition, and unregister it, in one
    /// transaction: `kind` and the kinds registered under it (`kind:…`). A kind already
    /// unregistered has what it left taken out. What other clients wrote stays, a relation or a
    /// claim of theirs that led into its zones included.
    pub fn clear_and_unregister(&self, kind: &str) -> GraphResult<()> {
        self.unregistering(kind, true)
    }

    fn unregistering(&self, kind: &str, clear: bool) -> GraphResult<()> {
        let (_writing, conn) = self.begin_write()?;
        let mut kinds = vec![kind.to_owned()];
        if clear {
            let under = format!("{kind}:");
            kinds.extend(
                self.clients
                    .read()
                    .unwrap_or_else(PoisonError::into_inner)
                    .keys()
                    .filter(|k| k.starts_with(&under))
                    .cloned(),
            );
        }
        db::in_transaction(&conn, |conn| {
            for kind in &kinds {
                if clear {
                    for (zone, _) in db::zones_of(conn, kind)? {
                        db::clear_zone(conn, &zone)?;
                    }
                }
                db::run(
                    conn,
                    "MATCH (c:Client) WHERE c.kind = $kind DELETE c;",
                    vec![("kind", db::s(kind))],
                )?;
            }
            Ok(())
        })
        .map_err(unavailable)?;
        for kind in &kinds {
            *self
                .departures
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(kind.clone())
                .or_default() += 1;
            self.clients
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(kind);
            self.materializers
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(kind);
        }
        Ok(())
    }

    /// Every partition the graph holds anything in, by name.
    pub fn partitions(&self) -> GraphResult<Vec<String>> {
        self.read(|conn| {
            let mut out: Vec<String> = Vec::new();
            for query in [
                "MATCH (k:KeyRow) RETURN DISTINCT k.partition_id;",
                "MATCH (n:Node) RETURN DISTINCT n.partition_id;",
            ] {
                for row in db::run(conn, query, db::no_params())? {
                    let partition = db::text(db::col(&row, 0));
                    if !out.contains(&partition) {
                        out.push(partition);
                    }
                }
            }
            out.sort();
            Ok(out)
        })
    }

    /// Take out everything in `partition`: its entries in every vector index, open or not, then
    /// every client's zone of the graph; the clients stay registered. The graph goes last, so it
    /// names the partition until all of it is gone, and a call that failed is made again.
    pub fn remove_partition(&self, partition: &str) -> GraphResult<()> {
        self.remove_indexed(partition)?;
        let (_writing, conn) = self.begin_write()?;
        db::in_transaction(&conn, |conn| db::clear_partition(conn, partition)).map_err(unavailable)
    }

    /// Every registered client's ontology, by kind.
    pub fn ontologies(&self) -> Vec<ToolOntology> {
        self.clients
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .cloned()
            .collect()
    }

    /// Read under the write gate only: a write that read it before could run after a
    /// `clear_and_unregister` and leave the client's data behind.
    fn registration(
        &self,
        _writing: &RwLockWriteGuard<'_, ()>,
        kind: &str,
    ) -> GraphResult<ToolOntology> {
        self.clients
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(kind)
            .cloned()
            .ok_or_else(|| GraphError::UnregisteredClient(kind.to_owned()))
    }

    // ------------------------------------------------------------ writes

    /// Write one key of `kind`'s zone: what it held is replaced by what `write` holds.
    pub fn write(&self, kind: &str, write: KeyWrite) -> GraphResult<Report> {
        self.write_many(kind, vec![write])
    }

    /// Take a key out of `kind`'s zone of `partition`.
    pub fn remove(&self, kind: &str, partition: &str, key: &str) -> GraphResult<Report> {
        self.remove_held(None, kind, partition, key)
    }

    /// [`Graph::remove`] for `holder`, admitted again once the write gate is held.
    pub(crate) fn remove_held(
        &self,
        holder: Option<&Client>,
        kind: &str,
        partition: &str,
        key: &str,
    ) -> GraphResult<Report> {
        let (writing, conn) = self.begin_write()?;
        if let Some(client) = holder {
            client.admit(partition)?;
        }
        self.registration(&writing, kind)?;
        let zone = db::zone(partition, kind);
        let held = db::held_keys(&conn, std::slice::from_ref(&zone)).map_err(unavailable)?;
        if !held.contains_key(&(zone, key.to_owned())) {
            return Ok(Report::default());
        }
        db::in_transaction(&conn, |conn| db::remove_key(conn, partition, kind, key))
            .map_err(unavailable)?;
        Ok(Report {
            removed: 1,
            ..Report::default()
        })
    }

    /// The keys `kind`'s zone of `partition` holds, with their revisions, by key.
    pub fn keys(&self, kind: &str, partition: &str) -> GraphResult<Vec<KeyState>> {
        let zone = db::zone(partition, kind);
        let held = self.read(|conn| db::held_keys(conn, std::slice::from_ref(&zone)))?;
        let mut keys: Vec<KeyState> = held
            .into_iter()
            .map(|((_, key), h)| KeyState {
                key,
                revision: h.revision,
            })
            .collect();
        keys.sort();
        Ok(keys)
    }

    /// Write many keys of `kind`'s zones at once; a later write of the same key wins. Keys into
    /// zones that hold nothing yet load in one bulk load when they bring at least the bulk
    /// threshold's nodes; every other key is written in a transaction of its own.
    pub fn write_many(&self, kind: &str, writes: Vec<KeyWrite>) -> GraphResult<Report> {
        self.write_held(None, kind, writes)
    }

    /// [`Graph::write_many`] for `holder`, admitted again once the write gate is held.
    #[allow(clippy::too_many_lines)] // one write: its keys compared with the graph, then in bulk or one at a time
    pub(crate) fn write_held(
        &self,
        holder: Option<&Client>,
        kind: &str,
        writes: Vec<KeyWrite>,
    ) -> GraphResult<Report> {
        let (writing, conn) = self.begin_write()?;
        if let Some(client) = holder {
            for write in &writes {
                client.admit(&write.partition)?;
            }
        }
        let ontology = self.registration(&writing, kind)?;
        let client = fingerprint(
            serde_json::to_string(&ontology)
                .map_err(|e| unavailable(e.to_string()))?
                .as_bytes(),
        );
        let mut cache = self.cache();

        let mut batch: BTreeMap<(String, String), KeyWrite> = BTreeMap::new();
        for write in writes {
            batch.insert((write.partition.clone(), write.key.clone()), write);
        }
        let zones: Vec<String> = batch
            .keys()
            .map(|(partition, _)| db::zone(partition, kind))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let held = db::held_keys(&conn, &zones).map_err(unavailable)?;
        let fresh: HashSet<&String> = zones
            .iter()
            .filter(|z| !held.keys().any(|(zone, _)| zone == *z))
            .collect();
        let node_keys: Vec<String> = batch
            .values()
            .flat_map(|w| {
                w.nodes
                    .iter()
                    .map(|n| db::node_key(&w.partition, kind, &w.key, &n.name))
            })
            .collect();
        let ids = db::held_ids(&conn, &node_keys).map_err(unavailable)?;

        let mut report = Report::default();
        let mut prepared = Vec::new();
        for ((partition, key), write) in batch {
            let zone = db::zone(&partition, kind);
            let fingerprint = key_fingerprint(&client, &write);
            let before = held.get(&(zone.clone(), key.clone()));
            if let Some(before) = before.filter(|b| b.fingerprint == fingerprint) {
                if before.revision != write.revision {
                    let id = db::key_id(&zone, &key);
                    db::in_transaction(&conn, |conn| {
                        db::set_revision(conn, &id, write.revision.as_deref())
                    })
                    .map_err(unavailable)?;
                }
                report.unchanged += 1;
                continue;
            }
            let (rows, left_out) = self.rows(&conn, &mut cache, &ontology, &write, &ids)?;
            let partial = !left_out.is_empty();
            report.left_out.extend(left_out);
            prepared.push(Prepared {
                partition,
                key,
                replacing: before.is_some(),
                zone,
                rows,
                fingerprint,
                partial,
            });
        }
        let (into_fresh, rest): (Vec<&Prepared>, Vec<&Prepared>) =
            prepared.iter().partition(|p| fresh.contains(&p.zone));
        let fresh_nodes: usize = into_fresh.iter().map(|p| p.rows.nodes.len()).sum();
        let by_key = if fresh_nodes >= self.bulk_threshold {
            match self.load_in_bulk(&conn, &mut cache, kind, &into_fresh)? {
                Some(loaded) => {
                    report.add(loaded);
                    rest
                }
                None => prepared.iter().collect(),
            }
        } else {
            prepared.iter().collect()
        };
        for p in by_key {
            report.add(self.write_key(&conn, &mut cache, kind, p)?);
        }
        report.left_out.sort_by(|a, b| {
            (&a.partition, &a.key, &a.node, &a.relation).cmp(&(
                &b.partition,
                &b.key,
                &b.node,
                &b.relation,
            ))
        });
        Ok(report)
    }

    /// What one key holds after its write, and what of it is left out: a node whose type the
    /// client's ontology does not declare or the registry does not hold, a name the write holds
    /// twice, a relation not declared, or from a node left out or of another type than it
    /// declares. A node keeps the id `ids` holds for it, and a new one gets a random id.
    #[allow(clippy::too_many_lines)] // one key, against its client and the graph
    fn rows(
        &self,
        conn: &Connection<'_>,
        cache: &mut Cache,
        ontology: &ToolOntology,
        write: &KeyWrite,
        ids: &HashMap<String, String>,
    ) -> GraphResult<(KeyRows, Vec<LeftOut>)> {
        let kind = &ontology.kind;
        let left = |node: &str, relation: Option<&str>, reason: String| LeftOut {
            partition: write.partition.clone(),
            key: write.key.clone(),
            node: node.to_owned(),
            relation: relation.map(str::to_owned),
            reason,
        };
        let mut rows = KeyRows {
            revision: write.revision.clone(),
            ..KeyRows::default()
        };
        let mut out = Vec::new();
        let mut present: HashMap<&str, &str> = HashMap::new();
        for node in &write.nodes {
            let reason = if present.contains_key(node.name.as_str()) {
                Some("the write holds this name twice".to_owned())
            } else if !ontology.declares_type(&node.type_id) {
                Some(format!(
                    "the client's ontology does not declare the type {}",
                    node.type_id
                ))
            } else if !self.known_types.contains(&node.type_id) {
                Some(format!("the registry holds no type {}", node.type_id))
            } else {
                None
            };
            if let Some(reason) = reason {
                out.push(left(&node.name, None, reason));
                continue;
            }
            present.insert(&node.name, &node.type_id);
            let node_key = db::node_key(&write.partition, kind, &write.key, &node.name);
            rows.nodes.push(NodeRow {
                node_id: ids
                    .get(&node_key)
                    .cloned()
                    .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string()),
                name: node.name.clone(),
                type_id: node.type_id.clone(),
                value: node.value.clone(),
                label: node.label.clone(),
                about_key: node.about.as_ref().map(|about| {
                    db::node_key(
                        &write.partition,
                        about.kind.as_deref().unwrap_or(kind),
                        about.key.as_deref().unwrap_or(&write.key),
                        &about.name,
                    )
                }),
                author: node.author.clone(),
                at: db::rfc3339(&node.at),
                device: node.device.clone(),
            });
        }
        for relation in &write.relations {
            let Some(declared) = ontology.relation(&relation.name) else {
                out.push(left(
                    &relation.from,
                    Some(&relation.name),
                    "the client's ontology does not declare this relation".to_owned(),
                ));
                continue;
            };
            let Some(from_type) = present.get(relation.from.as_str()) else {
                out.push(left(
                    &relation.from,
                    Some(&relation.name),
                    "it leads from a node the write does not hold, or that was left out".to_owned(),
                ));
                continue;
            };
            if !cache
                .is_a(conn, from_type, &declared.from_type)
                .map_err(unavailable)?
            {
                out.push(left(
                    &relation.from,
                    Some(&relation.name),
                    format!(
                        "it leads from a node of the type {from_type}, not {}",
                        declared.from_type
                    ),
                ));
                continue;
            }
            let link = LinkRow {
                from: relation.from.clone(),
                name: relation.name.clone(),
                to_kind: relation.to_kind.clone().unwrap_or_else(|| kind.clone()),
                to_key: relation.to_key.clone().unwrap_or_else(|| write.key.clone()),
                to: relation.to.clone(),
                to_type: declared.to_type.clone(),
            };
            if !rows.links.contains(&link) {
                rows.links.push(link);
            }
        }
        Ok((rows, out))
    }

    /// Write one key in one transaction. Where `LadybugDB` refuses part of it, each node and
    /// relation is tried alone and rolled back, and the key is written without what it refused.
    fn write_key(
        &self,
        conn: &Connection<'_>,
        cache: &mut Cache,
        kind: &str,
        p: &Prepared,
    ) -> GraphResult<Report> {
        let mut report = Report::default();
        let (plans, failed) =
            db::plan_key(conn, &mut cache.shapes, &p.partition, kind, &p.key, &p.rows);
        report.left_out.extend(left_out_nodes(p, &failed));
        let links = db::link_rows(&p.partition, kind, &p.key, &p.rows, &failed);
        let written = db::in_transaction(conn, |conn| {
            db::write_key(
                conn,
                &p.target(kind, failed.is_empty()),
                &plans,
                &links,
                self.faults,
            )
        });
        let appended = if written.is_ok() {
            plans.len()
        } else {
            let (bad_nodes, bad_links) =
                db::refused(conn, &p.partition, kind, &p.key, &plans, &links);
            report.left_out.extend(left_out_nodes(p, &bad_nodes));
            let plans: Vec<_> = plans
                .into_iter()
                .filter(|plan| !bad_nodes.contains_key(plan.name()))
                .collect();
            let mut kept = Vec::new();
            for (index, link) in db::link_rows(&p.partition, kind, &p.key, &p.rows, &bad_nodes)
                .into_iter()
                .enumerate()
            {
                match bad_links.get(&index) {
                    Some(reason) => report.left_out.push(LeftOut {
                        partition: p.partition.clone(),
                        key: p.key.clone(),
                        node: link.from_key.clone(),
                        relation: Some(link.name.clone()),
                        reason: reason.clone(),
                    }),
                    None => kept.push(link),
                }
            }
            db::in_transaction(conn, |conn| {
                db::write_key(conn, &p.target(kind, false), &plans, &kept, self.faults)
            })
            .map_err(unavailable)?;
            plans.len()
        };
        report.appended += appended;
        if p.replacing {
            report.replaced += 1;
        }
        Ok(report)
    }

    /// Load keys into zones that hold nothing yet in one bulk load. `None`: the load failed, what
    /// it wrote is taken out, and the keys are to be written one at a time.
    fn load_in_bulk(
        &self,
        conn: &Connection<'_>,
        cache: &mut Cache,
        kind: &str,
        which: &[&Prepared],
    ) -> GraphResult<Option<Report>> {
        let mut report = Report::default();
        let mut plans = Vec::new();
        let mut links = Vec::new();
        let mut keys = Vec::new();
        for p in which {
            let (key_plans, failed) =
                db::plan_key(conn, &mut cache.shapes, &p.partition, kind, &p.key, &p.rows);
            report.left_out.extend(left_out_nodes(p, &failed));
            links.extend(db::link_rows(&p.partition, kind, &p.key, &p.rows, &failed));
            plans.extend(key_plans);
            keys.push(p.target(kind, failed.is_empty()));
        }
        let rows = db::bulk_rows(&plans, &links, &keys);
        let zones: Vec<String> = which
            .iter()
            .map(|p| p.zone.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let id = uuid::Uuid::new_v4().simple().to_string();
        db::in_transaction(conn, |conn| db::mark_pending(conn, &id, &zones))
            .map_err(unavailable)?;
        let loaded = self
            .dir
            .staging()
            .map_err(|e| e.to_string())
            .and_then(|staging| db::bulk_copy(conn, &staging, &rows, &plans, self.faults));
        if let Err(e) = loaded {
            tracing::warn!(
                ?zones,
                "a bulk load failed, its keys are written one at a time: {e}"
            );
            self.faults.before_bulk_cleanup(&e).map_err(unavailable)?;
            for zone in &zones {
                db::clear_zone(conn, zone).map_err(unavailable)?;
            }
            db::in_transaction(conn, |conn| db::unmark_pending(conn, &id)).map_err(unavailable)?;
            return Ok(None);
        }
        db::in_transaction(conn, |conn| db::unmark_pending(conn, &id)).map_err(unavailable)?;
        report.bulk = plans.len();
        Ok(Some(report))
    }

    // ------------------------------------------------------------ reads

    /// A handle on `partitions`, fixed for as long as it lives.
    pub fn handle<I, P>(self: &Arc<Self>, partitions: I) -> Handle
    where
        I: IntoIterator<Item = P>,
        P: Into<String>,
    {
        let mut out: Vec<String> = Vec::new();
        for p in partitions {
            let p = p.into();
            if !out.contains(&p) {
                out.push(p);
            }
        }
        Handle {
            graph: Arc::clone(self),
            reach: Reach::Fixed(out),
        }
    }

    /// Every entity type that has fields, by name.
    pub fn entity_types(&self) -> GraphResult<Vec<TypeInfo>> {
        db::entity_types(&self.conn()?)
    }

    /// Entity types with no fields: the ones a claim is about.
    pub fn subject_types(&self) -> GraphResult<Vec<TypeInfo>> {
        db::subject_types(&self.conn()?)
    }

    pub fn get_type(&self, type_id: &TypeId) -> GraphResult<TypeInfo> {
        db::get_type(&self.conn()?, type_id)
    }

    pub fn get_type_by_name(&self, name: &str) -> GraphResult<TypeInfo> {
        db::get_type_by_name(&self.conn()?, name)
    }

    /// A type by id or, failing that, by name.
    pub fn resolve_type(&self, named: &str) -> GraphResult<TypeInfo> {
        match self.get_type(&TypeId::new(named)) {
            Err(GraphError::UnknownType(_)) => self.get_type_by_name(named),
            found => found,
        }
    }

    /// The type's fields, and theirs, recursively.
    pub fn shape(&self, type_id: &TypeId) -> GraphResult<ShapeNode> {
        let conn = self.conn()?;
        db::shape_for(&conn, &mut self.cache().shapes, type_id)
    }

    /// `type_id` and every type it extends, nearest first.
    pub fn generalizations(&self, type_id: &str) -> GraphResult<Vec<String>> {
        db::generalizations(&self.conn()?, type_id).map_err(unavailable)
    }

    // ------------------------------------------------------------ vector indexes

    /// The vector index named `name`, opened, or made empty for vectors of `dims` dimensions.
    /// Refused where it is open already, or was made for another dimension.
    pub fn index(&self, name: &str, dims: usize) -> GraphResult<VectorIndex> {
        let path = self.dir.index(name)?;
        VectorIndex::open(
            &path,
            name,
            dims,
            &self.indexes,
            Arc::clone(&self.dir),
            self.index_faults,
        )
    }

    /// Take the entries of `partition` out of every vector index. No index is opened, closed or
    /// deleted meanwhile.
    fn remove_indexed(&self, partition: &str) -> GraphResult<()> {
        let _moving = self
            .indexes
            .moving
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        for name in self.dir.index_names()? {
            let open = self
                .indexes
                .names
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&name)
                .and_then(Weak::upgrade);
            match open {
                Some(index) => index.remove_partition(partition)?,
                None => remove_partition_closed(&self.dir.index(&name)?, partition)?,
            }
        }
        Ok(())
    }

    /// The index open under `name`, as a search reaches it.
    fn open_index(&self, name: &str) -> GraphResult<Arc<Tables>> {
        self.indexes
            .names
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
            .and_then(Weak::upgrade)
            .ok_or_else(|| GraphError::NoIndex(name.to_owned()))
    }

    /// Delete the vector index named `name` without opening it; one never made changes nothing.
    /// Refused where it is open.
    pub fn delete_index(&self, name: &str) -> GraphResult<()> {
        let path = self.dir.index(name)?;
        let _moving = self
            .indexes
            .moving
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let held = self
            .indexes
            .names
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if held.contains_key(name) {
            return Err(GraphError::IndexHeld(name.to_owned()));
        }
        remove_database(&path).map_err(|e| unavailable(format!("removing the index: {e}")))
    }
}

/// A reader's way into the graph: the partitions it was made for, or those a client is granted
/// when each query runs; every client's zone in them, the shared registry, and nothing else. It takes no writes, and does not lead to the graph:
///
/// ```compile_fail
/// fn widen(handle: &graph_query_engine::Handle) {
///     let _ = handle.graph();
/// }
/// ```
#[derive(Clone)]
pub struct Handle {
    graph: Arc<Graph>,
    reach: Reach,
}

/// Which partitions a handle reads.
#[derive(Clone)]
enum Reach {
    /// Those the application made it for.
    Fixed(Vec<String>),
    /// Those `client` is granted, narrowed to `narrowed` where given.
    Granted {
        client: String,
        narrowed: Option<Vec<String>>,
    },
}

impl Handle {
    pub(crate) fn granted(
        graph: Arc<Graph>,
        client: String,
        narrowed: Option<Vec<String>>,
    ) -> Self {
        Self {
            graph,
            reach: Reach::Granted { client, narrowed },
        }
    }

    /// The partitions a query reads now.
    ///
    /// # Errors
    ///
    /// Where a partition the handle was made for is no longer granted.
    pub fn partitions(&self) -> GraphResult<Vec<String>> {
        match &self.reach {
            Reach::Fixed(partitions) => Ok(partitions.clone()),
            Reach::Granted { client, narrowed } => {
                let granted = self.graph.granted(client);
                let Some(narrowed) = narrowed else {
                    return Ok(granted);
                };
                match narrowed.iter().find(|p| !granted.contains(p)) {
                    Some(partition) => Err(GraphError::NotGranted {
                        client: client.clone(),
                        partition: partition.clone(),
                    }),
                    None => Ok(narrowed.clone()),
                }
            }
        }
    }

    /// The partitions a query naming `partition` reads: a client's handle refuses one outside
    /// them, where a handle of the application reads nothing of it.
    fn naming(&self, partition: &str) -> GraphResult<Vec<String>> {
        let partitions = self.partitions()?;
        match &self.reach {
            Reach::Granted { client, .. } if !partitions.iter().any(|p| p == partition) => {
                Err(GraphError::NotGranted {
                    client: client.clone(),
                    partition: partition.to_owned(),
                })
            }
            _ => Ok(partitions),
        }
    }

    fn scope<'a>(partitions: &'a [String], find: &Find<'a>) -> Scope<'a> {
        Scope {
            query: find.query,
            subjects: find.subjects,
            kind: find.kind,
            limit: find.query.map(crate::EntityQuery::limit_value),
            ..Scope::new(partitions)
        }
    }

    /// The `k` entries of the index named `index` nearest to `vector` among those of the
    /// partitions the handle reads, nearest first, each with its cosine distance.
    ///
    /// # Errors
    ///
    /// Where a partition the handle was made for is no longer granted, no index of that name is
    /// open, or `vector` is not of its dimension.
    pub fn nearest(&self, index: &str, vector: &[f32], k: usize) -> GraphResult<Vec<(Entry, f64)>> {
        self.nearest_with(index, vector, k, SEARCH_BREADTH)
    }

    /// [`Self::nearest`], the HNSW search keeping `efs` candidates.
    pub fn nearest_with(
        &self,
        index: &str,
        vector: &[f32],
        k: usize,
        efs: usize,
    ) -> GraphResult<Vec<(Entry, f64)>> {
        let partitions = self.partitions()?;
        self.graph
            .open_index(index)?
            .nearest_in(&partitions, vector, k, efs)
    }

    /// The nodes in scope that `find` narrows to, oldest first by time and then by partition, kind,
    /// key and name; at most the query's limit where a query is given.
    pub fn find(&self, find: &Find<'_>) -> GraphResult<Vec<NodeView>> {
        let partitions = self.partitions()?;
        let scope = Self::scope(&partitions, find);
        self.graph.read(|conn| db::select(conn, &scope))
    }

    /// How many nodes in scope `find` narrows to, reading no value.
    pub fn count(&self, find: &Find<'_>) -> GraphResult<usize> {
        let partitions = self.partitions()?;
        let scope = Scope {
            limit: None,
            ..Self::scope(&partitions, find)
        };
        self.graph.read(|conn| db::count(conn, &scope))
    }

    /// The node `node_id` of `kind`'s zone of `partition`, where it is in scope.
    pub fn node(
        &self,
        partition: &str,
        kind: &str,
        node_id: &str,
    ) -> GraphResult<Option<NodeView>> {
        let partitions = self.naming(partition)?;
        let scope = Scope {
            partition: Some(partition),
            kind: Some(kind),
            node_id: Some(node_id),
            ..Scope::new(&partitions)
        };
        Ok(self
            .graph
            .read(|conn| db::select(conn, &scope))?
            .into_iter()
            .next())
    }

    /// The node `kind`'s zone of `partition` holds under `key` by the name `name`, where it is in
    /// scope: how a reader finds again a node it found before, since a node id is not kept when
    /// the graph is made again.
    pub fn named(
        &self,
        partition: &str,
        kind: &str,
        key: &str,
        name: &str,
    ) -> GraphResult<Option<NodeView>> {
        let partitions = self.naming(partition)?;
        let node_keys = [db::node_key(partition, kind, key, name)];
        let scope = Scope {
            partition: Some(partition),
            kind: Some(kind),
            node_keys: Some(&node_keys),
            ..Scope::new(&partitions)
        };
        Ok(self
            .graph
            .read(|conn| db::select(conn, &scope))?
            .into_iter()
            .next())
    }

    /// The nodes the claims in scope are about, each with its partition and how many claims in
    /// scope are about it. A subject not written yet is none.
    pub fn subjects(&self) -> GraphResult<Vec<SubjectView>> {
        let partitions = self.partitions()?;
        self.graph.read(|conn| db::subjects(conn, &partitions))
    }

    /// The nodes in scope that the node `node_id` of `kind`'s zone of `partition` leads to by its
    /// relations named `relation`, or that lead to it, oldest first.
    pub fn related(
        &self,
        partition: &str,
        kind: &str,
        node_id: &str,
        relation: &str,
        direction: Direction,
    ) -> GraphResult<Vec<NodeView>> {
        let partitions = self.naming(partition)?;
        self.graph.read(|conn| {
            let keys = db::related_keys(
                conn,
                &mut self.graph.cache(),
                &partitions,
                partition,
                kind,
                node_id,
                relation,
                direction,
            )?;
            if keys.is_empty() {
                return Ok(Vec::new());
            }
            db::select(
                conn,
                &Scope {
                    node_keys: Some(&keys),
                    ..Scope::new(&partitions)
                },
            )
        })
    }

    /// The types of the nodes in scope, each with how many each partition holds.
    pub fn present_types(&self) -> GraphResult<Vec<PresentType>> {
        let partitions = self.partitions()?;
        self.graph.read(|conn| db::present_types(conn, &partitions))
    }

    /// One page of the nodes in scope, in order, and how many there are in all.
    pub fn page(&self, request: &PageRequest) -> GraphResult<Page> {
        let partitions = self.partitions()?;
        let base = Scope {
            kind: request.kind.as_deref(),
            type_id: request.type_id.as_ref(),
            ..Scope::new(&partitions)
        };
        let window = Scope {
            kind: base.kind,
            type_id: base.type_id,
            newest_first: request.newest_first,
            offset: request.offset,
            limit: Some(request.limit),
            ..Scope::new(&partitions)
        };
        self.graph.read(|conn| {
            Ok(Page {
                nodes: db::select(conn, &window)?,
                total: db::count(conn, &base)?,
            })
        })
    }

    /// Every registered client's ontology.
    pub fn ontologies(&self) -> Vec<ToolOntology> {
        self.graph.ontologies()
    }

    // The registry is shared by every partition: a handle reads it whole, and reaches nothing
    // else of the graph.

    /// See [`Graph::entity_types`].
    pub fn entity_types(&self) -> GraphResult<Vec<TypeInfo>> {
        self.graph.entity_types()
    }

    /// See [`Graph::subject_types`].
    pub fn subject_types(&self) -> GraphResult<Vec<TypeInfo>> {
        self.graph.subject_types()
    }

    /// See [`Graph::get_type`].
    pub fn get_type(&self, type_id: &TypeId) -> GraphResult<TypeInfo> {
        self.graph.get_type(type_id)
    }

    /// See [`Graph::get_type_by_name`].
    pub fn get_type_by_name(&self, name: &str) -> GraphResult<TypeInfo> {
        self.graph.get_type_by_name(name)
    }

    /// See [`Graph::resolve_type`].
    pub fn resolve_type(&self, named: &str) -> GraphResult<TypeInfo> {
        self.graph.resolve_type(named)
    }

    /// See [`Graph::shape`].
    pub fn shape(&self, type_id: &TypeId) -> GraphResult<ShapeNode> {
        self.graph.shape(type_id)
    }

    /// See [`Graph::generalizations`].
    pub fn generalizations(&self, type_id: &str) -> GraphResult<Vec<String>> {
        self.graph.generalizations(type_id)
    }
}
