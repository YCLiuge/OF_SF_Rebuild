"""Exercise three independent Rust processes through original HTTP and native economic messages."""
from argparse import ArgumentParser
from contextlib import closing, contextmanager, ExitStack
import http.client
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
from tempfile import TemporaryFile
from time import monotonic, sleep
from urllib.parse import urlsplit, urlunsplit
from uuid import uuid4

from archive_retirement import ROOT, connection
from archive_roundtrip import test_ports
from of_rebuild import load_legacy


def run(args):
    load_legacy(args.legacy)
    sys.path.insert(0, str(args.legacy / "tests"))
    from test_game_realm import pb, MsgId, login, join_after_intro, encode, receive
    base = os.environ["OFSF_DATABASE_URL"]
    database = "native_economy_" + uuid4().hex
    dsn = urlunsplit(urlsplit(base)._replace(path="/" + database))
    game, http_port = test_ports()
    env = dict(os.environ, OFSF_DATABASE_URL=dsn, OF_ACCOUNT_REGISTRATION="open", OFSF_REQUIRE_ACCOUNT_CHALLENGE="0")

    @contextmanager
    def serve():
        with TemporaryFile() as output:
            process = subprocess.Popen([str(args.server), "--game", f"127.0.0.1:{game}", "--http",
                f"127.0.0.1:{http_port}", "--resources", str(args.legacy / "resources")],
                env=env, stdout=output, stderr=subprocess.STDOUT)
            try:
                deadline = monotonic()+180
                while True:
                    try:
                        with closing(http.client.HTTPConnection("127.0.0.1",http_port,timeout=1)) as c:
                            c.request("GET","/healthz")
                            if c.getresponse().status==200:
                                break
                    except OSError:
                        pass
                    if process.poll() is not None or monotonic()>deadline:
                        output.seek(0)
                        raise AssertionError(f"startup exit={process.poll()}, ports={game}/{http_port}, output="
                                             +output.read().decode(errors="replace")[-1000:])
                    sleep(.1)
                yield
            finally:
                if process.poll() is None:
                    process.terminate()
                process.wait(timeout=15)

    def post(action, body, expected=(200,201)):
        with closing(http.client.HTTPConnection("127.0.0.1",http_port,timeout=15)) as c:
            c.request("POST","/local/v1/accounts/"+action,json.dumps(body),{"Content-Type":"application/json"})
            response=c.getresponse()
            assert response.status in expected, (action,response.status)
            return json.load(response)

    def call(client, method, packet, *, wire_notices=False, **fields):
        message = getattr(pb,method+"Req")(**fields)
        client.sendall(encode(getattr(MsgId,method+"Req"),message.SerializeToString(),packet))
        notices=[]
        for _ in range(160):
            head,raw=receive(client)
            if head.msg_id==getattr(MsgId,method+"Rsp") and head.packet_id==packet:
                return getattr(pb,method+"Rsp").FromString(raw),notices
            notices.append((head.msg_id, raw) if wire_notices else head.msg_id)
        raise AssertionError(method)

    user={"username":"wire-economy","password":secrets.token_urlsafe(24)}
    with ExitStack() as cleanup:
        admin=cleanup.enter_context(connection(base))
        admin("CREATE DATABASE "+database)
        cleanup.callback(admin,"DROP DATABASE "+database+" WITH (FORCE)")
        query=cleanup.enter_context(connection(dsn))
        def amount(uid,key):
            raw=query(f"SELECT encode(payload,'hex') FROM of_native_econ_inventory WHERE uid={uid} AND NOT instance AND item_key={key}")
            return pb.ItemDetail.FromString(bytes.fromhex(raw[0])).main_item.base_item.num if raw else 0

        def new_ticket(action):
            account=post(action,user)
            access=post("launch",{"slot":account["slot"],"ticket":account["ticket"]})
            return account["slot"],access

        def entered(token,resume=False):
            stream,_,identity=login(game,token,reconnect=resume)
            try:
                join_after_intro(stream)
                checked,_=call(stream,"PlayerPing",5,client_time_ms=783)
                assert checked.client_time_ms==783
            except BaseException:
                stream.close()
                raise
            return stream,identity

        with serve():
            slot,access=new_ticket("register")
            stream,uid=entered(access["ticket"])
            if args.fishing:
                from rust_native_fishing import prepare, verify
                # A pristine starter must record today's BP reset before first use.
                reset = f"uid={uid} AND kind='energy_reset' AND key='11'"
                today = "((CURRENT_TIMESTAMP AT TIME ZONE 'Asia/Shanghai') - interval '5 hours')::date"
                assert query(f"SELECT value::date={today} FROM of_native_recovery WHERE {reset}") == ["t"]
                query(f"UPDATE of_native_recovery SET value=to_char({today}-1,'YYYY-MM-DD') WHERE {reset}")
                with closing(stream):
                    call(stream, "PlayerMainData", 71000)
                    assert query(f"SELECT value::date={today} FROM of_native_recovery WHERE {reset}") == ["t"]
                    prepare(pb, stream, uid, call, query)
                _, fresh = new_ticket("login")
                stream, same = entered(fresh["ticket"])
                assert same == uid
                with closing(stream):
                    verify(pb, MsgId, stream, uid, call, query, amount)
                from native_rod_break import verify_breaks
                verify_breaks(pb, MsgId, uid, call, query, amount,
                              lambda: entered(new_ticket("login")[1]["ticket"]))
                from native_energy_rollover import verify_rollover
                verify_rollover(pb, MsgId, uid, call, query,
                                lambda: login(game, new_ticket("login")[1]["ticket"]))
                return
            if args.equipment_boxes:
                from rust_native_equipment_boxes import verify
                with closing(stream):
                    verify(pb, MsgId, stream, uid, call, query, amount, args.legacy / "resources")
                return
            with closing(stream):
                # 特惠招募体验包 costs 120 blue crystals and settles through ShopBuy.
                crystals, stars, tickets = (amount(uid, key) for key in (108, 102, 110))
                assert crystals >= 120
                fields = dict(shop_id=400, grid_id=6, buy_times=1, item_id=6020060)
                with connection(dsn) as holder:
                    holder("BEGIN")
                    holder(f"SELECT uid FROM of_native_players WHERE uid={uid} FOR NO KEY UPDATE")
                    board, _ = call(stream, "ShopInfo", 901, shop_id=400)
                    assert board.status == pb.StatusCode_OK
                    assert next(g for g in board.grids if g.grid_id == 6).buy_times == 0
                    started = monotonic()
                    busy, notices = call(stream, "ShopBuy", 902, **fields)
                    assert monotonic() - started < 3
                    assert busy.status == pb.StatusCode_PLAYER_OPERATION_LOCKED and busy.shop_id == 400
                    assert MsgId.PackNotice not in notices and amount(uid, 108) == crystals
                    holder("ROLLBACK")
                sale, notices = call(stream, "ShopBuy", 902, **fields)
                assert sale.status == pb.StatusCode_OK and sale.grids.buy_times == 1
                assert MsgId.PackNotice in notices
                assert {i.main_item.item_id: i.main_item.base_item.num for i in sale.items} == {102: 120, 110: 3}
                assert call(stream, "ShopBuy", 902, **fields)[0] == sale
                assert (amount(uid, 108), amount(uid, 102), amount(uid, 110)) == (crystals - 120, stars + 120, tickets + 3)
                letter=pb.MailBriefData(mail_id=2)
                letter.items.add(item_id=104,num=40)
                query(f"INSERT INTO of_native_econ_mail(uid,mail_id,payload) VALUES({uid},2,decode('{letter.SerializeToString().hex()}','hex'))")
                mails,_=call(stream,"GetMails",11)
                assert mails.status==pb.StatusCode_OK and len(mails.mails)==2
                result,_=call(stream,"OperateMails",12,mail_id=1,operate_type=5)
                assert result.status==pb.StatusCode_OK and len(result.claim_result)>300
                supply,_=call(stream,"OperateMails",14,mail_id=2,operate_type=5)
                assert supply.status==pb.StatusCode_OK
                promo,notices=call(stream,"UseRedemptionCode",70,code="OFGEMS")
                assert promo.status==pb.StatusCode_OK and notices.count(MsgId.ReceiveMailNotice)==6
                replay,notices=call(stream,"UseRedemptionCode",70,code="OFGEMS")
                assert replay==promo and MsgId.ReceiveMailNotice not in notices
                mail_id=int(query(f"SELECT mail_id FROM of_native_econ_offers WHERE uid={uid} AND product='100/1'")[0])
                gems=amount(uid,108)
                offer,_=call(stream,"OperateMails",71,mail_id=mail_id,operate_type=5)
                assert offer.status==pb.StatusCode_OK and amount(uid,108)==gems+120
                order,_=call(stream,"CreatePayOrder",72,shop_id=100,grid_id=1)
                assert order.status==1451 and amount(uid,108)==gems+180
                repeated,_=call(stream,"CreatePayOrder",72,shop_id=100,grid_id=1)
                assert repeated==order and amount(uid,108)==gems+180
                # Deterministic operator calendar in this disposable database.
                query("""INSERT INTO of_native_econ_event_policy VALUES(true,'{"mode":"permanent","events":[{"id":10000,"enabled":true}]}')
                         ON CONFLICT(single) DO UPDATE SET settings=EXCLUDED.settings""")
                pass_letter,signals=call(stream,"UseRedemptionCode",73,code="OFPASS")
                assert pass_letter.status==pb.StatusCode_OK and MsgId.ReceiveMailNotice in signals
                pass_mail=int(query(f"SELECT mail_id FROM of_native_econ_offers WHERE uid={uid} AND product LIKE '100000/1%'")[0])
                bought,_=call(stream,"OperateMails",74,mail_id=pass_mail,operate_type=5)
                assert bought.status==pb.StatusCode_OK
                card_order,_=call(stream,"CreatePayOrder",75,shop_id=201,grid_id=1)
                assert card_order.status==1451
                cards=amount(uid,127)
                activated,signals=call(stream,"ItemUse",76,item_id=127,num=1)
                assert activated.status==pb.StatusCode_OK and MsgId.MonthCardNotice in signals and amount(uid,127)==cards-1
                replay,_=call(stream,"ItemUse",76,item_id=127,num=1)
                assert replay==activated and amount(uid,127)==cards-1
                month,_=call(stream,"MonthCardReward",77)
                assert month.status==pb.StatusCode_OK
                cash=amount(uid,102)
                xp,_=call(stream,"ActivityBattlePassBuyExp",78,activity_battle_pass_id=10000)
                assert xp.status==pb.StatusCode_OK and xp.total_exp==1000 and amount(uid,102)==cash-50
                replay,_=call(stream,"ActivityBattlePassBuyExp",78,activity_battle_pass_id=10000)
                assert replay==xp and amount(uid,102)==cash-50
                tier=dict(activity_battle_pass_id=10000,level=1)
                for number,free,item in [(79,True,101),(80,False,4200452)]:
                    reward,_=call(stream,"GetActivityBattlePassLevelReward",number,is_get_free_reward=free,**tier)
                    assert reward.status==pb.StatusCode_OK and reward.rewards[0].main_item.item_id==item
                bundle,_=call(stream,"CreatePayOrder",81,shop_id=10000,grid_id=1)
                assert bundle.status==1451
                prior=amount(uid,110)
                staged,_=call(stream,"ActivityGiftReward",82,activity_id=3001,achieve_id=80300101)
                assert staged.status==pb.StatusCode_OK and amount(uid,110)==prior+5
                tickets=amount(uid,104)
                signed,events=call(stream,"ActivitySignIn",83,activity_id=2001,day=1)
                assert signed.status==pb.StatusCode_OK and signed.reward_id==2 and MsgId.PackNotice in events
                assert amount(uid,104)==tickets+2
                replay,_=call(stream,"ActivitySignIn",83,activity_id=2001,day=1)
                assert replay==signed and amount(uid,104)==tickets+2
                future,_=call(stream,"ActivitySignIn",84,activity_id=2001,day=2)
                assert future.status==pb.StatusCode_FAIL
                premium=amount(uid,108)
                wheel,notices=call(stream,"ActivityTurntableDraw",85,activity_id=7001,draw_times=1)
                assert wheel.status==pb.StatusCode_OK and len(wheel.reward_indexes)==1 and MsgId.PackNotice in notices
                assert amount(uid,108)==premium-6
                repeated,_=call(stream,"ActivityTurntableDraw",85,activity_id=7001,draw_times=1)
                assert repeated==wheel and amount(uid,108)==premium-6
                history,_=call(stream,"ActivityTurntableRecord",86,activity_id=7001,page=1)
                assert history.status==pb.StatusCode_OK and history.total_page==1 and [r.index for r in history.records]==list(wheel.reward_indexes)
                dessert,_=call(stream,"ActivityRegularReward",87,activity_id=4008,pool_type=1,param=80400801)
                assert dessert.status==pb.StatusCode_OK and [i.main_item.item_id for i in dessert.rewards]==[170,180,191]
                reloaded,_=call(stream,"ActivityRegularReward",88,activity_id=4008,pool_type=1,param=80400801)
                assert reloaded.status==pb.StatusCode_OK and not reloaded.rewards
                wish,_=call(stream,"ActivityUploadWishTxt",89,activity_id=260326131,txt="星光")
                assert wish.status==pb.StatusCode_OK and wish.txt=="星光"
                for festival in (260326150,260815150):
                    hit,notices=call(stream,"ActivitySandbagHit",90,activity_id=festival,npc_id=10301,hit_count=3)
                    if hit.status==pb.StatusCode_OK:
                        break
                    assert hit.status==pb.StatusCode_Activity_Close
                assert hit.status==pb.StatusCode_OK and hit.hit_count==3 and MsgId.ActivitySandbagDropNotice in notices
                replay,again=call(stream,"ActivitySandbagHit",90,activity_id=festival,npc_id=10301,hit_count=3)
                assert replay==hit and MsgId.ActivitySandbagDropNotice not in again
                first,notices=call(stream,"ActivitySandbagReward",91,activity_id=festival,reward_type=0,seq_list=[1])
                assert first.status==pb.StatusCode_OK and first.rewards and MsgId.PackNotice in notices
                assert query(f"SELECT sum(hits) FROM of_native_sandbag_days WHERE uid={uid}")==["3"]
                assert query(f"SELECT count(*) FROM of_native_sandbag_boxes WHERE uid={uid} AND used")==["1"]
                start=amount(uid,104)
                draw,notifications=call(stream,"Gacha",15,gacha_id=2000,is_single=False)
                assert draw.status==pb.StatusCode_OK and len(draw.items)==10 and MsgId.PackNotice in notifications
                replay,notifications=call(stream,"Gacha",15,gacha_id=2000,is_single=False)
                assert replay==draw and MsgId.PackNotice not in notifications
                # Submit a different real ten-pull, then deliberately never read its response.
                request=pb.GachaReq(gacha_id=2000,is_single=False)
                stream.sendall(encode(MsgId.GachaReq,request.SerializeToString(),16))
                deadline=monotonic()+10
                while query("SELECT count(*) FROM of_native_econ_recruit_log")!=["20"]:
                    if monotonic()>deadline: raise AssertionError("unread operation did not commit")
                    sleep(.01)
                original=query("SELECT encode(reply,'hex') FROM of_native_econ_recruit_receipts WHERE packet=16")[0]
                assert amount(uid,104)==start-20
        from dataclasses import asdict
        from realm_rules import RealmRules
        local_rules=json.dumps(asdict(RealmRules(activity_fragment_percent=100,activity_fragment_quantity=3)))
        query(f"INSERT INTO of_native_rules VALUES(true,'{local_rules}') ON CONFLICT(singleton) DO UPDATE SET settings=excluded.settings")
        with serve():
            # A server restart does not turn an authenticated resume chain into a fresh purchase.
            restored=post("launch",{"slot":slot,"resume":access["resume"]})
            stream,same=entered(restored["ticket"],True)
            assert same==uid
            with closing(stream):
                got,notices=call(stream,"Gacha",16,gacha_id=2000,is_single=False)
                assert got==pb.GachaRsp.FromString(bytes.fromhex(original)) and MsgId.PackNotice not in notices
                assert query("SELECT count(*) FROM of_native_econ_recruit_log")==["20"] and amount(uid,104)==start-20
                old,_=call(stream,"OperateMails",26,mail_id=1,operate_type=5)
                assert old.status==421
                invite_code=query(f"SELECT code FROM of_native_referral_codes WHERE owner={uid} AND event=6001")[0]
                promoter=query(f"SELECT event FROM of_native_referral_codes WHERE owner={uid} AND (event & 4294967295) IN (260326160,260815160) ORDER BY event DESC LIMIT 1")[0]
                recall_code=query(f"SELECT code FROM of_native_referral_codes WHERE owner={uid} AND event={int(promoter)}")[0]
                guest_user={"username":"returning-wire","password":secrets.token_urlsafe(24)}
                def guest_ticket(action):
                    account=post(action,guest_user)
                    return post("launch",{"slot":account["slot"],"ticket":account["ticket"]})["ticket"]
                guest,guest_id=entered(guest_ticket("register"))
                with closing(guest):
                    attempted,_=call(guest,"RecallCodeUse",60,code=recall_code)
                    assert attempted.status==pb.StatusCode_ACTIVITY_INVITE_NOT_OPEN
                    award,_=call(guest,"InviteCodeUse",61,code=invite_code)
                    assert award.status==pb.StatusCode_OK and {r.main_item.item_id:r.main_item.base_item.num for r in award.rewards}=={104:1,102:30,101:5000}
                    again,_=call(guest,"InviteCodeUse",61,code=invite_code)
                    assert again==award
                    prior,_=call(guest,"InviteCodeUse",62,code=invite_code)
                    assert prior.status==pb.StatusCode_INVITE_CODE_ALREADY_FILLED
                    from rust_native_life import exercise, pets, archaeology, restaurant, collections, gathering, ground, wishes
                    exercise(pb,MsgId,guest,guest_id,call,query,amount,args.legacy/"resources")
                    selected_pet,pet_name=pets(pb,MsgId,guest,stream,guest_id,call,query,amount)
                    archaeology(pb,MsgId,guest,guest_id,call,query,args.legacy/"resources")
                    restaurant(pb,guest,guest_id,call,query,amount)
                    collections(pb,guest,guest_id,call,amount)
                    gathering(pb,guest,guest_id,call,query,args.legacy/"resources")
                    ground(pb,guest,stream,guest_id,call,query)
                    from rust_native_life import timed_effects_and_chest
                    timed_effects_and_chest(pb,MsgId,guest,stream,guest_id,call,query,amount)
                    pending=wishes(pb,stream,guest,uid,guest_id,call,query,amount)
                claimed,_=call(stream,"ActivityInviteRewardClaim",63,activity_id=6001,condition_id=80601001)
                assert claimed.status==pb.StatusCode_OK and claimed.rewards[0].main_item.base_item.num==1000
                for _ in range(50):
                    friends,_=call(stream,"WishListByShopId",67001,shop_id=900,grid_id=4)
                    if friends.info and not friends.info[0].info.is_online:break
                    sleep(.05)
                assert friends.info and not friends.info[0].info.is_online
                paid,_=call(stream,"WishListBuy",67002,player_id=guest_id,info=pending)
                assert paid.status==pb.StatusCode_OK and paid.week_send_count==1
                assert query(f"SELECT count(*) FROM of_native_wish_orders WHERE recipient={guest_id} AND mail=0")==["1"]
                query(f"UPDATE of_native_wish_orders SET closing='2000-01-01 00:00:00' WHERE recipient={guest_id} AND mail=0")
                query(f"UPDATE of_native_referral_presence SET last_seen=extract(epoch FROM now())::bigint-16*86400,until=0 WHERE uid={guest_id}")
                guest,same_guest=entered(guest_ticket("login"))
                with closing(guest):
                    assert same_guest==guest_id
                    assert query(f"SELECT count(*) FROM of_native_wish_orders WHERE recipient={guest_id} AND mail=0")==["0"]
                    outcome=query(f"SELECT encode(m.payload,'hex') FROM of_native_wish_orders o JOIN of_native_econ_mail m ON m.uid=o.recipient AND m.mail_id=o.mail WHERE recipient={guest_id} AND o.grid=4 AND o.shop=900")
                    converted=pb.MailBriefData.FromString(bytes.fromhex(outcome[0]))
                    assert len(converted.items)==1 and converted.items[0].item_id==102 and converted.items[0].num>0
                    print("PASS queued offline gift delivered at real login with expired listing compensated once")
                    saved,_=call(guest,"PlayerMainData",60112)
                    assert saved.pet_instance_id==selected_pet
                    page,_=call(guest,"GetPet",60117,start_index=0,end_index=100)
                    assert any(pet.instance_id==selected_pet and pet.name==pet_name for pet in page.pets)
                    welcomed,_=call(guest,"RecallCodeUse",64,code=recall_code)
                    assert welcomed.status==pb.StatusCode_OK and {r.main_item.item_id:r.main_item.base_item.num for r in welcomed.rewards}=={102:500,125:50}
                referral,_=call(stream,"ActivityRecallRewardClaim",65,activity_id=int(promoter)&0xffffffff,condition_id=80509001)
                assert referral.status==pb.StatusCode_OK and referral.rewards[0].main_item.item_id==5173
                assert query(f"SELECT count(*) FROM of_native_referral_links WHERE owner={uid} AND guest={guest_id}")==["2"]
            _,fresh=new_ticket("login")
            post("launch",{"slot":slot,"resume":restored["resume"]},(400,401,403))
            stream,same=entered(fresh["ticket"])
            assert same==uid
            with closing(stream):
                accepted,notices=call(stream,"Gacha",16,gacha_id=2000,is_single=False)
                assert accepted.status==pb.StatusCode_OK and accepted.info.gacha_times==30 and MsgId.PackNotice in notices
                for page in range(1,7):
                    history,_=call(stream,"GachaRecord",30+page,gacha_id=2000,page=page)
                    assert history.status==pb.StatusCode_OK and history.total_page==6 and len(history.records)==5
                assert amount(uid,104)==start-30
            # Interrupt the next genuine fresh ticket between the committed reservation
            # and ownership activation. Its resume must never inherit the previous buyer.
            _,interrupted=new_ticket("login")
            post("launch",{"slot":slot,"resume":fresh["resume"]},(400,401,403))
            query("""CREATE FUNCTION block_activation() RETURNS trigger LANGUAGE plpgsql AS $$
                     BEGIN RAISE EXCEPTION 'intentional test failure after reservation'; END $$;
                     CREATE TRIGGER test_block BEFORE UPDATE OF epoch ON of_native_players
                     FOR EACH ROW WHEN (NEW.epoch>OLD.epoch) EXECUTE FUNCTION block_activation()""")
            with socket.create_connection(("127.0.0.1",game),timeout=8) as failed:
                request=pb.VerifyLoginTokenReq(login_token=interrupted["ticket"])
                failed.sendall(encode(MsgId.VerifyLoginTokenReq,request.SerializeToString(),1))
                try:
                    head,body=receive(failed)
                except (EOFError,ConnectionError):
                    pass
                else:
                    assert head.msg_id==MsgId.VerifyLoginTokenRsp and pb.VerifyLoginTokenRsp.FromString(body).status!=pb.StatusCode_OK
            assert query(f"SELECT reserved_economic_session<>economic_session AND reservation_epoch>epoch FROM of_native_players WHERE uid={uid}")==["t"]
            assert query("SELECT count(*) FROM of_native_econ_recruit_log")==["30"]
            query("DROP TRIGGER test_block ON of_native_players")
        with serve():
            verified=post("launch",{"slot":slot,"resume":interrupted["resume"]})
            stream,same=entered(verified["ticket"],True)
            assert same==uid
            with closing(stream):
                accepted,notices=call(stream,"Gacha",16,gacha_id=2000,is_single=False)
                assert accepted.status==pb.StatusCode_OK and accepted.info.gacha_times==40 and MsgId.PackNotice in notices
                assert amount(uid,104)==start-40
            assert query("SELECT count(*) FROM of_native_econ_claims")==["5"]
        assert query("SELECT count(*) FROM of_native_econ_gift_receipts")==["5"]
        assert query("SELECT count(*) FROM of_native_econ_recruit_log")==["40"]
        assert query("SELECT count(*) FROM of_native_econ_recruit_receipts")==["4"]
        assert query("SELECT count(DISTINCT epoch) FROM of_native_econ_recruit_receipts WHERE packet=16")==["3"]
    print("Rust TCP economy passed: store offers, monthly activation, season rewards, staged gifts, sign-in, turntable discount and history, daily dessert, anniversary wish, four ten-pulls, reconnect receipt replay and independent accounting.")


if __name__=="__main__":
    parser=ArgumentParser(description=__doc__)
    parser.add_argument("--legacy",type=Path,default=ROOT.parent/"OverField-Server")
    parser.add_argument("--server",type=Path,default=ROOT/"target"/"debug"/("of-game-server.exe" if os.name=="nt" else "of-game-server"))
    cases = parser.add_mutually_exclusive_group()
    cases.add_argument("--equipment-boxes", action="store_true", help="Run the isolated ItemUse equipment-box regression")
    cases.add_argument("--fishing", action="store_true", help="Check fishing tool selection on a restored role")
    run(parser.parse_args())
