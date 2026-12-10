//! Convergence under different synchronization and delivery orders.
//! Exhaustive and deterministic: every permutation is enumerated.

mod common;
use common::*;

use causalmesh_core::{Bundle, Error, Operation, Replica};

/// Builds a causally interesting history over 3 replicas and returns the
/// union of all operations (in some causal order).
fn interesting_history() -> Vec<Operation> {
    let mut p = peers(3);
    p[0].put("x", "a1").unwrap();
    p[1].put("x", "b1").unwrap();
    sync(&mut p, 0, 1);
    p[0].delete("x").unwrap(); // observes a1, b1
    p[2].put("x", "c1").unwrap(); // concurrent with everything above
    p[1].put("y", "b2").unwrap();
    sync(&mut p, 1, 2);
    p[2].put("y", "c2").unwrap(); // observes b2
    full_sync(&mut p);
    assert_all_converged(&p);
    p[0].history().to_vec()
}

/// Delivers single-operation bundles in `order`. A bundle that is not yet
/// deliverable is rejected (atomically) and retried later, like a buffer.
fn deliver(ops: &[Operation], order: &[usize]) -> Mem {
    let mut r = Replica::in_memory(rid(99));
    let mut pending: Vec<usize> = order.to_vec();
    while !pending.is_empty() {
        let before = pending.len();
        let mut still = Vec::new();
        for &i in &pending {
            let vv_before = r.version_vector().clone();
            match r.import_ops(vec![ops[i].clone()]) {
                Ok(rep) => assert_eq!(rep.applied, 1),
                Err(Error::MissingDependencies(_)) => {
                    assert_eq!(
                        r.version_vector(),
                        &vv_before,
                        "rejected import changed state"
                    );
                    still.push(i);
                }
                Err(e) => panic!("unexpected error {e}"),
            }
        }
        pending = still;
        assert!(
            pending.len() < before,
            "no progress: history not causally closed"
        );
    }
    r
}

#[test]
fn every_delivery_order_of_individual_operations_converges() {
    let ops = interesting_history();
    assert_eq!(ops.len(), 6);
    let expected = reference_of(&ops);
    let perms = permutations(ops.len());
    assert_eq!(perms.len(), 720);
    for order in perms {
        let r = deliver(&ops, &order);
        r.verify().unwrap();
        assert_eq!(r.state().materialized(), expected, "order {order:?}");
    }
    // Sanity-check the expected semantics themselves.
    let r = deliver(&ops, &[0, 1, 2, 3, 4, 5]);
    assert_eq!(values(&r, "x"), vec!["c1"]);
    assert!(r.get("x").has_concurrent_delete());
    assert_eq!(values(&r, "y"), vec!["c2"]);
}

#[test]
fn every_bundle_import_order_converges() {
    let mut p = peers(3);
    p[0].put("k", "a").unwrap();
    let b1 = p[0].export(None);
    p[1].put("k", "b").unwrap();
    sync(&mut p, 0, 1);
    p[1].delete("k").unwrap();
    let b2 = p[1].export(None);
    p[2].put("k", "c").unwrap();
    p[2].put("j", "c").unwrap();
    let b3 = p[2].export(None);
    sync(&mut p, 1, 2);
    p[2].put("j", "c2").unwrap();
    let b4 = p[2].export(Some(&b3.source_vv)); // incremental, depends on b2+b3
    let bundles: Vec<Bundle> = vec![b1, b2, b3, b4];

    let mut all_ops: Vec<Operation> = Vec::new();
    for b in &bundles {
        all_ops.extend(b.ops.iter().cloned());
    }
    all_ops.sort_by_key(|o| o.id);
    all_ops.dedup_by_key(|o| o.id);
    let expected = reference_of(&all_ops);

    for order in permutations(bundles.len()) {
        let mut r = Replica::in_memory(rid(50));
        let mut pending = order.clone();
        while !pending.is_empty() {
            let n = pending.len();
            pending.retain(|&i| match r.import(&bundles[i]) {
                Ok(_) => false,
                Err(Error::MissingDependencies(_)) => true,
                Err(e) => panic!("{e}"),
            });
            assert!(pending.len() < n, "stuck on order {order:?}");
        }
        r.verify().unwrap();
        assert_eq!(r.state().materialized(), expected, "order {order:?}");
    }
}

#[test]
fn every_pairwise_sync_schedule_converges_to_the_same_state() {
    let pairs = [(0, 1), (0, 2), (1, 2)];
    let mut canonical = None;
    // All 3^4 = 81 schedules of four pairwise syncs, interleaved with writes.
    for s in 0..81usize {
        let schedule: Vec<(usize, usize)> =
            (0..4).map(|k| pairs[(s / 3usize.pow(k)) % 3]).collect();
        let mut p = peers(3);
        p[0].put("x", "a").unwrap();
        p[1].put("x", "b").unwrap();
        p[2].delete("x").unwrap();
        for (step, &(i, j)) in schedule.iter().enumerate() {
            sync(&mut p, i, j);
            // Writes that depend on whatever was learned so far.
            if step == 1 {
                p[i].put("y", format!("after-step1-by-{i}")).unwrap();
            }
            for r in &p {
                r.verify().unwrap();
            }
        }
        full_sync(&mut p);
        assert_all_converged(&p);
        let union = p[0].history().to_vec();
        assert_eq!(p[0].state().materialized(), reference_of(&union));
        // "x" is the same in every schedule: three concurrent siblings.
        assert_eq!(values(&p[0], "x"), vec!["a", "b"]);
        assert!(p[0].get("x").has_concurrent_delete());
        let x_state = p[0].get("x");
        match &canonical {
            None => canonical = Some(x_state),
            Some(c) => assert_eq!(c, &x_state, "schedule {schedule:?}"),
        }
    }
}

#[test]
fn bundle_ops_in_reverse_order_are_reordered_causally() {
    let mut p = peers(2);
    for i in 0..20 {
        p[0].put("x", format!("v{i}")).unwrap();
        p[0].put(&format!("k{i}"), "v").unwrap();
    }
    let mut b = p[0].export(None);
    b.ops.reverse();
    let rep = p[1].import(&b).unwrap();
    assert_eq!(rep.applied, 40);
    assert_all_converged(&p);
}
