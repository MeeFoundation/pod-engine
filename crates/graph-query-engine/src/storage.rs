//! The directory the library client names: everything the engine writes is in it, and one open
//! graph holds it at a time. Spec: the storage capability of pod-docs' `graph-query-engine`.

use std::fs::{File, TryLockError};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use crate::{GraphError, GraphResult};

const LOCK: &str = "lock";
const GRAPH: &str = "graph";
const STAGING: &str = "staging";
const INDEXES: &str = "indexes";
/// The clients a rebuild of the graph keeps, from before the old graph goes until the new one
/// holds them.
const CLIENTS: &str = "clients.json";
const CLIENTS_NEW: &str = "clients.json.new";

/// The directory, held for as long as this lives.
pub(crate) struct Directory {
    root: PathBuf,
    /// Held by an exclusive lock; released when the file closes, a process
    /// that ends without closing it included.
    _lock: File,
}

impl Directory {
    /// Hold `root`, made if missing, and clear what a bulk load cut short left staged.
    pub(crate) fn open(root: &Path) -> GraphResult<Self> {
        std::fs::create_dir_all(root).map_err(|e| unavailable("making the directory", &e))?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(root.join(LOCK))
            .map_err(|e| unavailable("opening the lock", &e))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(GraphError::DirectoryHeld),
            Err(TryLockError::Error(e)) => return Err(unavailable("locking the directory", &e)),
        }
        let staging = root.join(STAGING);
        if staging.exists() {
            std::fs::remove_dir_all(&staging)
                .map_err(|e| unavailable("clearing the staging directory", &e))?;
        }
        remove_if_present(&root.join(CLIENTS_NEW))
            .map_err(|e| unavailable("clearing unsaved clients", &e))?;
        Ok(Self {
            root: root.to_owned(),
            _lock: lock,
        })
    }

    /// The graph's database: one file, with files of `LadybugDB`'s beside it named after it.
    pub(crate) fn graph(&self) -> PathBuf {
        self.root.join(GRAPH)
    }

    /// The vector index named `name`.
    pub(crate) fn index(&self, name: &str) -> GraphResult<PathBuf> {
        let valid = !name.is_empty()
            && name.len() <= 64
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !valid {
            return Err(GraphError::InvalidName(name.to_owned()));
        }
        let dir = self.root.join(INDEXES);
        std::fs::create_dir_all(&dir).map_err(|e| unavailable("making the index directory", &e))?;
        Ok(dir.join(name))
    }

    /// The names of the vector indexes kept.
    pub(crate) fn index_names(&self) -> GraphResult<Vec<String>> {
        let entries = match std::fs::read_dir(self.root.join(INDEXES)) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(unavailable("listing the indexes", &e)),
        };
        let mut names = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| unavailable("listing the indexes", &e))?;
            // `LadybugDB` names the files beside a database after it, with a dot.
            if let Some(name) = entry.file_name().to_str().filter(|n| !n.contains('.')) {
                names.push(name.to_owned());
            }
        }
        Ok(names)
    }

    /// The clients saved by a rebuild that has not finished; `None` where none is under way.
    pub(crate) fn saved_clients(&self) -> GraphResult<Option<Vec<u8>>> {
        match std::fs::read(self.root.join(CLIENTS)) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(unavailable("reading the saved clients", &e)),
        }
    }

    /// Save the clients a rebuild keeps, whole or not at all, before the old graph goes.
    pub(crate) fn save_clients(&self, bytes: &[u8]) -> GraphResult<()> {
        let saving = || -> std::io::Result<()> {
            let new = self.root.join(CLIENTS_NEW);
            let mut file = File::create(&new)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            std::fs::rename(&new, self.root.join(CLIENTS))?;
            #[cfg(unix)]
            File::open(&self.root)?.sync_all()?;
            Ok(())
        };
        saving().map_err(|e| unavailable("saving the clients", &e))
    }

    /// Forget the saved clients, once the graph holds them.
    pub(crate) fn forget_clients(&self) -> GraphResult<()> {
        remove_if_present(&self.root.join(CLIENTS))
            .map_err(|e| unavailable("removing the saved clients", &e))
    }

    pub(crate) fn staging(&self) -> GraphResult<Staging> {
        let dir = self
            .root
            .join(STAGING)
            .join(uuid::Uuid::new_v4().simple().to_string());
        std::fs::create_dir_all(&dir).map_err(|e| unavailable("staging a bulk load", &e))?;
        Ok(Staging(dir))
    }
}

fn remove_if_present(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn unavailable(what: &str, e: &std::io::Error) -> GraphError {
    GraphError::Unavailable(format!("{what}: {e}"))
}

/// A directory of CSV files for one bulk load, removed when dropped.
pub(crate) struct Staging(PathBuf);

impl Staging {
    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Remove a database `LadybugDB` keeps at `path`: the file, and the files beside it named after it.
pub(crate) fn remove_database(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let (Some(parent), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str()))
    else {
        return Ok(());
    };
    let prefix = format!("{name}.");
    for sibling in std::fs::read_dir(parent)?.flatten() {
        if sibling
            .file_name()
            .to_str()
            .is_some_and(|n| n.starts_with(&prefix))
        {
            std::fs::remove_file(sibling.path())?;
        }
    }
    Ok(())
}

/// BLAKE3, as hex: the same bytes give the same text in every build, which a hash kept on disk
/// across versions of the app needs and the standard library's hasher does not promise. A graph
/// whose stored fingerprints were made otherwise no longer matches its registry and is made again.
pub(crate) fn fingerprint(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}
