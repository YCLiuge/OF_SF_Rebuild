"""Exercise the original launcher gift protocol over the real native TLS gateway."""
from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory
from uuid import uuid4


def exercise(legacy,tls,http,old,entered,dsn,password):
    from rust_native_tls import http_json,connection
    from local_game_service import LocalGameService,MsgId,pb
    from local_identity import LocalIdentity
    from test_game_realm import next_msg
    def post(op,body):
        with tls.open(http) as s:return http_json(s,"POST","/local/v1/accounts/"+op,body)
    with tls.open(http) as s:
        code,published=http_json(s,"GET","/private/gifts")
    assert code==200 and published["ok"]
    with TemporaryDirectory() as temp:
        location=Path(temp)
        reference=LocalGameService(LocalIdentity(location/"identity.sqlite3"),location,legacy/"resources",port=0)
        reference.start()
        try:
            from private_gifts import catalog
            with reference.lock: expected=catalog()
        finally:reference.stop()
    assert expected==published["gifts"],set(map(str,expected))^set(map(str,published["gifts"]))
    grid=next(g for g in expected if g["shop"]==100 and g["grid"]==1)
    creds=dict(username="gift-probe",password=password)
    code,first=post("register",dict(creds,nickname="礼物测试"));assert code==201
    key=uuid4().hex
    def form(ticket,rid=key):
        return dict(ticket=ticket,request_id=rid,**{k:grid[k] for k in ("shop","grid","pool")})
    assert post("claim-gift",form(first["ticket"]))==(401,{"error":"gift_login_required"})
    assert post("claim-gift",form(first["gift_ticket"]))==(409,{"error":"gift_character_required"})
    assert post("claim-gift",dict(form(first["gift_ticket"]),player=345))[0]==400
    with old.connect(old.reserve(first["slot"],first["ticket"])) as player:
        entered(player)
        with ThreadPoolExecutor(max_workers=2) as pool:
            replies=list(pool.map(lambda _:post("claim-gift",form(first["gift_ticket"])),range(2)))
        assert all(code==200 and v["claimed"] and 0<v["gift_expires_in"]<=300 for code,v in replies),[r[0] for r in replies]
        successor=replies[0][1]["gift_ticket"]
        assert replies[1][1]["gift_ticket"]==successor!=first["gift_ticket"]
        assert next_msg(player.stream,MsgId.PaySendGoodsNotice,pb.PaySendGoodsNotice).shop_id==100
        assert next_msg(player.stream,MsgId.PackNotice,pb.PackNotice).items
        assert post("claim-gift",form(first["gift_ticket"],uuid4().hex))==(409,{"error":"gift_ticket_used"})
        assert post("claim-gift",form(successor))[0]==200
        with connection(dsn) as query:
            assert query(f"SELECT count(*) FROM of_native_econ_gift_receipts WHERE uid={player.player_id} AND request='{key}'")==["1"]
            query(f"UPDATE of_native_tickets SET expires=now() WHERE digest=decode('{sha256(successor.encode()).hexdigest()}','hex')")
        assert post("claim-gift",form(successor))==(401,{"error":"gift_login_required"})
    signed=post("login",creds)[1]
    assert post("claim-gift",form(signed["gift_ticket"],uuid4().hex))[0]==200
    assert post("change-password",dict(creds,new_password=password+"x"))[0]==200
    assert post("claim-gift",form(signed["gift_ticket"]))==(401,{"error":"gift_login_required"})
    print("PASS original launcher gift catalog",len(expected),"offers, scoped rotation, parallel exactly-once claim, native inventory, offline claim, expiry and password revocation")
