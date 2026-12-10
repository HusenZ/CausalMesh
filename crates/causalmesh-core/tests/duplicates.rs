//! Idempotent synchronization in the presence of duplicate operations.

mod common;
use common::*;

#[test]
fn importing_the_same_bundle_twice_is_a_no_op() {
    let mut p = peers(2);
    p[0].put("x", "1").unwrap();
    p[0].put("y", "2").unwrap();
    let bundle = p[0].export(None);
    let first = p[1].import(&bundle).unwrap();
    assert_eq!((first.applied, first.duplicates), (2, 0));
    let state = p[1].state().materialized();
    let log_len = p[1].log().ops().len();

    let second = p[1].import(&bundle).unwrap();
    assert_eq!((second.applied, second.duplicates), (0, 2));
    assert_eq!(p[1].state().materialized(), state);
    assert_eq!(
        p[1].log().ops().len(),
        log_len,
        "duplicates are not re-persisted"
    );
    p[1].verify().unwrap();
}

#[test]
fn duplicates_inside_one_bundle_are_deduplicated() {
    let mut p = peers(2);
    p[0].put("x", "1").unwrap();
    let mut bundle = p[0].export(None);
    let op = bundle.ops[0].clone();
    bundle.ops.push(op.clone());
    bundle.ops.push(op);
    let rep = p[1].import(&bundle).unwrap();
    assert_eq!((rep.applied, rep.duplicates), (1, 2));
    assert_eq!(p[1].history().len(), 1);
    p[1].verify().unwrap();
}

#[test]
fn own_operations_echoed_back_are_duplicates() {
    let mut p = peers(2);
    p[0].put("x", "1").unwrap();
    sync(&mut p, 0, 1);
    let echo = p[1].export(None); // contains A's own op
    let rep = p[0].import(&echo).unwrap();
    assert_eq!((rep.applied, rep.duplicates), (0, 1));
}

#[test]
fn repeated_sync_is_idempotent() {
    let mut p = peers(3);
    p[0].put("x", "a").unwrap();
    p[1].put("x", "b").unwrap();
    p[2].delete("x").unwrap();
    full_sync(&mut p);
    let snapshot: Vec<_> = p.iter().map(|r| r.state().materialized()).collect();
    for _ in 0..5 {
        full_sync(&mut p);
    }
    let after: Vec<_> = p.iter().map(|r| r.state().materialized()).collect();
    assert_eq!(snapshot, after);
    for r in &p {
        assert_eq!(r.history().len(), 3);
    }
    assert_all_converged(&p);
}

#[test]
fn overlapping_bundles_apply_each_operation_once() {
    let mut p = peers(2);
    p[0].put("x", "1").unwrap();
    let early = p[0].export(None);
    p[0].put("x", "2").unwrap();
    p[0].put("x", "3").unwrap();
    let full = p[0].export(None);
    let since_early = p[0].export(Some(&early.source_vv));
    assert_eq!(since_early.ops.len(), 2);

    let r1 = p[1].import(&early).unwrap();
    let r2 = p[1].import(&full).unwrap();
    let r3 = p[1].import(&since_early).unwrap();
    assert_eq!((r1.applied, r2.applied, r3.applied), (1, 2, 0));
    assert_eq!((r2.duplicates, r3.duplicates), (1, 2));
    assert_eq!(values(&p[1], "x"), vec!["3"]);
    assert_all_converged(&p);
}
