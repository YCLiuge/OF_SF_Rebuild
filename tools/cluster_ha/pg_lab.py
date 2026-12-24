"""Private PostgreSQL 17 fixture. No service names, existing data directories or DSNs."""
from contextlib import ExitStack
from pathlib import Path
import os
import re
import secrets
import shutil
import socket
import stat
import subprocess
import time


HOST = "127.0.0.1"
NODES = "abc"
REJECT = f"host replication all {HOST}/32 reject\nhost all all {HOST}/32 reject\n"
HERE = Path(__file__).resolve().parent


def check(ok, reason):
    if not ok:
        raise RuntimeError(reason)


def local(path):
    path = Path(os.path.abspath(path))
    check(os.name == "nt" and re.fullmatch("[A-Za-z]:", path.drive), "use a local Windows drive")
    for p in [*reversed(path.parents), path]:
        check(not p.lstat().st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT, "linked path")
    check(path.resolve(strict=True) == path, "ambiguous path")
    return path


def wait_for(test, label, seconds=25):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        result = test()
        if result:
            return result
        time.sleep(.10)
    raise RuntimeError(f"timeout waiting for {label}")


def ports(count):
    with ExitStack() as stack:
        values = []
        for _ in range(count):
            sock = stack.enter_context(socket.socket(socket.AF_INET, socket.SOCK_STREAM))
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
            sock.bind((HOST, 0))
            values.append(sock.getsockname()[1])
        return values


def lsn(value):
    check(re.fullmatch("[0-9A-F]{1,8}/[0-9A-F]{1,8}", value), "invalid WAL position")
    high, low = value.split("/")
    return (int(high, 16) << 32) + int(low, 16)


def config_peer(node):
    return "FIRST 1 (ha_" + node + ")"


class Cluster:
    def __init__(self, args):
        self.pg = local(args.pg_bin)
        self.psql = local(args.psql)
        self.ctl = local(self.pg / "pg_ctl.exe")
        self.home = local(args.work)
        check(self.home.is_dir() and self.home.is_absolute(), "provide an existing work directory")
        self.run = secrets.token_hex(10)
        self.root = self.home / ("pg-ha-" + self.run)
        self.nodes = {n: self.root / n for n in NODES}
        self.ports = dict(zip(NODES, ports(3)))
        self.running = {}
        self.retired = []
        self.roles, self.passwords = {}, {}
        self.writer = None
        self.primary = None
        self.timeline = 1
        self.system = None
        self.sync = None
        # Use a new per-run profile. No inherited service files, tokens, PG* or proxies.
        self.env = dict(SystemRoot=r"C:\Windows", WINDIR=r"C:\Windows",
                        COMSPEC=r"C:\Windows\System32\cmd.exe", LANG="C", LC_ALL="C",
                        PATH=r"C:\Windows\System32;C:\Windows")
        for key in ("TEMP", "TMP", "APPDATA", "LOCALAPPDATA", "USERPROFILE", "HOME", "PGSYSCONFDIR"):
            self.env[key] = str(self.root)
        for name in ("admin", "owner", "monitor", "inspector", "rep_a", "rep_b", "rep_c", "game_1"):
            self.add_role(name)

    def add_role(self, name):
        check(re.fullmatch("[a-z0-9_]+", name) and name not in self.roles, "bad role")
        self.roles[name] = name + "_" + self.run + "_" + secrets.token_hex(4)
        self.passwords[name] = secrets.token_hex(24)

    def __enter__(self):
        self.root.mkdir()
        local(self.root)
        return self

    def __exit__(self, exc_type, exc, tb):
        errors = []
        for node in list(self.running):
            try:
                self.stop(node)
            except Exception:
                errors.append(node)
        check(not errors, "shutdown failed, preserving the private fixture")
        root = local(self.root)
        check(root.parent == self.home and root.name == "pg-ha-" + self.run, "unsafe cleanup path")
        for p in root.rglob("*"):
            check(not p.lstat().st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT,
                  "linked path in fixture")
        shutil.rmtree(root)
        check(not root.exists(), "fixture cleanup failed")

    def invoke(self, args, data="", *, env=None, timeout=45, allow_error=False, quiet=False):
        # Do not include SQL, args, environment or child logs in errors or evidence.
        output = subprocess.DEVNULL if quiet else subprocess.PIPE
        try:
            proc = subprocess.run(args, input=data.encode("utf-8"), cwd=self.root,
                                  env=env or self.env, timeout=timeout, stdout=output, stderr=output,
                                  creationflags=subprocess.CREATE_NO_WINDOW)
        except subprocess.TimeoutExpired:
            raise RuntimeError(f"{Path(args[0]).name} timed out") from None
        if proc.returncode and not allow_error:
            code = re.search(rb"(?:ERROR|FATAL):\s+([0-9A-Z]{5}):", proc.stderr or b"")
            state = " SQLSTATE " + code[1].decode() if code else ""
            raise RuntimeError(f"{Path(args[0]).name} failed ({proc.returncode}){state}")
        return proc

    def conn(self, node, role="admin", *, tag="observer", variables=None):
        check(node in self.running and re.fullmatch("[a-z0-9_]+", tag), "unexpected client target")
        dsn = (f"host={HOST} hostaddr={HOST} port={self.ports[node]} user={self.roles[role]} "
               f"application_name=ha_{self.run}_{tag} dbname=postgres connect_timeout=3 "
               "sslmode=disable gssencmode=disable")
        args = [self.psql, "-X", "-w", "-qAt", "-v", "ON_ERROR_STOP=1", "-v",
                "VERBOSITY=verbose", "-d", dsn]
        for k, value in (variables or {}).items():
            args.extend(["-v", f"{k}={value}"])
        return args, dict(self.env, PGPASSWORD=self.passwords[role], PGCLIENTENCODING="UTF8")

    def sql(self, node, statement, role="admin", **kwargs):
        args, env = self.conn(node, role, **kwargs)
        return self.invoke(args, statement, env=env).stdout.decode("utf-8").strip()

    def denied(self, node, role, statement=None):
        args, env = self.conn(node, role)
        result = self.invoke(args, statement or "SELECT 1;", env=env, allow_error=True)
        if statement is None:
            check(result.returncode == 2 and b"pg_hba.conf rejects connection" in result.stderr,
                  f"{node} should deny {role} at login")
        else:
            check(result.returncode == 3 and b"42501:" in result.stderr,
                  f"{role} missing privilege denial")

    def boot(self, node):
        folder = local(self.nodes[node])
        check(folder.parent == self.root and folder not in self.retired, "unsafe PGDATA")
        lines = local(folder / "postmaster.pid").read_text("utf-8").splitlines()
        check(len(lines) >= 4 and lines[0].isdigit() and int(lines[0]) > 1
              and Path(lines[1]) == folder and lines[2].isdigit()
              and lines[3] == str(self.ports[node]), "unexpected postmaster")
        return tuple(lines[:4])

    def verify_boot(self, node):
        check(self.running.get(node) == self.boot(node), "postmaster changed")

    def stop(self, node):
        folder = local(self.nodes[node])
        check(node in self.running and folder.parent == self.root, "invalid stop target")
        if (folder / "postmaster.pid").exists():
            if self.running[node] is not None:
                self.verify_boot(node)
            else:
                self.boot(node)
            self.invoke([self.ctl, "stop", "-D", folder, "-m", "fast", "-w", "-t", "30"])
        check(not (folder / "postmaster.pid").exists(), "not stopped")
        self.running.pop(node)

    def hba(self, node, writer=None):
        check(writer is None or (self.primary == node and self.writer is None), "wrong writer")
        lines = [f"host replication {self.roles['rep_'+peer]} {HOST}/32 scram-sha-256"
                 for peer in NODES if peer != node]
        lines.extend(f"host postgres {self.roles[r]} {HOST}/32 scram-sha-256"
                     for r in ("admin", "monitor", writer) if r)
        folder = local(self.nodes[node])
        check(folder not in self.retired, "retired directory")
        (folder / "pg_hba.conf").write_text("\n".join(lines) + "\n" + REJECT, encoding="ascii")
        if node in self.running:
            self.verify_boot(node)
            self.invoke([self.ctl, "reload", "-D", folder])
            check(self.sql(node, "SELECT count(*) FROM pg_hba_file_rules WHERE error IS NOT NULL;") == "0",
                  "invalid pg_hba rules")

    def configure(self, node, source=None, sync=None):
        folder = local(self.nodes[node])
        check(node not in self.running and folder not in self.retired, "unsafe configuration target")
        settings = f"""listen_addresses = '{HOST}'
port = {self.ports[node]}
ssl = off
password_encryption = 'scram-sha-256'
lc_messages = 'C'
max_connections = 40
shared_buffers = '24MB'
wal_level = replica
max_wal_senders = 6
wal_keep_size = '192MB'
max_wal_size = '384MB'
min_wal_size = '32MB'
hot_standby = on
recovery_target_timeline = 'latest'
wal_receiver_status_interval = '1s'
wal_retrieve_retry_interval = '1s'
fsync = on
full_page_writes = on
synchronous_commit = on
autovacuum = off
log_statement = 'none'
log_min_error_statement = panic
"""
        if sync:
            settings += f"synchronous_standby_names = '{config_peer(sync)}'\n"
        if source:
            check(source == self.primary and source != node, "invalid upstream")
            role = "rep_" + node
            port = self.ports[source]
            # Relative to the postmaster's private PGDATA. No ambient pgpass.
            (folder / "replication.pass").write_text(
                f"{HOST}:{port}:replication:{self.roles[role]}:{self.passwords[role]}\n", encoding="ascii")
            settings += (f"primary_conninfo = 'host={HOST} hostaddr={HOST} port={port} "
                         f"user={self.roles[role]} application_name=ha_{node} sslmode=disable "
                         "gssencmode=disable connect_timeout=3 passfile=replication.pass'\n")
        else:
            (folder / "replication.pass").unlink(missing_ok=True)
        if node != self.primary:
            (folder / "standby.signal").touch()
        (folder / "postgresql.conf").write_text(settings, encoding="ascii")
        self.hba(node)

    def start(self, node):
        folder = local(self.nodes[node])
        check(node not in self.running and folder not in self.retired and folder.parent == self.root
              and not (folder / "postmaster.pid").exists()
              and (folder / "standby.signal").exists() == (node != self.primary), "unsafe start")
        self.running[node] = None
        # A background postmaster may inherit pg_ctl's output pipe on Windows.
        self.invoke([self.ctl, "start", "-D", folder, "-w", "-t", "30",
                     "-l", self.root / (node + ".log")], quiet=True)
        self.running[node] = self.boot(node)
        identity = self.sql(node, """SELECT current_setting('data_directory'), inet_server_addr(),
                inet_server_port(), pg_is_in_recovery(), system_identifier FROM pg_control_system();""").split("|")
        check(len(identity) == 5 and Path(identity[0]) == folder and identity[1:4] ==
              [HOST, str(self.ports[node]), "f" if node == self.primary else "t"], "wrong PGDATA")
        check(identity[4].isdecimal() and self.system in (None, identity[4]), "wrong cluster")
        self.system = identity[4]

    def writer_sql(self, name):
        login, owner = self.roles[name], self.roles["owner"]
        return f"""CREATE ROLE {login} LOGIN PASSWORD '{self.passwords[name]}' IN ROLE {owner};
            ALTER ROLE {login} IN DATABASE postgres SET role = '{owner}';"""

    def initialize(self):
        versions = {self.invoke([local(path), "--version"]).stdout.decode("ascii").split()[-1]
                    for path in (self.pg / "initdb.exe", self.pg / "postgres.exe", self.ctl, self.psql)}
        check(len(versions) == 1, "different PostgreSQL tool versions")
        self.version = versions.pop()
        check(self.version.startswith("17."), "PostgreSQL 17 required")
        self.primary, self.sync = "a", "b"
        password_file = self.root / "init.pass"
        password_file.write_text(self.passwords["admin"] + "\n", encoding="ascii")
        self.invoke([self.pg / "initdb.exe", "-D", self.nodes["a"], "-U", self.roles["admin"],
                     "--pwfile", password_file, "--auth=scram-sha-256", "--encoding=UTF8", "--locale=C",
                     "--no-instructions"], timeout=90)
        password_file.unlink()
        self.configure("a")
        self.start("a")
        for name in ("monitor", "rep_a", "rep_b", "rep_c"):
            extra = "REPLICATION" if name.startswith("rep_") else ""
            self.sql("a", f"CREATE ROLE {self.roles[name]} LOGIN {extra} PASSWORD '{self.passwords[name]}';")
        self.sql("a", f"""CREATE ROLE {self.roles['owner']} NOLOGIN;
            REVOKE CREATE ON SCHEMA public FROM PUBLIC;
            GRANT CREATE ON SCHEMA public TO {self.roles['owner']};
            CREATE TABLE public.ha_barrier (id int PRIMARY KEY, generation int NOT NULL);
            INSERT INTO public.ha_barrier VALUES (1, 0);
            {self.writer_sql('game_1')}""")
        self.sql("a", local(HERE / "install_probe.sql").read_text("utf-8"),
                 variables={"reader": self.roles["inspector"], "observer": self.roles["monitor"]})
        self.stop("a")
        for node in "bc":
            shutil.copytree(local(self.nodes["a"]), self.nodes[node])
            self.configure(node, source="a")
        self.configure("a", sync="b")
        for node in NODES:
            self.start(node)
        self.verify_primary()

    def verify_primary(self):
        node = self.primary
        self.verify_boot(node)
        row = self.sql(node, """SELECT system_identifier,
            left(pg_walfile_name(pg_current_wal_insert_lsn()), 8),
            current_setting('synchronous_standby_names'), current_setting('synchronous_commit'),
            current_setting('fsync'), current_setting('full_page_writes')
            FROM pg_control_system() WHERE NOT pg_is_in_recovery();""").split("|")
        check(row == [self.system, f"{self.timeline:08X}", config_peer(self.sync), "on", "on", "on"],
              "unexpected primary identity or policy")

    def mark(self):
        result = self.sql(self.primary, "SELECT pg_current_wal_insert_lsn();")
        lsn(result)
        return result

    def cover(self, node, mark):
        """Cross-check both ends. Caller samples an upper bound AFTER COMMIT."""
        self.verify_primary()
        self.verify_boot(node)
        lsn(mark)
        state = "sync" if node == self.sync else "async"
        src = self.primary
        sender = wait_for(lambda: self.sql(src, f"""SELECT flush_lsn, replay_lsn FROM pg_stat_replication
            WHERE state='streaming' AND sync_state='{state}' AND application_name='ha_{node}'
              AND usename='{self.roles['rep_'+node]}' AND client_addr='{HOST}'::inet
              AND pg_current_wal_flush_lsn() >= '{mark}'::pg_lsn AND flush_lsn >= '{mark}'::pg_lsn
              AND replay_lsn >= '{mark}'::pg_lsn;"""), f"{src}->{node} sender").split("|")
        standby = wait_for(lambda: self.sql(node, f"""SELECT pg_last_wal_receive_lsn(),pg_last_wal_replay_lsn()
            FROM pg_stat_wal_receiver WHERE status='streaming' AND pg_is_in_recovery()
              AND sender_host='{HOST}' AND sender_port={self.ports[src]} AND received_tli={self.timeline}
              AND (SELECT system_identifier FROM pg_control_system())='{self.system}'::bigint
              AND pg_last_wal_receive_lsn() >= '{mark}'::pg_lsn AND pg_last_wal_replay_lsn() >= '{mark}'::pg_lsn;
            """), f"{src}->{node} receiver").split("|")
        check(len(sender) == len(standby) == 2 and all(lsn(p) >= lsn(mark) for p in sender + standby),
              "marker not covered")
        return dict(source=src, replica=node, state=state, timeline=self.timeline, mark=mark,
                    flush=sender[0], replay=sender[1], received=standby[0], applied=standby[1])

    def admit(self):
        """No realm login until a new synchronous write has reached both endpoints."""
        node = self.primary
        check(self.writer is None and self.sync in self.running, "writer gate order")
        self.cover(self.sync, self.mark())
        name = f"game_{self.timeline}"
        if self.timeline > 1:
            self.add_role(name)
            former = self.roles[f"game_{self.timeline-1}"]
            self.sql(node, f"BEGIN; ALTER ROLE {former} NOLOGIN; {self.writer_sql(name)} COMMIT;")
        self.denied(node, name)
        self.sql(node, f"UPDATE public.ha_barrier SET generation={self.timeline} WHERE id=1;")
        proof = self.cover(self.sync, self.mark())
        for n in (node, self.sync):
            check(self.sql(n, "SELECT generation FROM public.ha_barrier;") == str(self.timeline),
                  "barrier not replayed")
        self.hba(node, name)
        self.writer = name
        check(self.sql(node, "SELECT current_user;", name) == self.roles["owner"], "incorrect schema role")
        self.denied(self.sync, name)
        if self.timeline > 1:
            self.denied(node, f"game_{self.timeline-1}")
        return proof

    def revoke(self):
        node = self.primary
        check(self.writer and node in self.running, "no admitted writer")
        self.hba(node)
        self.denied(node, self.writer)
        writer = self.roles[self.writer]
        wait_for(lambda: self.sql(node,
            f"SELECT count(*) FROM pg_stat_activity WHERE usename='{writer}';") == "0", "old pool exit")
        self.writer = None

    def rotate_game(self):
        """Replace the first game process without promoting PostgreSQL."""
        check(self.timeline == 1 and self.writer == "game_1", "wrong game restart order")
        self.revoke()
        self.roles["retired"] = self.roles.pop("game_1")
        self.passwords["retired"] = self.passwords.pop("game_1")
        self.add_role("game_1")
        self.sql(self.primary, f"BEGIN; ALTER ROLE {self.roles['retired']} NOLOGIN; "
                 f"{self.writer_sql('game_1')} COMMIT;")
        self.admit()
        self.denied(self.primary, "retired")

    def fork_marker(self):
        """Cancel the isolated fixture's *own* blocked marker, never a player operation."""
        node = self.primary
        check(set(self.running) == {node} and not self.writer, "marker injection order")
        self.verify_primary()
        check(self.sql(node, "SELECT count(*) FROM pg_stat_replication;") == "0", "peer still present")
        args, env = self.conn(node, tag="marker")
        before = self.mark()
        with subprocess.Popen(args, cwd=self.root, env=env, stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                              creationflags=subprocess.CREATE_NO_WINDOW) as proc:
            try:
                proc.stdin.write(b"BEGIN;\nUPDATE public.ha_barrier SET generation=-1;\nCOMMIT;\n")
                proc.stdin.flush()
                predicate = f"""application_name='ha_{self.run}_marker' AND datname='postgres'
                    AND usename='{self.roles['admin']}' AND client_addr='{HOST}'::inet
                    AND inet_server_port()={self.ports[node]} AND NOT pg_is_in_recovery()
                    AND backend_type='client backend' AND state='active' AND btrim(query)='COMMIT;'
                    AND wait_event_type='IPC' AND wait_event='SyncRep'"""
                pid = wait_for(lambda: self.sql(node, f"SELECT pid FROM pg_stat_activity WHERE {predicate};"),
                               "test marker waiting for synchronous replication")
                check(pid.isdecimal() and proc.poll() is None, "ambiguous waiting client")
                self.verify_boot(node)
                check(self.sql(node, f"""SELECT pg_cancel_backend(pid) FROM pg_stat_activity
                       WHERE {predicate} AND pid={pid} AND NOT EXISTS (SELECT 1 FROM pg_stat_replication);""")
                      == "t", "marker cancellation failed")
                _, stderr = proc.communicate(timeout=10)
                check(proc.returncode == 0 and b"01000:" in stderr and b"synchronous replication" in stderr,
                      "missing PG cancellation warning")
            finally:
                if proc.poll() is None:
                    proc.kill()
        after = self.mark()
        check(lsn(after) > lsn(before) and self.sql(node, "SELECT generation FROM public.ha_barrier;") == "-1",
              "missing local marker")
        return dict(before=before, after=after, warning="01000", released=False)

    def swap_sync(self, replacement):
        """The surviving candidate must already cover the sampled WAL position."""
        old = self.sync
        check(old != replacement and replacement != self.primary and self.writer, "wrong replacement")
        proof = self.cover(replacement, self.mark())
        folder = local(self.nodes[self.primary])
        self.verify_boot(self.primary)
        config = local(folder / "postgresql.conf")
        text = config.read_text("ascii")
        check(text.count(config_peer(old)) == 1, "unexpected policy")
        config.write_text(text.replace(config_peer(old), config_peer(replacement)), encoding="ascii")
        self.invoke([self.ctl, "reload", "-D", folder])
        wait_for(lambda: self.sql(self.primary, "SHOW synchronous_standby_names;") == config_peer(replacement),
                 "new synchronous policy")
        self.sync = replacement
        return dict(before=proof, after=self.cover(replacement, self.mark()))

    def fence(self, game=None):
        old = self.primary
        if game is None:
            check(set(self.running) == {old} and not self.writer, "drain first")
        else:
            check(set(self.running) == set(NODES) and self.writer and game.healthy(), "live domain required")
            self.hba(old)
            self.denied(old, self.writer)
        self.verify_boot(old)
        self.stop(old)
        if game is not None:
            game.expect_lease_loss()
            self.writer = None
        folder = local(self.nodes[old])
        (folder / "pg_hba.conf").write_text(REJECT, encoding="ascii")
        (folder / "standby.signal").touch()
        self.retired.append(folder)
        self.primary = None
        self.verify_fence()
        for node in list(self.running):
            self.stop(node)

    def verify_fence(self):
        check(self.retired and not self.writer, "writer not fenced")
        for old in self.retired:
            check(not (local(old) / "postmaster.pid").exists() and (old / "standby.signal").is_file()
                  and (old / "pg_hba.conf").read_text("ascii") == REJECT, "retired PGDATA not isolated")

    def candidate(self, node, proof):
        self.verify_fence()
        check(self.primary is None and node in self.running, "unexpected promotion target")
        self.verify_boot(node)
        row = self.sql(node, """SELECT system_identifier, pg_last_wal_replay_lsn(),
            (SELECT timeline_id FROM pg_control_checkpoint())
            FROM pg_control_system() WHERE pg_is_in_recovery()
            AND current_setting('primary_conninfo')='' AND NOT EXISTS (SELECT 1 FROM pg_stat_wal_receiver);
            """).split("|")
        check(len(row) == 3 and row[0] == self.system and row[2] == str(self.timeline),
              "detached recovery on original timeline required")
        return dict(node=node, replay=row[1], registered=(node == self.sync == proof["replica"]),
                    covered=lsn(row[1]) >= lsn(proof["mark"]))

    def promote(self, old, spare, proof, marker):
        self.verify_fence()
        new = self.sync
        check(self.primary is None and not self.running and set((old, new, spare)) == set(NODES)
              and self.retired[-1] == self.nodes[old]
              and proof["source"] == old and proof["replica"] == new and proof["state"] == "sync"
              and proof["timeline"] == self.timeline
              and all(lsn(proof[k]) >= lsn(proof["mark"]) for k in ("flush", "replay", "received", "applied")),
              "unexpected promotion proof")
        for n in (new, spare):
            self.configure(n, sync=spare if n == new else None)
            self.start(n)
        refused = self.candidate(spare, proof)
        check(not refused["registered"] and (marker is None or not refused["covered"]),
              "stale or unregistered spare was eligible")
        eligible = self.candidate(new, proof)
        check(eligible["registered"] and eligible["covered"], "registered member is behind")
        check(self.sql(new, "SELECT generation FROM public.ha_barrier;") == str(self.timeline),
              "unconfirmed local marker on candidate")
        self.verify_fence()
        self.verify_boot(new)
        self.invoke([self.ctl, "promote", "-D", self.nodes[new], "-w", "-t", "30"])
        self.primary, self.sync = new, spare
        self.timeline += 1
        self.verify_primary()
        history = local(self.nodes[new] / "pg_wal" / f"{self.timeline:08X}.history")
        lines = [s.split() for s in history.read_text("ascii").splitlines()
                 if s.strip() and not s.lstrip().startswith("#")]
        check([int(line[0]) for line in lines] == list(range(1, self.timeline)), "wrong timeline ancestry")
        fork = lines[-1][1]
        check(lsn(proof["mark"]) <= lsn(fork) and
              (marker is None or lsn(fork) <= lsn(marker["before"]) < lsn(marker["after"])),
              "fork does not cover confirmed history")
        self.denied(new, f"game_{self.timeline-1}")
        self.denied(new, "owner")
        self.stop(spare)
        self.configure(spare, source=new)
        self.start(spare)
        barrier = self.admit()
        return dict(rejected=refused, accepted=eligible, fork=fork, barrier=barrier)

    def rebuild(self, old):
        """Online physical backup from our live new primary into a brand new standby."""
        check(self.nodes[old] == self.retired[-1] and old not in self.running
              and self.writer and set(self.running) == set(NODES) - {old}, "invalid rejoin order")
        source = self.primary
        self.cover(self.sync, self.mark())
        folder = local(self.nodes[source])
        target = self.root / f"{old}-{self.timeline}"
        check(not target.exists() and not any((folder / "pg_tblspc").iterdir()), "unsupported backup layout")
        marker = self.root / f"begin-{self.timeline}.txt"
        args, env = self.conn(source, tag="online_backup")
        # Keep a single backend for start/stop. Closing it aborts a failed backup.
        with subprocess.Popen(args, cwd=self.root, env=env, stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                              creationflags=subprocess.CREATE_NO_WINDOW) as proc:
            try:
                proc.stdin.write((f"\\o {marker.name}\nSELECT pg_backup_start('ha-rejoin', true);\n"
                                  "\\o\n").encode("ascii"))
                proc.stdin.flush()
                start = wait_for(lambda: marker.read_text("ascii").strip() if marker.exists() else None,
                                 "backup start")
                lsn(start)
                # The fixture has no tablespaces, replication slots or user-created links.
                # WAL is kept on the source for streaming recovery. No live PID, credentials,
                # transient files or primary's admission policy are copied.
                skip = {"postmaster.pid", "postmaster.opts", "backup_label", "tablespace_map",
                        "pg_wal", "postgresql.conf", "postgresql.auto.conf", "pg_hba.conf",
                        "standby.signal", "recovery.signal", "replication.pass"}
                empty = {"pg_dynshmem", "pg_notify", "pg_replslot", "pg_serial", "pg_snapshots",
                         "pg_stat_tmp", "pg_subtrans"}
                def ignore(directory, files):
                    for name in files:
                        check(not (Path(directory) / name).lstat().st_file_attributes
                              & stat.FILE_ATTRIBUTE_REPARSE_POINT, "linked file in backup source")
                    if Path(directory) == folder:
                        return skip
                    if Path(directory).name in empty:
                        return files
                    return [name for name in files if name.startswith("pgsql_tmp")]
                shutil.copytree(folder, target, ignore=ignore)
                stop_sql = b"SELECT lsn, encode(convert_to(labelfile,'UTF8'),'hex'), length(spcmapfile) FROM pg_backup_stop(false);\n"
                output, _ = proc.communicate(stop_sql, timeout=45)
                check(proc.returncode == 0, "backup stop failed")
            finally:
                if proc.poll() is None:
                    proc.kill()
        end, encoded, maps = output.decode("ascii").strip().split("|")
        check(maps == "0" and lsn(start) < lsn(end), "unexpected backup metadata")
        (target / "backup_label").write_bytes(bytes.fromhex(encoded))
        (target / "pg_wal" / "archive_status").mkdir(parents=True)
        (target / "pg_wal" / "summaries").mkdir()
        for history in (folder / "pg_wal").glob("*.history"):
            shutil.copyfile(local(history), target / "pg_wal" / history.name)
        self.nodes[old] = target
        self.configure(old, source=source)
        self.start(old)
        proof = self.cover(old, self.mark())
        check(proof["state"] == "async" and lsn(proof["applied"]) >= lsn(end), "bad rejoin")
        self.denied(old, self.writer)
        self.denied(old, f"game_{self.timeline-1}")
        check(self.sql(old, "SELECT generation FROM public.ha_barrier;") == str(self.timeline),
              "old branch survived rebuild")
        return dict(start=start, end=end, standby=proof)
