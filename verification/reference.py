"""Independent Python reference model for CausalMesh (stdlib only).

This module re-implements the semantics described in PLAN.md from scratch.
It shares no code with the Rust engine:

* the canonical operation encoding and SHA-256 hash (PLAN.md §2.3);
* structural and causal validation of an operation history (§4.2, §4.4);
* the multi-value register materialization as a pure function of a set of
  operations (§2.4);
* the read classification Absent / Value / Deleted / Conflict (§2.5).

It is used by test_verification.py to check what the real `causalmesh`
binary outputs.
"""

from __future__ import annotations

import hashlib
import struct
from dataclasses import dataclass
from typing import Iterable

ENCODING_TAG = b"causalmesh-op-v1"
KIND_PUT = 1
KIND_DELETE = 2


@dataclass(frozen=True)
class Op:
    replica: str  # 32 lowercase hex chars
    counter: int
    deps: dict  # replica hex -> counter
    key: str
    kind: str  # "put" | "delete"
    value: str | None
    hash: str

    @property
    def dot(self) -> tuple[str, int]:
        return (self.replica, self.counter)

    @staticmethod
    def from_json(obj: dict) -> "Op":
        kind = obj["kind"]["type"]
        return Op(
            replica=obj["id"]["replica"],
            counter=obj["id"]["counter"],
            deps=dict(obj["deps"]),
            key=obj["key"],
            kind=kind,
            value=obj["kind"].get("value") if kind == "put" else None,
            hash=obj["hash"],
        )


def contains(vv: dict, dot: tuple[str, int]) -> bool:
    replica, counter = dot
    return counter >= 1 and vv.get(replica, 0) >= counter


def canonical_encoding(replica: str, counter: int, deps: dict, key: str, kind: str, value: str | None) -> bytes:
    out = bytearray(ENCODING_TAG)
    out += bytes.fromhex(replica)
    out += struct.pack(">Q", counter)
    kb = key.encode("utf-8")
    out += struct.pack(">I", len(kb)) + kb
    if kind == "put":
        vb = (value or "").encode("utf-8")
        out += bytes([KIND_PUT]) + struct.pack(">I", len(vb)) + vb
    elif kind == "delete":
        out += bytes([KIND_DELETE])
    else:
        raise ValueError(f"unknown kind {kind!r}")
    out += struct.pack(">I", len(deps))
    for r in sorted(deps, key=bytes.fromhex):
        out += bytes.fromhex(r) + struct.pack(">Q", deps[r])
    return bytes(out)


def op_hash(replica: str, counter: int, deps: dict, key: str, kind: str, value: str | None) -> str:
    return hashlib.sha256(canonical_encoding(replica, counter, deps, key, kind, value)).hexdigest()


def validate_history(ops: list[Op]) -> dict:
    """Validates a causally ordered history. Returns its version vector.

    Raises AssertionError describing the first violation.
    """
    vv: dict = {}
    seen = set()
    for i, op in enumerate(ops):
        where = f"history[{i}] {op.replica[:8]}:{op.counter}"
        assert op.counter >= 1, f"{where}: counter < 1"
        assert op.dot not in seen, f"{where}: duplicate dot"
        seen.add(op.dot)
        assert all(c >= 1 for c in op.deps.values()), f"{where}: zero dep entry"
        assert op.deps.get(op.replica, 0) == op.counter - 1, f"{where}: deps[origin] != counter-1"
        recomputed = op_hash(op.replica, op.counter, op.deps, op.key, op.kind, op.value)
        assert recomputed == op.hash, f"{where}: hash mismatch"
        assert vv.get(op.replica, 0) == op.counter - 1, f"{where}: FIFO gap"
        for r, c in op.deps.items():
            assert vv.get(r, 0) >= c, f"{where}: dependency {r[:8]}:{c} not delivered first"
        vv[op.replica] = op.counter
    return vv


def materialize(ops: Iterable[Op]) -> dict:
    """key -> sorted list of sibling ops (pure function of the op *set*)."""
    by_key: dict = {}
    for op in ops:
        by_key.setdefault(op.key, []).append(op)
    result = {}
    for key, key_ops in by_key.items():
        siblings = [x for x in key_ops if not any(contains(y.deps, x.dot) for y in key_ops)]
        siblings.sort(key=lambda o: (bytes.fromhex(o.replica), o.counter))
        result[key] = siblings
    return result


def classify(siblings: list[Op]) -> dict:
    """Builds the same JSON shape the CLI prints for a KeyState."""

    def dot(o: Op) -> dict:
        return {"replica": o.replica, "counter": o.counter}

    values = [{"dot": dot(o), "value": o.value} for o in siblings if o.kind == "put"]
    tombstones = [dot(o) for o in siblings if o.kind == "delete"]
    if not values and not tombstones:
        return {"status": "absent"}
    if not values:
        return {"status": "deleted", "tombstones": tombstones}
    if len(values) == 1 and not tombstones:
        return {"status": "value", **values[0]}
    return {"status": "conflict", "values": values, "tombstones": tombstones}


def expected_state(ops: list[Op]) -> dict:
    return {k: classify(s) for k, s in materialize(ops).items()}


if __name__ == "__main__":
    # Golden vector, mirrored by `op::tests::golden_hash` in Rust.
    r1 = f"{1:032x}"
    r2 = f"{2:032x}"
    print(op_hash(r1, 2, {r1: 1, r2: 3}, "greeting", "put", "hello"))
