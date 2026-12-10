//! End-to-end tests of the real `causalmesh` binary. Every command runs in a
//! fresh process, so these also exercise persistence and restart.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

fn bin() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_causalmesh"));
    c.env_remove("CAUSALMESH_DIR");
    c
}

fn run(dir: &Path, args: &[&str]) -> Output {
    bin()
        .arg("--dir")
        .arg(dir)
        .args(args)
        .output()
        .expect("spawn")
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = run(dir, args);
    assert!(
        out.status.success(),
        "`{args:?}` failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn fails(dir: &Path, args: &[&str]) -> String {
    let out = run(dir, args);
    assert!(!out.status.success(), "`{args:?}` unexpectedly succeeded");
    String::from_utf8(out.stderr).unwrap()
}

fn json(dir: &Path, args: &[&str]) -> Value {
    serde_json::from_str(&ok(dir, args)).expect("valid JSON")
}

fn setup(names: &[&str]) -> (tempfile::TempDir, Vec<PathBuf>) {
    let tmp = tempfile::tempdir().unwrap();
    let dirs: Vec<PathBuf> = names.iter().map(|n| tmp.path().join(n)).collect();
    for (d, n) in dirs.iter().zip(names) {
        ok(d, &["init", "--name", n]);
    }
    (tmp, dirs)
}

#[test]
fn init_put_get_delete_roundtrip() {
    let (_t, d) = setup(&["a"]);
    let a = &d[0];
    ok(a, &["put", "greeting", "hello"]);
    assert_eq!(ok(a, &["get", "greeting"]).trim(), "hello");
    let s = json(a, &["get", "greeting", "--json"]);
    assert_eq!(s["status"], "value");
    assert_eq!(s["value"], "hello");
    assert_eq!(s["dot"]["counter"], 1);

    ok(a, &["delete", "greeting"]);
    let s = json(a, &["get", "greeting", "--json"]);
    assert_eq!(s["status"], "deleted");
    assert_eq!(s["tombstones"].as_array().unwrap().len(), 1);
    assert_eq!(json(a, &["get", "nothing", "--json"])["status"], "absent");
    assert!(ok(a, &["verify"]).starts_with("ok:"));

    let info = json(a, &["info", "--json"]);
    assert_eq!(info["name"], "a");
    assert_eq!(info["operations"], 2);
}

#[test]
fn concurrent_writes_and_delete_are_visible_after_sync() {
    let (_t, d) = setup(&["a", "b"]);
    let (a, b) = (&d[0], &d[1]);
    ok(a, &["put", "color", "red"]);
    ok(a, &["sync", "--peer", b.to_str().unwrap()]);
    ok(a, &["put", "color", "blue"]);
    ok(b, &["put", "color", "green"]);
    ok(b, &["delete", "color"]); // supersedes green and red, not blue
    ok(b, &["sync", "--peer", a.to_str().unwrap()]);

    let ia = json(a, &["inspect", "--json"]);
    let ib = json(b, &["inspect", "--json"]);
    assert_eq!(ia["keys"], ib["keys"], "peers converge");
    assert_eq!(ia["version_vector"], ib["version_vector"]);
    let color = &ia["keys"]["color"];
    assert_eq!(color["status"], "conflict");
    assert_eq!(color["values"].as_array().unwrap().len(), 1);
    assert_eq!(color["values"][0]["value"], "blue");
    assert_eq!(color["tombstones"].as_array().unwrap().len(), 1);

    let human = ok(a, &["get", "color"]);
    assert!(
        human.contains("CONFLICT") && human.contains("concurrent delete"),
        "{human}"
    );
    let conflicts = json(a, &["conflicts", "--json"]);
    assert!(conflicts.get("color").is_some());

    // Resolve by writing after observing both siblings.
    ok(a, &["put", "color", "purple"]);
    ok(a, &["sync", "--peer", b.to_str().unwrap()]);
    assert_eq!(ok(b, &["get", "color"]).trim(), "purple");
    assert_eq!(ok(b, &["conflicts"]).trim(), "no conflicts");
}

#[test]
fn export_import_files_are_idempotent() {
    let (t, d) = setup(&["a", "b"]);
    let (a, b) = (&d[0], &d[1]);
    ok(a, &["put", "x", "1"]);
    ok(a, &["put", "y", "2"]);
    let bundle = t.path().join("a.bundle.json");
    ok(a, &["export", "--out", bundle.to_str().unwrap()]);
    let first = ok(b, &["import", bundle.to_str().unwrap()]);
    assert!(first.contains("2 applied, 0 duplicate"), "{first}");
    let second = ok(b, &["import", bundle.to_str().unwrap()]);
    assert!(second.contains("0 applied, 2 duplicate"), "{second}");
    assert_eq!(
        json(a, &["inspect", "--json"])["keys"],
        json(b, &["inspect", "--json"])["keys"]
    );
}

#[test]
fn incremental_export_with_since() {
    let (t, d) = setup(&["a", "b"]);
    let (a, b) = (&d[0], &d[1]);
    ok(a, &["put", "x", "1"]);
    ok(a, &["sync", "--peer", b.to_str().unwrap()]);
    ok(a, &["put", "x", "2"]);
    ok(a, &["put", "z", "3"]);
    let vv_file = t.path().join("b.vv.json");
    fs::write(&vv_file, ok(b, &["vv"])).unwrap();
    let out = ok(a, &["export", "--since", vv_file.to_str().unwrap()]);
    let bundle: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        bundle["ops"].as_array().unwrap().len(),
        2,
        "only missing ops exported"
    );
    let path = t.path().join("inc.json");
    fs::write(&path, out).unwrap();
    ok(b, &["import", path.to_str().unwrap()]);
    assert_eq!(ok(b, &["get", "x"]).trim(), "2");
}

#[test]
fn tampered_bundle_is_rejected_without_changes() {
    let (t, d) = setup(&["a", "b"]);
    let (a, b) = (&d[0], &d[1]);
    ok(a, &["put", "x", "honest"]);
    ok(b, &["put", "y", "mine"]);
    let path = t.path().join("bundle.json");
    ok(a, &["export", "--out", path.to_str().unwrap()]);
    let text = fs::read_to_string(&path)
        .unwrap()
        .replace("honest", "forged");
    fs::write(&path, text).unwrap();
    let before = ok(b, &["inspect", "--json"]);
    let err = fails(b, &["import", path.to_str().unwrap()]);
    assert!(err.contains("hash mismatch"), "{err}");
    assert_eq!(ok(b, &["inspect", "--json"]), before);
}

#[test]
fn history_lists_operations_in_causal_order() {
    let (_t, d) = setup(&["a"]);
    let a = &d[0];
    ok(a, &["put", "k", "1"]);
    ok(a, &["put", "other", "x"]);
    ok(a, &["delete", "k"]);
    let h = json(a, &["history", "--json"]);
    let ops = h.as_array().unwrap();
    assert_eq!(ops.len(), 3);
    assert_eq!(ops[2]["kind"]["type"], "delete");
    let only_k = json(a, &["history", "--key", "k", "--json"]);
    assert_eq!(only_k.as_array().unwrap().len(), 2);
}

#[test]
fn usage_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a");
    let out = bin().args(["get", "x"]).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no replica directory"));
    let err = fails(&a, &["get", "x"]);
    assert!(
        err.contains("not an initialized replica directory"),
        "{err}"
    );
    ok(&a, &["init"]);
    let err = fails(&a, &["init"]);
    assert!(err.contains("already initialized"), "{err}");
    let err = fails(&a, &["sync", "--peer", a.to_str().unwrap()]);
    assert!(err.contains("same replica"), "{err}");
}

#[test]
fn env_var_selects_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a");
    let st = bin()
        .env("CAUSALMESH_DIR", &a)
        .arg("init")
        .status()
        .unwrap();
    assert!(st.success());
    let st = bin()
        .env("CAUSALMESH_DIR", &a)
        .args(["put", "k", "v"])
        .status()
        .unwrap();
    assert!(st.success());
    assert_eq!(ok(&a, &["get", "k"]).trim(), "v");
}
