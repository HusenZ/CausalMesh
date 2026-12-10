# HANDOFF — CausalMesh

Last updated: 2026-12-10. Phase 1 complete and verified. Phase 2 has not
started and waits for approval.

## Verified state

All results below come from running `./scripts/check.sh` on macOS (arm64)
with rustc/cargo 1.100.1 and Python 3.14.4.

| Check | Command | Result |
|-------|---------|--------|
| Formatting | `cargo fmt --all -- --check` | clean |
| Lints | `cargo clippy --workspace --all-targets -- -D warnings` | clean (0 warnings) |
| Rust tests | `cargo test --workspace` | **80 passed, 0 failed** |
| Python verifier | `python3 -m unittest discover -s verification -v` | **8 passed** |

Rust tests by binary:

| Binary | Tests |
|--------|-------|
| core unit tests (`src/*`) | 13 |
| `tests/writes.rs` | 10 |
| `tests/deletes.rs` | 10 |
| `tests/duplicates.rs` | 5 |
| `tests/sync_order.rs` | 4 (one test checks all 720 delivery permutations, another checks all 81 sync schedules) |
| `tests/multi_peer.rs` | 5 (one test runs 60 seeded random scenarios of 150 steps each) |
| `tests/persistence.rs` | 11 |
| `tests/invalid.rs` | 14 |
| `causalmesh-cli/tests/cli.rs` | 8 (real binary, a new process per command) |

**Mutation check.** These bugs were injected into the engine by hand, one at
a time, and each made the suite fail. The original code was restored and the
suite went back to 0 failures:

* last-writer-wins: clearing all siblings on apply;
* never superseding siblings;
* ignoring equivocation (the hash comparison on duplicate dots);
* causal readiness ignoring `deps`.

**Cross-implementation check.** The SHA-256 hash of the canonical operation
encoding was computed first by the independent Python implementation
(`verification/reference.py`), then pinned as a golden vector in the Rust
test `op::tests::golden_hash`. Both agree. Python-built bundles import
successfully through the CLI.

## What is implemented (Phase 1)

1. Stable replica IDs: 128-bit random IDs, persisted in `replica.json`.
2. Causal metadata: each operation carries a dot plus a full causal context
   (a dotted version vector).
3. Unique operation IDs: gap-free per-replica counters, never reused after
   restart.
4. A multi-value register per key that keeps every concurrent update.
5. Put and delete, with deletes stored as explicit tombstones. Tombstones are
   never garbage-collected.
6. Conflict detection (`Conflict` state, `conflicts` command). A conflict is
   resolved by a causal write that observed all siblings. No LWW.
7. Persistent history: an append-only, fsynced JSONL log, replayed and
   validated on open, with torn-tail recovery.
8. Export and import of bundles, full or incremental (`--since <vv>`).
9. Idempotent, atomic, order-independent import, with equivocation detection.
10. CLI commands: `init`, `info`, `put`, `delete`, `get`, `inspect`,
    `conflicts`, `history`, `vv`, `export`, `import`, `sync`, `verify`.

Semantics of concurrent delete vs modification: a delete removes only what it
causally observed. A concurrent modification survives and appears as
`Conflict { values, tombstones }`. See PLAN.md §2.5.

## How to resume

```bash
./scripts/check.sh
```

On this machine `cargo` is not on the default `PATH`: Homebrew's `rustup` is
installed, but the toolchain is not linked. `check.sh` falls back to
`~/.rustup/toolchains/stable-*/bin` automatically. For manual commands:

```bash
export PATH="$HOME/.rustup/toolchains/stable-aarch64-apple-darwin/bin:$PATH"
```

Key entry points:

* `crates/causalmesh-core/src/state.rs`: `plan_import` (dedupe, equivocation
  check, causal ordering) and `apply` (causal delivery).
* `crates/causalmesh-core/src/register.rs`: MV-register semantics.
* `crates/causalmesh-core/src/reference.rs`: the brute-force model that every
  test checks against.

## Known limitations

* No file lock: running two processes on the same replica directory at the
  same time can reuse a counter. This would be detected later as
  equivocation, but it is not prevented. Planned for Phase 2.
* Startup replays the full log in O(history). There are no snapshots.
* Storage grows without bound, because there is no tombstone or history GC
  (Phase 3).
* Each operation carries an O(#replicas) version vector.
* Import ordering is a simple repeated-pass scheduler, roughly O(n·R²) in the
  worst case. This is fine at current scale.
* Imports must be causally complete with respect to local state. A partial
  bundle is rejected, not buffered. The caller retries, as the tests do.
* Operation hashes detect corruption, tampering and equivocation. They do not
  authenticate the author: there are no signatures.
* Values are UTF-8 strings only. Keys may be at most 1 KiB and values at most
  1 MiB.
* Recovering from equivocation (for example a backup restore followed by new
  writes) is manual: re-initialize the replica with a new ID.
* The `replica.json` write uses temp file plus rename, but the parent
  directory is not fsynced.

## Remaining work (not started)

* Phase 2: directory locking, snapshots, a localhost TCP anti-entropy
  protocol, crash-injection tests.
* Phase 3: membership, causal stability, safe tombstone GC, and stale-peer
  rejoin after GC.
* Phase 4: an expanded Python property and fault-injection suite, and
  benchmarks. Phase 1 includes only the verifier; there are no benchmarks yet.
* Phase 5: FastAPI service. Phase 6: React + TypeScript UI.
