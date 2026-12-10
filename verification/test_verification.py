"""Independent verification of the CausalMesh CLI against the Python model.

Run from the repository root after `cargo build`:

    python3 -m unittest discover -s verification -v

The binary path can be overridden with CAUSALMESH_BIN.
"""

from __future__ import annotations

import itertools
import json
import os
import random
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import reference as ref  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
BIN = Path(os.environ.get("CAUSALMESH_BIN", ROOT / "target" / "debug" / "causalmesh"))


class CliError(Exception):
    pass


def cm(d: Path, *args: str, check: bool = True) -> subprocess.CompletedProcess:
    env = {k: v for k, v in os.environ.items() if k != "CAUSALMESH_DIR"}
    proc = subprocess.run([str(BIN), "--dir", str(d), *args], capture_output=True, text=True, env=env)
    if check and proc.returncode != 0:
        raise CliError(f"{args}: {proc.stderr}")
    return proc


def cm_json(d: Path, *args: str):
    return json.loads(cm(d, *args).stdout)


def history(d: Path) -> list[ref.Op]:
    return [ref.Op.from_json(o) for o in cm_json(d, "history", "--json")]


def check_peer_against_model(test: unittest.TestCase, d: Path) -> dict:
    ops = history(d)
    vv = ref.validate_history(ops)
    inspected = cm_json(d, "inspect", "--json")
    test.assertEqual(inspected["version_vector"], vv, f"{d.name}: vv mismatch")
    test.assertEqual(inspected["keys"], ref.expected_state(ops), f"{d.name}: state mismatch")
    return inspected


def make_op(replica: str, counter: int, deps: dict, key: str, kind: str, value: str | None = None) -> dict:
    """Builds an operation entirely in Python, including its hash."""
    body = {"type": kind}
    if kind == "put":
        body["value"] = value
    return {
        "id": {"replica": replica, "counter": counter},
        "deps": deps,
        "key": key,
        "kind": body,
        "hash": ref.op_hash(replica, counter, deps, key, kind, value),
    }


def bundle(source: str, ops: list[dict]) -> dict:
    vv: dict = {}
    for o in ops:
        r, c = o["id"]["replica"], o["id"]["counter"]
        vv[r] = max(vv.get(r, 0), c)
    return {"format": "causalmesh-bundle", "version": 1, "source": source, "source_vv": vv, "ops": ops}


@unittest.skipUnless(BIN.exists(), f"binary not built: {BIN} (run `cargo build`)")
class VerifyCli(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)

    def tearDown(self):
        self._tmp.cleanup()

    def peers(self, n: int, prefix: str = "p") -> list[Path]:
        dirs = [self.tmp / f"{prefix}{i}" for i in range(n)]
        for i, d in enumerate(dirs):
            cm(d, "init", "--name", f"p{i}")
        return dirs

    def test_golden_hash_matches_rust(self):
        r1, r2 = f"{1:032x}", f"{2:032x}"
        self.assertEqual(
            ref.op_hash(r1, 2, {r1: 1, r2: 3}, "greeting", "put", "hello"),
            "08f84bc2f550fda3d682785facd7a736120be7f6e1c45aa319af287842611a5a",
        )

    def test_seeded_random_scenarios_match_reference_model(self):
        keys = ["a", "b", "c"]
        for seed in range(3):
            rng = random.Random(seed)
            dirs = self.peers(3, prefix=f"seed{seed}-p")
            for step in range(45):
                i = rng.randrange(3)
                roll = rng.random()
                if roll < 0.45:
                    cm(dirs[i], "put", rng.choice(keys), f"s{seed}-{step}")
                elif roll < 0.6:
                    cm(dirs[i], "delete", rng.choice(keys))
                else:
                    j = rng.choice([x for x in range(3) if x != i])
                    cm(dirs[i], "sync", "--peer", str(dirs[j]))
            for _ in range(2):
                for i, j in itertools.combinations(range(3), 2):
                    cm(dirs[i], "sync", "--peer", str(dirs[j]))
            states = [check_peer_against_model(self, d) for d in dirs]
            for s in states[1:]:
                self.assertEqual(s["keys"], states[0]["keys"], f"seed {seed}: peers diverged")
                self.assertEqual(s["version_vector"], states[0]["version_vector"])

    def test_every_bundle_import_order_gives_same_state(self):
        dirs = self.peers(3)
        cm(dirs[0], "put", "x", "a")
        cm(dirs[1], "put", "x", "b")
        cm(dirs[1], "sync", "--peer", str(dirs[0]))
        cm(dirs[1], "delete", "x")
        cm(dirs[2], "put", "x", "c")
        files = []
        for i, d in enumerate(dirs):
            f = self.tmp / f"b{i}.json"
            cm(d, "export", "--out", str(f))
            files.append(f)
        results = []
        for n, order in enumerate(itertools.permutations(range(3))):
            target = self.tmp / f"fresh{n}"
            cm(target, "init")
            pending = list(order)
            while pending:
                before = len(pending)
                pending = [i for i in pending if cm(target, "import", str(files[i]), check=False).returncode != 0]
                self.assertLess(len(pending), before, f"stuck on order {order}")
            results.append(check_peer_against_model(self, target)["keys"])
        for r in results[1:]:
            self.assertEqual(r, results[0])
        x = results[0]["x"]
        self.assertEqual(x["status"], "conflict")
        # B synced with A before deleting, so the delete observed "a" and "b";
        # only C's concurrent "c" survives, alongside the delete.
        self.assertEqual(sorted(v["value"] for v in x["values"]), ["c"])
        self.assertEqual(len(x["tombstones"]), 1)

    def test_python_built_operations_interoperate(self):
        (d,) = self.peers(1)
        px = f"{0xABC:032x}"
        o1 = make_op(px, 1, {}, "k", "put", "from-python")
        o2 = make_op(px, 2, {px: 1}, "k", "delete")
        o3 = make_op(px, 3, {px: 2}, "j", "put", "ünïcødé ✓")
        f = self.tmp / "py.json"
        f.write_text(json.dumps(bundle(px, [o3, o1, o2])))  # deliberately out of order
        out = cm(d, "import", str(f)).stdout
        self.assertIn("3 applied", out)
        state = check_peer_against_model(self, d)
        self.assertEqual(state["keys"]["k"]["status"], "deleted")
        self.assertEqual(state["keys"]["j"]["value"], "ünïcødé ✓")
        out = cm(d, "import", str(f)).stdout
        self.assertIn("0 applied, 3 duplicate", out)

    def test_invalid_histories_are_rejected_atomically(self):
        (d,) = self.peers(1)
        cm(d, "put", "keep", "me")
        before = cm(d, "inspect", "--json").stdout
        px, py = f"{1:032x}", f"{2:032x}"
        good = make_op(px, 1, {}, "x", "put", "ok")
        cases = {
            "gap": [good, make_op(px, 3, {px: 2}, "x", "put", "gap")],
            "missing dep": [make_op(px, 1, {py: 4}, "x", "put", "orphan")],
            "cycle": [make_op(px, 1, {py: 1}, "x", "put", "a"), make_op(py, 1, {px: 1}, "x", "put", "b")],
            "bad origin entry": [make_op(px, 2, {}, "x", "put", "v")],
            "tampered": [dict(good, kind={"type": "put", "value": "forged"})],
            "equivocation": [good, make_op(px, 1, {}, "x", "put", "other")],
        }
        for name, ops in cases.items():
            with self.subTest(name):
                f = self.tmp / f"{name}.json"
                f.write_text(json.dumps(bundle(px, ops)))
                proc = cm(d, "import", str(f), check=False)
                self.assertNotEqual(proc.returncode, 0, f"{name} accepted")
                self.assertIn("nothing was applied", proc.stderr)
                self.assertEqual(cm(d, "inspect", "--json").stdout, before)
        check_peer_against_model(self, d)

    def test_restart_and_torn_tail_recovery(self):
        (d,) = self.peers(1)
        cm(d, "put", "x", "1")
        cm(d, "put", "x", "2")
        with open(d / "ops.log", "ab") as f:
            f.write(b'{"id":{"repli')
        proc = cm(d, "get", "x")
        self.assertEqual(proc.stdout.strip(), "2")
        self.assertIn("torn write", proc.stderr)
        cm(d, "put", "x", "3")
        self.assertEqual(cm(d, "get", "x").stdout.strip(), "3")
        check_peer_against_model(self, d)


class ModelSelfTest(unittest.TestCase):
    """The reference model's own semantics, independent of the binary."""

    def test_concurrent_put_survives_delete(self):
        a, b = f"{1:032x}", f"{2:032x}"
        put_a = ref.Op.from_json(make_op(a, 1, {}, "k", "put", "v"))
        del_b = ref.Op.from_json(make_op(b, 1, {}, "k", "delete"))
        state = ref.expected_state([put_a, del_b])["k"]
        self.assertEqual(state["status"], "conflict")

    def test_observed_put_is_deleted(self):
        a = f"{1:032x}"
        put = ref.Op.from_json(make_op(a, 1, {}, "k", "put", "v"))
        dele = ref.Op.from_json(make_op(a, 2, {a: 1}, "k", "delete"))
        for ops in ([put, dele], [dele, put]):
            self.assertEqual(ref.expected_state(ops)["k"]["status"], "deleted")


if __name__ == "__main__":
    unittest.main()
