//! Search by meaning: an owner's texts with the vectors it made, under an HNSW index by cosine
//! distance, kept by name in the graph's directory until its owner deletes it. A search reaches
//! only what its owner put into that index. Spec: the vector-index capability of pod-docs'
//! `graph-query-engine`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use lbug::{Connection, Database, LogicalType, Value as Lv};

use crate::storage::{remove_database, Directory};
use crate::{GraphError, GraphResult};

/// How many candidates the HNSW search keeps: `LadybugDB`'s default, 200, misses the nearest of
/// 50,000 vectors, which 500 finds; this is twice that.
pub const SEARCH_BREADTH: usize = 1000;

/// One text in an index, as its owner gave it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    /// The partition it is from.
    pub partition: String,
    /// The owner's label for what kind of text it is.
    pub kind: String,
    /// The owner's label for what a citation of it names.
    pub reference: String,
    pub text: String,
}

/// Texts and their vectors, searchable by meaning, kept in the graph's directory under a name.
pub struct VectorIndex {
    /// Closed before `held` lets the name go; `None` once closed.
    db: Option<Database>,
    path: PathBuf,
    name: String,
    held: Arc<Mutex<HashSet<String>>>,
    /// The graph's directory stays held while any index of it is open.
    _dir: Arc<Directory>,
    entries: RwLock<HashMap<String, Entry>>,
    dims: usize,
    indexed: RwLock<bool>,
    /// One add or remove at a time: `LadybugDB` takes one write transaction, and `entries` follows
    /// the commits in their order.
    writing: Mutex<()>,
    faults: IndexFaults,
}

impl Drop for VectorIndex {
    fn drop(&mut self) {
        drop(self.db.take());
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.name);
    }
}

/// Where the crate's tests make an index's making or an add end the process. Empty without
/// `test-util`, and every check below does nothing.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct IndexFaults {
    /// The process ends once an index's tables are made, before its dimension is kept.
    #[cfg(feature = "test-util")]
    pub(crate) make_aborts: bool,
    /// The process ends in the middle of an add, after its first entry.
    #[cfg(feature = "test-util")]
    pub(crate) add_aborts: bool,
}

#[cfg_attr(not(feature = "test-util"), allow(clippy::unused_self))]
impl IndexFaults {
    /// Once an index's tables are made.
    fn after_index_tables(self) {
        #[cfg(feature = "test-util")]
        if self.make_aborts {
            std::process::abort();
        }
    }

    /// After an add's first entry.
    fn after_first_entry(self) {
        #[cfg(feature = "test-util")]
        if self.add_aborts {
            std::process::abort();
        }
    }
}

fn unavailable(e: impl std::fmt::Display) -> GraphError {
    GraphError::Unavailable(e.to_string())
}

const DELETE: &str = "MATCH (c:Chunk) WHERE c.id = $id DELETE c;";
const INSERT: &str = "CREATE (:Chunk {id: $id, part: $part, kind: $kind, reference: $reference, text: $text, emb: $emb});";
const CREATE_INDEX: &str =
    "CALL CREATE_VECTOR_INDEX('Chunk', 'chunk_emb', 'emb', metric := 'cosine');";
const INDEX_NAME: &str = "chunk_emb";

/// Whether the HNSW index is built, as the catalog says.
fn built(conn: &Connection<'_>) -> GraphResult<bool> {
    let rows = conn
        .query("CALL SHOW_INDEXES() RETURN index_name;")
        .map_err(unavailable)?;
    for row in rows {
        if text(row.map_err(unavailable)?.first()) == INDEX_NAME {
            return Ok(true);
        }
    }
    Ok(false)
}

fn meta(conn: &Connection<'_>, name: &str) -> GraphResult<Option<String>> {
    let mut query = conn
        .prepare("MATCH (m:IndexMeta) WHERE m.name = $name RETURN m.value;")
        .map_err(unavailable)?;
    let mut rows = conn
        .execute(&mut query, vec![("name", Lv::String(name.to_owned()))])
        .map_err(unavailable)?;
    let row = rows.next().transpose().map_err(unavailable)?;
    Ok(row.and_then(|r| match r.first() {
        Some(Lv::String(v)) => Some(v.clone()),
        _ => None,
    }))
}

fn set_meta(conn: &Connection<'_>, name: &str, value: &str) -> GraphResult<()> {
    let mut delete = conn
        .prepare("MATCH (m:IndexMeta) WHERE m.name = $name DELETE m;")
        .map_err(unavailable)?;
    conn.execute(&mut delete, vec![("name", Lv::String(name.to_owned()))])
        .map_err(unavailable)?;
    let mut create = conn
        .prepare("CREATE (:IndexMeta {name: $name, value: $value});")
        .map_err(unavailable)?;
    conn.execute(
        &mut create,
        vec![
            ("name", Lv::String(name.to_owned())),
            ("value", Lv::String(value.to_owned())),
        ],
    )
    .map_err(unavailable)?;
    Ok(())
}

fn text(value: Option<&Lv>) -> String {
    match value {
        Some(Lv::String(s)) => s.clone(),
        _ => String::new(),
    }
}

impl VectorIndex {
    /// The index at `path`, opened, or made empty for vectors of `dims` dimensions; `held` names
    /// the indexes open, and one of them is refused. One whose making was cut short is made again.
    pub(crate) fn open(
        path: &Path,
        name: &str,
        dims: usize,
        held: Arc<Mutex<HashSet<String>>>,
        dir: Arc<Directory>,
        faults: IndexFaults,
    ) -> GraphResult<Self> {
        if !held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.to_owned())
        {
            return Err(GraphError::IndexHeld(name.to_owned()));
        }
        let release = |e: GraphError| {
            held.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(name);
            e
        };
        let opened = (|| {
            let mut db = crate::graph::database(path)?;
            let loaded = if let Some(loaded) = Self::load(&db, dims)? {
                loaded
            } else {
                drop(db);
                remove_database(path).map_err(unavailable)?;
                db = crate::graph::database(path)?;
                Self::make(&db, dims, faults)?;
                (HashMap::new(), false)
            };
            Ok((db, loaded))
        })();
        let (db, (entries, indexed)) = opened.map_err(release)?;
        Ok(Self {
            db: Some(db),
            path: path.to_owned(),
            name: name.to_owned(),
            held,
            _dir: dir,
            entries: RwLock::new(entries),
            dims,
            indexed: RwLock::new(indexed),
            writing: Mutex::new(()),
            faults,
        })
    }

    /// Make `db` an empty index of `dims` dimensions. Made only once its dimension is kept.
    fn make(db: &Database, dims: usize, faults: IndexFaults) -> GraphResult<()> {
        let conn = Connection::new(db).map_err(unavailable)?;
        conn.query("CREATE NODE TABLE IndexMeta(name STRING, value STRING, PRIMARY KEY(name));")
            .map_err(unavailable)?;
        conn.query(&format!(
            "CREATE NODE TABLE Chunk(id STRING, part STRING, kind STRING, reference STRING, text STRING, emb FLOAT[{dims}], PRIMARY KEY(id));"
        ))
        .map_err(unavailable)?;
        faults.after_index_tables();
        set_meta(&conn, "dims", &dims.to_string())
    }

    /// The entries `db` holds and whether its HNSW index is built, after checking its dimension;
    /// `None` where `db` is no index, or one whose making was cut short.
    fn load(db: &Database, dims: usize) -> GraphResult<Option<(HashMap<String, Entry>, bool)>> {
        let conn = Connection::new(db).map_err(unavailable)?;
        let tables: Vec<String> = conn
            .query("CALL show_tables() RETURN name;")
            .map_err(unavailable)?
            .map(|r| r.map(|r| text(r.first())))
            .collect::<Result<_, _>>()
            .map_err(unavailable)?;
        if !["IndexMeta", "Chunk"]
            .iter()
            .all(|t| tables.iter().any(|n| n == t))
        {
            return Ok(None);
        }
        let Some(kept) = meta(&conn, "dims")?.and_then(|d| d.parse::<usize>().ok()) else {
            return Ok(None);
        };
        if kept != dims {
            return Err(GraphError::DimensionMismatch {
                index: kept,
                given: dims,
            });
        }
        let rows = conn
            .query("MATCH (c:Chunk) RETURN c.id, c.part, c.kind, c.reference, c.text;")
            .map_err(unavailable)?;
        let entries: HashMap<String, Entry> = rows
            .into_iter()
            .map(|r| {
                let r = r.map_err(unavailable)?;
                let entry = Entry {
                    id: text(r.first()),
                    partition: text(r.get(1)),
                    kind: text(r.get(2)),
                    reference: text(r.get(3)),
                    text: text(r.get(4)),
                };
                Ok::<_, GraphError>((entry.id.clone(), entry))
            })
            .collect::<Result<_, _>>()?;
        let indexed = built(&conn)?;
        Ok(Some((entries, indexed)))
    }

    fn conn(&self) -> GraphResult<Connection<'_>> {
        let db = self
            .db
            .as_ref()
            .ok_or_else(|| unavailable("the index is closed"))?;
        Connection::new(db).map_err(unavailable)
    }

    /// Build the HNSW index where entries are kept and it is not built yet.
    fn ensure_indexed(&self, conn: &Connection<'_>) -> GraphResult<()> {
        let mut indexed = self.indexed.write().unwrap_or_else(PoisonError::into_inner);
        if !*indexed && !self.is_empty() {
            conn.query(CREATE_INDEX).map_err(unavailable)?;
            *indexed = true;
        }
        Ok(())
    }

    /// End the process in the middle of the next add, after its first entry.
    #[cfg(feature = "test-util")]
    #[must_use]
    pub fn with_add_aborting(mut self) -> Self {
        self.faults.add_aborts = true;
        self
    }

    /// Delete the index: nothing of it is left on the device. Its name is let go only once its
    /// files are gone, so no open finds them going.
    pub fn delete(mut self) -> GraphResult<()> {
        drop(self.db.take());
        remove_database(&self.path).map_err(unavailable)
    }

    /// Add entries, all of them or none, each replacing the entry of its id where the index holds
    /// one: the HNSW index takes rows inserted after it was built.
    pub fn add<V: AsRef<[f32]>>(&self, entries: Vec<Entry>, vectors: &[V]) -> GraphResult<()> {
        if entries.len() != vectors.len() {
            return Err(GraphError::InvalidArgument(format!(
                "{} entries and {} vectors",
                entries.len(),
                vectors.len()
            )));
        }
        if let Some(v) = vectors.iter().find(|v| v.as_ref().len() != self.dims) {
            return Err(GraphError::DimensionMismatch {
                index: self.dims,
                given: v.as_ref().len(),
            });
        }
        if entries.is_empty() {
            return Ok(());
        }
        let _writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        let conn = self.conn()?;
        conn.query("BEGIN TRANSACTION;").map_err(unavailable)?;
        let inserted = (|| {
            let mut delete = conn.prepare(DELETE).map_err(unavailable)?;
            let mut insert = conn.prepare(INSERT).map_err(unavailable)?;
            for (n, (entry, vector)) in entries.iter().zip(vectors).enumerate() {
                conn.execute(&mut delete, vec![("id", Lv::String(entry.id.clone()))])
                    .map_err(unavailable)?;
                conn.execute(
                    &mut insert,
                    vec![
                        ("id", Lv::String(entry.id.clone())),
                        ("part", Lv::String(entry.partition.clone())),
                        ("kind", Lv::String(entry.kind.clone())),
                        ("reference", Lv::String(entry.reference.clone())),
                        ("text", Lv::String(entry.text.clone())),
                        ("emb", float_array(vector.as_ref())),
                    ],
                )
                .map_err(unavailable)?;
                if n == 0 {
                    self.faults.after_first_entry();
                }
            }
            Ok::<_, GraphError>(())
        })();
        match inserted {
            Ok(()) => conn.query("COMMIT;").map_err(unavailable)?,
            Err(e) => {
                let _ = conn.query("ROLLBACK;");
                return Err(e);
            }
        };
        self.entries
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(entries.into_iter().map(|e| (e.id.clone(), e)));
        // The entries are kept: a build that fails now is tried again by the next search.
        if let Err(e) = self.ensure_indexed(&conn) {
            tracing::warn!(index = %self.name, "building the HNSW index failed: {e}");
        }
        Ok(())
    }

    /// Remove the entries of `ids`, all of them or none; an id the index does not hold is passed
    /// over.
    pub fn remove(&self, ids: &[String]) -> GraphResult<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let _writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        let conn = self.conn()?;
        conn.query("BEGIN TRANSACTION;").map_err(unavailable)?;
        let removed = (|| {
            let mut delete = conn.prepare(DELETE).map_err(unavailable)?;
            for id in ids {
                conn.execute(&mut delete, vec![("id", Lv::String(id.clone()))])
                    .map_err(unavailable)?;
            }
            Ok::<_, GraphError>(())
        })();
        match removed {
            Ok(()) => conn.query("COMMIT;").map_err(unavailable)?,
            Err(e) => {
                let _ = conn.query("ROLLBACK;");
                return Err(e);
            }
        };
        let mut entries = self.entries.write().unwrap_or_else(PoisonError::into_inner);
        for id in ids {
            entries.remove(id);
        }
        Ok(())
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn dims(&self) -> usize {
        self.dims
    }

    pub fn len(&self) -> usize {
        self.entries
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
    }

    /// The `k` entries nearest to `vector`, nearest first, with their
    /// cosine distance.
    pub fn nearest(&self, vector: &[f32], k: usize) -> GraphResult<Vec<(Entry, f64)>> {
        self.nearest_with(vector, k, SEARCH_BREADTH)
    }

    /// [`Self::nearest`], the HNSW search keeping `efs` candidates.
    pub fn nearest_with(
        &self,
        vector: &[f32],
        k: usize,
        efs: usize,
    ) -> GraphResult<Vec<(Entry, f64)>> {
        if vector.len() != self.dims {
            return Err(GraphError::DimensionMismatch {
                index: self.dims,
                given: vector.len(),
            });
        }
        if self.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.conn()?;
        if !*self.indexed.read().unwrap_or_else(PoisonError::into_inner) {
            let _writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
            self.ensure_indexed(&conn)?;
        }
        let mut query = conn
            .prepare(&format!(
                "CALL QUERY_VECTOR_INDEX('Chunk', 'chunk_emb', $q, $k, efs := {efs}) RETURN node.id, distance ORDER BY distance;"
            ))
            .map_err(unavailable)?;
        let rows = conn
            .execute(
                &mut query,
                vec![
                    ("q", float_array(vector)),
                    ("k", Lv::Int64(i64::try_from(k).unwrap_or(i64::MAX))),
                ],
            )
            .map_err(unavailable)?;
        let entries = self.entries.read().unwrap_or_else(PoisonError::into_inner);
        let mut out = Vec::new();
        for row in rows {
            let row = row.map_err(unavailable)?;
            let (Some(Lv::String(id)), Some(distance)) = (row.first(), row.get(1)) else {
                continue;
            };
            let distance = match distance {
                Lv::Double(d) => *d,
                Lv::Float(f) => f64::from(*f),
                _ => f64::NAN,
            };
            if let Some(entry) = entries.get(id) {
                out.push((entry.clone(), distance));
            }
        }
        Ok(out)
    }
}

fn float_array(vector: &[f32]) -> Lv {
    Lv::Array(
        LogicalType::Float,
        vector.iter().map(|x| Lv::Float(*x)).collect(),
    )
}
