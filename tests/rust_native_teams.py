"""Verify team authority, concurrent admissions and persistent membership over native sockets."""
from argparse import ArgumentParser
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager
from dataclasses import asdict
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
from tempfile import TemporaryFile
from time import monotonic,sleep
from urllib.parse import urlsplit,urlunsplit
from uuid import uuid4
from archive_retirement import ROOT,connection
from archive_roundtrip import test_ports
from of_rebuild import load_legacy


def run(args):
    load_legacy(args.legacy)
    sys.path.insert(0,str(args.legacy/"tests"))
    from test_game_realm import login,join,next_msg,pb,MsgId
    from test_native_gacha import call
    from realm_rules import RealmRules
    base=os.environ["OFSF_DATABASE_URL"];name="native_team_"+uuid4().hex
    dsn=urlunsplit(urlsplit(base)._replace(path="/"+name));game,http=test_ports()
    env=dict(os.environ,OFSF_DATABASE_URL=dsn,OF_ACCOUNT_REGISTRATION="open",OFSF_REQUIRE_ACCOUNT_CHALLENGE="0")
    profiles=[dict(username="teams-"+k,nickname=k,password=secrets.token_urlsafe(24)) for k in ("captain","member","guest","observer")]

    @contextmanager
    def serving(resources=None):
        with TemporaryFile() as log:
            proc=subprocess.Popen([str(args.server),"--game",f"127.0.0.1:{game}","--http",f"127.0.0.1:{http}","--resources",str(resources or args.legacy/"resources")],env=env,stdout=log,stderr=subprocess.STDOUT)
            try:
                until=monotonic()+90
                while monotonic()<until and proc.poll() is None:
                    try:
                        with closing(HTTPConnection("127.0.0.1",http,timeout=2)) as c:
                            c.request("GET","/healthz")
                            if c.getresponse().status==200:break
                    except OSError:sleep(.1)
                else:raise AssertionError(("server startup",proc.poll()))
                yield
            except BaseException:
                log.seek(0);print(log.read()[-3000:].decode(errors="replace"),file=sys.stderr);raise
            finally:
                proc.terminate();proc.wait(timeout=20)
    def post(kind,data):
        with closing(HTTPConnection("127.0.0.1",http,timeout=35)) as c:
            c.request("POST","/local/v1/accounts/"+kind,json.dumps(data).encode(),{"Content-Type":"application/json"})
            r=c.getresponse();assert r.status in (200,201),(kind,r.status);return json.load(r)
    def character(i,new):
        data=post("register" if new else "login",profiles[i]);t=post("launch",{"slot":data["slot"],"ticket":data["ticket"]})
        c,_,uid=login(game,t["ticket"],reconnect=True);main,snap=join(c);return c,uid,main
    def op(c,name,**kw):return call(c,name,31,**kw)
    def create(c,name="team"):return op(c,"MPTeamCreate",team_name=name,mode_id=1001,sub_mode_id=100101,character_id=101001)
    def accept(c,team):return op(c,"MPTeamJoin",team_id=team,character_id=101001)
    def invite(c,uid,status=1):assert op(c,"MPTeamInvite",target_id=uid).status==status
    with connection(base) as admin:
        admin("CREATE DATABASE "+name)
        try:
            with connection(dsn) as sql:
                if args.personal_cold:
                    from rust_personal_cold import verify
                    verify(http,game,sql,serving,args.legacy,args.server,env)
                    return
                cfg=asdict(RealmRules());cfg.update(mp_team_members=2,mp_team_name_length=6,mp_team_limit=1)
                if args.courses:cfg.update(mp_team_members=6,mp_team_limit=2,enable_collapse_rooms=1)
                if args.field:cfg.update(monster_gift_percent=100)
                sql("CREATE TABLE of_native_rules(singleton boolean PRIMARY KEY CHECK(singleton),settings text NOT NULL)")
                sql("INSERT INTO of_native_rules VALUES(true,'"+json.dumps(cfg)+"')")
                if args.personal_world:
                    from rust_personal_world import verify
                    verify(http,game,sql,serving,args.legacy)
                    return
                if args.personal:
                    from rust_personal_import import verify
                    verify(http,game,sql,serving,args.legacy)
                    return
                if args.jobs:
                    from rust_native_jobs import verify
                    verify(character,sql,serving,args.legacy)
                    return
                if args.field:
                    from rust_native_overworld import verify
                    verify(character,sql,serving)
                    return
                if args.arena:
                    from rust_native_arena import verify
                    verify(character,sql,args.legacy,serving)
                    return
                if args.courses:
                    from rust_native_courses import courses
                    with serving():courses(character,sql,args.legacy)
                    return
                with serving():
                    a,leader,_=character(0,True);b,second,bmain=character(1,True);c,third,cmain=character(2,True)
                    with a,b,c:
                        assert create(a,"１２３").status==1604
                        assert create(a,"超过最大六字限制").status==1603
                        assert create(a,"<队伍>").status==1605
                        d=create(a,"同行");assert d.status==1,d
                        team=d.team_detail.base.team_id
                        assert d.team_detail.base.max_members==2 and d.team_detail.members.leader==leader
                        assert set(d.team_detail.members.members)=={leader}
                        assert create(b).status==1637 and accept(c,team).status==1637
                        assert op(c,"MPTeamInfo",team_id=team).status==1608
                        invite(a,second)
                        assert next_msg(b,MsgId.MPTeamInviteNotice,pb.MPTeamInviteNotice).inviter==leader
                        sql(f"UPDATE of_native_mp_invites SET expires=0 WHERE player={second}")
                        assert accept(b,team).status==1637
                        invite(a,second);invite(a,third)
                        with ThreadPoolExecutor(max_workers=2) as threads:
                            f=[threads.submit(accept,x,team) for x in (b,c)]
                            results=[i.result().status for i in f]
                        assert sorted(results)==[1,1610],results
                        if results[0]==1:member,mid,visitor,vid,roster,rest=b,second,c,third,bmain,2
                        else:member,mid,visitor,vid,roster,rest=c,third,b,second,cmain,1
                        assert op(member,"MPTeamDismiss").status==1609
                        assert op(member,"MPTeamRename",new_name="拒绝").status==1609
                        assert op(member,"MPSwapCharacter",character_id=101001).status==1617
                        cid=next(x.character_id for x in roster.characters if x.character_id!=101001)
                        swap=op(member,"MPSwapCharacter",character_id=cid);assert swap.new_info.character.character_id==cid
                        assert op(a,"MPTeamInfo").team_detail.members.members[mid].player_info.character.character_id==cid
                        assert op(a,"MPTeamRename",new_name="花园同行").status==1
                        assert next_msg(member,MsgId.MPTeamRenameNotice,pb.MPTeamRenameNotice).team_name=="花园同行"
                        assert op(a,"MPTeamGameModeChange",mode_id=1002,sub_mode_id=100201).status==1
                        assert op(a,"MPTeamKickMember",target_id=mid).target_id==mid
                        assert next_msg(member,MsgId.MPTeamPlayerKickedNotice,pb.MPTeamPlayerKickedNotice).team_id==team
                        invite(a,mid,1616)
                        assert accept(visitor,team).status==1
                        assert op(a,"MPTeamQuit").team_id==team
                        assert op(visitor,"MPTeamInfo").team_detail.members.leader==vid
                with serving():
                    captain,uid,_=character(rest,False);a,leader,_=character(0,False)
                    with captain,a:
                        saved=next_msg(captain,MsgId.PlayerMPGameNotice,pb.PlayerMPGameNotice).m_p_team
                        assert saved.base.team_name=="花园同行" and saved.members.leader==uid
                        invite(captain,leader);assert accept(a,team).status==1
                        assert op(captain,"MPTeamDismiss").status==1
                        assert next_msg(a,MsgId.MPTeamDismissNotice,pb.MPTeamDismissNotice).team_id==team
                        assert op(a,"MPTeamInfo").status==1608 and create(a).team_detail.base.team_id>team
                        assert op(a,"MPTeamQuit").status==1
                        for table in ("teams","members","invites","kicks"):assert sql("SELECT count(*) FROM of_native_mp_"+table)==["0"]
        finally:
            admin("DROP DATABASE "+name+" WITH (FORCE)")
    print("PASS real Rust TCP multiplayer: 3 users, concurrent final slot, durable team and captain, invitations, cooldown, role/mode updates, restart and disband")


if __name__=="__main__":
    args=ArgumentParser(description=__doc__)
    args.add_argument("--personal-cold",action="store_true",help="Restore unsealed original import journals and pending previews")
    args.add_argument("--personal",action="store_true",help="Compare launcher personal imports and undo to the original service")
    args.add_argument("--personal-world",action="store_true",help="Compare world snapshots and sealed map/history repairs to the original service")
    args.add_argument("--jobs",action="store_true",help="Exercise national daily job cards and weekly bonus claims")
    args.add_argument("--field",action="store_true",help="Exercise national overworld flags, puzzles, chests, encounters and voices")
    args.add_argument("--arena",action="store_true",help="Exercise timed field challenges and Boss Rush with restart and season rollover")
    args.add_argument("--courses",action="store_true",help="Exercise multiplayer courses on four native sockets")
    args.add_argument("--legacy",type=Path,default=ROOT.parent/"OverField-Server")
    args.add_argument("--server",type=Path,default=ROOT/"target/debug/of-game-server.exe")
    run(args.parse_args())
