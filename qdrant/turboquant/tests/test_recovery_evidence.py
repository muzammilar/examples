"""Projected native API envelopes; no Docker or network calls."""

import ast
import copy
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import Mock

from recovery_evidence import RecoveryEvidence, ROOT, BINARY

HOSTS = ["q0", "q1", "q2"]
NAMES = ["float-ram", "float-disk", "scalar8", "turbo4"]
GROUPS = [f"customers-{i}" for i in range(3)]


def graph(host="q0"):
    return {
        "peer_id": HOSTS.index(host) + 1,
        "peers": {str(i + 1): {"uri": f"http://{h}:6335"} for i, h in enumerate(HOSTS)},
        "raft_info": {"leader": 1},
    }


def cluster(host="q0"):
    return {
        "peer_id": HOSTS.index(host) + 1,
        "local_shards": [
            {"shard_id": i + 1, "shard_key": g, "state": "Active"}
            for i, g in enumerate(GROUPS)
        ],
        "remote_shards": [],
        "shard_transfers": [],
    }


def frozen():
    return {g: [i] for i, g in enumerate(GROUPS)}


class RecoveryTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.policy = RecoveryEvidence()

    def check(self, operation, **request):
        return self.policy.check(operation, **request)

    def test_ready_and_transitional(self):
        request = {
            "graphs": {h: graph(h) for h in HOSTS},
            "collections": {h: {n: cluster(h) for n in NAMES} for h in HOSTS},
        }
        self.assertIs(self.check("ready", **request), True)
        request["collections"]["q0"]["turbo4"]["local_shards"] = []
        self.assertIs(self.check("ready", **request), False)
        request["collections"]["q0"]["turbo4"] = cluster("q0")
        request["graphs"]["q2"]["peers"]["3"]["uri"] = "http://foreign:6335"
        with self.assertRaises(RuntimeError):
            self.check("ready", **request)

    def test_ready_requires_one_common_raft_leader(self):
        request = {
            "graphs": {h: graph(h) for h in HOSTS},
            "collections": {h: {n: cluster(h) for n in NAMES} for h in HOSTS},
        }
        request["graphs"]["q2"]["raft_info"]["leader"] = 2
        self.assertIs(self.check("ready", **request), False)

    def test_ready_identity_and_roster(self):
        for change in ("missing", "wrong-peer", "duplicate-group", "different-shard"):
            request = {
                "graphs": {h: graph(h) for h in HOSTS},
                "collections": {h: {n: cluster(h) for n in NAMES} for h in HOSTS},
            }
            info = request["collections"]["q2"]["turbo4"]
            if change == "missing":
                del request["graphs"]["q1"]
            if change == "wrong-peer":
                info["peer_id"] = 1
            if change == "duplicate-group":
                info["local_shards"][1]["shard_key"] = "customers-0"
            if change == "different-shard":
                info["local_shards"][1]["shard_id"] = 4
            with self.subTest(change=change), self.assertRaises(RuntimeError):
                self.check("ready", **request)

    def test_target_modes(self):
        for mode, host in (("process", "q0"), ("write-leader", "q2"), ("disk", "q2")):
            self.assertEqual(
                self.check("target", graph=graph(), mode=mode, alternate=None)[
                    "target"
                ],
                host,
            )
        self.assertEqual(
            self.check("target", graph=graph(), mode="process", alternate="q1")["peer"],
            2,
        )
        with self.assertRaises(RuntimeError):
            self.check("target", graph=graph(), mode="disk", alternate="q1")

    def test_barrier_requires_every_physical_copy(self):
        state = {h: cluster(h) for h in HOSTS}
        requests = self.check("barrier-plan", frozen=frozen(), clusters=state)
        self.assertEqual(len(requests), 9)
        points = [[{"id": i} for i in r["ids"]] for r in requests]
        self.assertIs(self.check("barrier", requests=requests, points=points), True)
        points[0] = []
        self.assertIs(self.check("barrier", requests=requests, points=points), False)
        points[0] = [{"id": 0}, {"id": 0}]
        self.assertIs(self.check("barrier", requests=requests, points=points), False)
        for h in HOSTS:
            state[h]["local_shards"] = []
        with self.assertRaises(RuntimeError):
            self.check("barrier-plan", frozen=frozen(), clusters=state)

    def test_barrier_rejects_wrong_group_and_duplicate_peer(self):
        state = {h: cluster(h) for h in HOSTS}
        state["q2"]["peer_id"] = 1
        with self.assertRaises(RuntimeError):
            self.check("barrier-plan", frozen=frozen(), clusters=state)
        ids = frozen()
        ids["customers-0"] = [1]
        with self.assertRaises(RuntimeError):
            self.check(
                "barrier-plan", frozen=ids, clusters={h: cluster(h) for h in HOSTS}
            )

    def journal(self):
        return [
            {"stage": stage, "ids": [i], "count": 1, "shard_key": g}
            for i, g in enumerate(GROUPS)
            for stage in ("attempt", "ack")
        ]

    def freeze(self, rows, tail=b""):
        with tempfile.TemporaryDirectory(dir=ROOT / ".build") as directory:
            path = Path(directory) / "writer.jsonl"
            path.write_bytes(
                b"".join(json.dumps(r).encode() + b"\n" for r in rows) + tail
            )
            return self.check("freeze", path=str(path))

    def test_live_complete_prefix(self):
        self.assertEqual(self.freeze(self.journal(), b'{"stage":"ack",\xff'), frozen())
        self.assertEqual(self.freeze(self.journal()), frozen())

    def test_duplicate_unpaired_and_raw_nul_refused(self):
        for rows, tail in (
            (self.journal() + self.journal(), b""),
            (self.journal()[1:], b""),
            (self.journal(), b"{}\x00hidden\n"),
        ):
            with self.assertRaises(RuntimeError):
                self.freeze(rows, tail)

    def test_linked_journal_refused(self):
        with tempfile.TemporaryDirectory(dir=ROOT / ".build") as directory:
            path = Path(directory)
            (path / "file").write_text("{}\n")
            (path / "link").symlink_to(path / "file")
            with self.assertRaises(RuntimeError):
                self.check("freeze", path=str(path / "link"))

    def test_ordered_drop_and_resume(self):
        state = {name: cluster() for name in NAMES}
        for info in state.values():
            info["remote_shards"] = [{"shard_id": i, "peer_id": 3} for i in (1, 2, 3)]
        result = self.check("drop-plan", old=3, graph=graph(), collections=state)
        self.assertEqual(
            [a["collection"] for a in result["actions"]],
            [n for n in NAMES for _ in range(3)],
        )
        self.assertIs(result["remove_peer"], True)
        for info in state.values():
            info["remote_shards"] = []
        partial = graph()
        del partial["peers"]["3"]
        result = self.check("drop-plan", old=3, graph=partial, collections=state)
        self.assertEqual(result, {"actions": [], "remove_peer": False})
        with self.assertRaises(RuntimeError):
            self.check("drop-plan", old=1, graph=graph(), collections=state)

    def test_replacement_identity_and_assignment(self):
        with self.assertRaises(RuntimeError):
            self.check("joined", old=3, graph=graph())
        replacement = graph()
        replacement["peers"]["4"] = replacement["peers"].pop("3")
        self.assertEqual(self.check("joined", old=3, graph=replacement), 4)
        source = {n: cluster() for n in NAMES}
        target = {n: cluster("q2") for n in NAMES}
        for info in target.values():
            info["peer_id"] = 4
            info["local_shards"] = []
        actions = self.check("replicate-plan", new=4, source=source, target=target)
        self.assertEqual(len(actions), 12)
        self.assertEqual(
            [a["collection"] for a in actions], [n for n in NAMES for _ in range(3)]
        )
        for info in target.values():
            info["local_shards"] = copy.deepcopy(cluster()["local_shards"])
        self.assertEqual(
            self.check("replicate-plan", new=4, source=source, target=target), []
        )
        target["turbo4"]["local_shards"][0]["shard_id"] = 10
        with self.assertRaises(RuntimeError):
            self.check("replicate-plan", new=4, source=source, target=target)

    def test_stale_pin_precedes_transport(self):
        policy = copy.copy(self.policy)
        policy.binary = "0" * 64
        with self.assertRaisesRegex(RuntimeError, "changed"):
            policy.check("target", graph=graph(), mode="disk", alternate=None)

    def test_direct_wrong_checkout_precedes_docker(self):
        with tempfile.TemporaryDirectory(dir=ROOT / ".build") as directory:
            result = subprocess.run(
                [sys.executable, str(ROOT / "scripts/fault.py"), "recover"],
                cwd=directory,
                capture_output=True,
                text=True,
                env={},
            )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("owned example checkout", result.stderr)

    def test_make_builds_each_fault_entry_before_controller(self):
        for target in ("failover", "write-leader-failure", "disk-failure", "recover"):
            with self.subTest(target=target):
                result = subprocess.run(
                    ["/usr/bin/make", "-n", target],
                    cwd=ROOT,
                    text=True,
                    capture_output=True,
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertLess(
                    result.stdout.index("shard-recovery/Cargo.toml"),
                    result.stdout.index("python3 scripts/fault.py"),
                )
        result = subprocess.run(
            ["/usr/bin/make", "recover", "CARGO=false"],
            cwd=ROOT,
            text=True,
            capture_output=True,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("python3 scripts/fault.py", result.stdout)

    def test_actual_ack_barrier_refuses_empty_state_before_points(self):
        tree = ast.parse((ROOT / "scripts/fault.py").read_text())
        node = next(
            n
            for n in tree.body
            if isinstance(n, ast.FunctionDef) and n.name == "ack_barrier"
        )
        with tempfile.TemporaryDirectory(dir=ROOT / ".build") as directory:
            root = Path(directory)
            (root / "fault-test.jsonl").write_text(
                "".join(json.dumps(r) + "\n" for r in self.journal())
            )
            api = Mock(side_effect=lambda h, m, p: {**cluster(h), "local_shards": []})
            namespace = {
                "policy": self.policy,
                "ROOT": root,
                "case": "test",
                "json": json,
                "hosts": HOSTS,
                "api": api,
                "wait": lambda predicate, description: predicate(),
            }
            exec(
                compile(ast.Module(body=[node], type_ignores=[]), "fault.py", "exec"),
                namespace,
            )
            with self.assertRaises(RuntimeError):
                namespace["ack_barrier"]()
            self.assertEqual(api.call_count, 3)
            self.assertTrue(all(c.args[1] == "GET" for c in api.call_args_list))


if __name__ == "__main__":
    unittest.main()
