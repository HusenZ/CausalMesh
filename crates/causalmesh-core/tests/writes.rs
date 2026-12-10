//! Sequential and concurrent writes, conflict detection and resolution.

mod common;
use common::*;

use causalmesh_core::{CausalOrder, KeyState};

#[test]
fn sequential_writes_on_one_replica_overwrite() {
    let mut p = peers(1);
    p[0].put("x", "1").unwrap();
    p[0].put("x", "2").unwrap();
    p[0].put("x", "3").unwrap();
    match p[0].get("x") {
        KeyState::Value(v) => {
            assert_eq!(v.value, "3");
            assert_eq!(v.dot.counter, 3);
        }
        other => panic!("expected value, got {other:?}"),
    }
    assert_eq!(p[0].register_siblings("x"), 1);
    assert_eq!(p[0].history().len(), 3, "history keeps every operation");
    p[0].verify().unwrap();
}

#[test]
fn sequential_writes_across_replicas_after_sync_do_not_conflict() {
    let mut p = peers(2);
    p[0].put("x", "from-a").unwrap();
    sync(&mut p, 0, 1);
    p[1].put("x", "from-b").unwrap(); // B has seen A's write: causally after
    sync(&mut p, 0, 1);
    for r in &p {
        assert_eq!(values(r, "x"), vec!["from-b"]);
        assert!(!r.get("x").is_conflict());
    }
    assert_all_converged(&p);
}

#[test]
fn concurrent_writes_are_all_preserved() {
    let mut p = peers(2);
    let a = p[0].put("x", "a").unwrap();
    let b = p[1].put("x", "b").unwrap();
    assert_eq!(a.deps.compare(&b.deps), CausalOrder::Equal); // both from empty state
    assert!(
        !a.depends_on(&b.id) && !b.depends_on(&a.id),
        "writes are concurrent"
    );
    sync(&mut p, 0, 1);
    for r in &p {
        assert!(r.get("x").is_conflict());
        assert_eq!(values(r, "x"), vec!["a", "b"]);
    }
    assert_eq!(p[0].conflicts().len(), 1);
    assert_all_converged(&p);
}

#[test]
fn concurrent_writes_after_shared_base_preserve_both() {
    let mut p = peers(2);
    p[0].put("x", "base").unwrap();
    sync(&mut p, 0, 1);
    p[0].put("x", "a").unwrap();
    p[1].put("x", "b").unwrap();
    sync(&mut p, 0, 1);
    for r in &p {
        assert_eq!(
            values(r, "x"),
            vec!["a", "b"],
            "base superseded, both branches kept"
        );
    }
    assert_all_converged(&p);
}

#[test]
fn three_way_concurrency() {
    let mut p = peers(3);
    p[0].put("x", "a").unwrap();
    p[1].put("x", "b").unwrap();
    p[2].put("x", "c").unwrap();
    full_sync(&mut p);
    for r in &p {
        assert_eq!(values(r, "x"), vec!["a", "b", "c"]);
    }
    assert_all_converged(&p);
}

#[test]
fn concurrent_identical_values_are_distinct_siblings() {
    // Same value, different dots: still two concurrent writes. Nothing is
    // merged by value equality, so the history stays exact.
    let mut p = peers(2);
    p[0].put("x", "same").unwrap();
    p[1].put("x", "same").unwrap();
    sync(&mut p, 0, 1);
    assert!(p[0].get("x").is_conflict());
    assert_eq!(values(&p[0], "x"), vec!["same", "same"]);
    assert_all_converged(&p);
}

#[test]
fn a_write_that_observed_all_siblings_resolves_the_conflict() {
    let mut p = peers(2);
    p[0].put("x", "a").unwrap();
    p[1].put("x", "b").unwrap();
    sync(&mut p, 0, 1);
    assert!(p[0].get("x").is_conflict());
    p[0].put("x", "resolved").unwrap();
    assert_eq!(values(&p[0], "x"), vec!["resolved"]);
    sync(&mut p, 0, 1);
    for r in &p {
        assert_eq!(values(r, "x"), vec!["resolved"]);
        assert!(r.conflicts().is_empty());
    }
    assert_all_converged(&p);
}

#[test]
fn partial_observation_supersedes_only_what_was_seen() {
    // A sees B's write but not C's. A's write replaces B's only.
    let mut p = peers(3);
    p[1].put("x", "b").unwrap();
    p[2].put("x", "c").unwrap();
    sync(&mut p, 0, 1);
    p[0].put("x", "a-over-b").unwrap();
    full_sync(&mut p);
    for r in &p {
        assert_eq!(values(r, "x"), vec!["a-over-b", "c"]);
    }
    assert_all_converged(&p);
}

#[test]
fn independent_keys_do_not_interfere() {
    let mut p = peers(2);
    p[0].put("x", "1").unwrap();
    p[1].put("y", "2").unwrap();
    sync(&mut p, 0, 1);
    for r in &p {
        assert_eq!(values(r, "x"), vec!["1"]);
        assert_eq!(values(r, "y"), vec!["2"]);
        assert!(r.conflicts().is_empty());
    }
    assert_all_converged(&p);
}

#[test]
fn operation_ids_are_unique_and_gap_free_per_replica() {
    let mut p = peers(2);
    for i in 0..5 {
        p[0].put(&format!("k{i}"), "v").unwrap();
        p[1].delete(&format!("k{i}")).unwrap();
    }
    full_sync(&mut p);
    let mut dots: Vec<_> = p[0].history().iter().map(|o| o.id).collect();
    let n = dots.len();
    dots.sort();
    dots.dedup();
    assert_eq!(dots.len(), n, "dots are unique");
    for r in [rid(1), rid(2)] {
        let counters: Vec<u64> = dots
            .iter()
            .filter(|d| d.replica == r)
            .map(|d| d.counter)
            .collect();
        assert_eq!(counters, (1..=5).collect::<Vec<_>>());
    }
}

trait SiblingCount {
    fn register_siblings(&self, key: &str) -> usize;
}

impl SiblingCount for Mem {
    fn register_siblings(&self, key: &str) -> usize {
        self.state().register(key).map_or(0, |r| r.siblings().len())
    }
}
