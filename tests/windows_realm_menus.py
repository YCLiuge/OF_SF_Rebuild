"""Exercise the Windows operator cutover against a disposable PostgreSQL instance."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import secrets
import shutil
import socket
import subprocess
import tempfile
from urllib.parse import unquote, urlsplit, urlunsplit
from zipfile import ZipFile, ZIP_DEFLATED


def run(args):
    repo = Path(__file__).resolve().parents[1]
    tools = repo / "tools/windows"
    scripts = [tools / name for name in ("NativeRealm.ps1", "Install-NativeRealmMenus.ps1", "Stage-RealmRelease.ps1")]
    tested_scripts = {f.name:hashlib.sha256(f.read_bytes()).hexdigest() for f in scripts}
    prefix = "menutest_" + secrets.token_hex(6)
    database = os.environ["OFSF_DATABASE_URL"]
    source = urlsplit(database)
    names = [prefix + suffix for suffix in ("_realm", "_operators", "_restored", "_op_restored")]
    dbs = [urlunsplit(source._replace(path="/" + name)) for name in names]

    def psql(dsn, query):
        parts = urlsplit(dsn)
        return subprocess.check_output([args.pg / "psql.exe", "-w", "-XAtq", "-v", "ON_ERROR_STOP=1", "-c", query],
            env=dict(os.environ, PGHOST=parts.hostname, PGPORT=str(parts.port or 5432), PGUSER=unquote(parts.username or ""),
                     PGPASSWORD=unquote(parts.password or ""), PGDATABASE=unquote(parts.path[1:])), text=True, encoding="utf-8").strip()

    created = []
    try:
        for name in names:
            psql(database, "CREATE DATABASE " + name)
            created.append(name)
        for dsn in dbs[:2]:
            psql(dsn, "CREATE TABLE menu_probe(value int); INSERT INTO menu_probe VALUES(19)")
        with tempfile.TemporaryDirectory(prefix="ofs menu-") as tmp:
            root = Path(tmp).resolve()
            ops = root / "ops"
            ops.mkdir()
            binary = root / "run" / "of-game-server.exe"
            binary.parent.mkdir()
            shutil.copyfile(args.binary, binary)
            (root / "OF_SF_Manager.cmd").write_bytes(b"@echo original manager\r\n")
            (ops / "run-task.ps1").write_text('param([ValidateSet("Realm","Gateway")][string]$Role)\nSet-StrictMode -Version Latest\nif($Role -eq "Realm") {\n$env:OF_GAME_HOST="menu-test.example"\nfunction LegacyServer($command) {"legacy-Realm"}\n& LegacyServer start\n} else {"legacy-Gateway"}\n')
            (ops / "Manage-Server.ps1").write_text('param([ValidateSet("Status","Start","Stop","Restart","Backup","Deploy")][string]$Action="Status",[string]$ZipPath,[string]$ReleaseName,[switch]$NoRestart)\n"legacy-$Action"\n')
            ports = []
            sockets = []
            for _ in range(3):
                sock = socket.socket()
                sock.bind(("127.0.0.1", 0))
                sockets.append(sock)
                ports.append(sock.getsockname()[1])
            for sock in sockets:
                sock.close()
            config = json.loads((tools / "realm.example.json").read_bytes())
            config.update(binary=str(binary), resources=str(args.resources), realm_task="realm", gateway_tasks=["gateway"],
                          gateway_ports=[], monitor_tasks=[], http_port=ports[0], game_port=ports[1], admin_port=ports[2],
                          arguments=["--workers","2","--pg-connections","8"], timeout_seconds=30)
            settings = root / "settings.json"
            settings.write_text(json.dumps(config))
            package = root / "operator-test.zip"
            exe = binary.read_bytes()
            with ZipFile(package, "w", ZIP_DEFLATED, compresslevel=1) as bundle:
                sums = []
                def add(name, blob):
                    bundle.writestr(name, blob)
                    sums.append(hashlib.sha256(blob).hexdigest()+"  "+name)
                add("of-game-server.exe", exe)
                add("vcruntime140.dll", (Path(os.environ["SystemRoot"])/"System32/vcruntime140.dll").read_bytes())
                add("NATIVE-COVERAGE.json", json.dumps({"status":"release","executable_sha256":hashlib.sha256(exe).hexdigest()}).encode())
                for base in ("data","swirlnoisetexture"):
                    for f in sorted((args.resources/base).glob("*")):
                        if f.is_file():
                            add("resources/"+base+"/"+f.name, f.read_bytes())
                bundle.writestr("SHA256SUMS","\n".join(sums)+"\n")
            (root / config["environment_file"]).write_text(json.dumps(dict(OFSF_DATABASE_URL=dbs[0],
                OFSF_OPERATOR_DATABASE_URL=dbs[1], OFSF_PG_BIN=str(args.pg), OF_ADMIN_TOKEN=secrets.token_hex(24))))
            win_env = {k:v for k,v in os.environ.items() if k.casefold() != "psmodulepath"}
            proc = subprocess.run(["powershell.exe", "-NoProfile", "-ExecutionPolicy", "Bypass", "-File",
                str(repo / "tests/windows_realm_menus.ps1"), "-Root", root, "-Tools", tools, "-Settings", settings],env=win_env)
            if proc.returncode:
                raise RuntimeError("Windows lifecycle test failed")
            archives = sorted((root / "backups/native").iterdir())
            assert len(archives) == 4
            for archive in archives:
                assert {f.name for f in archive.iterdir()} == {"realm.dump", "operators.dump", "SHA256SUMS"}
                for line in (archive / "SHA256SUMS").read_text().splitlines():
                    digest, file = line.split("  ")
                    assert hashlib.sha256((archive / file).read_bytes()).hexdigest() == digest
            for target, filename in zip(dbs[2:], ("realm.dump", "operators.dump")):
                subprocess.run([args.pg / "pg_restore.exe", "-w", "-e", "-d", urlsplit(target).path[1:], archives[0] / filename],
                               env=dict(os.environ, PGHOST=source.hostname, PGPORT=str(source.port or 5432),
                                        PGUSER=unquote(source.username or ""), PGPASSWORD=unquote(source.password or "")), check=True)
                assert psql(target, "SELECT value FROM menu_probe") == "19"
            print("PASS realm and operator dumps restore in separate databases; both archives SHA-256 verified")
            if args.report:
                assert tested_scripts == {f.name:hashlib.sha256(f.read_bytes()).hexdigest() for f in scripts}
                args.report.write_text(json.dumps({"executable_sha256":hashlib.sha256(exe).hexdigest(),
                    "windows_scripts_sha256":tested_scripts,
                    "shell":"Windows PowerShell 5.1","scheduler":"isolated test double",
                    "checks":["original realm environment inherited","existing gateway launcher retained",
                        "unready or running authority switch refused","held gateway kept disabled on startup",
                        "native start, status, stop and restart","backup restart and NoRestart",
                        "native ZIP deploy and previous binary rollback","old entry files restored byte-for-byte",
                        "four dual-database backups checksummed","one game and one operator database restored",
                        "independent stdout and stderr","native summary and gateway task state","caller credentials preserved"]},
                    ensure_ascii=False,indent=2)+"\n",encoding="utf-8")
    finally:
        for name in reversed(created):
            psql(database, "DROP DATABASE " + name + " WITH (FORCE)")


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--report",type=Path)
    for name in ("binary", "resources", "pg"):
        p.add_argument("--" + name, type=lambda v: Path(v).resolve(strict=True), required=True)
    run(p.parse_args())
