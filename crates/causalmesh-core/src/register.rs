//! Multi-value register with explicit tombstones.
//!
//! The register holds the *siblings* of a key: the operations on that key
//! that no other known operation on the same key causally supersedes.
//! Concurrent puts are all kept, and a delete only removes what it causally
//! observed.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::id::Dot;
use crate::op::{OpKind, Operation};

#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct MvRegister {
    siblings: BTreeMap<Dot, OpKind>,
}

impl MvRegister {
    pub fn new() -> Self {
        Self::default()
    }

    /// Applies `op`, which must be causally ready: everything in its causal
    /// past has been applied and nothing that supersedes it has been.
    /// Removes every sibling `op` observed, then adds `op`.
    pub(crate) fn apply(&mut self, op: &Operation) {
        self.siblings.retain(|dot, _| !op.deps.contains(dot));
        self.siblings.insert(op.id, op.kind.clone());
    }

    /// Current siblings in deterministic (dot) order.
    pub fn siblings(&self) -> &BTreeMap<Dot, OpKind> {
        &self.siblings
    }

    pub fn state(&self) -> KeyState {
        KeyState::from_siblings(&self.siblings)
    }
}

/// A value together with the dot of the operation that wrote it.
#[derive(Clone, PartialEq, Eq, Debug, Serialize)]
pub struct VersionedValue {
    pub dot: Dot,
    pub value: String,
}

/// The readable state of one key. See PLAN.md §2.5.
#[derive(Clone, PartialEq, Eq, Debug, Serialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum KeyState {
    /// No operation on this key is known.
    Absent,
    /// Exactly one live value and no concurrent tombstone.
    Value(VersionedValue),
    /// Only tombstones remain. Tombstones are kept to block resurrection.
    Deleted { tombstones: Vec<Dot> },
    /// Concurrent siblings: several values, or values concurrent with deletes.
    /// Nothing is discarded. A later write that observes all siblings
    /// resolves it.
    Conflict {
        values: Vec<VersionedValue>,
        tombstones: Vec<Dot>,
    },
}

impl KeyState {
    pub fn from_siblings(siblings: &BTreeMap<Dot, OpKind>) -> Self {
        let mut values = Vec::new();
        let mut tombstones = Vec::new();
        for (dot, kind) in siblings {
            match kind {
                OpKind::Put { value } => values.push(VersionedValue {
                    dot: *dot,
                    value: value.clone(),
                }),
                OpKind::Delete => tombstones.push(*dot),
            }
        }
        match (values.len(), tombstones.len()) {
            (0, 0) => KeyState::Absent,
            (0, _) => KeyState::Deleted { tombstones },
            (1, 0) => KeyState::Value(values.pop().expect("one value")),
            _ => KeyState::Conflict { values, tombstones },
        }
    }

    /// Live values (empty for `Absent` and `Deleted`).
    pub fn values(&self) -> Vec<&str> {
        match self {
            KeyState::Value(v) => vec![v.value.as_str()],
            KeyState::Conflict { values, .. } => values.iter().map(|v| v.value.as_str()).collect(),
            KeyState::Absent | KeyState::Deleted { .. } => Vec::new(),
        }
    }

    pub fn is_conflict(&self) -> bool {
        matches!(self, KeyState::Conflict { .. })
    }

    pub fn is_deleted(&self) -> bool {
        matches!(self, KeyState::Deleted { .. })
    }

    /// True if a delete is concurrent with surviving values.
    pub fn has_concurrent_delete(&self) -> bool {
        matches!(self, KeyState::Conflict { tombstones, .. } if !tombstones.is_empty())
    }
}
