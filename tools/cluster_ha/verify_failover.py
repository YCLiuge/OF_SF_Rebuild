"""Offline consistency check of failover.py JSON. Does not authenticate its producer."""
import json
from pathlib import Path
import re
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from pg_lab import check, lsn


def integer(value):
    return type(value) is int and value > 0


def covered(sample, source, replica, timeline, mode="sync"):
    check(integer(sample["timeline"])
          and (sample["source"], sample["replica"], sample["timeline"], sample["state"])
          == (source, replica, timeline, mode), "unexpected replication edge")
    mark = lsn(sample["mark"])
    check(mark > 0 and all(lsn(sample[key]) >= mark for key in ("flush", "replay", "received", "applied")),
          "incomplete replication proof")
    return mark


def verify_ingress(report, rounds):
    schema = report["schema"]
    if schema != 3:
        check("silence" not in report, "unexpected dual-port evidence")
    if schema == 1:
        check("routes" not in report, "wrong gateway evidence schema")
        return
    routes = report.get("routes")
    check(isinstance(routes, list) and len(routes) == len(rounds) + 2, "missing gateway evidence")
    for epoch, row in enumerate(routes, 1):
        selected = (epoch - 1) % 2
        counts = [1 - selected, selected]
        ingress = "gateway-" + "ab"[selected]
        expected = dict(epoch=epoch, target="game-" + "aabca"[epoch-1], ingress=ingress)
        if schema == 2:
            expected.update(live=counts, closed=counts)
        else:
            retry = "gateway-" + "ba"[selected] if epoch > 2 else None
            expected.update(game_live=counts, withdrawn=[0, 0] if epoch == 1 else counts,
                            http_login=ingress, http_retry=retry)
        check(row == expected and type(row["epoch"]) is int
              and all(type(n) is int for v in row.values() if isinstance(v, list) for n in v),
              "inconsistent gateway admission or withdrawal")
    if schema == 3:
        evidence = report.get("silence")
        check(isinstance(evidence, dict) and set(evidence) == {
            "lease_ms", "game_ms", "http_ms", "rejected", "owner_ready", "fence_blocked"
        } and evidence["owner_ready"] is True and evidence["fence_blocked"] is True
              and integer(evidence["rejected"]) and evidence["rejected"] == 4
              and integer(evidence["lease_ms"]) and evidence["lease_ms"] == 4000
              and all(integer(evidence[k]) and 4000 <= evidence[k] <= 6000 for k in ("game_ms", "http_ms")),
              "missing or inconsistent control silence evidence")


def verify(report):
    check(type(report["schema"]) is int and report["schema"] in (1, 2, 3)
          and report["synthetic"] is True and report["loopback"] is True
          and isinstance(report["postgres"], str) and re.fullmatch(r"17\.[0-9]+", report["postgres"]),
          "wrong fixture")
    check(report["negatives"] == dict(mismatches=13, privilege_denials=8)
          and all(integer(n) for n in report["negatives"].values()), "missing gate tests")
    restart = report["game_restart"]
    check(all(integer(restart[k]) for k in ("ms", "units", "story_items"))
          and restart["units"] == 1_000_120 and restart["story_items"] <= 17,
          "invalid game-only restart or first reward")
    swap = report["sync"]
    check(swap["wait"] == "IPC/SyncRep", "missing wait")
    mark = 0
    for action, node in (("transfer", "c"), ("restored", "b")):
        before = covered(swap[action]["before"], "a", node, 1, "async")
        after = covered(swap[action]["after"], "a", node, 1)
        check(mark <= before <= after, "incomplete synchronous handoff")
        mark = after
    rounds = report["rounds"]
    check(isinstance(rounds, list) and 1 <= len(rounds) <= 3, "unexpected number of rounds")
    verify_ingress(report, rounds)
    seen = {"inventory": set(), "replies": set()}
    for t, row in enumerate(rounds, 1):
        old, new, spare = "abcab"[t-1:t+2]
        current = covered(row["confirmed"], old, new, t)
        check(current > mark, "missing new transaction")
        handoff = row["takeover"]
        eligible, rejected = handoff["accepted"], handoff["rejected"]
        check(eligible["node"] == new and eligible["registered"] is True and eligible["covered"] is True
              and lsn(eligible["replay"]) >= current, "unqualified candidate")
        check(rejected["node"] == spare and rejected["registered"] is False
              and rejected["covered"] is (lsn(rejected["replay"]) >= current), "wrong spare")
        fork = lsn(handoff["fork"])
        check(current <= fork and lsn(eligible["replay"]) <= fork, "fork below confirmed history")
        if t % 2 == 0:
            marker = row["marker"]
            check(row["shutdown"] == "game handle then PG" and marker["warning"] == "01000"
                  and marker["released"] is False and not rejected["covered"]
                  and fork <= lsn(marker["before"]) < lsn(marker["after"]), "uncertain branch not excluded")
        else:
            check(row["marker"] is None and row["shutdown"] == "PG then lease loss", "wrong failure mode")
        barrier = covered(handoff["barrier"], new, spare, t+1)
        backup = row["rejoin"]
        rebuilt = covered(backup["standby"], new, old, t+1, "async")
        mark = covered(row["final"], new, spare, t+1)
        check(fork < barrier <= lsn(backup["start"]) < lsn(backup["end"]) <= rebuilt <= mark,
              "unsafe rebuild or barrier order")
        check(all(integer(row[k]) for k in ("receipts", "buys", "through_scene_ms", "units"))
              and row["receipts"] == row["buys"] == t+1, "receipt mismatch")
        check(row["units"] == restart["units"] + 60 * t, "reward balance mismatch")
        for key, history in seen.items():
            check(isinstance(row[key], str) and re.fullmatch("[a-f0-9]{64}", row[key])
                  and row[key] not in history,
                  "missing asset or receipt change")
            history.add(row[key])
    return len(rounds)


if __name__ == "__main__":
    check(len(sys.argv) == 2, "usage: python -I -B verify_failover.py <evidence.json>")
    data = json.loads(Path(sys.argv[1]).read_text("utf-8"))
    count = verify(data)
    print(f"PASS {count} failovers, WAL lineage, receipt counts and rejoin evidence")
    if data["schema"] >= 2:
        print(f"PASS {len(data['routes'])} GAME admissions via two gateways")
    if data["schema"] == 3:
        print("PASS paired HTTP, opposite-gateway retries and lease expiry before withdrawal")
