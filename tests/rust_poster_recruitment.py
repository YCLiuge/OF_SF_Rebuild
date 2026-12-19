"""Exercise the poster selection through the normal game protocol and its PostgreSQL ledger."""
from argparse import ArgumentParser
from contextlib import closing
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import secrets
import sys

from rust_scene_federation import ROOT, database, native_process, of_rebuild, request, test_ports


def exercise(binary, legacy):
    of_rebuild.load_legacy(legacy)
    sys.path.insert(0, str(legacy / "tests"))
    from test_game_realm import encode, join_after_intro, login, MsgId, pb, receive

    def call(stream, name, packet, **fields):
        body = getattr(pb, name + "Req")(**fields).SerializeToString()
        stream.sendall(encode(getattr(MsgId, name + "Req"), body, packet))
        for _ in range(160):
            head, raw = receive(stream)
            if head.msg_id == getattr(MsgId, name + "Rsp") and head.packet_id == packet:
                return getattr(pb, name + "Rsp").FromString(raw)
        raise AssertionError(name)

    with database() as (dsn, query):
        http, game = test_ports()
        env = dict(os.environ, OFSF_DATABASE_URL=dsn, OF_ADMIN_PORT="0",
                   OF_ACCOUNT_REGISTRATION="open", OFSF_REQUIRE_ACCOUNT_CHALLENGE="0")
        with native_process(binary, legacy / "resources", env, http, game):
            for headers in ({}, {"X-OF-Resource-Plan": "plaza"}):
                with closing(HTTPConnection("127.0.0.1", http, timeout=5)) as connection:
                    connection.request("GET", "/private/resource-plan", headers=headers)
                    response = connection.getresponse()
                    assert response.status == 200
                    plan = json.loads(response.read())
                    assert plan.get("poster_recruitment", False) == bool(headers)
                    assert "poster_recruitment" not in plan.get("plaza", {})
            for item in (10690, 12040):
                user = {"username": f"poster-{item}", "password": secrets.token_urlsafe(22)}
                status, account = request(http, "POST", "/local/v1/accounts/register", user)
                assert status == 201
                status, ticket = request(http, "POST", "/local/v1/accounts/launch",
                                         {key: account[key] for key in ("ticket", "slot")})
                assert status == 200
                stream, _, uid = login(game, ticket["ticket"])
                with closing(stream):
                    join_after_intro(stream)
                    listing = call(stream, "GachaList", 20)
                    assert any(b.gacha_id == 2002 for b in listing.gachas)
                    query(f"INSERT INTO of_native_econ_recruit(uid,pool,pulls) VALUES ({uid},2002,299)")
                    def claim(pool, target, packet):
                        return call(stream, "GachaFullPick", packet, gacha_id=pool, item_id=target)
                    assert claim(2002, item, 21).status != pb.StatusCode_OK
                    query(f"UPDATE of_native_econ_recruit SET pulls=300 WHERE uid={uid} AND pool=2002")
                    assert claim(2002, 10290, 22).status != pb.StatusCode_OK
                    award = claim(2002, item, 23)
                    assert award.status == pb.StatusCode_OK and len(award.item) == 1, award
                    detail = award.item[0].main_item
                    assert detail.item_id == detail.poster.poster_id == item
                    assert detail.poster.instance_id != 0 and detail.poster.star == 1
                    assert claim(2002, item, 24).status != pb.StatusCode_OK
                    assert query(f"SELECT concat_ws(':',pulls,picked_item) FROM of_native_econ_recruit WHERE uid={uid} AND pool=2002 AND picked") == [f"300:{item}"]
                    assert query(f"SELECT count(*) FROM of_native_econ_inventory WHERE uid={uid} AND instance AND item_key={detail.poster.instance_id}") == ["1"]
                    query(f"UPDATE of_native_econ_recruit SET pulls=301 WHERE uid={uid} AND pool=2002")
                    assert claim(2002, item, 26).status != pb.StatusCode_OK
                    query(f"INSERT INTO of_native_econ_recruit(uid,pool,pulls) VALUES ({uid},2000,300)")
                    assert claim(2000, item, 25).status != pb.StatusCode_OK
        print("PASS both SSR poster choices, stable inventory IDs, 300-pull gate, duplicate rejection and unchanged character selection")


if __name__ == "__main__":
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--legacy", type=Path, default=ROOT.parent / "OverField-Server")
    args = parser.parse_args()
    exercise(args.binary.resolve(strict=True), args.legacy.resolve(strict=True))
