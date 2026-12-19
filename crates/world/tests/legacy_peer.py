"""Drive the original federation transport in a disposable three-node world."""
import json
from pathlib import Path
import subprocess
import sys
sys.stdin.reconfigure(encoding="utf-8")

root, legacy = map(Path, sys.argv[1:3])
sys.path[:0] = [str(legacy / "tests"), str(legacy / "app")]
from test_federation_world import make_configs
from federation_world import World

paths = make_configs(root, names=("a", "b", "c"), scenes={10: ["b", "a"], 101: "c"})
# Trust exact leaves also when their issuing CA is not in the world manifest.
# The legacy SSL context uses VERIFY_X509_PARTIAL_CHAIN for this case.
subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2", "-config", "req.cnf",
                "-subj", "/CN=TestWorldCA", "-keyout", "ca.key", "-out", "ca.pem",
                "-addext", "basicConstraints=critical,CA:TRUE"], cwd=root, check=True, capture_output=True)
(root / "leaf.cnf").write_text("basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\n"
                              "extendedKeyUsage=serverAuth,clientAuth\nsubjectAltName=IP:127.0.0.1\n", encoding="ascii")
subprocess.run(["openssl", "req", "-new", "-key", "b.key", "-config", "req.cnf", "-subj", "/CN=b", "-out", "b.csr"],
               cwd=root, check=True, capture_output=True)
subprocess.run(["openssl", "x509", "-req", "-in", "b.csr", "-CA", "ca.pem", "-CAkey", "ca.key", "-set_serial", "23",
                "-days", "2", "-extfile", "leaf.cnf", "-out", "b.pem"], cwd=root, check=True, capture_output=True)
def start(name):
    participant = World(root, paths[name])
    participant.start(lambda peer, rpc: {"source": peer, "data": rpc})
    return participant


world = start("b")
observer = start("c")
print(json.dumps({"manifest": world.topology.digest}), flush=True)
try:
    for line in sys.stdin:
        action = json.loads(line)
        if action == "stop":
            break
        if action == "offline":
            world.close()
            print("true", flush=True)
            continue
        if action == "online":
            world = start("b")
            print("true", flush=True)
            continue
        print(json.dumps(world.call("a", action)), flush=True)
finally:
    world.close()
    observer.close()
