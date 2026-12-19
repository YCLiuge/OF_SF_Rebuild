"""Exercise a real launcher import across world domains, then seal and selectively merge history."""
from contextlib import closing
from copy import deepcopy
from http.client import HTTPConnection
import json
from pathlib import Path
from tempfile import TemporaryDirectory
from time import monotonic,sleep


def verify(port,game,sql,serving,legacy):
    from save_import_data import project
    from test_native_import_resume import archive
    from test_native_save_import import world
    from test_game_realm import login,join
    from test_native_gacha import call
    from proto import net_pb2 as pb
    from private_dungeons import _table
    from utils import db
    def post(server,op,body):
        with closing(HTTPConnection("127.0.0.1",server,timeout=45)) as c:
            c.request("POST","/local/v1/accounts/"+op,json.dumps(body).encode(),{"Content-Type":"application/json"})
            r=c.getresponse();result=json.load(r);assert r.status in (200,201),(op,r.status,result);return result
    creds={"username":"native-world-probe","password":"personal-import-world-secret","nickname":"世界档案"}
    data=project(archive(1,True));data["identity"]={"public_label":4443456,"nickname":"世界档案甲"}
    stamp=1760976000
    data.update(field_progress={"scene":1,"devices":[[1006,1,4]],"goals":[[1006,10641,3]],
                        "riddles":[400003],"challenges":[[200003,31000]],"collectibles":[[2,10201027,1],[2,10201021,0]]},
        map_history={"points":[[1,49]],"discoveries":[10201027]},
        home=[[1,5042202,[-123,35,456,2],[-20,160,-40,1],2]],
        gather_totals=[[1,0,12],[1,3,42]],achievement_book={"dates":[[60010012,stamp]],"individual":[60010011],"groups":[]},
        badge_tree={"pages":[[1,[3,31],True]],"achievements":[[50101010,1],[50001000,5]],"claimed":[50101010]})
    with TemporaryDirectory() as folder,world(Path(folder),legacy/"resources") as (original,_):
        from private_map_progress import catalog,COLLECTION_TYPES
        _,markers,_=catalog()
        known=_table("CollectionItem","collection_item")
        marker=next(i for i,places in markers.items() if len(places)==1 and places.get(1) in COLLECTION_TYPES and known.get(i,{}).get("new_collection_type")==COLLECTION_TYPES[places[1]])
        data["map_history"]["discoveries"]=[marker]
        char=_table("Character","character")[101001]
        actor_goal=next(a["achieve_i_d"] for a in _table("Character","character_achieve")[char["character_achieve_i_d"]]["achieve_info"] if a["achieve_i_d"])
        data["character_achievements"]=[[101001,[actor_goal],[],[[actor_goal,1]]]]
        auth=post(original,"register",creds);token={"import_ticket":auth["import_ticket"]}
        reference=post(original,"import-preview",{**token,"data":data});assert reference["eligible"]
        post(original,"import-apply",{**token,"preview_id":reference["preview_id"]})
        pid=db.conn.execute("SELECT player_id FROM private_slots WHERE slot=?",(auth["slot"],)).fetchone()[0]
        counters=dict(db.conn.execute("SELECT k,CAST(v AS integer) FROM player_kv WHERE player_id=? AND ns='field_collection_achievements' AND k LIKE '%:%'",(pid,)))
        assert counters
    with serving():
        acc=post(port,"register",creds);t={"import_ticket":acc["import_ticket"]}
        def preview(data):return post(port,"import-preview",{**t,"data":data})
        def apply(preview):return post(port,"import-apply",{**t,"preview_id":preview["preview_id"]})
        uid=int(sql("SELECT uid FROM of_native_players WHERE slot='"+acc["slot"]+"'")[0])
        p=preview(data);assert p["counts"]==reference["counts"],(p["counts"],reference["counts"])
        assert p["identity"]==reference["identity"],(p["identity"],reference["identity"])
        assert p["warnings"][-1]==reference["warnings"][-1] or any("樱庭世界" in s for s in p["warnings"])
        apply(p)
        def check_applied():
            assert sql(f"SELECT scene||':'||area FROM of_native_region_devices WHERE uid={uid}") == ["1:1006"]
            assert sql(f"SELECT progress FROM of_native_scoped_area_goals WHERE goal=10641 AND uid={uid}") == ["3"]
            assert sql(f"SELECT points FROM of_native_map_progress WHERE uid={uid} AND scene=1")==["49"]
            assert sql(f"SELECT points FROM of_native_home_furniture WHERE player={uid} AND item=5042202")
            assert sql(f"SELECT total FROM of_native_gather_counts WHERE uid={uid} AND place=1 AND kind=3")==["42"]
            assert sql(f"SELECT finished FROM of_native_achievement_dates WHERE uid={uid} AND achievement=60010012")==[str(stamp)]
            assert sql(f"SELECT count(*) FROM of_native_goal_claims WHERE uid={uid} AND system IN ('badge_page','badge_achieve','achieve_one')")==["3"]
            current=sql(f"SELECT point||':'||scene||'='||count FROM of_native_field_counters WHERE uid={uid} AND kind='collection_count'")
            assert dict(line.split('=') for line in current)=={k:str(n) for k,n in counters.items()},(current,counters)
        check_applied()
        post(port,"import-undo",t)
        assert not sql(f"SELECT item FROM of_native_home_furniture WHERE player={uid}")
        assert not sql(f"SELECT goal FROM of_native_scoped_area_goals WHERE uid={uid}")
        assert not sql(f"SELECT achievement FROM of_native_achievement_dates WHERE uid={uid}")
        apply(preview(data));check_applied()
        grant=post(port,"launch",{"slot":acc["slot"],"ticket":acc["ticket"]})
        sock,opening,_=login(game,grant["ticket"],reconnect=True)
        with closing(sock):
            main,snap=join(sock);assert opening.scene_id==main.scene_id==snap.data.scene_id==1
            assert next(x for x in snap.data.areas if x.area_id==1006).level==4
            actor=next(x for x in snap.data.players if x.player_id==main.player_id)
            assert actor.team.char1.pos.x==17 and actor.team.char1.rot.y==-400
            assert any(x.riddle_id==400003 and x.is_win for x in snap.data.riddles)
            assert any(x.challenge_id==200003 and x.use_time==31000 for x in snap.data.challenges)
            assert actor_goal in next(c for c in main.characters if c.character_id==101001).rewarded_achievement_id_lst
            assert next(a for a in call(sock,"AreaAchieveList",771,area_id=1006).achieves if a.achieve_id==10641).count==3
        changed=deepcopy(data);changed["map_history"]["points"]=[[1,79]]
        changed["home"][0][2][0]=654;changed["gather_totals"]=[[1,3,999]]
        changed["achievement_book"]["dates"].append([60010013,stamp+86400])
        until=monotonic()+10
        while True:
            repaired=preview(changed)
            if repaired.get("history_repair"):break
            assert monotonic()<until,repaired;sleep(.05)
        assert apply(repaired)["history_repair"];assert apply(repaired)["history_repair"]
        assert sql(f"SELECT points FROM of_native_map_progress WHERE uid={uid} AND scene=1")==["79"]
        assert sql(f"SELECT finished FROM of_native_achievement_dates WHERE uid={uid} AND achievement=60010013")==[str(stamp+86400)]
        assert sql(f"SELECT total FROM of_native_gather_counts WHERE uid={uid} AND place=1 AND kind=3")==["42"]
        furniture=sql(f"SELECT encode(data,'hex') FROM of_native_home_furniture WHERE player={uid} ORDER BY fid")
        assert [pb.FurnitureDetailsInfo.FromString(bytes.fromhex(raw)).pos.x for raw in furniture]==[-123]
    print("PASS original/Pg world counts and collection goals; regional devices, poses, furniture, gathers, badges, character goals, book dates, rollback, native scene packets and selective sealed history repair")
