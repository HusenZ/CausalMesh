//! Export/import bundle format.

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::id::ReplicaId;
use crate::op::Operation;
use crate::vv::VersionVector;

pub const BUNDLE_FORMAT: &str = "causalmesh-bundle";
pub const BUNDLE_VERSION: u32 = 1;

/// A set of operations exported from one replica, in causal order.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Bundle {
    pub format: String,
    pub version: u32,
    /// Replica that produced the bundle.
    pub source: ReplicaId,
    /// The source's version vector at export time.
    pub source_vv: VersionVector,
    pub ops: Vec<Operation>,
}

impl Bundle {
    pub fn new(source: ReplicaId, source_vv: VersionVector, ops: Vec<Operation>) -> Self {
        Self {
            format: BUNDLE_FORMAT.to_string(),
            version: BUNDLE_VERSION,
            source,
            source_vv,
            ops,
        }
    }

    /// Header checks. Per-operation checks happen during import planning.
    pub fn validate_header(&self) -> Result<()> {
        if self.format != BUNDLE_FORMAT {
            return Err(Error::InvalidBundle(format!(
                "unknown format {:?}",
                self.format
            )));
        }
        if self.version != BUNDLE_VERSION {
            return Err(Error::InvalidBundle(format!(
                "unsupported version {} (expected {BUNDLE_VERSION})",
                self.version
            )));
        }
        if let Some(op) = self.ops.iter().find(|op| !self.source_vv.contains(&op.id)) {
            return Err(Error::InvalidBundle(format!(
                "operation {} is outside the source version vector",
                op.id
            )));
        }
        Ok(())
    }

    pub fn to_json(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    pub fn from_json(s: &str) -> Result<Self> {
        serde_json::from_str(s).map_err(|e| Error::InvalidBundle(e.to_string()))
    }
}
