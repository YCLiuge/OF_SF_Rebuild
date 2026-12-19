"""Exercise the distributed player ZIP, C++ bridge, real TapTap YooAsset layout and isolated realm feeds."""
import argparse
from contextlib import contextmanager
from concurrent.futures import ThreadPoolExecutor
from hashlib import md5, sha256
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import importlib.util
import json
from pathlib import Path
import socket
import struct
import sys
from tempfile import TemporaryDirectory
from threading import Event, Thread
from time import monotonic
from types import SimpleNamespace
from zipfile import ZipFile
import zlib


class Feed:
    def __init__(self):
        self.objects = {}
        self.pointer = None
        self.calls = []
        self.pause = None
        self.gate = Event()
    def add(self, data):
        digest = sha256(data).hexdigest()
        self.objects[digest] = data
        return digest
    def publish(self, packs):
        rev = self.add(json.dumps({"version": 1, "packs": packs}, sort_keys=True).encode())
        self.pointer = dict(version=1, revision=rev, url="/private/releases/" + rev)
        return rev


@contextmanager
def serving(feed):
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args): pass
        def do_GET(self):
            feed.calls.append(self.path)
            if self.path == "/private/resource-plan":
                doc = {"release": "auto"}
                if self.headers.get("X-OF-Resource-Plan") == "plaza":
                    doc["plaza"] = {}
                    if feed.pointer:
                        doc["feature_assets"] = feed.pointer
                body = json.dumps(doc).encode()
            else:
                digest = self.path.removeprefix("/private/releases/")
                if digest == feed.pause:
                    feed.gate.wait(10)
                body = feed.objects.get(digest)
                if body is None:
                    self.send_error(404)
                    return
            self.send_response(200)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        Thread(target=server.serve_forever, daemon=True).start()
        port = server.server_port
        channels = SimpleNamespace(open=lambda p: socket.create_connection(("127.0.0.1", p), timeout=5))
        try:
            yield SimpleNamespace(http_port=port, channels=channels)
        finally:
            feed.gate.set()
            server.shutdown()


def alternate_phone(original):
    from art_bundle import parts, object_table
    raw, nodes = parts(original)
    pixels = next(obj for cls, obj in object_table(raw).values() if cls == 28)
    p = raw.find(pixels) + len(pixels) // 2
    assert raw[p] == pixels[len(pixels) // 2]
    raw[p] ^= 16
    name = bytes(nodes[0][0])
    info = bytes(16) + struct.pack(">IIIHIQQI", 1,len(raw),len(raw),0,1,0,len(raw),4) + name + b"\0"
    head = b"UnityFS\0" + struct.pack(">I",8) + b"5.x.x\0" + b"2021.3.45f2c1\0"
    pos = len(head)
    head += struct.pack(">QIII", 0, len(info), len(info), 0x240)
    head += bytes(-len(head) % 16)
    prefix = bytearray(head + info)
    prefix.extend(bytes(-len(prefix) % 16))
    struct.pack_into(">Q", prefix, pos, len(prefix) + len(raw))
    return bytes(prefix + raw), zlib.crc32(raw)


def run(args):
    import os
    with TemporaryDirectory(prefix="of-launcher-features-", dir=args.player.resolve().parent) as temp:
        work = Path(temp)
        with ZipFile(args.player) as pack, ZipFile(args.bridge) as bridge:
            data_files = set(pack.namelist())
            assert all(not n.startswith("OverField-Server/resources/operator/role-portrait") for n in data_files)
            for name in bridge.namelist():
                assert pack.read(name) == bridge.read(name)
            for name in data_files:
                if name.startswith(("OverField-Server/app/", "OverField-Server/resources/data/", "OverField-Server/resources/swirlnoisetexture/", "client_tools/")) and name.endswith((".py",".json",".bytes",".bundle")):
                    pack.extract(name, work)
        root = work / "OverField-Server"
        sys.path[:0] = [str(root/"app"), str(root/"app/upstream"), str(work/"client_tools"),
                        str(args.legacy/"vendor/common"), str(args.legacy/"vendor/win64")]
        from player_update import _verify_zip_manifest
        _verify_zip_manifest(args.player)
        from art_bundle import validate
        from realm_feature_assets import Sync, inventory
        from realm_maintenance import SelectedFeed
        from game_dispatch import GameDispatch, Assets, PREFIX
        from hidden_character_assets import _PORTRAIT_FILES
        from hidden_characters import supports_roster
        from client_build_catalog import source_edition
        os.environ["LOCALAPPDATA"] = str(work/"cache")
        f, other = Feed(), Feed()
        crc = {name: v[0] for name,v in _PORTRAIT_FILES.items()}
        crc.update({"phone-case-previews.bundle":0x11b827b3,"zongzi-wheel.bundle":0xcd9c8adc})
        groups = {}
        def entry(feed, name, blob, unity_crc):
            digest = feed.add(blob)
            return dict(name=name, sha256=digest, size=len(blob), unity_crc=unity_crc, url="/private/releases/"+digest)
        for key, files in inventory().items():
            entries = []
            for name in sorted(files):
                blob = (args.legacy/"resources/operator"/name).read_bytes()
                validate(blob, name, crc[name])
                entries.append(entry(f, name, blob, crc[name]))
            groups[key] = dict(id=key, title=key, kind="unityfs-sprites", version=1, files=entries)
        all_rev = f.publish(list(groups.values()))
        for name in ("game_dispatch.py", "plaza_assets.py", "sprite_manifest.py"):
            assert (args.cpp_kit/"OverField-Server/app"/name).is_file()
        cpp_spec = importlib.util.spec_from_file_location("cpp_legacy_gateway", args.cpp_gateway)
        cpp = importlib.util.module_from_spec(cpp_spec)
        cpp_spec.loader.exec_module(cpp)
        with serving(f) as remote, serving(other) as remote2:
            d = GameDispatch("http://127.0.0.1:18881", "127.0.0.1", 14001, client_root=args.client)
            d.maintenance = SelectedFeed(remote)
            # Mirror the C++ cache's ordinary files and read-only hard links, with no joins
            # between writable YooAsset cache files and the installed client's originals.
            cache = work/"cpp"/"Client"
            cache.mkdir(parents=True)
            (cache.parent/".stock-ready").write_text("1")
            (cache.parent/"client-config.json").write_text("{}")
            (cache/"version").write_bytes((args.client/"version").read_bytes())
            from game_dispatch import PACKAGE
            stream = cache/"launcher_Data/StreamingAssets/yoo"/PACKAGE
            manifests = cache/"launcher_Data/yoo"/PACKAGE/"ManifestFiles"
            stream.mkdir(parents=True)
            manifests.mkdir(parents=True)
            for leaf,(source,*_) in d.assets._bundles.items():
                os.link(source,stream/leaf)
            for leaf,(source,_) in d.assets._meta.items():
                parent = stream if d.assets.build in leaf else manifests
                (parent/leaf).write_bytes(source.read_bytes())
            d2 = GameDispatch(d.origin,d.game_host,d.game_port,region_name=d.region_name)
            from game_dispatch import BUILD,PATCH,PACKAGE
            d2.assets = cpp.InstalledAssets(cache, BUILD, PATCH, PREFIX, PACKAGE)
            d2.maintenance = SelectedFeed(remote2)
            s, s2 = Sync(d), Sync(d2)
            d._realm_features = s
            d2._realm_features = s2
            def get(dispatch, sync):
                sync.next_probe = 0
                done = sync.start(dispatch.maintenance.remote)
                done.result(timeout=45)
                code, body = dispatch.response("/dispatch/client_hot_update", refresh_resources=True)
                assert code == 200, body
                version = body["currentVersion"].split("_")[-1]
                assert dispatch.assets.open(PREFIX+".version").read() == version.encode()
                return version
            v = get(d, s)
            assert s.revision == all_rev and supports_roster(v), v
            manifest = d.assets.open(PREFIX+"_"+v+".bytes").read()
            data = f.objects[groups["hidden-role-portraits"]["files"][0]["sha256"]]
            assert md5(data).hexdigest().encode() in manifest
            assert d.assets.open(md5(data).hexdigest()+".bundle").read() == data
            check_count = len(f.calls)
            assert get(d,s) == v
            assert f.calls[check_count:].count("/private/resource-plan") >= 1
            assert not any(q.startswith("/private/releases/") for q in f.calls[check_count:])
            name = "phone-case-previews.bundle"
            original = (args.legacy/"resources/operator"/name).read_bytes()
            changed, new_crc = alternate_phone(original)
            validate(changed, name, new_crc)
            new_phone = dict(groups["phone-case-previews"], files=[entry(other,name,changed,new_crc)])
            other.publish([new_phone])
            v2 = get(d2,s2)
            assert not supports_roster(v2) and source_edition(v2) == source_edition(v)
            assert d2.assets.open(md5(changed).hexdigest()+".bundle").read() == changed
            assert md5(changed).hexdigest().encode() in d2.assets.open(PREFIX+"_"+v2+".bytes").read()
            assert s.selected.keys() == groups.keys() and s2.selected.keys() == {"phone-case-previews"}
            missing = "a" * 64
            incomplete = dict(new_phone,files=[dict(new_phone["files"][0],sha256=missing,url="/private/releases/"+missing)])
            other.publish([incomplete])
            s2.next_probe = 0
            try:
                s2.start(remote2).result(timeout=10)
            except ValueError:
                pass
            else:
                raise AssertionError("Missing asset was published")
            assert d2.response("/dispatch/client_hot_update",refresh_resources=True)[1]["currentVersion"].endswith(v2)
            assert s2.selected.keys() == {"phone-case-previews"}
            # In-flight probe for one realm cannot block stock requests in the other
            # realm or publish to its per-gateway selection, even with identical labels.
            f.publish([groups["zongzi-wheel"]])
            f.pause = f.pointer["revision"]
            s.next_probe = 0
            pending = s.start(remote)
            before = monotonic()
            with ThreadPoolExecutor(8) as pool:
                ready = list(pool.map(lambda _: d.response("/dispatch/region_info")[0], range(8)))
            assert ready == [200]*8 and monotonic()-before < 2.5
            other.publish([])
            empty = get(d2,s2)
            assert s2.selected == {} and not supports_roster(empty)
            issued = PREFIX + "_" + empty
            (manifests/(issued+".bytes")).write_bytes(d2.assets.open(issued+".bytes").read())
            (manifests/(issued+".hash")).write_bytes(d2.assets.open(issued+".hash").read())
            (manifests/(PREFIX+".version")).write_bytes(empty.encode())
            f.gate.set()
            pending.result(timeout=10)
            assert d.response("/dispatch/client_hot_update", refresh_resources=True)[0]==200
            assert set(s.selected) == {"zongzi-wheel"} and s2.selected == {}
            other.pointer = None
            assert get(d2,s2) == d.assets.patch and s2.selected is None
            # Simulate relaunching the same local cache against the old realm.
            d3 = GameDispatch(d.origin,d.game_host,d.game_port,region_name=d.region_name)
            d3.assets = cpp.InstalledAssets(cache,BUILD,PATCH,PREFIX,PACKAGE)
            assert d3.assets.plaza_version == empty
            d3.maintenance = SelectedFeed(remote2)
            s3 = d3._realm_features = Sync(d3)
            assert get(d3,s3) == d.assets.patch
            # An unmodified r36 reads the bounded plans through the same published HTTP contract.
            assert d.maintenance.resource_release() == "auto" and d.maintenance.resource_settings() == ("auto", {})
    print("PASS r36 package verifier, actual C++ bridge, TapTap hidden-role manifests, changed artwork/CRC, cache reuse, same-name realms, interrupted transfers, empty packs and old-plan fallback")


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for arg in ("player","bridge","legacy","client","cpp-kit","cpp-gateway"):
        p.add_argument("--"+arg,type=Path,required=True)
    run(p.parse_args())
