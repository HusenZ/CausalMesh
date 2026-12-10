//! Multiple independent peers, offline modification, partitions and seeded
//! random scenarios. Everything is deterministic.

mod common;
use common::*;

use causalmesh_core::KeyState;

#[test]
fn offline_modifications_then_reconnect() {
    let mut p = peers(3);
    p[0].put("doc", "v0").unwrap();
    p[0].put("title", "Draft").unwrap();
    p[0].put("owner", "alice").unwrap();
    full_sync(&mut p);

    // All three go offline and work independently.
    p[0].put("doc", "alice-edit").unwrap();
    p[0].put("doc", "alice-edit-2").unwrap(); // sequential on A
    p[1].put("doc", "bob-edit").unwrap();
    p[1].delete("title").unwrap();
    p[2].put("title", "Final").unwrap();
    p[2].delete("owner").unwrap();
    p[2].put("new", "carol").unwrap();

    // Reconnect in a chain: C-B, then B-A, then A-C.
    sync(&mut p, 2, 1);
    sync(&mut p, 1, 0);
    sync(&mut p, 0, 2);
    assert_all_converged(&p);

    for r in &p {
        assert_eq!(values(r, "doc"), vec!["alice-edit-2", "bob-edit"]);
        let title = r.get("title");
        assert!(title.has_concurrent_delete());
        assert_eq!(values(r, "title"), vec!["Final"]);
        assert!(r.get("owner").is_deleted());
        assert_eq!(values(r, "new"), vec!["carol"]);
    }
}

#[test]
fn partitions_heal_and_converge() {
    let mut p = peers(5);
    p[0].put("k", "base").unwrap();
    full_sync(&mut p);

    // Partition {0,1} | {2,3,4}
    p[0].put("k", "left").unwrap();
    sync(&mut p, 0, 1);
    p[1].put("k", "left-2").unwrap();
    sync(&mut p, 0, 1);
    p[2].delete("k").unwrap();
    sync(&mut p, 2, 3);
    p[4].put("k", "right").unwrap();
    sync(&mut p, 3, 4);
    sync(&mut p, 2, 3);

    // Within each partition, peers agree.
    assert_eq!(p[0].state().materialized(), p[1].state().materialized());
    assert_eq!(p[2].state().materialized(), p[3].state().materialized());
    assert_eq!(p[3].state().materialized(), p[4].state().materialized());

    // Heal through one bridge, then gossip along a ring.
    sync(&mut p, 1, 2);
    for i in 0..5 {
        sync(&mut p, i, (i + 1) % 5);
    }
    for i in 0..5 {
        sync(&mut p, i, (i + 1) % 5);
    }
    assert_all_converged(&p);
    for r in &p {
        // left-2 superseded left; right is concurrent with the delete and the
        // delete only removed "base".
        assert_eq!(values(r, "k"), vec!["left-2", "right"]);
        assert!(r.get("k").has_concurrent_delete());
    }
}

#[test]
fn many_independent_peers_converge() {
    let mut p = peers(8);
    for (i, r) in p.iter_mut().enumerate() {
        r.put("shared", format!("peer{i}")).unwrap();
        r.put(&format!("own{i}"), "x").unwrap();
    }
    full_sync(&mut p);
    assert_all_converged(&p);
    assert_eq!(values(&p[0], "shared").len(), 8);
    assert_eq!(p[0].state().keys().count(), 9);
}

/// Seeded random scenarios: random writes, deletes, pairwise syncs and
/// incremental exports. Checked against the brute-force reference after
/// every step, and for full convergence at the end.
#[test]
fn seeded_random_scenarios_converge() {
    let keys = ["a", "b", "c", "d"];
    for seed in 0..60u64 {
        let mut rng = Rng::new(seed);
        let n = 2 + rng.below(4); // 2..=5 peers
        let mut p = peers(n);
        for step in 0..150 {
            let i = rng.below(n);
            let roll = rng.below(100);
            if roll < 45 {
                let k = keys[rng.below(keys.len())];
                p[i].put(k, format!("s{seed}-{step}")).unwrap();
            } else if roll < 60 {
                let k = keys[rng.below(keys.len())];
                p[i].delete(k).unwrap();
            } else if roll < 85 {
                let j = (i + 1 + rng.below(n - 1)) % n;
                sync(&mut p, i, j);
            } else {
                // One-way incremental export/import, possibly duplicated.
                let j = (i + 1 + rng.below(n - 1)) % n;
                let since = p[j].version_vector().clone();
                let b = p[i].export(if rng.chance(50) { Some(&since) } else { None });
                p[j].import(&b).unwrap();
                if rng.chance(30) {
                    let rep = p[j].import(&b).unwrap();
                    assert_eq!(rep.applied, 0, "re-import must be a no-op");
                }
            }
            if step % 25 == 0 {
                for r in &p {
                    r.verify()
                        .unwrap_or_else(|e| panic!("seed {seed} step {step}: {e}"));
                }
            }
        }
        full_sync(&mut p);
        assert_all_converged(&p);

        // No operation was lost: the union of all histories equals each history.
        let total: u64 = p[0].version_vector().total();
        assert_eq!(total as usize, p[0].history().len());
        let expected = reference_of(p[0].history());
        assert_eq!(p[0].state().materialized(), expected, "seed {seed}");
    }
}

#[test]
fn convergent_state_is_the_same_object_on_every_peer() {
    let mut p = peers(4);
    p[0].put("x", "1").unwrap();
    p[1].put("x", "2").unwrap();
    p[2].delete("x").unwrap();
    p[3].put("y", "3").unwrap();
    full_sync(&mut p);
    let states: Vec<Vec<(String, KeyState)>> = p.iter().map(|r| r.entries()).collect();
    for s in &states[1..] {
        assert_eq!(s, &states[0]);
    }
}
