//! Brute-force reference model and invariant checks.
//!
//! This is a deliberately naive, order-independent restatement of the
//! semantics in PLAN.md §2.4. Tests and the `verify` CLI command use it to
//! cross-check the incremental engine. It shares no code with the
//! incremental algorithm in `state.rs` / `register.rs`.

use std::collections::{BTreeMap, BTreeSet};

use crate::id::Dot;
use crate::op::{OpKind, Operation};
use crate::state::ReplicaState;
use crate::vv::VersionVector;

/// Siblings per key computed from a *set* of operations:
/// `X` is a sibling iff no other op on the same key has `X` in its `deps`.
pub fn materialize(ops: &[Operation]) -> BTreeMap<String, BTreeMap<Dot, OpKind>> {
    let mut by_key: BTreeMap<&str, Vec<&Operation>> = BTreeMap::new();
    for op in ops {
        by_key.entry(op.key.as_str()).or_default().push(op);
    }
    by_key
        .into_iter()
        .map(|(key, key_ops)| {
            let siblings = key_ops
                .iter()
                .filter(|x| !key_ops.iter().any(|y| y.deps.contains(&x.id)))
                .map(|x| (x.id, x.kind.clone()))
                .collect();
            (key.to_string(), siblings)
        })
        .collect()
}

/// Checks every structural invariant of a replica state. Returns a
/// description of the first violation found.
pub fn check_invariants(state: &ReplicaState) -> Result<(), String> {
    let history = state.history();

    // 1. Every op is valid, unique, and causally ready at its history position.
    let mut seen: BTreeSet<Dot> = BTreeSet::new();
    let mut vv = VersionVector::new();
    for (i, op) in history.iter().enumerate() {
        op.validate()
            .map_err(|e| format!("history[{i}] invalid: {e}"))?;
        if !seen.insert(op.id) {
            return Err(format!("history[{i}] duplicate dot {}", op.id));
        }
        if vv.get(&op.origin()) != op.id.counter - 1 || !op.deps.le(&vv) {
            return Err(format!(
                "history[{i}] {} not causally ready at its position",
                op.id
            ));
        }
        vv.set(op.origin(), op.id.counter);
    }

    // 2. The version vector summarizes the history exactly.
    if &vv != state.version_vector() {
        return Err("version vector does not match history".into());
    }
    if vv.total() != history.len() as u64 {
        return Err("history has gaps".into());
    }

    // 3. Incremental registers equal the brute-force model.
    let expected = materialize(history);
    let actual = state.materialized();
    if expected != actual {
        return Err(format!(
            "materialized state differs from reference model\nexpected: {expected:?}\nactual:   {actual:?}"
        ));
    }

    // 4. Siblings are pairwise concurrent.
    for (key, siblings) in &actual {
        for a in siblings.keys() {
            for b in siblings.keys() {
                if a != b && state.get_op(b).is_some_and(|op| op.deps.contains(a)) {
                    return Err(format!("key {key:?}: sibling {a} is dominated by {b}"));
                }
            }
        }
    }
    Ok(())
}
