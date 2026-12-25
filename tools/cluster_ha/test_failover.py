"""Offline regression tests for the checked-in synthetic PostgreSQL evidence."""
import base64
import json
from pathlib import Path
import sys
import unittest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
from fixture_player import fields, read_varint, varint
from pg_lab import lsn
from verify_failover import verify


class Evidence(unittest.TestCase):
    def setUp(self):
        self.data = json.loads((HERE / "example_evidence.json").read_text("utf-8"))
        self.round = self.data["rounds"][1]

    def test_complete(self):
        self.assertEqual(verify(self.data), 3)

    def test_gateway_report(self):
        self.data = json.loads((HERE / "example_gateway_evidence.json").read_text("utf-8"))
        self.assertEqual(verify(self.data), 3)
        rows = self.data.pop("routes")
        with self.assertRaises(RuntimeError):
            verify(self.data)
        self.data["routes"] = rows
        for k, v in [("epoch", 1), ("target", "game-a"), ("ingress", "gateway-b"),
                     ("live", [0, 0]), ("closed", [0, 1]), ("closed", [True, False])]:
            with self.subTest(k=k, v=v):
                original, rows[2] = rows[2], dict(rows[2], **{k: v})
                with self.assertRaises(RuntimeError):
                    verify(self.data)
                rows[2] = original
        self.data["schema"] = 1
        with self.assertRaises(RuntimeError):
            verify(self.data)

    def test_http_and_game_control_loss(self):
        source = (HERE / "example_dual_evidence.json").read_text("utf-8")
        self.assertEqual(verify(json.loads(source)), 3)
        for path, value in (
            (("schema",), 2),
            (("silence",), None),
            (("silence", "rejected"), 3),
            (("silence", "fence_blocked"), 1),
            (("silence", "owner_ready"), False),
            (("silence", "lease_ms"), 4_000.0),
            (("silence", "game_ms"), 3999),
            (("silence", "http_ms"), 6001),
            (("routes", 0, "withdrawn"), [1, 0]),
            (("routes", 1, "game_live"), [False, 1]),
            (("routes", 1, "http_login"), "gateway-a"),
            (("routes", 2, "http_retry"), "gateway-a"),
            (("routes", 3, "http_retry"), None),
            (("routes", 3, "target"), "game-b"),
        ):
            with self.subTest(path=path):
                data = json.loads(source)
                cursor = data
                for key in path[:-1]:
                    cursor = cursor[key]
                cursor[path[-1]] = value
                with self.assertRaises(RuntimeError):
                    verify(data)

    def test_refuse_corruption(self):
        for path, value in [
            (("postgres",), "17."),
            (("game_restart", "ms"), True),
            (("game_restart", "story_items"), True),
            (("negatives", "mismatches"), 13.0),
            (("rounds", 0, "confirmed", "timeline"), True),
            (("rounds", 0, "through_scene_ms"), True),
            (("rounds", 0, "buys"), 2.0),
            (("rounds", 0, "takeover", "accepted", "registered"), "false"),
            (("rounds", 0, "takeover", "accepted", "covered"), 1),
            (("rounds", 0, "takeover", "rejected", "registered"), 0),
            (("rounds", 0, "takeover", "rejected", "covered"), 1),
            (("rounds", 2, "inventory"), self.data["rounds"][0]["inventory"]),
            (("rounds", 2, "replies"), self.data["rounds"][0]["replies"]),
            (("game_restart", "units"), 1_000_240),
            (("negatives", "privilege_denials"), 0),
            (("sync", "transfer", "before", "state"), "sync"),
            (("rounds", 0, "final", "replica"), "a"),
            (("rounds", 1, "confirmed", "applied"), "0/1"),
            (("rounds", 1, "confirmed", "timeline"), 3),
            (("rounds", 1, "takeover", "accepted", "registered"), False),
            (("rounds", 1, "takeover", "rejected", "covered"), True),
            (("rounds", 1, "takeover", "fork"), self.round["marker"]["after"]),
            (("rounds", 1, "marker", "released"), True),
            (("rounds", 1, "rejoin", "standby", "state"), "sync"),
            (("rounds", 2, "rejoin", "end"), "FFFF/FFFFFFFF"),
            (("rounds", 2, "buys"), 5),
            (("rounds", 2, "units"), self.round["units"]),
            (("rounds", 2, "replies"), self.round["replies"]),
            (("rounds", 2, "inventory"), self.round["inventory"]),
        ]:
            with self.subTest(path=path):
                data = json.loads(json.dumps(self.data))
                cursor = data
                for key in path[:-1]:
                    cursor = cursor[key]
                cursor[path[-1]] = value
                with self.assertRaises(RuntimeError):
                    verify(data)


class Protocol(unittest.TestCase):
    def test_constants_track_realm(self):
        game = HERE.parents[1] / "crates/game-server/src"
        locks = (game / "realm_lease.rs").read_text("utf-8")
        probe = (HERE / "install_probe.sql").read_text("utf-8")
        for name, key in (("PRIMARY", "6177445104"), ("READY", "6177445105")):
            self.assertRegex(locks, rf"const {name}:\s*i64\s*=\s*{key};")
            self.assertEqual(probe.count(key), 2)
        pattern = r'application_name\("ofsf-realm-control"\)'
        self.assertRegex((game / "main.rs").read_text("utf-8"), pattern)
        self.assertIn("'ofsf-realm-control'", probe)

    def test_positions(self):
        self.assertLess(lsn("0/FFFFFFFF"), lsn("1/0"))
        for bad in ("0", "-1/0", "0/100000000", "0//1", "1/2;"):
            with self.assertRaises(RuntimeError):
                lsn(bad)

    def test_starter_balance(self):
        resource = HERE.parents[1] / "crates/game-server/content/starter-inventory.json"
        row = dict(json.loads(resource.read_text("utf-8"))["items"])[108]
        item = fields(fields(fields(base64.b64decode(row))[1])[5])
        self.assertEqual((item[1], item[2]), (108, 1_000_000))

    def test_native_wire(self):
        for n in (0, 127, 128, 1000001, 2**32 - 1):
            self.assertEqual(read_varint(varint(n), 0), (n, len(varint(n))))
        self.assertEqual(fields(b"\x08\x01\x12\x02OK"), {1: 1, 2: b"OK"})
        for bad in (b"\x80", b"\x12\x02x", b"\x0b", b"\x08" + b"\xff" * 11):
            with self.assertRaises((ValueError, RuntimeError)):
                fields(bad)


if __name__ == "__main__":
    unittest.main()
