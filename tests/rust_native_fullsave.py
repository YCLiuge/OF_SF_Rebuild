"""Compare one original and one PG role after a real OFFULLSAVE request."""
from contextlib import closing
from pathlib import Path
import sqlite3
import sys
from tempfile import TemporaryDirectory
sys.path.insert(0,str(Path(__file__).resolve().parent))
from rust_native_tls import connection


# Scene.json, in order for maps 1–5, plaza 9999 and homes 1000–1003.
SCENE_QUESTS = {100021, 102021, 103012, 200141, 200121, 100011, 100094, 200011, 200001, 200133}


def check_scene_quests(quests, pb):
    gates = {q.quest_id: q for q in quests if q.quest_id in SCENE_QUESTS}
    assert gates.keys() == SCENE_QUESTS, SCENE_QUESTS - gates.keys()
    for q in gates.values():
        assert q.status == pb.QuestStatus_Finish and q.complete_count >= 1, q
        assert q.conditions and all(c.status == pb.QuestStatus_Finish and c.progress >= 1
                                    for c in q.conditions), q


def exercise(legacy,player,dsn,pb):
    from local_identity import LocalIdentity
    from local_game_service import LocalGameService
    from test_game_realm import join,login
    from test_native_permanent_codes import redeem
    from test_native_gacha import call
    from test_game_archive import put
    uid=player.player_id
    families=("collection","collected_moons","emotion_moons","achieve_group","achieve_one","badge_achieve","badge_page","treasure_achieve","life_achieve","area_first_unlock")
    def trigger(sock):
        sock.settimeout(45)
        ok,notices=redeem(sock,"OFFULLSAVE",4661)
        assert ok.status==1,ok
        assert any(isinstance(v,pb.AchieveNotice) for v in notices)
        assert any(isinstance(v,pb.QuestNotice) for v in notices)
        assert any(isinstance(v,pb.ReceiveMailNotice) and "卡顿" in v.mail.content for v in notices)
        assert redeem(sock,"OFFULLSAVE",4661)==(ok,[])
        assert redeem(sock,"OFFULLSAVE",4662)[0].status==891
        return notices
    with TemporaryDirectory(prefix="original-full-save-") as path:
        state=Path(path);identity=LocalIdentity(state/"identity.sqlite3")
        source=LocalGameService(identity,state,legacy/"resources",port=0);source.start()
        try:
            slot,key=identity.create_profile("全解参照")
            sock,_,ref=login(source.port,identity.issue_ticket(slot,key))
            with closing(sock):
                join(sock)
                with closing(sqlite3.connect(state/"game.sqlite")) as original:
                    initial_ach={(k,pb.Achieve.FromString(raw).count) for k,raw in original.execute("SELECT achieve_id,achieve_blob FROM achieve WHERE player_id=?",(ref,))}
                trigger(sock)
                with closing(sqlite3.connect(state/"game.sqlite")) as db:
                    def values(sql):
                        return {tuple(row) for row in db.execute(sql,(ref,))}
                    old={
                        "collections":values("SELECT item_id,collection_type,hex(item_blob) FROM collections WHERE player_id=?"),
                        "challenges":values("SELECT scene_id,challenge_id,hex(challenge_blob) FROM challenges WHERE player_id=?"),
                        "claims":{(k,int(v)) for k,v in values("SELECT system,key FROM claimed_rewards WHERE player_id=?") if k in families},
                        "markers":{(int(s.split(':')[1]),*(int(n) for n in k.split(':'))) for s,k in values("SELECT ns,k FROM player_kv WHERE player_id=? AND ns LIKE 'map_points:%'")},
                        "boxes":values("SELECT zone,idx,template,hex(data) FROM private_boxes WHERE player_id=? AND dynamic=0 AND zone>0"),
                        "facts":values("SELECT dungeon,kind,point,template FROM private_dungeon_facts WHERE player=?"),
                        "achievements":{(key,pb.Achieve.FromString(raw).count) for key,raw in values("SELECT achieve_id,achieve_blob FROM achieve WHERE player_id=?") if pb.Achieve.FromString(raw).count>0}-initial_ach,
                        "quest-finish":{(k,) for k,raw in values("SELECT quest_id,quest_blob FROM quests WHERE player_id=?") if pb.Quest.FromString(raw).status==pb.QuestStatus_Finish},
                        "chapters":{(k,id) for k,b in values("SELECT chapter_id,chapter_blob FROM chapters WHERE player_id=?") for id in pb.Chapter.FromString(b).rewarded_story_ids},
                    }
        finally:
            source.stop()
    with connection(dsn) as query:
        # Drain delayed login rewards before attributing asynchronous notices to the test request.
        assert call(player.stream,"GetArchiveInfo",4655,key="full-save-fixture-barrier").status==1
        totals=lambda:tuple(query(f"SELECT (SELECT count(*) FROM of_native_{name} WHERE uid={uid})") for name in
            ("permanent_codes","world_collections","journal_quests","journal_chapters","field_boxes","econ_achievements","econ_mail","region_devices","goal_claims"))
        before=totals()
        initial_pg={tuple(map(int,row.split(':'))) for row in query(f"SELECT achievement||':'||count FROM of_native_econ_achievements WHERE uid={uid}")}
        query("CREATE FUNCTION fullsave_fault() RETURNS trigger LANGUAGE plpgsql AS $$BEGIN RAISE EXCEPTION 'injected before receipt mail'; END$$")
        query(f"CREATE TRIGGER fullsave_fault BEFORE INSERT ON of_native_econ_mail FOR EACH ROW WHEN(NEW.uid={uid}) EXECUTE FUNCTION fullsave_fault()")
        fail,notices=redeem(player.stream,"OFFULLSAVE",4661)
        assert fail.status==pb.StatusCode_Item_Get_Fail and not notices,(fail,len(notices))
        assert totals()==before,"last-write fault leaked progress or consumed a receipt"
        query("DROP TRIGGER fullsave_fault ON of_native_econ_mail")
        notices = trigger(player.stream)
        check_scene_quests((q for n in notices if isinstance(n, pb.QuestNotice) for q in n.quests), pb)
        assert list(call(player.stream, "WorldLevelAchieveList", 4663).unlock_world_levels) == list(range(6))
        import json
        def projected(table,*columns):
            return {tuple(json.loads(v)) for v in query("SELECT json_build_array("+",".join(columns)+")::text FROM of_native_"+table+f" WHERE uid={uid}")}
        actual={
            "collections":projected("world_collections","item","kind","upper(encode(payload,'hex'))"),
            "challenges":projected("challenges","scene","point","upper(encode(payload,'hex'))"),
            "claims":{(k,id) for k,id in projected("goal_claims","system","key") if k in families},
            "markers":projected("map_markers","scene","kind","point"),
            "boxes":projected("field_boxes","scene","idx","template","upper(encode(payload,'hex'))"),
            "facts":projected("dungeon_facts","did","kind","point","template"),
            "achievements":{(k,n) for k,n in projected("econ_achievements","achievement","count") if n>0}-initial_pg,
            "quest-finish":{(k,) for k,raw in projected("journal_quests","quest","encode(payload,'hex')") if pb.Quest.FromString(bytes.fromhex(raw)).status==pb.QuestStatus_Finish},
            "chapters":{(k,id) for k,raw in projected("journal_chapters","chapter","encode(payload,'hex')") for id in pb.Chapter.FromString(bytes.fromhex(raw)).rewarded_story_ids},
        }
        for k,v in old.items():
            assert v==actual[k],(k,len(v),len(actual[k]),sorted(v-actual[k])[:4],sorted(actual[k]-v)[:4])
        assert put(player.stream,"BeginnerGuideKey",";9001").value=="1001,1002,1003,9001;" or set(call(player.stream,"GetArchiveInfo",78,key="BeginnerGuideKey").value.rstrip(";").split(","))=={"9001","1001","1002","1003"}
        assert call(player.stream,"GetArchiveInfo",79,key="引导图片_引导界面-拍照引导一").value=="已显示"
    print("PASS OFFULLSAVE original/PG exact row sets, durable packet replay, late transaction rollback and stale guide queue:",{k:len(v) for k,v in old.items()})


def check_old_save(connect, dsn, uid, pb):
    # Simulate an old redeemed journal with one missing and one unfinished SELECTWORLD gate.
    pending = pb.Quest(quest_id=102021, status=pb.QuestStatus_InProgress).SerializeToString().hex()
    with connection(dsn) as sql:
        rows = f"FROM of_native_journal_quests WHERE uid={uid} AND quest IN (100021,102021)"
        sql(f"DELETE FROM of_native_journal_quests WHERE uid={uid} AND quest=100021")
        sql(f"UPDATE of_native_journal_quests SET payload=decode('{pending}','hex') WHERE uid={uid} AND quest=102021")
        assert sql("SELECT quest " + rows) == ["102021"]
        restored, main = connect(False)
        assert restored.player_id == uid
        check_scene_quests(main.quest_detail.quests, pb)
        saved = [pb.Quest.FromString(bytes.fromhex(v)) for v in sql("SELECT encode(payload,'hex') " + rows)]
        assert {q.quest_id for q in saved if q.status == pb.QuestStatus_Finish} == {100021, 102021}
        restored.stream.close()
    print("PASS old OFFULLSAVE repairs both SELECTWORLD gates in login data and storage")


def check_live_marker(sock, main, pb):
    from private_story_catalog import catalog
    from test_native_gacha import call
    from test_native_permanent_codes import redeem

    assert main.world_level == 0 and list(call(sock, "WorldLevelAchieveList", 4669).unlock_world_levels) == [0]
    assert not any(q.quest_id in SCENE_QUESTS and q.status == pb.QuestStatus_Finish for q in main.quest_detail.quests)
    assert call(sock, "ChangeSceneChannel", 4670, scene_id=9999).status == pb.StatusCode_OK
    active = call(sock, "AcceptQuest", 4671, quest_type=pb.EQuestType_MainQuest, quest_id=1000001)
    assert active.status == pb.StatusCode_OK and active.quest.quest_id == 100011
    assert active.quest.status == pb.QuestStatus_InProgress

    reply, notices = redeem(sock, "OFFULLSAVE", 4672)
    assert reply.status == pb.StatusCode_OK
    main_steps = {step for _, _, steps in catalog().values() for step in steps}
    changed = {q.quest_id: q.status for frame in notices if isinstance(frame, pb.QuestNotice)
               for q in frame.quests if q.quest_id in main_steps}
    expected = (SCENE_QUESTS & main_steps) | {active.quest.quest_id}
    assert changed == dict.fromkeys(expected, pb.QuestStatus_Finish), changed
    print("PASS ordinary role stays locked until OFFULLSAVE closes the active marker and opens maps live")


if __name__=="__main__":
    import argparse,os,sys,secrets
    from contextlib import ExitStack
    from urllib.parse import urlsplit,urlunsplit
    from uuid import uuid4
    from rust_native_tls import ROOT,of_rebuild,serving,test_ports,http_json
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary",type=Path,required=True)
    p.add_argument("--legacy",type=Path,default=ROOT.parent/"OverField-Server")
    p.add_argument("--dye",action="store_true")
    p.add_argument("--world",action="store_true")
    p.add_argument("--pin",action="store_true")
    p.add_argument("--plaza",action="store_true")
    p.add_argument("--roster", action="store_true")
    args=p.parse_args();args.legacy=args.legacy.resolve();args.binary=args.binary.resolve(strict=True);args.manager=args.plaza;args.package=None
    of_rebuild.load_legacy(args.legacy);sys.path.insert(0,str(args.legacy/"tests"))
    from local_game_service import pb,MsgId
    from local_game_wire import encode,receive
    from local_identity import LocalIdentity
    from player_tls_channels import PlayerTlsChannels
    from remote_password import RemotePassword
    from test_game_realm import join
    from test_native_player_gateway import certificates
    with ExitStack() as stack:
        original=os.environ["OFSF_DATABASE_URL"];admin=stack.enter_context(connection(original));db="offull_"+uuid4().hex
        admin("CREATE DATABASE "+db);stack.callback(admin,"DROP DATABASE "+db+" WITH (FORCE)")
        dsn=urlunsplit(urlsplit(original)._replace(path="/"+db));tmp=Path(stack.enter_context(TemporaryDirectory(prefix="native-world-")))
        cert=certificates(tmp);ports=test_ports(4);game,http,public,manager=ports
        admin_token=secrets.token_urlsafe(24)
        stack.enter_context(serving(args,dsn,cert,ports,False,admin_token))
        tls=PlayerTlsChannels(f"https://localhost:{public}",str(cert/"ca.pem"),account_port=http,game_port=game)
        old=RemotePassword(LocalIdentity(tmp/"client.sqlite"),tls,http,game)
        pw=secrets.token_urlsafe(24)
        def connect(new,name="full-state"):
            with tls.open(http) as stream:
                status,body=http_json(stream,"POST","/local/v1/accounts/"+("register" if new else "login"),dict(username=name,nickname="FullProbe" if name=="full-state" else name,password=pw))
                assert status in (200,201),status
            peer=stack.enter_context(old.connect(old.reserve(body["slot"],body["ticket"])))
            request = pb.PlayerLoginReq(is_reconnect=True, resource_version="5000-01-01-00-00-00" if args.roster else "")
            peer.stream.sendall(encode(MsgId.PlayerLoginReq,request.SerializeToString(),2))
            h,b=receive(peer.stream);assert h.msg_id==MsgId.PlayerLoginRsp and pb.PlayerLoginRsp.FromString(b).status==1
            main,_=join(peer.stream);return peer,main
        peer,_=connect(True)
        if args.plaza:
            from rust_native_plaza import exercise as plaza
            plaza(args.legacy,peer,dsn,pb,connect)
            from http.client import HTTPConnection
            import json
            with closing(HTTPConnection('127.0.0.1',manager,timeout=8)) as m:
                m.request('GET','/admin/v1/operations/realm.telemetry',headers={'Authorization':'Bearer '+admin_token})
                r=m.getresponse();assert r.status==200,r.status
                counts=json.loads(r.read())['result']['plaza_requests'];assert len(counts)==12 and all(v['requests']>0 for v in counts),counts
            print('PASS authenticated management telemetry names all 12 exercised national plaza requests')
        elif args.world or args.pin:
            from rust_native_investigation import world, pin
            if args.world:world(args.legacy,peer,dsn,pb,connect)
            if args.pin:pin(peer,dsn,pb,connect)
        elif args.dye:
            from rust_native_dye import exercise as dye
            dye(args.legacy,peer,dsn,pb,connect)
        elif args.roster:
            from rust_native_warehouse import exercise, check_roster_rewards
            exercise(args.legacy, peer, dsn, pb)
            check_roster_rewards(args.legacy, peer, dsn, pb, connect)
        else:
            exercise(args.legacy,peer,dsn,pb)
            peer.stream.close()
            again,main=connect(False)
            from test_native_permanent_codes import check_story_snapshot
            from test_native_gacha import call
            check_story_snapshot(main)
            check_scene_quests(main.quest_detail.quests, pb)
            assert main.world_level == 0 and list(call(again.stream, "WorldLevelAchieveList", 94).unlock_world_levels) == list(range(6))
            assert 11001001 in call(again.stream,"GetCollectMoonInfo",92,scene_id=1).collected_moon_ids
            medals=call(again.stream,"GetCharacterAchievementList",93,character_id=101001)
            assert medals.rewarded_id_lst and set(medals.rewarded_id_lst)=={m.achieve_id for m in medals.character_achievement_lst}
            print("PASS restored main journal, original moon info and character medal list over TLS")
            again.stream.close()
            check_old_save(connect, dsn, peer.player_id, pb)
            marker,ordinary=connect(True,"marker-probe")
            check_live_marker(marker.stream,ordinary,pb)
            from native_prayer_progress import exercise as prayer_progress
            prayer_progress(connect, dsn, pb)
            from native_life_tasks import exercise as life_tasks
            life_tasks(connect, dsn, pb)
            from native_story_runes import exercise as story_runes
            story_runes(connect, dsn, pb)
            from native_owned_runes import exercise as owned_runes
            owned_runes(connect, dsn, pb)
