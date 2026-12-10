# CausalMesh

CausalMesh is a peer-to-peer replicated key-value engine written from scratch
in Rust. Peers modify data while disconnected and synchronize later. Updates
made concurrently on different peers are never silently discarded, and
deleted records are never resurrected.

**Status:** Phase 1 (causal replication foundation) is complete and verified.
See [`HANDOFF.md`](HANDOFF.md) for the verified state and
[`PLAN.md`](PLAN.md) for the design and roadmap.

## How it works (short version)

* Every peer has a stable random **replica ID** (128 bits).
* Every write or delete is an **operation** with a unique ID, its *dot*
  `(replica, counter)`. It carries its **causal context**: the version vector
  of everything its peer had seen. Dot plus context form a dotted version
  vector.
* Each key is a **multi-value register**. An operation replaces exactly the
  operations it causally observed. Concurrent writes remain as *siblings*.
* **Deletes are explicit tombstones.** A delete removes only the values it
  observed. A modification made concurrently with a delete survives and is
  reported as a conflict that includes the delete. Tombstones are kept, so a
  stale peer cannot bring back a deleted value.
* **Sync** exchanges operation histories. Import is validated, deduplicated
  (idempotent), reordered into causal order, and atomic: either all of it is
  applied or none of it is. Any delivery order gives the same final state.
* Each peer's history is an append-only, fsynced JSON-lines log, replayed
  and checked on startup. A torn final write is recovered. Any other
  corruption is a hard error.

Read results:

| state      | meaning |
|------------|---------|
| `absent`   | the key was never written |
| `value`    | one current value |
| `deleted`  | only tombstones remain |
| `conflict` | concurrent values, possibly together with a concurrent delete. The next write resolves it. |

## Requirements

* Rust (stable, 1.88 or newer) with `cargo`, `rustfmt` and `clippy`
* Python 3.10 or newer, for the verifier (standard library only)

Everything runs locally. No Docker or network services are needed.

## Build and test

```bash
cargo build
```

```bash
./scripts/check.sh
```

`check.sh` runs `cargo fmt --check`, `cargo clippy -D warnings`,
`cargo test --workspace`, and the Python verifier in `verification/`.

## CLI tour

```bash
alias cm=./target/debug/causalmesh

cm --dir /tmp/alice init --name alice
cm --dir /tmp/bob   init --name bob

cm --dir /tmp/alice put color red
cm --dir /tmp/alice sync --peer /tmp/bob      # both peers now have color=red

# both go offline
cm --dir /tmp/alice put color blue            # Alice edits
cm --dir /tmp/bob   delete color              # Bob deletes concurrently

cm --dir /tmp/alice sync --peer /tmp/bob
cm --dir /tmp/alice get color
# CONFLICT: 1 concurrent value(s) + 1 concurrent delete(s)
#   [3f17ebfd:2] "blue"
#   [303c9e79:1] <deleted>

cm --dir /tmp/alice put color purple          # resolves the conflict (it saw both)
```

Commands (the `--dir` flag can be replaced by the `CAUSALMESH_DIR` environment variable):

| command | purpose |
|---------|---------|
| `init [--name N]` | create a replica directory with a new random ID |
| `info [--json]` | ID, name, version vector, counts |
| `put KEY VALUE` / `delete KEY` | local write or tombstone |
| `get KEY [--json]` | read one key |
| `inspect [KEY] [--json]` | all keys with siblings and tombstones |
| `conflicts [--json]` | keys that have concurrent siblings |
| `history [--key K] [--json]` | operation log in causal order |
| `vv` | version vector as JSON |
| `export [--out F] [--since VV.json]` | write a bundle (full, or only what a peer is missing) |
| `import FILE` (or `-` for stdin) | atomic, idempotent import |
| `sync --peer DIR` | two-way sync with another local replica |
| `verify` | replay the log and check every invariant against the reference model |

## Repository layout

```
crates/causalmesh-core/   replication engine library (no CLI/API/UI deps)
  src/id.rs               replica IDs, dots
  src/vv.rs               version vectors
  src/op.rs               operations, canonical encoding, SHA-256, validation
  src/register.rs         multi-value register, KeyState
  src/state.rs            causal state, delivery, import planning
  src/bundle.rs           export/import format
  src/storage.rs          OpLog trait, FileLog (JSONL+fsync), MemoryLog
  src/replica.rs          Replica facade, directory layout
  src/reference.rs        brute-force reference model + invariant checker
  tests/                  deterministic integration tests
crates/causalmesh-cli/    `causalmesh` binary + end-to-end tests
verification/             independent Python model + CLI verification
scripts/check.sh          full verification gate
```

## Known limitations (Phase 1)

* No tombstone or history garbage collection. Storage grows without bound
  (by design, until Phase 3).
* One process per replica directory. There is no file lock yet.
* Startup replays the whole log. There are no snapshots yet.
* Sync runs between local directories or through bundle files. There is no
  network transport yet.
* Values are UTF-8 strings. Operations are hashed but not signed, so the
  author is not authenticated.
* Each operation carries a full version vector, so its size is O(number of
  replicas).
