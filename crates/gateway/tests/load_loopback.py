"""Run the Rust TLS transport capacity benchmark on a temporary local topology."""
import argparse
from contextlib import ExitStack, contextmanager
import os
from pathlib import Path
from queue import Queue
import sqlite3
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Thread
import time


sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "tests"))
from host_memory import memory_available_mib


@contextmanager
def daemon(command, env):
    with subprocess.Popen(command, env=env, stdout=subprocess.PIPE, text=True) as process:
        try:
            ready = Queue()
            Thread(target=lambda: ready.put(process.stdout.readline()), daemon=True).start()
            line = ready.get(timeout=15).strip()
            if not line.endswith(tuple(str(i) for i in range(10))):
                raise RuntimeError(f"Child failed to start: {line}")
            yield line.rsplit(" ", 1)[-1]
        finally:
            if process.poll() is None:
                process.terminate()
                process.wait(timeout=60)


def run(args):
    root = args.server.resolve(strict=True)
    platform = "win64" if sys.platform == "win32" else "linux-x86_64"
    sys.path[:0] = [str(root / p) for p in ("app", "app/upstream", "vendor/common", f"vendor/{platform}", "tests")]
    from test_native_player_gateway import certificates
    gateway = args.binary.resolve(strict=True)
    driver = args.driver.resolve(strict=True)
    env = dict(os.environ, TOKIO_WORKER_THREADS=str(args.workers))
    with TemporaryDirectory(prefix="of-tunnel-load-") as tmp, ExitStack() as stack:
        temp = Path(tmp)
        certs = certificates(temp)
        if not certs:
            raise RuntimeError("OpenSSL is required")
        with sqlite3.connect(temp / "identity.sqlite3") as identity:
            identity.execute("CREATE TABLE realm_gateway_key(id INTEGER PRIMARY KEY, key BLOB NOT NULL)")
            identity.execute("INSERT INTO realm_gateway_key VALUES(1, randomblob(32))")
        identity.close()
        echo = stack.enter_context(daemon([driver, "echo", "127.0.0.1:0"], env))
        address = stack.enter_context(daemon([
            gateway, "--listen", "127.0.0.1:0", "--http", "127.0.0.1:1", "--game", echo,
            "--state", temp, "--cert", certs / "server.pem", "--key", certs / "server.key",
            "--max-connections", str(args.clients)], env))
        stop = temp / "stop-admission"
        command = [driver, "load", address, "localhost", certs / "ca.pem", args.source,
                   str(args.source_port), str(args.clients), str(args.rps), str(args.rounds), stop]
        start = time.monotonic()
        initial = low = memory_available_mib()
        print(f"loopback TLS echo; workers_per_process={args.workers} clients={args.clients} "
              f"rps={args.rps} rounds={args.rounds} initial_free_mib={initial}", flush=True)
        with subprocess.Popen(command, env=env) as process:
            try:
                while process.poll() is None:
                    available = memory_available_mib()
                    low = min(available, low)
                    if available < args.reserve_mib and not stop.exists():
                        print(f"Available memory {available} MiB reached admission limit", flush=True)
                        stop.touch()
                    if time.monotonic() - start > args.timeout:
                        raise TimeoutError("Load driver exceeded wall-clock deadline")
                    time.sleep(.2)
                print(f"sampled_low_free_mib={low}", flush=True)
                return process.returncode
            finally:
                if process.poll() is None:
                    process.terminate()
                    process.wait(timeout=10)


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--server", type=Path, required=True)
    cli.add_argument("--binary", type=Path, required=True)
    cli.add_argument("--driver", type=Path, required=True)
    cli.add_argument("--clients", type=int, default=1024)
    cli.add_argument("--rps", type=int, default=1000)
    cli.add_argument("--rounds", type=int, default=4)
    cli.add_argument("--workers", type=int, default=4)
    cli.add_argument("--source", default="127.0.0.2")
    cli.add_argument("--source-port", type=int, default=20000)
    cli.add_argument("--reserve-mib", type=int, default=768)
    cli.add_argument("--timeout", type=int, default=180)
    sys.exit(run(cli.parse_args()))
