# CausalMesh — Project Plan

CausalMesh is a peer-to-peer replicated key-value engine. Independent peers
modify data while disconnected and later synchronize without losing concurrent
updates and without resurrecting deleted records. The central problem is the
safe management of causal history when peers reconnect with stale data.

This document is the engineering plan. `README.md` is the user-facing
overview; `HANDOFF.md` records the verified state of the work.

---

## 1. Architecture

```
┌──────────────────────────────────────────────────────────────────────┐
│  Future: React + TypeScript UI  (Phase 6)                            │
├──────────────────────────────────────────────────────────────────────┤
│  Future: FastAPI service        (Phase 5)                            │
├──────────────────────────────────────────────────────────────────────┤
│  causalmesh-cli   (Rust binary: init/put/delete/get/inspect/sync…)   │
├──────────────────────────────────────────────────────────────────────┤
│  causalmesh-core  (Rust library — the replication engine)            │
│   ids ─ version vectors ─ operations ─ MV registers ─ causal state   │
│   bundles (export/import) ─ op-log storage trait ─ replica facade     │
├──────────────────────────────────────────────────────────────────────┤
│  Storage: append-only JSON-lines operation log per replica directory │
└──────────────────────────────────────────────────────────────────────┘
          ▲
          │ reads CLI JSON output and exported histories
┌─────────┴────────────────────────────────────────────────────────────┐
│  verification/ (Python, stdlib only): independent reference model,   │
│  hash re-implementation, seeded multi-peer scenario driver           │
└──────────────────────────────────────────────────────────────────────┘
```

Rules:

* `causalmesh-core` has no dependency on the CLI, HTTP, or UI. Its only
  dependencies are `serde`/`serde_json` (encoding), `sha2` (operation
  hashes), `thiserror` (errors) and `getrandom` (replica identities). No
  CRDT or replication library is used.
* The CLI is a thin layer over `causalmesh-core::Replica`.
* The Python verifier never links against the Rust code. It re-implements the
  semantics from this document and checks the Rust output against it.
* Everything runs locally. No Docker, no cloud services.

---

## 2. Core data structures

### 2.1 Replica identity

`ReplicaId` — 128 random bits from the OS CSPRNG, written as 32 lowercase hex
characters. Generated once at `init`, stored in `replica.json`, and never
reused. A peer may also have a human-readable `name`, which is a label only
and never appears in operations.

A random 128-bit ID makes accidental collisions negligible. Restoring a
replica directory from an old backup and then writing would reuse operation
counters. The engine detects this as *equivocation* (same dot, different
content) and rejects it at sync time (§4.4).

### 2.2 Dots and version vectors

* `Dot = (ReplicaId, counter)` with `counter ≥ 1`. It is the unique identifier
  of an operation. Each replica numbers its own operations 1, 2, 3, … with no
  gaps, across all keys.
* `VersionVector = BTreeMap<ReplicaId, u64>`. Entries are never zero: zero
  entries are omitted, so each vector has exactly one encoding.
  `vv.contains(dot) ⇔ vv[dot.replica] ≥ dot.counter`.

Because every replica numbers its operations without gaps and the engine
delivers them in causal order (§4.2), a replica's *applied* vector always
describes a downward-closed set of operations. The vector is therefore an
exact summary of what the replica has seen.

### 2.3 Operations (dotted version vectors)

```text
Operation {
  id:   Dot              // unique identifier (the "dot")
  deps: VersionVector    // causal context: everything the origin had applied
  key:  String
  kind: Put { value: String } | Delete      // Delete is an explicit tombstone
  hash: sha256(canonical_encoding)          // integrity + equivocation check
}
```

The pair `(id, deps)` is a dotted version vector. `deps` is the whole applied
vector of the origin replica at the moment it created the operation, so

* `deps[id.replica] == id.counter − 1` always holds (FIFO for each origin);
* operation `X` is in the causal past of `Y` ⇔ `Y.deps.contains(X.id)`;
* `X` and `Y` are concurrent ⇔ neither contains the other's dot.

**Canonical encoding** (hashed with SHA-256, written as lowercase hex):

```text
b"causalmesh-op-v1"
replica_id              16 raw bytes
counter                 u64 big-endian
len(key)                u32 big-endian, then UTF-8 key bytes
kind tag                u8: 1 = put, 2 = delete
  (put only) len(value) u32 big-endian, then UTF-8 value bytes
len(deps)               u32 big-endian
  for each dep, ascending by replica bytes: 16 raw replica bytes, u64 BE counter
```

### 2.4 Multi-value register (per key)

The state of a key is its set of **siblings**: the operations on that key that
are not in the causal past of any other known operation on the same key.
Stated as a pure function of a set of operations `S`:

```text
siblings(k) = { X ∈ S | X.key = k ∧ ¬∃ Y ∈ S: Y.key = k ∧ Y.deps.contains(X.id) }
```

Because this depends only on the *set* of operations, every replica that holds
the same set has the same state. This holds whatever the delivery order and
however many duplicates arrive. The engine maintains it incrementally (§4.2),
and both the Rust tests and the Python verifier recompute it from scratch.

### 2.5 Read semantics, including concurrent delete vs modify

| Siblings                                 | `KeyState`                                   |
|------------------------------------------|----------------------------------------------|
| none (no operation on the key)           | `Absent`                                     |
| exactly one `Put`                        | `Value`                                      |
| one or more `Delete`s and no `Put`       | `Deleted` (tombstone dots retained)          |
| ≥ 2 `Put`s, or ≥ 1 `Put` and ≥ 1 `Delete` | `Conflict { values, tombstones }`            |

**Concurrent delete vs modification.** A delete removes exactly the values it
causally observed. A `Put` concurrent with a `Delete` is *not* removed: the
key becomes a `Conflict` that holds the surviving value(s) and records that a
concurrent delete happened (`tombstones` is non-empty). Applications that
want a single answer may treat a conflict as "value present", so updates win
for visibility. The delete is still recorded and reported, never silently
dropped.

**No resurrection.** A value that a delete observed can never come back. The
delete's `deps` covers it, the engine delivers it causally before the delete
everywhere, and the tombstone is kept forever in Phase 1 (no GC). A stale peer
that reconnects and resends old operations can only resend operations that
are already covered, and those are deduplicated. A *new* write by a stale peer
that never saw the delete is a genuine concurrent update. It is shown as a
conflict, not hidden.

**Resolution.** Any new `put` or `delete` made by a replica that has seen all
current siblings has all of them in its `deps` and replaces them. The conflict
is resolved explicitly by a user or application write, not by a timestamp or
replica-ID tie-break. No last-writer-wins rule exists anywhere in the engine.

---

## 3. Persistence

A replica directory contains:

```text
<dir>/replica.json   {"format": "causalmesh-replica", "version": 1, "replica_id": "...", "name": "..."}
<dir>/ops.log        one JSON-encoded Operation per line, in causal (apply) order
```

* `ops.log` is append-only. Each local write or import appends one buffer of
  complete lines and then calls `fsync` (`File::sync_data`).
* **Invariant:** the log is a causally ordered sequence, so every prefix is
  causally closed. A crash part-way through an append leaves at most one torn
  final line.
* **Recovery:** on open, the log is replayed through the same validation as
  an import. A final line without a trailing newline that fails to parse is a
  torn write. It is truncated and reported. Any other malformed, mis-hashed or
  causally invalid line is a hard `CorruptLog` error, never silently skipped.
* Snapshots and compaction are out of scope for Phase 1. Startup cost grows
  linearly with history.

---

## 4. Protocols

### 4.1 Local write

1. `counter = applied[self] + 1`, `deps = applied` (a full copy).
2. Build the operation and compute its hash.
3. Append it to the log and fsync. Only then apply it in memory.

### 4.2 Causal application (shared by writes, imports and log replay)

Operation `X` is **ready** when `applied[X.origin] == X.counter − 1` and
`applied[r] ≥ n` for every `(r, n)` in `X.deps`. Applying a ready `X` on key
`k`:

1. remove every sibling of `k` whose dot `X.deps` contains;
2. add `X` as a sibling;
3. `applied[X.origin] = X.counter`.

Causal delivery means everything in `X`'s causal past has already been
applied, and nothing that supersedes `X` has been. The incremental result
therefore equals the pure definition in §2.4.

### 4.3 Export

`export(since: Option<VersionVector>)` returns a `Bundle`:

```json
{"format": "causalmesh-bundle", "version": 1,
 "source": "<replica id>", "source_vv": {...}, "ops": [ ...causal order... ]}
```

It contains every operation whose dot `since` does not contain. The default is
the full history. Peers can exchange version vectors (`causalmesh vv`) to send
only the missing part.

### 4.4 Import (atomic and idempotent)

1. Check the bundle `format` and `version`, and that every op's dot is within
   `source_vv`.
2. For each op, check its structure: `counter ≥ 1`,
   `deps[origin] == counter − 1`, no zero entries in `deps`, non-empty key,
   and a correct hash.
3. **Deduplicate.** Skip an op whose dot is already applied, or that appears
   earlier in the same bundle, if its hash matches. If the hash differs, fail
   with `Equivocation`.
4. **Order causally.** Repeatedly take any op that is ready against a
   tentative vector. If ops remain with no progress possible (a gap, a missing
   dependency or a cycle), fail with `MissingDependencies`.
5. Append the ordered ops to the log (one fsync), then apply them in memory.

If any step fails, nothing is written or applied. Importing the same bundle
any number of times, in any order relative to other bundles, gives the same
state.

### 4.5 Synchronize (CLI convenience)

`sync --dir A --peer B` exports `B` since `A.vv` into `A`, then exports `A`
since `B.vv` into `B`. Afterwards both hold the same set of operations, so
their states are identical.

---

## 5. Phase-by-phase development plan

Each phase ships with its own tests and completion criteria and can be
verified on its own.

### Phase 1 — Causal replication foundation ✅ complete and verified

Status (2026-12-10): all completion criteria met. 80 Rust tests and 8 Python
verification tests pass; fmt and clippy (`-D warnings`) are clean. Details
are in `HANDOFF.md`.

Tasks and files:

| Task | File(s) |
|------|---------|
| Replica IDs, dots | `crates/causalmesh-core/src/id.rs` |
| Version vectors | `crates/causalmesh-core/src/vv.rs` |
| Operations, canonical encoding, hashing, structural validation | `crates/causalmesh-core/src/op.rs` |
| Multi-value register and `KeyState` | `crates/causalmesh-core/src/register.rs` |
| In-memory causal state, readiness, import planning | `crates/causalmesh-core/src/state.rs` |
| Bundle format | `crates/causalmesh-core/src/bundle.rs` |
| Storage trait, file log, memory log, recovery | `crates/causalmesh-core/src/storage.rs` |
| Replica facade (put/delete/get/export/import/open/init) | `crates/causalmesh-core/src/replica.rs` |
| Brute-force reference model and invariant checks | `crates/causalmesh-core/src/reference.rs` |
| Errors | `crates/causalmesh-core/src/error.rs` |
| CLI | `crates/causalmesh-cli/src/main.rs` |
| Rust tests | `crates/causalmesh-core/tests/*.rs`, `crates/causalmesh-cli/tests/cli.rs` |
| Python verifier | `verification/reference.py`, `verification/test_verification.py` |
| Verification gate | `scripts/check.sh` |

Completion criteria:

* All listed features are implemented, and the tests below pass under
  `cargo test --workspace`.
* `cargo fmt --all -- --check` and
  `cargo clippy --workspace --all-targets -- -D warnings` are clean.
* The Python verifier passes against the real CLI binary.

### Phase 2 — Storage hardening and local network synchronization

* Exclusive locking of a replica directory (one writer process).
* Snapshots of the materialized state plus a log index, for faster startup.
  This is not tombstone GC: the full history stays available for export.
* A peer-to-peer anti-entropy protocol over localhost TCP: exchange version
  vectors, then stream the missing ops. Reuses `Bundle` and `import`.
* Tests: crash-injection on append, snapshot ≡ replay, TCP sync between
  processes, interrupted transfers.

### Phase 3 — Membership, causal stability and safe tombstone GC

* Explicit replica membership (join, retire).
* Track each peer's acknowledged vector. An operation is *causally stable*
  once every member has acknowledged it.
* Compact stable tombstones and superseded history. A peer whose state is
  older than the compaction frontier must do a full state transfer and cannot
  sync incrementally. This is the main risk area (§7).
* Tests: stale-peer rejoin after GC does not resurrect, retiring members, GC
  frontier correctness.

### Phase 4 — Python verification and benchmarking suite

* Property-based scenario generation (seeded) and fault injection (duplicate,
  reorder, truncate, tamper) against the CLI.
* Benchmarks: write throughput, import throughput, startup replay time, and
  vector size against peer count.

### Phase 5 — FastAPI service

* An HTTP API over a local replica. The integration choice (PyO3 bindings or
  a JSON-over-stdio engine process) is decided at the start of the phase. The
  engine crate stays API-agnostic.

### Phase 6 — React + TypeScript interface

* Visualise peers, keys, siblings and conflicts. Trigger syncs and resolve
  conflicts.

---

## 6. Testing strategy

All core tests are deterministic. "Random" scenarios use a fixed-seed
in-crate PRNG (xorshift), never wall-clock timing or threads.

| Area | Test file | What it covers |
|------|-----------|----------------|
| Sequential and concurrent writes | `tests/writes.rs` | overwrite, 2-way and 3-way concurrency, resolution |
| Writes vs deletes | `tests/deletes.rs` | tombstones, concurrent put/delete, no resurrection, stale peers |
| Duplicates | `tests/duplicates.rs` | re-import, duplicates inside a bundle, own ops echoed back |
| Sync orders | `tests/sync_order.rs` | every permutation of bundle delivery, every sync schedule |
| Multiple peers, offline work, convergence | `tests/multi_peer.rs` | partitions, gossip, seeded random scenarios vs reference model |
| Persistence | `tests/persistence.rs` | restart equality, counter continuity, torn tail, corruption |
| Invalid histories | `tests/invalid.rs` | gaps, missing deps, cycles, bad deps, tampered hash, equivocation, atomicity |
| CLI | `crates/causalmesh-cli/tests/cli.rs` | end-to-end via the real binary |
| Independent verification | `verification/test_verification.py` | Python reference model and hash vs CLI output |

Every scenario test ends by checking, for every replica:
`state == reference::materialize(history)` (brute-force §2.4), and
`check_invariants()` (each sibling's dot is applied, no sibling dominates
another, the vector matches the history).

---

## 7. Technical risks and design decisions

| Decision / risk | Choice and rationale |
|-----------------|----------------------|
| DVV vs per-key context | `deps` is the full causal past (a vector per op), not a per-key context. It is simpler and gives exact causal delivery across keys. Cost: O(#replicas) per op. |
| Causal delivery required | Imports must be causally complete with respect to local state. Partial or out-of-order bundles are rejected atomically, not buffered. This is simpler and safe. A pending buffer can be added later if a transport needs it. |
| Update-wins visibility, delete recorded | Concurrent writes are never lost (the requirement). Concurrent deletes stay visible as `tombstones` in a conflict. |
| No LWW / timestamps | Wall clocks are unreliable across disconnected peers. Conflicts are surfaced and resolved by a causal write. |
| Tombstones kept forever | Needed so arbitrarily stale peers can sync safely. Storage grows without bound until Phase 3. |
| Hash per operation | Detects corruption, tampering and replica-ID reuse (equivocation). It does not authenticate the author: no signatures until a later phase. |
| String values | UTF-8 strings only in Phase 1 (JSON-friendly). Binary values are deferred. |
| Single process per directory | No file lock in Phase 1. Two concurrent writers on one directory could both use the same counter. Documented, and addressed in Phase 2. |
| Full replay on startup | O(history). Acceptable for Phase 1. Snapshots come in Phase 2. |
| Equivocation after backup restore | Detected and rejected, but not repaired automatically. Operator guidance: re-initialize with a new replica ID. |
