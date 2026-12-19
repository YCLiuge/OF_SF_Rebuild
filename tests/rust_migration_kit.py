"""Portable kit extraction and isolated database rehearsal fixtures."""
from hashlib import sha256
from pathlib import Path, PurePosixPath
import subprocess
from zipfile import ZipFile


def extract(archive, stage):
    stage.mkdir()
    with ZipFile(archive) as src:
        names=src.namelist()
        assert len(names)==len({n.casefold() for n in names})
        for name in names:
            path = PurePosixPath(name)
            assert not path.is_absolute() and not any(c in name for c in "\\:")
            assert all(part not in ("", ".", "..") for part in name.split("/"))
            if len(path.parts) > 1:
                assert path.parent.as_posix() in ("retail-compiler/app", "retail-compiler/resources/data")
        sums={n:h for h,n in (r.split("  ",1) for r in src.read("SHA256SUMS").decode().splitlines())}
        assert set(sums)==set(names)-{"SHA256SUMS"}
        for n,h in sums.items():
            data=src.read(n)
            assert sha256(data).hexdigest()==h,n
            output = stage / n
            output.parent.mkdir(parents=True, exist_ok=True)
            output.write_bytes(data)
    assert (stage/"MIGRATION.md").is_file() and (stage/"import_native_backup.py").is_file()
    return stage


def refused(cmd, env, data, reason):
    end=subprocess.run(cmd,env=env,input=data,capture_output=True,timeout=60)
    assert end.returncode and reason in end.stderr,end.stderr[-750:]


def target_guards(cmd,env,query,header):
    # This generated test database is still completely empty before these checks.
    query("CREATE TABLE operator_data(id int PRIMARY KEY); INSERT INTO operator_data VALUES(718)")
    refused(cmd,env,header,b"import requires an empty native realm")
    assert query("SELECT to_regclass('public.of_native_players') IS NULL AND to_regclass('public.of_native_pending_import') IS NULL")==["t"]
    assert query("SELECT id FROM operator_data")==["718"]
    query("DROP TABLE operator_data")
    refused(cmd,env,b'{"format":"unknown"}\n',b"unknown snapshot format")
    assert query("SELECT to_regclass('public.of_native_pending_import') IS NULL")==["t"]


def snapshot_cycle(binary, env, recovered, tmp, source, query):
    archive=tmp/"native-pg.dump"
    exe=[str(binary),"--offline-operation"]
    identity="SELECT uid,public_label,wire_id FROM of_native_players ORDER BY uid"
    expected=source(identity)
    assert len(expected)>=2
    subprocess.run([*exe,"state.backup","--archive",str(archive)],env=env,check=True,timeout=90)
    subprocess.run([*exe,"state.restore","--archive",str(archive)],env=recovered,check=True,timeout=180)
    assert query("SELECT roles FROM of_native_imports")==["2"]
    assert query(identity)==expected
    assert query("SELECT count(*) FROM of_native_archive WHERE convert_from(key,'UTF8')='mod.setting'")[0]!="0"
