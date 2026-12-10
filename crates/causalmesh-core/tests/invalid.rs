//! Invalid causal histories are rejected atomically.

mod common;
use common::*;

use causalmesh_core::{Bundle, Error, OpKind, Operation, Replica, VersionVector};

fn fresh() -> Mem {
    Replica::in_memory(rid(100))
}

/// Asserts `ops` is rejected and that nothing was applied.
fn assert_rejected(ops: Vec<Operation>, check: impl Fn(&Error) -> bool) {
    let mut r = fresh();
    r.put("pre-existing", "v").unwrap();
    let before = (
        r.version_vector().clone(),
        r.state().materialized(),
        r.log().ops().len(),
    );
    let err = r.import_ops(ops).expect_err("import must be rejected");
    assert!(check(&err), "unexpected error: {err:?}");
    let after = (
        r.version_vector().clone(),
        r.state().materialized(),
        r.log().ops().len(),
    );
    assert_eq!(before, after, "rejected import must not change anything");
    r.verify().unwrap();
}

#[test]
fn gap_in_origin_sequence() {
    let second = op(1, 2, &[(1, 1)], "x", put_kind("v"));
    assert_rejected(vec![second], |e| match e {
        Error::MissingDependencies(m) => m[0].replica == rid(1) && m[0].required == 1,
        _ => false,
    });
}

#[test]
fn missing_dependency_on_another_replica() {
    let a1 = op(1, 1, &[(2, 3)], "x", put_kind("v"));
    assert_rejected(vec![a1], |e| matches!(e, Error::MissingDependencies(_)));
}

#[test]
fn causal_cycle() {
    let a1 = op(1, 1, &[(2, 1)], "x", put_kind("a"));
    let b1 = op(2, 1, &[(1, 1)], "x", put_kind("b"));
    assert_rejected(
        vec![a1, b1],
        |e| matches!(e, Error::MissingDependencies(m) if m.len() == 2),
    );
}

#[test]
fn origin_entry_inconsistent_with_counter() {
    // Claims to be the first op of replica 1 but depends on 1:1 itself.
    let self_dep = op(1, 1, &[(1, 1)], "x", put_kind("v"));
    assert_rejected(vec![self_dep], |e| {
        matches!(e, Error::InvalidOperation { .. })
    });
    // Counter 3 whose context skips its predecessor.
    let skip = op(1, 3, &[(1, 1)], "x", put_kind("v"));
    assert_rejected(vec![skip], |e| matches!(e, Error::InvalidOperation { .. }));
}

#[test]
fn zero_counter() {
    let zero = op(1, 0, &[], "x", put_kind("v"));
    assert_rejected(vec![zero], |e| matches!(e, Error::InvalidOperation { .. }));
}

#[test]
fn non_canonical_zero_entry_in_context() {
    let good = op(1, 1, &[], "x", put_kind("v"));
    let json = serde_json::to_string(&good)
        .unwrap()
        .replace("\"deps\":{}", &format!("\"deps\":{{\"{}\":0}}", rid(5)));
    let bad: Operation = serde_json::from_str(&json).unwrap();
    assert_rejected(vec![bad], |e| matches!(e, Error::InvalidOperation { .. }));
}

#[test]
fn empty_key() {
    let bad = op(1, 1, &[], "", put_kind("v"));
    assert_rejected(vec![bad], |e| matches!(e, Error::InvalidOperation { .. }));
    let mut r = fresh();
    assert!(matches!(r.put("", "v"), Err(Error::InvalidKey(_))));
    assert!(r.history().is_empty());
}

#[test]
fn tampered_content() {
    let mut forged = op(1, 1, &[], "x", put_kind("original"));
    forged.kind = put_kind("forged");
    assert_rejected(vec![forged], |e| matches!(e, Error::HashMismatch { .. }));

    let mut forged_deps = op(1, 1, &[], "x", OpKind::Delete);
    forged_deps.deps = [(rid(2), 1)].into_iter().collect();
    assert_rejected(vec![forged_deps], |e| {
        matches!(e, Error::HashMismatch { .. })
    });
}

#[test]
fn equivocation_against_local_history() {
    let mut r = fresh();
    let mut other = Replica::in_memory(rid(1));
    other.put("x", "original").unwrap();
    r.import(&other.export(None)).unwrap();
    // Same dot (1:1), different content, valid hash: replica id reuse or fork.
    let fork = op(1, 1, &[], "x", put_kind("forked"));
    let err = r.import_ops(vec![fork]).unwrap_err();
    assert!(matches!(err, Error::Equivocation { .. }), "{err:?}");
    assert_eq!(values(&r, "x"), vec!["original"]);
}

#[test]
fn equivocation_within_one_bundle() {
    let a = op(1, 1, &[], "x", put_kind("a"));
    let b = op(1, 1, &[], "x", put_kind("b"));
    assert_rejected(vec![a, b], |e| matches!(e, Error::Equivocation { .. }));
}

#[test]
fn one_bad_operation_rejects_the_whole_bundle() {
    let mut ops = Vec::new();
    for c in 1..=3 {
        let deps: Vec<(u128, u64)> = if c > 1 { vec![(1, c - 1)] } else { vec![] };
        ops.push(op(1, c, &deps, "x", put_kind(&format!("v{c}"))));
    }
    let mut bad = op(2, 1, &[], "y", put_kind("ok"));
    bad.kind = put_kind("tampered");
    ops.push(bad);
    assert_rejected(ops, |e| matches!(e, Error::HashMismatch { .. }));
}

#[test]
fn bundle_header_validation() {
    let mut src = Replica::in_memory(rid(1));
    src.put("x", "v").unwrap();
    let good = src.export(None);
    let mut r = fresh();

    let mut wrong_format = good.clone();
    wrong_format.format = "something-else".into();
    assert!(matches!(
        r.import(&wrong_format),
        Err(Error::InvalidBundle(_))
    ));

    let mut wrong_version = good.clone();
    wrong_version.version = 99;
    assert!(matches!(
        r.import(&wrong_version),
        Err(Error::InvalidBundle(_))
    ));

    let mut outside_vv = good.clone();
    outside_vv.source_vv = VersionVector::new();
    assert!(matches!(
        r.import(&outside_vv),
        Err(Error::InvalidBundle(_))
    ));

    assert!(matches!(
        Bundle::from_json("{\"format\":"),
        Err(Error::InvalidBundle(_))
    ));
    assert!(r.history().is_empty());
    r.import(&good).unwrap();
    assert_eq!(values(&r, "x"), vec!["v"]);
}

#[test]
fn restored_replica_recovers_its_own_operations_from_peers() {
    // A replica whose local state lost its own ops (e.g. restored backup)
    // can safely re-learn them from a peer and continue numbering after them.
    let mut a = Replica::in_memory(rid(1));
    let mut b = Replica::in_memory(rid(2));
    a.put("x", "1").unwrap();
    a.put("x", "2").unwrap();
    a.sync_with(&mut b).unwrap();
    let mut restored = Replica::in_memory(rid(1));
    restored.import(&b.export(None)).unwrap();
    let next = restored.put("x", "3").unwrap();
    assert_eq!(next.id.counter, 3);
    restored.sync_with(&mut b).unwrap();
    assert_converged(&[&restored, &b]);
}

#[test]
fn restored_replica_that_wrote_before_resync_is_detected_as_equivocation() {
    let mut a = Replica::in_memory(rid(1));
    let mut b = Replica::in_memory(rid(2));
    a.put("x", "original").unwrap();
    a.sync_with(&mut b).unwrap();
    let mut restored = Replica::in_memory(rid(1)); // lost its state
    restored.put("x", "reused-dot").unwrap(); // reuses dot 1:1
    let err = b.import(&restored.export(None)).unwrap_err();
    assert!(matches!(err, Error::Equivocation { .. }));
    assert_eq!(values(&b, "x"), vec!["original"]);
}
