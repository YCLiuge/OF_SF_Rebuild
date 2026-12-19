"""Verify the game's TLS and PostgreSQL paths while both native management pools are occupied."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from http.client import HTTPConnection, HTTPSConnection, HTTPException
import ssl
from threading import Barrier
from time import perf_counter, sleep

from rust_native_tls import connection


def game_ping(player, pb, encode, receive, sequence):
    start = perf_counter()
    player.stream.sendall(encode(1007, pb.PlayerPingReq(client_time_ms=sequence).SerializeToString(), sequence))
    while True:
        head, body = receive(player.stream)
        if head.msg_id == 1008:
            break
    assert head.packet_id == sequence and pb.PlayerPingRsp.FromString(body).client_time_ms == sequence
    return round((perf_counter()-start)*1000, 3)


def exercise(dsn, op, owner, player, pb, encode, receive, put, manager, manager_https, certs):
    # This lock exists only in this test's disposable realm. Two GETs and two
    # independent writes must actually reach PostgreSQL before measuring game traffic.
    with connection(dsn) as sql, ThreadPoolExecutor(max_workers=4) as workers:
        sql("BEGIN; LOCK TABLE of_native_management_audit IN ACCESS EXCLUSIVE MODE")
        try:
            reads = [workers.submit(op, "audit.list", token=owner) for _ in range(2)]
            writes = [workers.submit(op, "notice.publish", {"title": f"isolation-{n}", "body": "fixture"},
                                    token=owner) for n in range(2)]
            deadline = perf_counter() + 2
            while sql("SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() "
                      "AND application_name='ofsf-manager' AND wait_event_type='Lock'") != ["4"]:
                assert perf_counter() < deadline, "the four management transactions did not reach the lock"
                sleep(.01)
                sql("SELECT pg_stat_clear_snapshot()")
            samples = [game_ping(player, pb, encode, receive, sequence) for sequence in range(8100, 8124)]
            assert put(player.stream, "manager-isolation", "committed").status == pb.StatusCode_OK
            assert all(not result.done() for result in reads + writes)
        finally:
            sql("COMMIT")
        assert all(result.result()[0] == 200 for result in reads)
        for result in writes:
            code, data, _ = result.result()
            assert code == 200
            assert op("notice.withdraw", {"id": data["result"]["id"]}, token=owner)[0] == 200
    print(f"PASS native control isolation: 4 blocked operator DB connections, 24 TLS game pings "
          f"(max {max(samples)} ms) and 1 acknowledged player save")

    context = ssl.create_default_context(cafile=str(certs/"ca.pem"))
    start = Barrier(65)
    def request(secure, path):
        conn = (HTTPSConnection("localhost", manager_https, context=context, timeout=4) if secure
                else HTTPConnection("127.0.0.1", manager, timeout=4))
        with closing(conn):
            conn.request("GET", "/admin/" + path)
            result = conn.getresponse()
            assert result.status == 200 and result.read()
    def visit(n):
        start.wait(timeout=30)
        served = 0
        for path in ("", "app/main.js", "app/routes.js", "overview.js"):
            try:
                request(n % 2 == 0, path)
                served += 1
            except (OSError, HTTPException):
                pass
        return served
    with ThreadPoolExecutor(max_workers=64) as workers:
        visits = [workers.submit(visit, n) for n in range(64)]
        start.wait(timeout=30)
        samples = []
        while len(samples) < 32 or not all(v.done() for v in visits):
            samples.append(game_ping(player, pb, encode, receive, 12000 + len(samples)))
            sleep(.001)
        served = sum(v.result() for v in visits)
    assert served == 256, f"Management HTTP/HTTPS burst completed only {served}/256 requests"
    for secure in (True, False):
        request(secure, "app/main.js")
    assert put(player.stream, "manager-burst", "committed").status == pb.StatusCode_OK
    print(f"PASS 64 concurrent HTTP/HTTPS operators, {served}/256 offered asset requests served, "
          f"{len(samples)} game pings (max {max(samples)} ms), both listeners recovered and player save committed")
