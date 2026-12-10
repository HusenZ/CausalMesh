//! Replica facade: identity, causal state and persistent history together.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::bundle::Bundle;
use crate::error::{Error, Result};
use crate::id::ReplicaId;
use crate::op::{OpKind, Operation};
use crate::reference;
use crate::register::KeyState;
use crate::state::ReplicaState;
use crate::storage::{FileLog, MemoryLog, OpLog, RecoveryReport};
use crate::vv::VersionVector;

pub const METADATA_FILE: &str = "replica.json";
pub const LOG_FILE: &str = "ops.log";
const METADATA_FORMAT: &str = "causalmesh-replica";
const METADATA_VERSION: u32 = 1;

/// Outcome of an import.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize)]
pub struct ImportReport {
    /// New operations applied.
    pub applied: usize,
    /// Operations skipped because they were already known.
    pub duplicates: usize,
}

/// Contents of `replica.json`.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct ReplicaMetadata {
    pub format: String,
    pub version: u32,
    pub replica_id: ReplicaId,
    #[serde(default)]
    pub name: Option<String>,
}

/// One replica: a stable identity, its causal state and its operation log.
#[derive(Debug)]
pub struct Replica<L: OpLog = FileLog> {
    id: ReplicaId,
    name: Option<String>,
    state: ReplicaState,
    log: L,
    recovery: RecoveryReport,
}

impl<L: OpLog> Replica<L> {
    /// Opens a replica over an existing log, replaying and validating all of
    /// its history. The log must be in causal order. Anything else is
    /// reported as corruption.
    pub fn open_with(id: ReplicaId, name: Option<String>, mut log: L) -> Result<Self> {
        let (ops, recovery) = log.load()?;
        let mut state = ReplicaState::new();
        for (i, op) in ops.into_iter().enumerate() {
            let line = i + 1;
            op.validate().map_err(|e| Error::CorruptLog {
                line,
                reason: e.to_string(),
            })?;
            state.apply(op).map_err(|e| Error::CorruptLog {
                line,
                reason: format!("history is not causally ordered: {e}"),
            })?;
        }
        Ok(Self {
            id,
            name,
            state,
            log,
            recovery,
        })
    }

    pub fn id(&self) -> ReplicaId {
        self.id
    }

    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    pub fn state(&self) -> &ReplicaState {
        &self.state
    }

    pub fn version_vector(&self) -> &VersionVector {
        self.state.version_vector()
    }

    pub fn history(&self) -> &[Operation] {
        self.state.history()
    }

    /// What recovery did when this replica was opened.
    pub fn recovery(&self) -> &RecoveryReport {
        &self.recovery
    }

    pub fn log(&self) -> &L {
        &self.log
    }

    /// Writes `value` to `key`, superseding every sibling this replica has seen.
    pub fn put(&mut self, key: &str, value: impl Into<String>) -> Result<Operation> {
        self.write(
            key,
            OpKind::Put {
                value: value.into(),
            },
        )
    }

    /// Records a tombstone for `key`, removing every sibling this replica has
    /// seen. Values written concurrently elsewhere survive (PLAN.md §2.5).
    pub fn delete(&mut self, key: &str) -> Result<Operation> {
        self.write(key, OpKind::Delete)
    }

    fn write(&mut self, key: &str, kind: OpKind) -> Result<Operation> {
        let op = self.state.prepare_local(self.id, key, kind)?;
        self.log.append(std::slice::from_ref(&op))?;
        self.state.apply(op.clone())?;
        Ok(op)
    }

    pub fn get(&self, key: &str) -> KeyState {
        self.state.key_state(key)
    }

    /// Every key ever written, with its current state.
    pub fn entries(&self) -> Vec<(String, KeyState)> {
        self.state
            .keys()
            .map(|k| (k.to_string(), self.state.key_state(k)))
            .collect()
    }

    /// Keys whose state is a conflict.
    pub fn conflicts(&self) -> Vec<(String, KeyState)> {
        self.entries()
            .into_iter()
            .filter(|(_, s)| s.is_conflict())
            .collect()
    }

    /// Exports every operation not covered by `since` (all if `None`).
    pub fn export(&self, since: Option<&VersionVector>) -> Bundle {
        Bundle::new(
            self.id,
            self.version_vector().clone(),
            self.state.ops_since(since),
        )
    }

    /// Imports a bundle atomically and idempotently.
    pub fn import(&mut self, bundle: &Bundle) -> Result<ImportReport> {
        bundle.validate_header()?;
        self.import_ops(bundle.ops.iter().cloned())
    }

    /// Imports raw operations atomically and idempotently. On error, neither
    /// the log nor the in-memory state changes.
    pub fn import_ops(&mut self, ops: impl IntoIterator<Item = Operation>) -> Result<ImportReport> {
        let plan = self.state.plan_import(ops)?;
        self.log.append(&plan.to_apply)?;
        let applied = plan.to_apply.len();
        for op in plan.to_apply {
            // Cannot fail: the plan has already ordered the ops causally.
            self.state.apply(op)?;
        }
        Ok(ImportReport {
            applied,
            duplicates: plan.duplicates,
        })
    }

    /// Two-way synchronization: each side receives what it is missing.
    pub fn sync_with<M: OpLog>(
        &mut self,
        other: &mut Replica<M>,
    ) -> Result<(ImportReport, ImportReport)> {
        let into_self = other.export(Some(self.version_vector()));
        let r1 = self.import(&into_self)?;
        let into_other = self.export(Some(other.version_vector()));
        let r2 = other.import(&into_other)?;
        Ok((r1, r2))
    }

    /// Checks all invariants against the brute-force reference model.
    pub fn verify(&self) -> std::result::Result<(), String> {
        reference::check_invariants(&self.state)
    }
}

impl Replica<MemoryLog> {
    /// An ephemeral replica with an empty in-memory log.
    pub fn in_memory(id: ReplicaId) -> Self {
        Self::open_with(id, None, MemoryLog::new()).expect("empty memory log always loads")
    }
}

impl Replica<FileLog> {
    /// Initializes a new replica directory with a freshly generated identity.
    pub fn init(dir: impl AsRef<Path>, name: Option<String>) -> Result<Self> {
        Self::init_with_id(dir, ReplicaId::generate()?, name)
    }

    /// Initializes a replica directory with a given identity. Use this only
    /// for tests. Production replicas must use [`Replica::init`].
    pub fn init_with_id(
        dir: impl AsRef<Path>,
        id: ReplicaId,
        name: Option<String>,
    ) -> Result<Self> {
        let dir = dir.as_ref();
        let meta_path = dir.join(METADATA_FILE);
        if meta_path.exists() || dir.join(LOG_FILE).exists() {
            return Err(Error::AlreadyInitialized(dir.to_path_buf()));
        }
        fs::create_dir_all(dir)?;
        let meta = ReplicaMetadata {
            format: METADATA_FORMAT.to_string(),
            version: METADATA_VERSION,
            replica_id: id,
            name,
        };
        write_atomic(&meta_path, serde_json::to_string_pretty(&meta)?.as_bytes())?;
        fs::File::create(dir.join(LOG_FILE))?.sync_all()?;
        Self::open(dir)
    }

    /// Opens an existing replica directory, replaying its history.
    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dir.as_ref();
        let meta = read_metadata(dir)?;
        Self::open_with(meta.replica_id, meta.name, FileLog::new(dir.join(LOG_FILE)))
    }
}

/// Reads and validates `replica.json`.
pub fn read_metadata(dir: &Path) -> Result<ReplicaMetadata> {
    let meta_path = dir.join(METADATA_FILE);
    let text = match fs::read_to_string(&meta_path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(Error::NotInitialized(dir.to_path_buf()));
        }
        Err(e) => return Err(e.into()),
    };
    let meta: ReplicaMetadata =
        serde_json::from_str(&text).map_err(|e| Error::InvalidMetadata(e.to_string()))?;
    if meta.format != METADATA_FORMAT || meta.version != METADATA_VERSION {
        return Err(Error::InvalidMetadata(format!(
            "unsupported format {:?} version {}",
            meta.format, meta.version
        )));
    }
    Ok(meta)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp: PathBuf = path.with_extension("json.tmp");
    {
        let mut f = fs::File::create(&tmp)?;
        std::io::Write::write_all(&mut f, bytes)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}
