//! Persistent history, restart recovery and on-disk corruption handling.

mod common;
use common::*;

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use causalmesh_core::replica::LOG_FILE;
use causalmesh_core::{Error, Replica};

fn log_path(dir: &Path) -> std::path::PathBuf {
    dir.join(LOG_FILE)
}

#[test]
fn state_survives_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("a");
    let (id, vv, materialized, history) = {
        let mut r = Replica::init(&dir, Some("alice".into())).unwrap();
        r.put("x", "1").unwrap();
        r.put("y", "2").unwrap();
        r.delete("x").unwrap();
        (
            r.id(),
            r.version_vector().clone(),
            r.state().materialized(),
            r.history().to_vec(),
        )
    };
    let r = Replica::open(&dir).unwrap();
    assert_eq!(r.id(), id, "replica identity is stable");
    assert_eq!(r.name(), Some("alice"));
    assert_eq!(r.version_vector(), &vv);
    assert_eq!(r.state().materialized(), materialized);
    assert_eq!(r.history(), history.as_slice());
    assert!(r.recovery().is_clean());
    r.verify().unwrap();
}

#[test]
fn counters_continue_after_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("a");
    {
        let mut r = Replica::init(&dir, None).unwrap();
        r.put("x", "1").unwrap();
        r.put("x", "2").unwrap();
    }
    let mut r = Replica::open(&dir).unwrap();
    let op = r.put("x", "3").unwrap();
    assert_eq!(op.id.counter, 3, "no dot reuse after restart");
    let r = Replica::open(&dir).unwrap();
    assert_eq!(values(&r, "x"), vec!["3"]);
}

#[test]
fn imported_operations_are_persisted() {
    let tmp = tempfile::tempdir().unwrap();
    let a_dir = tmp.path().join("a");
    let b_dir = tmp.path().join("b");
    {
        let mut a = Replica::init(&a_dir, None).unwrap();
        let mut b = Replica::init(&b_dir, None).unwrap();
        a.put("x", "a").unwrap();
        b.put("x", "b").unwrap();
        a.sync_with(&mut b).unwrap();
    }
    let a = Replica::open(&a_dir).unwrap();
    let b = Replica::open(&b_dir).unwrap();
    assert_converged(&[&a, &b]);
    assert_eq!(values(&a, "x"), vec!["a", "b"]);
}

#[test]
fn offline_peers_with_restarts_between_every_step() {
    let tmp = tempfile::tempdir().unwrap();
    let dirs: Vec<_> = (0..3).map(|i| tmp.path().join(format!("p{i}"))).collect();
    for d in &dirs {
        Replica::init(d, None).unwrap();
    }
    let step = |i: usize, f: &dyn Fn(&mut Replica)| {
        let mut r = Replica::open(&dirs[i]).unwrap();
        f(&mut r);
    };
    let sync_dirs = |i: usize, j: usize| {
        let mut a = Replica::open(&dirs[i]).unwrap();
        let mut b = Replica::open(&dirs[j]).unwrap();
        a.sync_with(&mut b).unwrap();
    };
    step(0, &|r| {
        r.put("k", "a").unwrap();
    });
    sync_dirs(0, 1);
    step(1, &|r| {
        r.delete("k").unwrap();
    });
    step(2, &|r| {
        r.put("k", "c").unwrap();
    });
    sync_dirs(1, 2);
    sync_dirs(2, 0);
    sync_dirs(0, 1);
    let rs: Vec<Replica> = dirs.iter().map(|d| Replica::open(d).unwrap()).collect();
    let refs: Vec<&Replica> = rs.iter().collect();
    assert_converged(&refs);
    assert_eq!(values(&rs[0], "k"), vec!["c"]);
    assert!(rs[0].get("k").has_concurrent_delete());
}

#[test]
fn torn_trailing_write_is_truncated_and_recovered() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("a");
    let expected = {
        let mut r = Replica::init(&dir, None).unwrap();
        r.put("x", "1").unwrap();
        r.put("y", "2").unwrap();
        r.state().materialized()
    };
    let clean_len = fs::metadata(log_path(&dir)).unwrap().len();
    // Simulate a crash in the middle of appending a record.
    let mut f = OpenOptions::new()
        .append(true)
        .open(log_path(&dir))
        .unwrap();
    f.write_all(br#"{"id":{"replica":"0000"#).unwrap();
    drop(f);

    let mut r = Replica::open(&dir).unwrap();
    assert_eq!(r.recovery().truncated_bytes, 22);
    assert_eq!(r.state().materialized(), expected);
    assert_eq!(fs::metadata(log_path(&dir)).unwrap().len(), clean_len);
    r.put("z", "3").unwrap();
    drop(r);

    let r = Replica::open(&dir).unwrap();
    assert!(r.recovery().is_clean());
    assert_eq!(r.history().len(), 3);
    r.verify().unwrap();
}

#[test]
fn missing_final_newline_is_repaired() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("a");
    {
        let mut r = Replica::init(&dir, None).unwrap();
        r.put("x", "1").unwrap();
    }
    let mut bytes = fs::read(log_path(&dir)).unwrap();
    assert_eq!(bytes.pop(), Some(b'\n'));
    fs::write(log_path(&dir), &bytes).unwrap();

    let mut r = Replica::open(&dir).unwrap();
    assert!(r.recovery().repaired_newline);
    assert_eq!(r.history().len(), 1);
    r.put("x", "2").unwrap();
    drop(r);
    let r = Replica::open(&dir).unwrap();
    assert!(r.recovery().is_clean());
    assert_eq!(values(&r, "x"), vec!["2"]);
}

#[test]
fn corrupt_record_in_the_middle_is_a_hard_error() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("a");
    {
        let mut r = Replica::init(&dir, None).unwrap();
        r.put("x", "1").unwrap();
        r.put("x", "2").unwrap();
    }
    let text = fs::read_to_string(log_path(&dir)).unwrap();
    let mut lines: Vec<&str> = text.lines().collect();
    lines[0] = "{not json";
    fs::write(log_path(&dir), lines.join("\n") + "\n").unwrap();
    match Replica::open(&dir) {
        Err(Error::CorruptLog { line: 1, .. }) => {}
        other => panic!("expected CorruptLog at line 1, got {other:?}"),
    }
}

#[test]
fn tampered_record_is_detected_by_hash() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("a");
    {
        let mut r = Replica::init(&dir, None).unwrap();
        r.put("x", "honest").unwrap();
    }
    let text = fs::read_to_string(log_path(&dir)).unwrap();
    fs::write(log_path(&dir), text.replace("honest", "forged")).unwrap();
    match Replica::open(&dir) {
        Err(Error::CorruptLog { line: 1, reason }) => assert!(reason.contains("hash"), "{reason}"),
        other => panic!("expected CorruptLog, got {other:?}"),
    }
}

#[test]
fn causally_misordered_log_is_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("a");
    {
        let mut r = Replica::init(&dir, None).unwrap();
        r.put("x", "1").unwrap();
        r.put("x", "2").unwrap();
    }
    let text = fs::read_to_string(log_path(&dir)).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    fs::write(log_path(&dir), format!("{}\n{}\n", lines[1], lines[0])).unwrap();
    assert!(matches!(
        Replica::open(&dir),
        Err(Error::CorruptLog { line: 1, .. })
    ));
}

#[test]
fn init_and_open_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("a");
    assert!(matches!(Replica::open(&dir), Err(Error::NotInitialized(_))));
    let a = Replica::init(&dir, None).unwrap();
    assert!(matches!(
        Replica::init(&dir, None),
        Err(Error::AlreadyInitialized(_))
    ));
    let b = Replica::init(tmp.path().join("b"), None).unwrap();
    assert_ne!(a.id(), b.id(), "fresh replicas get distinct random ids");
    fs::write(dir.join("replica.json"), "{\"format\":\"other\"}").unwrap();
    assert!(matches!(
        Replica::open(&dir),
        Err(Error::InvalidMetadata(_))
    ));
}

#[test]
fn rejected_import_leaves_the_log_file_untouched() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("a");
    let mut r = Replica::init(&dir, None).unwrap();
    r.put("x", "1").unwrap();
    let before = fs::read(log_path(&dir)).unwrap();
    let valid = op(7, 1, &[], "y", put_kind("ok"));
    let orphan = op(8, 2, &[(8, 1)], "y", put_kind("missing parent"));
    assert!(matches!(
        r.import_ops(vec![valid, orphan]),
        Err(Error::MissingDependencies(_))
    ));
    assert_eq!(fs::read(log_path(&dir)).unwrap(), before);
    drop(r);
    let r = Replica::open(&dir).unwrap();
    assert_eq!(r.history().len(), 1);
}
