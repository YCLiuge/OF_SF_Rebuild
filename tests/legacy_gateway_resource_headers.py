"""Exercise the real r36 ACCOUNT channel against a patched legacy Gate and a loopback origin."""
import argparse
import asyncio
from contextlib import closing
from hashlib import sha256
from http.client import HTTPConnection
from pathlib import Path
import secrets
import sys
from tempfile import TemporaryDirectory
from types import ModuleType, SimpleNamespace

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from of_rebuild import load_legacy


def module_from(name, source):
    module = ModuleType(name)
    module.__file__ = name + ".py"
    exec(compile(source, module.__file__, "exec"), module.__dict__)
    return module


async def exercise(legacy, source, player_zip):
    load_legacy(legacy)
    if player_zip:
        sys.path.insert(0, str(player_zip.resolve() / "OverField-Server/app"))
    sys.path.insert(0, str(legacy / "tests"))
    import player_tls_channels
    import realm_resource_versions
    from player_tls_channels import PlayerTlsChannels
    from realm_resource_versions import remote_read
    from test_native_player_gateway import certificates
    import player_gateway_peer as proof

    if player_zip:
        import launcher_transport
        for stock in (player_tls_channels, realm_resource_versions, launcher_transport):
            assert Path(stock.__file__).is_relative_to(player_zip.resolve()), stock.__name__
    module = module_from("fixture_gateway", source.read_bytes())
    captures = []
    data = b'{"version":1,"packs":[]}'
    fingerprint = sha256(data).hexdigest()
    asset = "/private/releases/" + fingerprint
    etag = '"' + fingerprint + '"'
    key = secrets.token_bytes(32)

    async def backend(reader, writer):
        head = (await reader.readuntil(b"\r\n\r\n")).decode("ascii").split("\r\n")
        method, path, _ = head[0].split()
        headers = {k.lower(): v.strip() for k, v in (row.split(":", 1) for row in head[1:] if row)}
        body = await reader.readexactly(int(headers.get("content-length", 0)))
        captures.append((path, headers, body))
        status, content = "200 OK", data
        if path == "/private/resource-plan":
            content = b"negotiated" if headers.get("x-of-resource-plan") == "plaza" else b"legacy"
        if path == asset and headers.get("if-none-match") == etag:
            status, content = "304 Not Modified", b""
        writer.write(f"HTTP/1.1 {status}\r\nETag: {etag}\r\nContent-Length: {len(content)}\r\nConnection: close\r\n\r\n".encode())
        if method != "HEAD":
            writer.write(content)
        await writer.drain()
        writer.close()
        await writer.wait_closed()

    async with await asyncio.start_server(backend, "127.0.0.1", 0) as origin:
        port = origin.sockets[0].getsockname()[1]
        gate = module.Gate(port, port + 1, 32, key)
        with TemporaryDirectory() as temp:
            cert = certificates(Path(temp))
            assert cert, "OpenSSL is needed for the stock launcher TLS channel"
            async with await module.listen(gate, "127.0.0.1", 0, module.tls(cert/"server.pem", cert/"server.key")) as listener:
                edge = listener.sockets[0].getsockname()[1]
                tls = PlayerTlsChannels(f"https://localhost:{edge}", str(cert/"ca.pem"), account_port=port)

                def send(method, path, headers, body, direct):
                    with (tls.verified_socket() if direct else tls.open(port)) as channel, closing(HTTPConnection("localhost", timeout=5)) as c:
                        c.sock = channel
                        c.request(method, path, body, headers)
                        r = c.getresponse()
                        return r.status, r.read(), r.getheader("ETag")

                async def fetch(path, headers=None, method="GET", body=None, direct=False):
                    return await asyncio.to_thread(send, method, path, headers or {}, body, direct)

                opt = {"X-OF-Resource-Plan":"plaza", "X-OF-Activity-Calendar":"2", "If-None-Match":etag, "X-UI-Theme":"dark"}
                assert (await fetch("/private/resource-plan"))[:2] == (200, b"legacy")
                assert (await fetch("/private/resource-plan", opt))[:2] == (200, b"negotiated")
                assert set(captures[-1][1]) == {"host", "connection", "x-of-resource-plan"}
                remote = SimpleNamespace(channels=tls, http_port=port)
                assert await asyncio.to_thread(remote_read, remote, "/private/resource-plan", 512, headers=opt) == b"negotiated"
                assert await asyncio.to_thread(remote_read, remote, asset, 512) == data
                assert (await fetch("/private/resource-plan", {"X-OF-Resource-Plan":"other"}))[1] == b"legacy"
                assert (await fetch("/private/plaza"))[0] == 200
                assert set(captures[-1][1]) == {"host", "connection"}
                assert (await fetch("/private/plaza", opt))[0] == 200
                assert set(captures[-1][1]) == {"host", "connection", "x-of-activity-calendar"}
                assert (await fetch(asset)) == (200, data, etag)
                assert (await fetch(asset, method="HEAD")) == (200, b"", etag)
                for method in ("GET", "HEAD"):
                    assert (await fetch(asset, opt, method)) == (304, b"", etag)
                    assert set(captures[-1][1]) == {"host", "connection", "if-none-match"}
                for tag in ("*", 'W/' + etag, etag + ', "another"'):
                    await fetch(asset, {"If-None-Match":tag})
                    assert captures[-1][1]["if-none-match"] == tag
                await fetch(asset, {"If-None-Match":"a"*513})
                assert "if-none-match" not in captures[-1][1]
                action = "/local/v1/accounts/login"
                assert (await fetch(action, dict(opt, **{"Content-Type":"application/json"}), "POST", b"{}"))[0] == 200
                path, hdr, body = captures[-1]
                assert proof.verify(key, hdr[proof.HEADER.lower()], path, body, "127.0.0.1", "127.0.0.1")
                assert set(hdr) == {"host","connection","content-length","content-type",proof.HEADER.lower()}
                before = len(captures)
                assert (await fetch("/private/resource-plan", method="HEAD"))[0] == 404
                assert (await fetch(asset, direct=True))[0] == 404
                assert (await fetch("/private/resource-plan", {"Cookie":"theme=dark"}))[0] == 400
                assert len(captures) == before
    print("PASS stock TLS ACCOUNT plan, immutable GET/HEAD/304, calendar isolation, bounded condition, signed POST and direct HTTPS scope")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--legacy", type=Path, required=True)
    parser.add_argument("--source", type=Path, help="Exact deployed or archive player_gateway.py")
    parser.add_argument("--player-zip", type=Path, help="Use the player archive's own TLS transport and resource reader")
    args = parser.parse_args()
    legacy = args.legacy.resolve()
    asyncio.run(exercise(legacy, args.source or legacy/"app/player_gateway.py", args.player_zip))
