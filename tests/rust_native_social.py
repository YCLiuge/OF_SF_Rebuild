"""Exercise a pair of original clients, PG friendship state, and a real out-of-process Mod."""
from argparse import ArgumentParser
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, ExitStack
from hashlib import sha256
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import secrets
import socket
import struct
import subprocess
import sys
from tempfile import TemporaryDirectory, TemporaryFile
from time import monotonic, sleep
from urllib.parse import urlsplit, urlunsplit
from uuid import uuid4

sys.path.insert(0,str(Path(__file__).resolve().parent))
from archive_retirement import ROOT, connection
from archive_roundtrip import of_rebuild,test_ports

def exact(stream,n):
    result=bytearray()
    while len(result)<n:
        part=stream.recv(n-len(result))
        if not part: raise EOFError("Mod framing")
        result.extend(part)
    return bytes(result)

def run(args):
    of_rebuild.load_legacy(args.legacy)
    sys.path.insert(0,str(args.legacy/"tests"))
    from test_game_realm import login,join,pb,MsgId,encode,receive
    game,api=test_ports()
    base=os.environ["OFSF_DATABASE_URL"]
    db="social_"+uuid4().hex
    dsn=urlunsplit(urlsplit(base)._replace(path="/"+db))
    counter=iter(range(8,999))
    def post(action,data):
        with closing(HTTPConnection("127.0.0.1",api,timeout=10)) as conn:
            conn.request("POST","/local/v1/accounts/"+action,json.dumps(data).encode(),{"Content-Type":"application/json"})
            r=conn.getresponse()
            assert r.status in (200,201),r.status
            return json.load(r)
    def rpc(sock,kind,packet=None,**fields):
        n=next(counter) if packet is None else packet
        request=getattr(pb,kind+"Req")(**fields)
        sock.sendall(encode(getattr(MsgId,kind+"Req"),request.SerializeToString(),n))
        for _ in range(200):
            head,body=receive(sock)
            if head.msg_id==getattr(MsgId,kind+"Rsp") and head.packet_id==n:
                return getattr(pb,kind+"Rsp").FromString(body)
        raise AssertionError(kind)
    with ExitStack() as outer:
        op=outer.enter_context(connection(base));op("CREATE DATABASE "+db)
        outer.callback(op,"DROP DATABASE "+db+" WITH (FORCE)")
        query=outer.enter_context(connection(dsn))
        folder=Path(outer.enter_context(TemporaryDirectory()))
        mod=outer.enter_context(closing(socket.socket()))
        mod.bind(("127.0.0.1",0));mod.listen(1);mod.settimeout(12)
        manifest=folder/"mods.json"
        manifest.write_text(json.dumps([{"request":60001,"response":60002,"listen":"127.0.0.1:"+str(mod.getsockname()[1])}]))
        env=dict(os.environ,OFSF_MODS=str(manifest),OFSF_DATABASE_URL=dsn,OF_ACCOUNT_REGISTRATION="open")
        log=outer.enter_context(TemporaryFile())
        server=subprocess.Popen([str(args.binary),"--game",f"127.0.0.1:{game}","--http",f"127.0.0.1:{api}",
                                 "--resources",str(args.legacy/"resources"),"--pg-connections","4"],env=env,stdout=log,stderr=subprocess.STDOUT)
        def stop():
            server.terminate();server.wait(timeout=15)
        outer.callback(stop)
        until=monotonic()+45
        while True:
            try:
                with socket.create_connection(("127.0.0.1",api),timeout=.4):break
            except OSError:
                if monotonic()>until or server.poll() is not None:
                    log.seek(0);raise RuntimeError(log.read().decode(errors="replace")[-1200:])
                sleep(.06)
        def player(username,nickname):
            reg=post("register",dict(username=username,nickname=nickname,password=secrets.token_urlsafe(18)))
            assert reg["created"]
            grant=post("launch",dict(slot=reg["slot"],ticket=reg["ticket"]))
            sock,_,uid=login(game,grant["ticket"])
            outer.enter_context(closing(sock));join(sock);return sock,uid
        a,alice=player("social-alice","Straße")
        b,bob=player("social-bob","好友乙")
        # Four PG connections select one settings worker. Hold Alice's key
        # until Bob's full SET/GET has returned through that very same worker.
        for sock in (a,b):
            assert rpc(sock,"SetArchiveInfo",key="ui.density",value="base").status==1
        # Occupy both permitted fallback connections. A third role can write
        # both new and existing keys while the two original row locks remain.
        c,carol=player("social-carol","好友丙")
        assert rpc(c,"SetArchiveInfo",key="ui.density",value="base").status==1
        with connection(dsn) as holder, ThreadPoolExecutor(2) as workers:
            holder("BEGIN")
            holder(f"SELECT 1 FROM of_native_archive WHERE uid IN ({alice},{bob}) AND key=convert_to('ui.density','UTF8') FOR UPDATE")
            held=[workers.submit(rpc,s,"SetArchiveInfo",key="ui.density",value="locked") for s in (a,b)]
            try:
                limit=monotonic()+5
                while query("SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock' AND query LIKE 'SELECT of_native_set_preference%'")!=["2"]:
                    assert monotonic()<limit,"two fallback transactions did not reach their locks"
                    sleep(.01)
                assert rpc(c,"SetArchiveInfo",key="ui.density",value="other").status==1
                assert rpc(c,"SetArchiveInfo",key="mod.new.setting",value="created").status==1
                assert rpc(c,"GetArchiveInfo",key="ui.density").value=="other"
                assert rpc(c,"GetArchiveInfo",key="mod.new.setting").value=="created"
                assert all(not f.done() for f in held)
            finally:
                holder("COMMIT")
            assert all(f.result().status==1 for f in held)
        with connection(dsn) as holder,ThreadPoolExecutor(1) as executor:
            holder("BEGIN")
            holder(f"SELECT 1 FROM of_native_archive WHERE uid={alice} AND key=convert_to('ui.density','UTF8') FOR UPDATE")
            blocked=executor.submit(rpc,a,"SetArchiveInfo",key="ui.density",value="alice")
            try:
                deadline=monotonic()+6
                while query("""SELECT EXISTS(SELECT FROM pg_stat_activity WHERE datname=current_database()
                      AND wait_event_type='Lock' AND query LIKE 'SELECT of_native_set_preference%')""")!=["t"]:
                    assert monotonic()<deadline,"busy key never entered isolated transaction"
                    sleep(.02)
                assert rpc(b,"SetArchiveInfo",key="ui.density",value="bob").status==1
                assert rpc(b,"GetArchiveInfo",key="ui.density").value=="bob" and not blocked.done()
            finally:
                holder("COMMIT")
            assert blocked.result().value=="alice"
        with connection(dsn) as holder:
            holder("BEGIN")
            holder(f"SELECT 1 FROM of_native_archive WHERE uid={alice} AND key=convert_to('ui.density','UTF8') FOR UPDATE")
            try:
                started=monotonic()
                assert rpc(a,"SetArchiveInfo",key="ui.density",value="unexpected").status==2
                assert 4.5 < monotonic()-started < 10
            finally:
                holder("ROLLBACK")
            assert rpc(a,"GetArchiveInfo",key="ui.density").value=="alice"
            assert query(f"SELECT convert_from(value,'UTF8') FROM of_native_archive WHERE uid={alice} AND key=convert_to('ui.density','UTF8')")==["alice"]
        digest="~ofn1-"+sha256("of-private-name-v1\0strasse".encode()).hexdigest()
        full_width_uid=str(alice).translate(str.maketrans("0123456789","０１２３４５６７８９"))
        for k in (digest,"STRASSE",str(alice),f"  {full_width_uid}\u3000"):
            hit=rpc(b,"FriendSearch",search_args=k)
            assert hit.status==1 and hit.data.nick_name=="Straße" and hit.data.is_online
        for k in ("4294967296", "查无此人"):
            miss=rpc(b,"FriendSearch",search_args=k)
            assert miss.status==pb.StatusCode_PLAYER_NOT_FOUND and not miss.HasField("data")
        assert rpc(b,"FriendSearch",search_args=" \t ").status==pb.StatusCode_BAD_REQ
        assert rpc(c,"ChangeNickName",nick_name="000000543210").status==pb.StatusCode_OK
        assert rpc(b,"FriendSearch",search_args="000000543210").data.player_id==carol
        assert rpc(c,"ChangeNickName",nick_name=str(alice)).status==pb.StatusCode_OK
        assert rpc(b,"FriendSearch",search_args=str(alice)).data.player_id==alice
        assert rpc(a,"ChangePhoneBackground",phone_background=8055).status==1332
        assert rpc(a,"ChangePhoneBackground",phone_background=8001).phone_background==8001
        assert rpc(a,"ChangePhoneCase",phone_case=7001).phone_case==7001
        assert rpc(a,"UpdatePlayerAppearance",appearance=pb.PlayerAppearance()).status==1
        assert rpc(a,"UpdateTeam",char1=101002,char2=101002).status==3
        assert rpc(a,"UpdateTeam",char1=101002,char2=101001).status==1
        social=rpc(b,"OtherPlayerInfo",player_id=alice).other_info
        assert (social.phone_background,social.phone_case,social.character_id)==(8001,7001,101002)
        with ThreadPoolExecutor(2) as threads:
            one=threads.submit(rpc,a,"FriendAdd",player_id=bob)
            two=threads.submit(rpc,b,"FriendAdd",player_id=alice)
            statuses=(one.result().status,two.result().status)
        assert sorted(statuses)==[1,791],statuses
        receiver,requester=(b,alice) if statuses[0]==1 else (a,bob)
        assert rpc(receiver,"Friend",type=1).info[0].info.player_id==requester
        assert rpc(receiver,"FriendHandle",player_id=requester,is_agree=True).status==1
        assert rpc(a,"Friend",type=2).info[0].info.player_id==bob
        grant=pb.MailBriefData(mail_id=225)
        for item,quantity in ((1501,4),(190,10),(1101,5),(31101,20),(270,4),(205,6),(1,375)):
            grant.items.add(item_id=item,num=quantity)
        raw=grant.SerializeToString().hex()
        query(f"INSERT INTO of_native_econ_mail(uid,mail_id,payload) VALUES({alice},225,decode('{raw}','hex'))")
        assert rpc(a,"OperateMails",operate_type=5,mail_id=225).status==1
        for _ in range(2):
            gift=rpc(a,"UseItemFriendIntimacy",packet=976,friend_id=bob,item_id=1501)
            assert gift.status==1 and gift.intimacy==5
        assert rpc(b,"OtherPlayerInfo",player_id=alice).friend_intimacy==5
        assert query("SELECT used FROM of_native_friend_gifts")==["1"]
        for _ in range(2):
            lvl=rpc(a,"CharacterLevelUp",packet=977,char_id=101001,nums=[1])
            assert lvl.status==1 and lvl.level==2 and lvl.exp==0,lvl
        skill=rpc(a,"CharacterSkillLevelUp",char_id=101001,skill_id=1010700)
        assert skill.status==1 and skill.skill.skill_level==2,skill
        assert rpc(a,"CharacterLevelBreak",char_id=101001).status==3
        for star in (1,2,3,4,5):
            improved=rpc(a,"CharacterStarUp",packet=850+star,char_id=101001)
            assert improved.status==1 and improved.star==star,improved
        # 1+3+5+6+1 shards bought the stars. The remaining four were exchanged.
        assert len(improved.items)==1 and improved.items[0].main_item.base_item.num>0
        assert rpc(a,"CharacterStarUp",packet=855,char_id=101001)==improved
        assert rpc(a,"CharacterStarUp",char_id=101001).status==13
        def worn_weapon():
            roster=rpc(a,"GetAllCharacterEquip")
            assert roster.status==1
            return next(i.main_item.weapon for i in roster.items if i.main_item.weapon.instance_id==1)
        assert not worn_weapon().is_lock
        assert rpc(a,"LockEquip",instance_id=1,equip_type=1).status==3
        for _ in range(2):
            assert rpc(a,"LockEquip",packet=878,instance_id=1,equip_type=0).status==1
            strength=rpc(a,"WeaponStrength",packet=879,weapon_instance_id=1)
            assert strength.status==1 and strength.strength_level==1,strength
        assert worn_weapon().is_lock and worn_weapon().strength_level==1
        assert rpc(a,"CharacterGatherWeaponUpdate",character_id=101001,weapon_id=1).status==1443
        assert rpc(a,"CharacterGatherWeaponUpdate",character_id=101001,weapon_id=2).status==1
        assert rpc(a,"CharacterGatherWeaponUpdate",character_id=101001,weapon_id=0).status==1
        stone=pb.ItemDetail()
        stone.main_item.item_id=20001
        stone.main_item.item_tag=pb.EBagItemTag_Inscription
        stone.main_item.inscription.inscription_id=20001
        stone.main_item.inscription.level=1
        query(f"INSERT INTO of_native_econ_items(uid,item_key,instance,payload) VALUES({alice},20001,false,decode('{stone.SerializeToString().hex()}','hex')) ON CONFLICT(uid,instance,item_key) DO UPDATE SET payload=excluded.payload")
        inset=rpc(a,"WeaponInscriptionInlaid",packet=880,weapon_instance_id=1,inscription_id=20001)
        assert inset.status==1 and inset.inscriptions[0].weapon_instance_id==1,inset
        moved=rpc(a,"WeaponInscriptionInlaid",packet=880,weapon_instance_id=62,inscription_id=20001)
        assert {w.instance_id:w.inscription1 for w in moved.weapon_instances}=={1:0,62:20001},moved
        assert rpc(a,"WeaponInscriptionInlaid",packet=880,weapon_instance_id=62,inscription_id=20001)==moved
        assert rpc(a,"WeaponInscriptionRemove",weapon_instance_id=62).status==1
        edit=rpc(a,"CharacterEquipUpdate",char_id=101002,equipment_preset=pb.EquipmentPreset(preset_index=1,weapon=1))
        assert edit.status==1 and not edit.items and edit.character[0].equipment_presets[1].weapon==1,edit
        switched=rpc(a,"CharacterEquipPresetSwitch",packet=881,char_id=101002,preset_index=1)
        assert switched.status==1 and switched.preset_index==1,switched
        assert worn_weapon().wearer_id==101002
        assert rpc(a,"CharacterEquipPresetSwitch",packet=881,char_id=101002,preset_index=1)==switched
        assert query(f"SELECT count::text FROM of_native_econ_achievements WHERE uid={alice} AND achievement=60000231")==["1"]
        assert rpc(a,"GetAchieveGroupList").status==1
        book=rpc(a,"GetAchieveOneGroup",group_id=60070000)
        assert book.status==1 and (60070001,2) in [(v.achieve_id,v.count) for v in book.current_group_achieve_info.achieve_lst]
        claimed=rpc(a,"GetOneAchieveAward",achieve_id=60070001)
        assert claimed.status==1 and claimed.rewards,claimed
        assert rpc(a,"GetOneAchieveAward",achieve_id=60070001).status==207
        assert rpc(a,"GetAchieveGroupAward",group_id=60070000).status==2
        again=rpc(a,"GetAchieveOneGroup",group_id=60070000).current_group_achieve_info
        assert 60070001 in again.rewarded_achieve_id_lst
        assert again.finish_achieve_lst==book.current_group_achieve_info.finish_achieve_lst
        assert rpc(a,"SetFriendExtInfo",player_id=bob,data=[pb.SetFriendExtInfoData(type=1,value="旧友")]).status==1
        assert rpc(a,"Friend",type=2).info[0].alias=="旧友"
        assert not rpc(b,"Friend",type=2).info[0].alias
        assert rpc(a,"ChangeSign",sign="私密签名").status==1
        assert rpc(a,"ChangeHideType",packet=987,hide_type=2).hide_value==2
        assert rpc(a,"ChangeHideType",packet=987,hide_type=2).hide_value==2
        assert not rpc(b,"OtherPlayerInfo",player_id=alice).other_info.sign
        assert rpc(a,"OtherPlayerInfo",player_id=alice).other_info.sign=="私密签名"
        assert rpc(a,"FriendBlack",player_id=bob).status==1
        search=rpc(b,"FriendSearch",search_args=str(alice))
        assert search.status==1 and search.friend_status==pb.FriendStatus_BLACK and not search.data.sign
        assert rpc(b,"FriendAdd",player_id=alice).status==790
        assert rpc(b,"SendChatMsg",type=2,player_id=alice,text="test").status==790
        assert rpc(a,"FriendBlack",player_id=bob,is_remove=True).status==1
        assert rpc(b,"FriendAdd",player_id=alice).status==1
        assert query("SELECT count(*) FROM of_native_friends WHERE status=1")==["1"]
        # An unknown extension without a server handler leaves the vanilla channel usable.
        a.sendall(encode(60009,b"unregistered",82))
        assert rpc(a,"PlayerPing",client_time_ms=100).client_time_ms==100
        payload=b"\x00community\xff"
        a.sendall(encode(60001,payload,86))
        with closing(mod.accept()[0]) as accepted:
            uid,cmd,pkt,length=struct.unpack(">IIII",exact(accepted,16))
            assert (uid,cmd,pkt,exact(accepted,length))==(alice,60001,86,payload)
            assert rpc(b,"PlayerPing",client_time_ms=123).client_time_ms==123
            reply=payload[::-1];accepted.sendall(struct.pack(">I",len(reply))+reply)
        for _ in range(200):
            hdr,body=receive(a)
            if hdr.msg_id==60002:
                assert hdr.packet_id==86 and body==reply
                break
        else: raise AssertionError("missing mod reply")
        from native_wallet_cases import check_archive_quota, check_recovery, check_posters, check_prayer
        check_archive_quota(rpc,b,bob,query)
        check_recovery(rpc,b,bob,query,pb)
        check_posters(rpc,b,bob,query,pb)
        check_prayer(rpc,b,bob,query,pb,args.legacy/"resources")
        from native_differential import compare
        same,_=player("native-parity","协议对照")
        compare(same,args.legacy,folder/"reference")
    print("PASS real-client friendship races, names, rosters, visibility, phone and team updates, DM blocking and independent Mod response")

if __name__=="__main__":
    p=ArgumentParser(description=__doc__)
    p.add_argument("--binary",type=Path,default=ROOT/"target/release/of-game-server.exe")
    p.add_argument("--legacy",type=Path,default=ROOT.parent/"OverField-Server")
    run(p.parse_args())
