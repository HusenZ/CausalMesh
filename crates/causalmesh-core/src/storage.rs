//! Persistent operation history.
//!
//! The engine needs an append-only, ordered log of operations. [`FileLog`]
//! stores one JSON operation per line and fsyncs every append. [`MemoryLog`]
//! keeps everything in memory for fast deterministic tests.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::op::Operation;

/// What happened while loading a log.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct RecoveryReport {
    /// Bytes of an incomplete trailing line (torn write) that were removed.
    pub truncated_bytes: u64,
    /// True if the last complete record lacked its trailing newline and one
    /// was added.
    pub repaired_newline: bool,
}

impl RecoveryReport {
    pub fn is_clean(&self) -> bool {
        self.truncated_bytes == 0 && !self.repaired_newline
    }
}

/// Append-only operation log.
pub trait OpLog {
    /// Loads every stored operation in stored order, repairing a torn tail
    /// if necessary.
    fn load(&mut self) -> Result<(Vec<Operation>, RecoveryReport)>;

    /// Durably appends `ops` in order. The caller applies them in memory
    /// only after this returns `Ok`.
    fn append(&mut self, ops: &[Operation]) -> Result<()>;
}

/// In-memory log for tests and ephemeral replicas.
#[derive(Clone, Default, Debug)]
pub struct MemoryLog {
    ops: Vec<Operation>,
}

impl MemoryLog {
    pub fn new() -> Self {
        Self::default()
    }

    /// Stored operations (for restart simulation).
    pub fn ops(&self) -> &[Operation] {
        &self.ops
    }

    pub fn from_ops(ops: Vec<Operation>) -> Self {
        Self { ops }
    }
}

impl OpLog for MemoryLog {
    fn load(&mut self) -> Result<(Vec<Operation>, RecoveryReport)> {
        Ok((self.ops.clone(), RecoveryReport::default()))
    }

    fn append(&mut self, ops: &[Operation]) -> Result<()> {
        self.ops.extend_from_slice(ops);
        Ok(())
    }
}

/// JSON-lines log file.
#[derive(Debug)]
pub struct FileLog {
    path: PathBuf,
}

impl FileLog {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl OpLog for FileLog {
    fn load(&mut self) -> Result<(Vec<Operation>, RecoveryReport)> {
        let mut report = RecoveryReport::default();
        let mut bytes = Vec::new();
        match File::open(&self.path) {
            Ok(mut f) => {
                f.read_to_end(&mut bytes)?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok((Vec::new(), report));
            }
            Err(e) => return Err(e.into()),
        }

        let mut ops = Vec::new();
        let mut offset = 0usize;
        let mut line_no = 0usize;
        while offset < bytes.len() {
            line_no += 1;
            let rest = &bytes[offset..];
            match rest.iter().position(|&b| b == b'\n') {
                Some(len) => {
                    let line = &rest[..len];
                    let op: Operation =
                        serde_json::from_slice(line).map_err(|e| Error::CorruptLog {
                            line: line_no,
                            reason: e.to_string(),
                        })?;
                    ops.push(op);
                    offset += len + 1;
                }
                None => {
                    // Final record without a newline: either a complete record
                    // whose newline was lost, or a torn write.
                    if let Ok(op) = serde_json::from_slice::<Operation>(rest) {
                        ops.push(op);
                        let mut f = OpenOptions::new().append(true).open(&self.path)?;
                        f.write_all(b"\n")?;
                        f.sync_data()?;
                        report.repaired_newline = true;
                    } else {
                        let f = OpenOptions::new().write(true).open(&self.path)?;
                        f.set_len(offset as u64)?;
                        f.sync_data()?;
                        report.truncated_bytes = rest.len() as u64;
                    }
                    break;
                }
            }
        }
        Ok((ops, report))
    }

    fn append(&mut self, ops: &[Operation]) -> Result<()> {
        if ops.is_empty() {
            return Ok(());
        }
        let mut buf = Vec::new();
        for op in ops {
            serde_json::to_writer(&mut buf, op)?;
            buf.push(b'\n');
        }
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        f.write_all(&buf)?;
        f.sync_data()?;
        Ok(())
    }
}
