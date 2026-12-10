//! In-memory causal state of one replica, with no I/O.
//!
//! Holds the applied version vector, the full operation history in causal
//! order, and the materialized multi-value register for every key. All
//! mutation goes through causal delivery (`apply`), and imports are planned
//! (validated, deduplicated, causally ordered) before anything is mutated.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashMap, VecDeque};

use crate::error::{Error, MissingDependency, Result};
use crate::id::{Dot, ReplicaId};
use crate::op::{OpKind, Operation, validate_key, validate_value};
use crate::register::{KeyState, MvRegister};
use crate::vv::VersionVector;

/// Result of planning an import: operations to apply, in causal order.
#[derive(Debug, Default)]
pub struct ImportPlan {
    pub to_apply: Vec<Operation>,
    /// Operations skipped because they were already known (same dot, same hash).
    pub duplicates: usize,
}

#[derive(Clone, Default, Debug)]
pub struct ReplicaState {
    applied: VersionVector,
    history: Vec<Operation>,
    index: HashMap<Dot, usize>,
    registers: BTreeMap<String, MvRegister>,
}

impl ReplicaState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Version vector of all applied operations.
    pub fn version_vector(&self) -> &VersionVector {
        &self.applied
    }

    /// Full operation history in causal (application) order.
    pub fn history(&self) -> &[Operation] {
        &self.history
    }

    pub fn get_op(&self, dot: &Dot) -> Option<&Operation> {
        self.index.get(dot).map(|&i| &self.history[i])
    }

    pub fn key_state(&self, key: &str) -> KeyState {
        self.registers
            .get(key)
            .map_or(KeyState::Absent, MvRegister::state)
    }

    pub fn register(&self, key: &str) -> Option<&MvRegister> {
        self.registers.get(key)
    }

    /// Every key that has at least one operation, in sorted order.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.registers.keys().map(String::as_str)
    }

    /// Materialized siblings of every key. Used for convergence comparison.
    pub fn materialized(&self) -> BTreeMap<String, BTreeMap<Dot, OpKind>> {
        self.registers
            .iter()
            .map(|(k, r)| (k.clone(), r.siblings().clone()))
            .collect()
    }

    /// True if `op` can be delivered against `vv`: its origin's previous
    /// operation and every dependency are present, and it is not present.
    fn ready_against(op: &Operation, vv: &VersionVector) -> bool {
        vv.get(&op.origin()) == op.id.counter - 1 && op.deps.le(vv)
    }

    pub fn is_ready(&self, op: &Operation) -> bool {
        Self::ready_against(op, &self.applied)
    }

    /// Builds the next local operation for `origin`. Does not apply it.
    pub fn prepare_local(&self, origin: ReplicaId, key: &str, kind: OpKind) -> Result<Operation> {
        validate_key(key)?;
        if let OpKind::Put { value } = &kind {
            validate_value(value)?;
        }
        let counter = self.applied.get(&origin) + 1;
        let op = Operation::new(Dot::new(origin, counter), self.applied.clone(), key, kind);
        debug_assert!(op.validate().is_ok());
        Ok(op)
    }

    /// Validates, deduplicates and causally orders `ops` against this state
    /// without changing it. Fails atomically on any invalid or
    /// undeliverable operation.
    pub fn plan_import(&self, ops: impl IntoIterator<Item = Operation>) -> Result<ImportPlan> {
        let mut duplicates = 0;
        let mut fresh: BTreeMap<Dot, Operation> = BTreeMap::new();
        for op in ops {
            op.validate()?;
            if let Some(existing) = self.get_op(&op.id) {
                if existing.hash != op.hash {
                    return Err(Error::Equivocation { dot: op.id });
                }
                duplicates += 1;
                continue;
            }
            match fresh.entry(op.id) {
                Entry::Occupied(e) => {
                    if e.get().hash != op.hash {
                        return Err(Error::Equivocation { dot: op.id });
                    }
                    duplicates += 1;
                }
                Entry::Vacant(e) => {
                    e.insert(op);
                }
            }
        }

        // Per-origin FIFO queues. BTreeMap order puts each origin's ops in
        // counter order.
        let mut queues: BTreeMap<ReplicaId, VecDeque<Operation>> = BTreeMap::new();
        for (dot, op) in fresh {
            queues.entry(dot.replica).or_default().push_back(op);
        }

        let mut tentative = self.applied.clone();
        let mut ordered = Vec::new();
        loop {
            let mut progress = false;
            for queue in queues.values_mut() {
                while queue
                    .front()
                    .is_some_and(|op| Self::ready_against(op, &tentative))
                {
                    let op = queue.pop_front().expect("front checked");
                    tentative.set(op.origin(), op.id.counter);
                    ordered.push(op);
                    progress = true;
                }
            }
            if !progress {
                break;
            }
        }

        let missing: Vec<MissingDependency> = queues
            .values()
            .flatten()
            .flat_map(|op| {
                op.deps.missing_from(&tentative).into_iter().map(
                    move |(replica, available, required)| MissingDependency {
                        op: op.id,
                        replica,
                        available,
                        required,
                    },
                )
            })
            .collect();
        if !missing.is_empty() {
            return Err(Error::MissingDependencies(missing));
        }

        Ok(ImportPlan {
            to_apply: ordered,
            duplicates,
        })
    }

    /// Applies one causally ready operation. Rejects anything else, so the
    /// state can never hold a causally invalid history.
    pub(crate) fn apply(&mut self, op: Operation) -> Result<()> {
        if self.index.contains_key(&op.id) {
            return Err(Error::InvalidOperation {
                dot: op.id,
                reason: "already applied".into(),
            });
        }
        if !self.is_ready(&op) {
            let missing = op
                .deps
                .missing_from(&self.applied)
                .into_iter()
                .map(|(replica, available, required)| MissingDependency {
                    op: op.id,
                    replica,
                    available,
                    required,
                })
                .collect();
            return Err(Error::MissingDependencies(missing));
        }
        self.registers.entry(op.key.clone()).or_default().apply(&op);
        self.applied.set(op.origin(), op.id.counter);
        self.index.insert(op.id, self.history.len());
        self.history.push(op);
        Ok(())
    }

    /// Operations not covered by `since`, in causal order. With no `since`,
    /// returns the full history.
    pub fn ops_since(&self, since: Option<&VersionVector>) -> Vec<Operation> {
        self.history
            .iter()
            .filter(|op| since.is_none_or(|s| !s.contains(&op.id)))
            .cloned()
            .collect()
    }
}
