//! Error type for the engine.

use std::fmt;
use std::path::PathBuf;

use crate::id::{Dot, ReplicaId};

/// One unsatisfied causal dependency of an operation that could not be
/// delivered.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct MissingDependency {
    /// The operation that could not be applied.
    pub op: Dot,
    /// Replica whose history is incomplete.
    pub replica: ReplicaId,
    /// Highest counter available (locally plus earlier in the bundle).
    pub available: u64,
    /// Counter the operation requires.
    pub required: u64,
}

impl fmt::Display for MissingDependency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} needs {}:{} but only {} available",
            self.op,
            self.replica.short(),
            self.required,
            self.available
        )
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid replica id {0:?} (expected 32 lowercase hex characters)")]
    InvalidReplicaId(String),

    #[error("invalid operation {dot}: {reason}")]
    InvalidOperation { dot: Dot, reason: String },

    #[error("hash mismatch for operation {dot}: content does not match its recorded hash")]
    HashMismatch { dot: Dot },

    #[error(
        "equivocation: operation {dot} is already known with different content \
         (replica id reused or history forked)"
    )]
    Equivocation { dot: Dot },

    #[error("causal history incomplete: {} operation(s) cannot be delivered; first: {}",
        .0.len(), .0.first().map(ToString::to_string).unwrap_or_default())]
    MissingDependencies(Vec<MissingDependency>),

    #[error("invalid bundle: {0}")]
    InvalidBundle(String),

    #[error("invalid key: {0}")]
    InvalidKey(String),

    #[error("invalid value: {0}")]
    InvalidValue(String),

    #[error("corrupt operation log at line {line}: {reason}")]
    CorruptLog { line: usize, reason: String },

    #[error("not an initialized replica directory: {}", .0.display())]
    NotInitialized(PathBuf),

    #[error("replica directory already initialized: {}", .0.display())]
    AlreadyInitialized(PathBuf),

    #[error("invalid replica metadata: {0}")]
    InvalidMetadata(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
