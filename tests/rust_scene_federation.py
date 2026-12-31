"""Run the r13.33 native client on Rust/Rust, Python/Rust and Rust/Python realms."""
import argparse
from contextlib import ExitStack, closing, contextmanager
from http.client import HTTPConnection
from io import BytesIO
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory, TemporaryFile
from time import monotonic, sleep
from urllib.parse import urlsplit, urlunsplit
from uuid import uuid4
from unittest.mock import patch

from archive_roundtrip import ROOT, of_rebuild, test_ports
from archive_retirement import connection


def request(port, method, path, data=None):
    with closing(HTTPConnection("127.0.0.1", port, timeout=3)) as client:
        client.request(method, path, json.dumps(data) if data else None,
                       {"Content-Type": "application/json"})
        response = client.getresponse()
        return response.status, json.loads(response.read())


@contextmanager
def native_process(binary, resources, env, http, game):
    args = [str(binary), "--workers", "2", "--resources", str(resources),
            "--http", f"127.0.0.1:{http}", "--game", f"127.0.0.1:{game}"]
    with TemporaryFile() as log:
        proc = subprocess.Popen(args, cwd=ROOT, env=env, stdout=log, stderr=subprocess.STDOUT)
        try:
            until = monotonic() + 60
            while True:
                try:
                    if request(http, "GET", "/healthz")[0] == 200:
                        break
                except OSError:
                    pass
                if proc.poll() is not None or monotonic() >= until:
                    raise RuntimeError("Rust realm failed readiness")
                sleep(.08)
            yield proc
        except BaseException:
            log.seek(0)
            print(log.read().decode(errors="replace")[-2000:], file=sys.stderr)
            raise
        finally:
            if proc.poll() is None:
                proc.terminate()
            proc.wait(15)


@contextmanager
def database():
    base=os.environ["OFSF_DATABASE_URL"]
    name="ofsf_world_"+uuid4().hex
    dsn=urlunsplit(urlsplit(base)._replace(path="/"+name))
    with connection(base) as admin:
        admin("CREATE DATABASE "+name)
        try:
            with connection(dsn) as query:
                yield dsn,query
        finally:
            # PostgreSQL may still be reaping the last backend just after
            # the disposable realm process exits. Never terminate sessions.
            until = monotonic() + 12
            while True:
                remaining = admin("SELECT coalesce(state, '?') || '/' || coalesce(wait_event, '?') "
                                  "FROM pg_stat_activity WHERE datname='" + name + "'")
                if remaining:
                    if monotonic() >= until:
                        raise RuntimeError("Temporary realm clients still attached: " + str(remaining))
                    sleep(.1)
                    continue
                try:
                    admin("DROP DATABASE "+name)
                    break
                except RuntimeError as error:
                    if "SQLSTATE b'55006'" not in str(error) or monotonic() >= until:
                        raise
                    sleep(.1)


class RustRealm:
    def __init__(self, args, root, name, config, http, game, uid):
        self.http, self.game, self.config = http, game, config
        self.name, self.uid = name, uid
        self.args, self.root = args, root
        self.life = ExitStack()
        self.process = None
        self.keys = None

    def __enter__(self):
        try:
            dsn,self.db=self.life.enter_context(database())
            self.env = {k: v for k, v in os.environ.items() if not k.startswith(("OF_", "OFSF_"))}
            self.env.update(OFSF_DATABASE_URL=dsn, OF_ADMIN_PORT="0", OF_ACCOUNT_REGISTRATION="open")
            # Initialize using the same application schema and management CLI as an operator.
            with self.start():
                pass
            settings = self.root / (self.name + "-rules.json")
            settings.write_text(json.dumps({"uid_start": self.uid}), encoding="utf-8")
            subprocess.run([str(self.args.binary), "--offline-operation", "rules.set", "--settings", str(settings)],
                           env=self.env, check=True, timeout=30, stdout=subprocess.DEVNULL)
            self.env["OF_FEDERATION_CONFIG"] = str(self.config)
            self.restart()
            status, data = request(self.http, "POST", "/local/v1/profiles", {"nickname":"player-" + self.name})
            assert status == 201, (status, data.get("error"))
            self.keys = {k: data[k] for k in ("slot", "profile_key")}
            return self
        except BaseException:
            self.__exit__(*sys.exc_info())
            raise

    def start(self):
        return native_process(self.args.binary, self.args.legacy / "resources", self.env, self.http, self.game)

    def stop(self):
        if self.process:
            self.process.close()
            self.process = None

    def restart(self):
        self.stop()
        self.process = ExitStack()
        self.process.enter_context(self.start())

    def __exit__(self, *_):
        self.stop()
        self.life.close()

    @property
    def address(self):
        return self.http, self.game, self.keys


def project_old_boot(args,legacy,root):
    import migrate
    from local_identity import LocalIdentity
    sys.path.insert(0,str(ROOT/"tools"))
    from import_native_backup import project
    ranges={"a":(1000001,1999999),"b":(2000001,2999999)}
    configs=legacy.make_configs(root/"certs",("a","b"),{9999:"a"},uid_ranges=ranges)
    http,game=test_ports(2)
    state=root/"source"
    with legacy.realm(state,configs["a"],http,game,1000001) as node:
        with legacy.enter(node,1000001):
            pass
        identity=LocalIdentity(state/"identity.sqlite3")
        for expected in range(1000002,1000007):
            slot,key=identity.create_profile("peer-"+str(expected))
            with legacy.enter((http,game,{"slot":slot,"profile_key":key}),expected):
                pass
    future=8_000_000_000_000_000_000
    with closing(sqlite3.connect(state/"game.sqlite")) as old:
        assert old.execute("UPDATE world_boot SET epoch=? WHERE node='a'",(future,)).rowcount==1
        pids=[r[0] for r in old.execute("SELECT player_id FROM private_slots ORDER BY player_id")]
        pid,peer,third,fourth,fifth,_=pids
        old.execute("DELETE FROM realm_native_role_ids")
        old.executemany("INSERT OR REPLACE INTO realm_public_uids VALUES(?,?)",
                        zip(pids,[1100001,1050001,1000002,1000003,1000004,1000005]))
        old.executemany("INSERT INTO private_friend_since VALUES(?,?,?)",
                        [(pid,peer,123456789),(third,fourth,201),(third,fifth,202)])
        old.execute("""INSERT INTO private_wish_orders(giver,recipient,shop,grid,pool,created,item,units,extra,extra_units,
                    replacement,price,unique_goods,closing,sent,count_at_send,mail)
                    VALUES(?,?,7,8,9,10,11,1,0,0,0,0,0,'',10,1,99)""",(peer,pid))
        # Source personal-save imports write only the lifetime total. The next
        # collection writes a normal operating day and daily counters.
        old.executemany("INSERT OR REPLACE INTO field_gather_counts VALUES(?,?,?,?,?,?,?,?)",
                        [(pid,0,1,1,71,"",0,0),(pid,0,2,1,32,"2024-01-02",3,1)])
        old.commit()
    backup=root/"cold.zip"
    migrate.backup(state,backup)
    stage=root/"stage"
    stage.mkdir()
    with BytesIO() as stream,patch.dict(os.environ,OF_FEDERATION_CONFIG=str(root/"no-live-world.json")):
        project(argparse.Namespace(legacy=args.legacy,backup=backup),stage,stream)
        first,body=stream.getvalue().split(b"\n",1)
    header=json.loads(first)
    assert header["world_boot"]==[["a",future]]
    return header,body,future,configs["a"],http,game


def cold_generation(args,legacy,root):
    header,body,future,config,http,game=project_old_boot(args,legacy,root)
    first=dict(header)
    first.pop("world_boot")
    with database() as (dsn,query):
        env=dict(os.environ,OFSF_DATABASE_URL=dsn,OF_ADMIN_PORT="0")
        cmd=[str(args.binary),"--import-snapshot","--resources",str(args.legacy/"resources")]
        def apply(head,expect=True):
            p=subprocess.run(cmd,input=json.dumps(head).encode()+b"\n"+body,check=False,
                             env=env,capture_output=True,timeout=120)
            assert (p.returncode==0)==expect,p.stderr.decode(errors="replace")[-500:]
        epoch="SELECT epoch FROM of_native_world_boot WHERE node='a'"
        apply(first)  # Earlier migration tools and archives did not supply this field.
        assert query("SELECT concat_ws(',',place,total,day,used,lucky) FROM of_native_gather_counts WHERE uid=1100001 ORDER BY place")==["1,71,0,0,0","2,32,19724,3,1"]
        edge="SELECT concat_ws(',',a,b,since) FROM of_native_friend_since ORDER BY a,b"
        gift="SELECT concat_ws(',',giver,recipient,mail) FROM of_native_wish_orders"
        repaired=["1000002,1000003,201","1000002,1000004,202"]
        assert query(edge)==repaired+["1050001,1100001,123456789"]
        assert query(gift)==["1050001,1100001,99"]
        # A receipt from an earlier binary may still refer to the SQLite ID
        # of a different existing player. Preserve fulfilled mail and a live
        # friendship removal on replay.
        query("UPDATE of_native_imports SET wish_refs_mapped=false")
        query("DELETE FROM of_native_friend_since")
        query("INSERT INTO of_native_friend_since VALUES(1000002,1000004,201),(1000002,1000005,202)")
        query("UPDATE of_native_wish_orders SET giver=1000002,mail=54321")
        apply(header)
        assert query(edge)==repaired and query(gift)==["1050001,1100001,54321"]
        assert query(epoch)==[str(future)]
        with native_process(args.binary,args.legacy/"resources",
                            dict(env,OF_FEDERATION_CONFIG=str(config)),http,game):
            assert query(epoch)==[str(future+1)]
        apply(header)
        assert query(epoch)==[str(future+1)]
        apply(dict(header,world_boot=[["a",future+99]],public_mod_catalog={}),expect=False)
        assert query(epoch)==[str(future+1)]
    print("PASS legacy cold backup, double-remapped friendship age and wish giver, lifetime-only and dated gather counters, missing-header receipt repair, monotonic world boot across clock rollback, atomic replay",flush=True)


def exercise(args, legacy, root, modes):
    ranges = {"a": (1000001,1999999), "b": (2000001,2999999)}
    configs = legacy.make_configs(root / "certs", ("a","b"), {9999:["a","b"],1:"b"}, uid_ranges=ranges)
    ports = iter(test_ports(4))
    nodes, rust = {}, {}
    with ExitStack() as servers:
        for name, mode in zip(ranges, modes):
            http, game = next(ports), next(ports)
            uid = ranges[name][0]
            if mode == "rust":
                node = servers.enter_context(RustRealm(args, root, name, configs[name], http, game, uid))
                nodes[name], rust[name] = node.address, node
            else:
                nodes[name] = servers.enter_context(legacy.realm(root/name, configs[name], http, game, uid))
        a, b = ranges["a"][0], ranges["b"][0]
        with ExitStack() as clients:
            one = clients.enter_context(legacy.enter(nodes["a"], a))
            two = clients.enter_context(legacy.enter(nodes["b"], b))
            legacy.observe(one, ("enter", b, "player-b"))
            legacy.observe(two, ("enter", a, "player-a"))
            if "a" in rust:
                # A native 1016 resets the roster even when the channel stays
                # the same. Restore the remote avatar without waiting for a move.
                legacy.switch(one, 9999, 1)
                legacy.observe(one, ("enter", b, "player-b"))
            legacy.move(two, -322)
            legacy.observe(one, ("move", b, -322))
            legacy.move(one, -721)
            legacy.observe(two, ("move", a, -721))
            legacy.switch(two, 9999, 2)
            legacy.observe(one, ("leave", b, None))
            legacy.move(two, -323)
            legacy.observe(one, ("move", b, -323), seconds=.8, absent=True)
            legacy.switch(one, 9999, 2)
            legacy.observe(one, ("enter", b, "player-b"))
            legacy.observe(two, ("enter", a, "player-a"))
            legacy.switch(one, 1, 1)
            legacy.switch(two, 1, 1)
            legacy.observe(one, ("enter", b, "player-b"))
            legacy.observe(two, ("enter", a, "player-a"))
            legacy.move(two, -324)
            legacy.observe(one, ("move", b, -324))
            assert legacy.switch(two, 2, 1) == {b}
            legacy.observe(one, ("leave", b, None))
            assert legacy.switch(one, 2, 1) == {a}
            legacy.move(two, -325)
            legacy.observe(one, ("move", b, -325), seconds=.8, absent=True)
            legacy.switch(one, 9999, 1)
            legacy.switch(two, 9999, 1)
            legacy.observe(one, ("enter", b, "player-b"))
            two.close()
            legacy.observe(one, ("leave", b, None))
            with legacy.enter(nodes["b"], b):
                legacy.observe(one, ("enter", b, "player-b"))
            legacy.observe(one, ("leave", b, None))
            if "b" in rust:
                # B owns plaza channel 2. Abrupt owner termination must evict old
                # actors by lease; a new owner boot and home epoch restore visibility.
                with legacy.enter(nodes["b"], b) as joined:
                    legacy.switch(one, 9999, 2)
                    legacy.switch(joined, 9999, 2)
                    legacy.observe(one, ("enter", b, "player-b"))
                    epoch = int(rust["b"].db("SELECT epoch FROM of_native_world_boot WHERE node='b'")[0])
                    rust["b"].stop()
                    legacy.observe(one, ("leave", b, None), seconds=12)
                rust["b"].restart()
                assert int(rust["b"].db("SELECT epoch FROM of_native_world_boot WHERE node='b'")[0]) > epoch
                with legacy.enter(nodes["b"], b) as joined:
                    legacy.switch(joined, 9999, 2)
                    legacy.observe(one, ("enter", b, "player-b"))
                    legacy.move(joined, -326)
                    legacy.observe(one, ("move", b, -326))
        for name in nodes:
            if name in rust:
                names = rust[name].db("SELECT name FROM of_native_players")
            else:
                with closing(sqlite3.connect((root/name/"game.sqlite").as_uri()+"?mode=ro",uri=True)) as db:
                    names = [row[0] for row in db.execute("SELECT player_name FROM players")]
            assert names == ["player-"+name]
    print("PASS " + "/".join(modes) + " native public scenes, both owners, movement, isolation, rejoin"
          + (", owner lease expiry and restart" if "b" in rust else ""), flush=True)


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--legacy", type=Path, required=True, help="r13.33 distribution with its original client fixtures")
    p.add_argument("--binary", type=Path, default=ROOT/"target/release/of-game-server.exe")
    args = p.parse_args()
    args.legacy, args.binary = args.legacy.resolve(strict=True), args.binary.resolve(strict=True)
    of_rebuild.load_legacy(args.legacy)
    sys.path.insert(0, str(args.legacy/"tests"))
    import test_native_federation_e2e as legacy
    with TemporaryDirectory(prefix="ofsf-world-import-") as tmp:
        cold_generation(args,legacy,Path(tmp))
    for pair in (("rust","rust"), ("legacy","rust"), ("rust","legacy")):
        with TemporaryDirectory(prefix="ofsf-world-") as tmp:
            exercise(args, legacy, Path(tmp), pair)
