"""Windows loopback test. Creates its own PostgreSQL cluster and temporary credentials."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager, ExitStack
from http.client import HTTPConnection, HTTPException
import json
import os
from pathlib import Path
import secrets
import shutil
import socket
import subprocess
import tempfile
import time


HOST = "127.0.0.1"
PRIMARY = 6177445104


def check(condition, message):
    if not condition:
        raise RuntimeError(message)


@contextmanager
def scratch():
    # PostgreSQL creates a restricted token on Windows. Use the profile's
    # inherited ACL, not a mode-0700 ACL that only names Administrators.
    parent = Path(tempfile.gettempdir()).resolve(strict=True)
    name = "ofsf-manager-" + secrets.token_hex(16)
    root = parent / name
    root.mkdir()
    try:
        yield root
    finally:
        check(root.resolve(strict=True) == parent / name, "unexpected fixture path")
        check(not (root / "cluster/postmaster.pid").exists(), "refusing to remove a live cluster")
        shutil.rmtree(root)


def wait(probe, label, timeout=120):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            result = probe()
            if result:
                return result
        except (OSError, HTTPException, json.JSONDecodeError):
            pass  # The manager socket changes owners at a clean handoff.
        time.sleep(.15)
    raise RuntimeError("timeout waiting for " + label)


def bind(port):
    sock = socket.socket()
    sock.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
    sock.bind((HOST, port))
    return sock


def listening(port):
    with socket.socket() as sock:
        sock.settimeout(.5)
        return sock.connect_ex((HOST, port)) == 0


class Fixture:
    def __init__(self, args, root):
        self.root = Path(root)
        self.pg = args.pg_bin.resolve(strict=True)
        self.psql = args.psql.resolve(strict=True)
        self.server = args.server.resolve(strict=True)
        self.resources = args.resources.resolve(strict=True)
        self.with_browser = getattr(args, "browser", False)
        self.base = dict(SystemRoot=r"C:\Windows", WINDIR=r"C:\Windows",
                         COMSPEC=r"C:\Windows\System32\cmd.exe", LANG="C", LC_ALL="C",
                         PATH=r"C:\Windows\System32;C:\Windows")
        for name in ("HOME", "TEMP", "TMP", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "PGSYSCONFDIR"):
            self.base[name] = str(root)
        with ExitStack() as stack:
            self.port, self.game, self.http, self.admin = [
                stack.enter_context(bind(0)).getsockname()[1] for _ in range(4)]
        self.user = "fixture_" + secrets.token_hex(8)
        self.password = secrets.token_hex(20)
        self.root_password = secrets.token_hex(16)
        self.bearer = secrets.token_hex(24)
        self.session = secrets.token_hex(16)
        self.flags = dict(cwd=root, creationflags=subprocess.CREATE_NO_WINDOW)

    def run(self, command, text="", env=None, quiet=False):
        try:
            target = subprocess.DEVNULL if quiet else subprocess.PIPE
            proc = subprocess.run(command, input=text.encode(), env=env or self.base, timeout=90,
                                  stdout=target, stderr=target, **self.flags)
        except subprocess.TimeoutExpired:
            raise RuntimeError(f"{Path(command[0]).name} timed out") from None
        check(proc.returncode == 0, f"{Path(command[0]).name} failed ({proc.returncode})")
        return (proc.stdout or b"").decode().strip()

    def query(self, statement, database="postgres"):
        args = [self.psql, "-X", "-qAtw", "-v", "ON_ERROR_STOP=1", "-h", HOST,
                "-p", str(self.port), "-U", self.user, "-d", database]
        return self.run(args, statement, dict(self.base, PGPASSWORD=self.password))

    @contextmanager
    def database(self):
        data = self.root / "cluster"
        password = self.root / "init.pass"
        password.write_text(self.password + "\n", encoding="ascii")
        self.run([self.pg / "initdb.exe", "-D", data, "-U", self.user, "--pwfile", password,
                  "--auth=scram-sha-256", "--encoding=UTF8", "--locale=C", "--no-instructions"])
        password.unlink()
        (data / "postgresql.conf").write_text(
            f"listen_addresses='{HOST}'\nport={self.port}\nshared_buffers='24MB'\n"
            "max_connections=48\nlog_min_error_statement=panic\n", encoding="ascii")
        (data / "pg_hba.conf").write_text(
            f"host all {self.user} {HOST}/32 scram-sha-256\nhost all all {HOST}/32 reject\n",
            encoding="ascii")
        ctl = [self.pg / "pg_ctl.exe", "-D", data, "-w", "-t", "30"]
        self.run(ctl + ["start", "-l", self.root / "postmaster.log"], quiet=True)
        try:
            real = self.query("SELECT current_setting('data_directory'), inet_server_port()").split("|")
            check(Path(real[0]) == data and int(real[1]) == self.port, "unexpected database")
            self.query("CREATE DATABASE operators")
            yield
        finally:
            pid = (data / "postmaster.pid").read_text(encoding="utf-8").splitlines()
            check(Path(pid[1]) == data and int(pid[3]) == self.port, "unexpected postmaster")
            self.run(ctl + ["stop", "-m", "fast"], quiet=True)

    @contextmanager
    def game_server(self, https=None):
        dsn = f"postgresql://{self.user}:{self.password}@{HOST}:{self.port}/"
        env = dict(self.base, OFSF_DATABASE_URL=dsn + "postgres?sslmode=disable",
                   OFSF_OPERATOR_DATABASE_URL=dsn + "operators?sslmode=disable",
                   OFSF_ADMIN_INITIAL_PASSWORD=self.root_password, OF_ADMIN_PORT=str(self.admin),
                   OF_ADMIN_TOKEN=self.bearer, OF_NATIVE_SESSION=self.session,
                   OF_REGISTRATION="closed", OF_ACCOUNT_REGISTRATION="open")
        if https:
            port, cert, key = https
            env.update(OFSF_ADMIN_HTTPS_LISTEN=f"{HOST}:{port}", OFSF_ADMIN_HTTPS_ORIGIN=f"https://{HOST}:{port}",
                       OFSF_ADMIN_HTTPS_CERT=str(cert), OFSF_ADMIN_HTTPS_KEY=str(key))
        args = [self.server, "--resources", self.resources, "--game", f"{HOST}:{self.game}",
                "--http", f"{HOST}:{self.http}", "--workers", "3", "--pg-connections", "6"]
        with (self.root / "server.log").open("ab") as log:
            self.host = subprocess.Popen(args, env=env, stdout=log, stderr=log,
                                         stdin=subprocess.DEVNULL, **self.flags)
        try:
            self.await_phase("running")
            yield
        finally:
            if self.host.poll() is None:
                self.host.terminate()  # Only this test's retained private host handle.
                self.host.wait(timeout=10)
            ports = [self.game, self.http, self.admin] + ([https[0]] if https else [])
            wait(lambda: not any(map(listening, ports)), "port release", 30)

    def request(self, path, body=None, cookie=None, port=None):
        headers = {"Content-Type": "application/json"}
        if port is None:
            if cookie is None:
                headers["Authorization"] = "Bearer " + self.bearer
            elif cookie:
                headers["Cookie"] = cookie
        with closing(HTTPConnection(HOST, port or self.admin, timeout=35)) as client:
            client.request("GET" if body is None else "POST", path,
                           None if body is None else json.dumps(body), headers)
            reply = client.getresponse()
            return (reply.status, json.loads(reply.read()),
                    reply.getheader("Set-Cookie", "").split(";", 1)[0])

    def op(self, name, body=None, cookie=None, status=200):
        code, reply, _ = self.request("/admin/v1/operations/" + name, body, cookie)
        check(code == status, f"{name} returned {code}, expected {status}")
        return reply.get("result", reply.get("error"))

    def login(self, username, password, phase):
        code, reply, cookie = self.request("/admin/v1/auth/login", dict(username=username, password=password), "")
        check(code == 200 and cookie and reply["result"]["lifecycle"] == phase, "operator login")
        return cookie

    def await_phase(self, target, cookie=None):
        def matches():
            check(self.host.poll() is None, "host exited while waiting for " + target)
            code, reply, _ = self.request("/admin/v1/auth/session", cookie=cookie)
            return code == 200 and reply["result"]["lifecycle"] == target
        wait(matches, target)
        print("PASS", target, flush=True)

    def offline(self):
        check(not listening(self.game) and not listening(self.http), "player sockets survived")
        check(self.query(f"SELECT pg_try_advisory_lock({PRIMARY})") == "t", "lease still busy")
        check(self.op("realm.status")["lifecycle"] == "standby", "standby status")
        check(self.op("accounts.list", status=409)["code"] == "realm_not_running", "idle data access")

    def full_exit(self):
        check(self.op("realm.stop", {}) == {"requested": True}, "legacy response")
        check(self.host.wait(timeout=30) == 0, "host did not fully exit")
        print("PASS full exit", flush=True)

    def browser(self):
        node = shutil.which("node")
        check(node and os.environ.get("MANAGER_BROWSER"), "set MANAGER_BROWSER to the local Edge executable")
        env = dict(self.base, MANAGER_BROWSER=os.environ["MANAGER_BROWSER"],
                   NODE_PATH=os.environ.get("NODE_PATH", ""))
        script = Path(__file__).resolve().with_name("realm_lifecycle_browser.mjs")
        result = self.run([node, script], json.dumps([self.admin, self.root_password]), env)
        check(result == "PASS", "unexpected browser output")
        print("PASS real browser login, standby, reload, start, return to settings", flush=True)

    def tls_handoff(self):
        from datetime import datetime, timedelta, timezone
        from http.client import HTTPSConnection
        import ipaddress
        import ssl
        from cryptography import x509
        from cryptography.hazmat.primitives import hashes, serialization
        from cryptography.hazmat.primitives.asymmetric import ec
        import psutil

        with bind(0) as sock:
            port = sock.getsockname()[1]
        key = ec.generate_private_key(ec.SECP256R1())
        name = x509.Name([x509.NameAttribute(x509.NameOID.COMMON_NAME, "loopback fixture")])
        now = datetime.now(timezone.utc)
        cert = (x509.CertificateBuilder().subject_name(name).issuer_name(name)
                .serial_number(x509.random_serial_number()).public_key(key.public_key())
                .not_valid_before(now - timedelta(minutes=1)).not_valid_after(now + timedelta(hours=1))
                .add_extension(x509.SubjectAlternativeName([x509.IPAddress(ipaddress.ip_address(HOST))]), False)
                .sign(key, hashes.SHA256()))
        crt, pem = self.root / "fixture.crt", self.root / "fixture.key"
        crt.write_bytes(cert.public_bytes(serialization.Encoding.PEM))
        private = key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
                                    serialization.NoEncryption())
        pem.write_bytes(private)
        trusted = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        trusted.load_verify_locations(cafile=crt)
        origin = f"https://{HOST}:{port}"

        def request(path, body=None, cookie="", source=origin, expected=200):
            with closing(HTTPSConnection(HOST, port, timeout=30, context=trusted)) as client:
                client.request("GET" if body is None else "POST", "/admin/v1/" + path,
                               None if body is None else json.dumps(body),
                               {"Content-Type": "application/json", "Origin": source, "Cookie": cookie})
                response = client.getresponse()
                check(response.status == expected, f"TLS {path} returned {response.status}")
                return json.loads(response.read()).get("result"), response.getheader("Set-Cookie", "")

        def assert_ports(pid, wanted):
            sockets = psutil.Process(pid).net_connections(kind="tcp")
            check({s.laddr.port for s in sockets if s.status == psutil.CONN_LISTEN} == wanted,
                  "listener ownership mismatch")

        with self.game_server((port, crt, pem)):
            active = {self.game, self.http, self.admin, port}
            assert_ports(self.op("realm.telemetry")["runtime"]["pid"], active)
            _, token = request("auth/login", {"username": "root", "password": self.root_password})
            check("; Secure" in token and "HttpOnly" in token, "insecure TLS cookie")
            cookie = token.split(";", 1)[0]
            request("operations/realm.standby", {}, cookie, "https://invalid.example", 403)
            request("operations/realm.standby", {}, cookie)
            self.await_phase("standby")
            assert_ports(self.host.pid, {self.admin, port})
            pem.write_bytes(b"invalid replacement key")
            request("operations/realm.start", {}, cookie)
            self.await_phase("start_failed")
            session, _ = request("auth/session", cookie=cookie)
            check(session["lifecycle"] == "start_failed", "lost TLS standby on startup failure")
            pem.write_bytes(private)
            request("operations/realm.start", {}, cookie)
            self.await_phase("running")
            assert_ports(self.op("realm.telemetry")["runtime"]["pid"], active)
            check(request("auth/session", cookie=cookie)[0]["lifecycle"] == "running", "TLS session continuity")
            self.full_exit()
            print("PASS HTTPS, origin checks, same listener owner, failed TLS replacement and recovery", flush=True)

    def exercise(self):
        with self.game_server():
            start_pid = self.op("realm.telemetry")["runtime"]["pid"]
            check(start_pid != self.host.pid, "missing worker")
            self.op("realm.start", {}, "", 401)
            self.op("realm.start", {}, status=409)
            self.op("realm.standby", {"path": "invalid"}, status=400)
            self.op("realm.stop", {"command": "invalid"}, status=400)
            root = self.login("root", self.root_password, "running")
            credentials = {}
            for name, operation in (("starter", "realm.start"), ("stopper", "realm.standby")):
                password = credentials[name] = secrets.token_hex(12)
                status, _, _ = self.request("/admin/v1/operators",
                    dict(username=name, password=password, operations=[operation]), root)
                check(status == 200, "operator creation")
            stopper = self.login("stopper", credentials["stopper"], "running")
            self.op("realm.start", {}, stopper, 403)
            self.op("realm.stop", {}, stopper, 403)
            self.op("capacity.set", {"limit": 113}, root)
            check(self.op("realm.standby", {}, stopper)["lifecycle"] == "stopping", "stop receipt")
            self.await_phase("standby", root)
            self.offline()
            starter = self.login("starter", credentials["starter"], "standby")
            self.op("realm.status", cookie=starter, status=403)
            self.op("realm.standby", {}, starter, 403)
            self.op("realm.start", {"args": []}, starter, 400)
            self.op("realm.start", {}, stopper, 403)
            code, schema, _ = self.request("/admin/v1/schema", cookie=starter)
            check(code == 200 and list(schema["result"]["operations"]) == ["realm.start"],
                  "starter permission scope")
            with ThreadPoolExecutor(1) as maintenance:
                held = maintenance.submit(self.query, f"SELECT pg_advisory_lock({PRIMARY}); SELECT pg_sleep(5);")
                wait(lambda: self.query(f"SELECT pg_try_advisory_lock({PRIMARY})") == "f", "maintenance", 3)
                check(self.op("realm.start", {}, starter, 409)["code"] == "state_busy", "maintenance lock")
                self.await_phase("standby", starter)
                held.result()
            with bind(self.game) as blocker:
                blocker.listen()
                def attempt(_):
                    return self.request("/admin/v1/operations/realm.start", {}, starter)[0]
                with ThreadPoolExecutor(3) as jobs:
                    check(sorted(jobs.map(attempt, range(3))) == [200, 409, 409], "concurrent starts")
                self.await_phase("start_failed", starter)
                check(not listening(self.http), "failed start left account socket")
            check(self.op("realm.start", {}, starter)["lifecycle"] == "starting", "start receipt")
            self.await_phase("running", root)
            meta = self.op("realm.telemetry")
            check(meta["runtime"]["pid"] != start_pid and meta["capacity"]["limit"] == 113,
                  "fresh worker did not load durable capacity")
            check(self.request("/healthz", port=self.http)[1]["nativeSession"] == self.session and
                  listening(self.game), "wrong instance or sockets")
            audit = self.query("SELECT actor, operation FROM of_native_management_audit "
                               "WHERE operation LIKE 'realm.%' ORDER BY seq").splitlines()
            check(audit == ["stopper|realm.standby", "starter|realm.start", "starter|realm.start"],
                  "unexpected audit trail")
            print("PASS isolated permissions, session continuity, concurrent starts, recovery, audit", flush=True)
            self.op("realm.standby", {}, stopper)
            self.await_phase("standby", starter)
            self.offline()
            self.full_exit()
        with self.game_server():
            if self.with_browser:
                self.browser()
            self.full_exit()
        with self.game_server():
            self.op("realm.standby", {})
            self.await_phase("standby")
            self.op("realm.start", {})
            self.full_exit()  # Script stop while the replacement is still booting.
        with self.game_server():
            self.host.terminate()
            self.host.wait(timeout=10)
        check(self.query(f"SELECT pg_try_advisory_lock({PRIMARY})") == "t", "orphaned generation")
        print("PASS parent loss releases worker, ports and lease", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--browser", action="store_true", help="also run the real Edge/Playwright round trip")
    parser.add_argument("--https", action="store_true", help="exercise a temporary certificate with cryptography and psutil")
    for argument in ("pg-bin", "psql", "server", "resources"):
        parser.add_argument("--" + argument, type=Path, required=True)
    with scratch() as folder:
        args = parser.parse_args()
        fixture = Fixture(args, folder)
        with fixture.database():
            fixture.exercise()
            if args.https:
                fixture.tls_handoff()
