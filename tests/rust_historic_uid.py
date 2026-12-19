"""Cold-migrate a realm that assigned role IDs 1 and 2 before public UIDs existed."""
from contextlib import closing,ExitStack
import http.client
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from time import monotonic,sleep
from urllib.parse import urlsplit,urlunsplit
from uuid import uuid4

from archive_retirement import ROOT,connection
from archive_roundtrip import test_ports


def verify(args):
    from local_game_service import LocalGameService
    from local_identity import LocalIdentity
    from test_game_realm import login,join
    from test_native_gacha import call
    from utils import db
    import migrate

    base=os.environ["OFSF_DATABASE_URL"]
    name="native_historic_"+uuid4().hex
    url=urlunsplit(urlsplit(base)._replace(path="/"+name))
    env=dict(os.environ,OFSF_DATABASE_URL=url)
    with ExitStack() as cleanup:
        admin=cleanup.enter_context(connection(base))
        admin("CREATE DATABASE "+name)
        cleanup.callback(admin,"DROP DATABASE "+name+" WITH (FORCE)")
        query=cleanup.enter_context(connection(url))
        tmp=Path(cleanup.enter_context(TemporaryDirectory(prefix="native-historic-")))
        source=tmp/"old"
        source.mkdir()
        identity=LocalIdentity(source/"identity.sqlite3")
        roles=[identity.create_profile(n) for n in ("旧甲","旧乙")]
        game=LocalGameService(identity,source,args.legacy/"resources",port=0)
        game.start()
        try:
            with game.lock,db.conn:
                for role,(slot,_) in enumerate(roles,1):
                    db.conn.execute("INSERT INTO private_slots(player_id,slot) VALUES(?,?)",(role,slot))
                    db.init_player(role)
                    db.conn.execute("UPDATE players SET player_name=? WHERE player_id=?",(identity.profile_name(slot),role))
                db.conn.executemany("INSERT INTO friend(player_id,friend_id,friend_status) VALUES(?,?,2)",[(1,2),(2,1)])
        finally:
            game.stop()
        backup=tmp/"source.zip"
        migrate.backup(source,backup)
        subprocess.run([sys.executable,"-I","-B",str(ROOT/"tools/import_native_backup.py"),"--legacy",str(args.legacy),
                        "--backup",str(backup),"--binary",str(args.binary)],env=env,cwd=tmp,check=True,timeout=120)
        assert query("SELECT uid||':'||source_local_uid FROM of_native_players ORDER BY uid")==["1000001:1","1000002:2"]
        assert query("SELECT owner||':'||other_uid FROM of_native_friends ORDER BY owner")==["1000001:1000002","1000002:1000001"]
        http_port,game_port=test_ports()
        cmd=[str(args.binary),"--resources",str(args.legacy/"resources"),"--http",f"127.0.0.1:{http_port}","--game",f"127.0.0.1:{game_port}"]
        with subprocess.Popen(cmd,env=env) as process:
            try:
                until=monotonic()+60
                while True:
                    try:
                        with closing(http.client.HTTPConnection("127.0.0.1",http_port,timeout=10)) as client:
                            client.request("POST","/local/v1/sessions",json.dumps(dict(slot=roles[0][0],profile_key=roles[0][1])),{"Content-Type":"application/json"})
                            response=client.getresponse()
                            assert response.status==200,response.status
                            ticket=json.loads(response.read())["ticket"]
                            break
                    except OSError:
                        if process.poll() is not None or monotonic()>until:raise
                        sleep(.08)
                peer,_,wire=login(game_port,ticket)
                with closing(peer):
                    main,_=join(peer)
                    assert (wire,main.player_id,main.player_label)==(1000001,)*3
                    assert call(peer,"Friend",452,type=2).info[0].info.player_id==1000002
                    assert call(peer,"FriendSearch",453,search_args="1000002").data.player_id==1000002
                    assert call(peer,"FriendSearch",454,search_args="2").status!=1
            finally:
                process.terminate()
                process.wait(timeout=15)
    print("PASS cold-migrated original private role IDs 1/2, preserved their public wire IDs, cross-role friendships and rejected hidden numeric lookup")
