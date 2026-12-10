//! Deletes, tombstones, concurrent delete vs modification, and resurrection.

mod common;
use common::*;

use causalmesh_core::{KeyState, OpKind, Replica};

#[test]
fn delete_records_an_explicit_tombstone() {
    let mut p = peers(1);
    p[0].put("x", "v").unwrap();
    let d = p[0].delete("x").unwrap();
    assert!(d.kind.is_delete());
    match p[0].get("x") {
        KeyState::Deleted { tombstones } => assert_eq!(tombstones, vec![d.id]),
        other => panic!("expected deleted, got {other:?}"),
    }
    assert!(p[0].get("x").values().is_empty());
    assert_eq!(p[0].history().len(), 2, "tombstone kept in history");
}

#[test]
fn put_after_observed_delete_revives_key_normally() {
    let mut p = peers(2);
    p[0].put("x", "v1").unwrap();
    p[0].delete("x").unwrap();
    sync(&mut p, 0, 1);
    p[1].put("x", "v2").unwrap(); // causally after the delete
    sync(&mut p, 0, 1);
    for r in &p {
        assert_eq!(values(r, "x"), vec!["v2"]);
        assert!(!r.get("x").is_conflict());
    }
    assert_all_converged(&p);
}

#[test]
fn concurrent_delete_and_modify_keeps_the_modification_and_reports_the_delete() {
    let mut p = peers(2);
    p[0].put("x", "base").unwrap();
    sync(&mut p, 0, 1);
    p[0].put("x", "edited").unwrap(); // A modifies
    let del = p[1].delete("x").unwrap(); // B concurrently deletes
    sync(&mut p, 0, 1);
    for r in &p {
        let s = r.get("x");
        assert!(s.is_conflict(), "{s:?}");
        assert!(s.has_concurrent_delete());
        assert_eq!(
            values(r, "x"),
            vec!["edited"],
            "concurrent update must not be lost"
        );
        match s {
            KeyState::Conflict { tombstones, .. } => assert_eq!(tombstones, vec![del.id]),
            _ => unreachable!(),
        }
    }
    assert_all_converged(&p);
}

#[test]
fn delete_resolves_conflict_with_concurrent_delete() {
    let mut p = peers(2);
    p[0].put("x", "edited").unwrap();
    p[1].delete("x").unwrap();
    sync(&mut p, 0, 1);
    p[0].delete("x").unwrap(); // observes both siblings
    sync(&mut p, 0, 1);
    for r in &p {
        assert!(r.get("x").is_deleted());
        assert_eq!(tombstone_count(&r.get("x")), 1);
    }
    assert_all_converged(&p);
}

#[test]
fn concurrent_deletes_are_a_plain_delete_not_a_conflict() {
    let mut p = peers(2);
    p[0].put("x", "v").unwrap();
    sync(&mut p, 0, 1);
    p[0].delete("x").unwrap();
    p[1].delete("x").unwrap();
    sync(&mut p, 0, 1);
    for r in &p {
        let s = r.get("x");
        assert!(s.is_deleted(), "{s:?}");
        assert_eq!(tombstone_count(&s), 2, "both tombstones retained");
        assert!(r.conflicts().is_empty());
    }
    assert_all_converged(&p);
}

#[test]
fn delete_wins_regardless_of_delivery_order_when_it_observed_the_put() {
    // Hand-built: put (1,1) then delete (1,2) that observed it. Deliver the
    // delete *first* in the bundle. The engine must order causally.
    let put = op(1, 1, &[], "x", put_kind("v"));
    let del = op(1, 2, &[(1, 1)], "x", OpKind::Delete);
    let mut r = Replica::in_memory(rid(9));
    let report = r.import_ops(vec![del.clone(), put.clone()]).unwrap();
    assert_eq!(report.applied, 2);
    assert!(r.get("x").is_deleted());
    assert_eq!(r.history()[0].id, put.id, "stored in causal order");
    r.verify().unwrap();
}

#[test]
fn stale_peer_resending_old_history_cannot_resurrect() {
    let mut p = peers(3);
    p[0].put("x", "secret").unwrap();
    full_sync(&mut p); // everyone has "secret"
    p[1].delete("x").unwrap();
    sync(&mut p, 0, 1); // A and B know about the delete; C is stale

    // C reconnects and pushes its full (stale) history to A, many times.
    let stale = p[2].export(None);
    for _ in 0..3 {
        let rep = p[0].import(&stale).unwrap();
        assert_eq!(rep.applied, 0);
        assert!(p[0].get("x").is_deleted(), "stale data must not resurrect");
    }
    sync(&mut p, 2, 0);
    for r in &p {
        assert!(r.get("x").is_deleted());
        assert!(r.get("x").values().is_empty());
    }
    assert_all_converged(&p);
}

#[test]
fn stale_peer_with_new_concurrent_write_is_surfaced_not_lost() {
    let mut p = peers(3);
    p[0].put("x", "v1").unwrap();
    full_sync(&mut p);
    p[1].delete("x").unwrap();
    sync(&mut p, 0, 1);
    // C never saw the delete and edits offline: a genuine concurrent update.
    p[2].put("x", "offline-edit").unwrap();
    full_sync(&mut p);
    for r in &p {
        let s = r.get("x");
        assert!(s.has_concurrent_delete(), "{s:?}");
        assert_eq!(
            values(r, "x"),
            vec!["offline-edit"],
            "v1 stays deleted; edit kept"
        );
    }
    assert_all_converged(&p);
}

#[test]
fn delete_of_unknown_key_is_a_blind_tombstone() {
    let mut p = peers(2);
    p[0].delete("ghost").unwrap();
    p[1].put("ghost", "boo").unwrap();
    sync(&mut p, 0, 1);
    for r in &p {
        assert!(r.get("ghost").has_concurrent_delete());
        assert_eq!(values(r, "ghost"), vec!["boo"]);
    }
    assert_all_converged(&p);
}

#[test]
fn tombstones_are_never_garbage_collected_in_phase_one() {
    let mut p = peers(2);
    for i in 0..10 {
        p[0].put("x", format!("v{i}")).unwrap();
        p[0].delete("x").unwrap();
    }
    sync(&mut p, 0, 1);
    assert_eq!(p[1].history().len(), 20);
    assert_eq!(
        p[1].history().iter().filter(|o| o.kind.is_delete()).count(),
        10
    );
    assert!(p[1].get("x").is_deleted());
}
