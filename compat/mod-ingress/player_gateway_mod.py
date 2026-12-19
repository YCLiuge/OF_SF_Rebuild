"""Opt-in Mod transport for gates that already terminate player TLS."""

import asyncio
from contextlib import suppress
import json
import os
from pathlib import Path
import re
import sys


def _configured_port():
    setting = os.environ.get("OFSF_MOD_PUBLIC_INGRESS")
    config = Path(__file__).with_name("mod-public-ingress.json")
    try:
        if setting is None:
            with config.open("rb") as stream:
                raw = stream.read(257)
            if len(raw) > 256:
                raise ValueError("configuration too large")
            fields = json.loads(raw)
            if not isinstance(fields, dict) or set(fields) != {"port"} or type(fields["port"]) is not int:
                raise ValueError("expected an integer port")
            setting = f"127.0.0.1:{fields['port']}"
        if not setting:
            return None
        match = re.fullmatch(r"127\.0\.0\.1:([0-9]{1,5})", setting)
        if not match or not 1 <= int(match[1]) <= 65535:
            raise ValueError("OFSF_MOD_PUBLIC_INGRESS must be an IPv4 loopback port")
        return int(match[1])
    except FileNotFoundError:
        return None
    except (OSError, ValueError) as error:
        print(f"Optional Mod public route disabled: {error}", file=sys.stderr, flush=True)
        return None


_PORT = _configured_port()
_CONTENT = re.compile(rb"(?:GET|HEAD) /mod/v1/(?:objects/[0-9a-f]{64}|realms/([A-Za-z0-9_.-]{1,128})/channels/([A-Za-z0-9_.-]{1,128})/current) HTTP/1\.[01]\r\n")
_SESSION = b"GET /mod/v1/session HTTP/1.1\r\n"
_PRIVATE = {b"authorization", b"proxy-authorization", b"cookie", b"forwarded", b"x-real-ip"}
_CAPACITY = {"content": 32, "session": 64}
_active = dict.fromkeys(_CAPACITY, 0)


def classify(line):
    if _PORT is None:
        return None
    if line == _SESSION:
        return "session"
    match = _CONTENT.fullmatch(line)
    if match and all(part not in (b".", b"..") for part in match.groups()):
        return "content"
    return None


async def _header(reader, first):
    head = bytearray(first)
    size = len(first)
    async with asyncio.timeout(8):
        while True:
            line = await reader.readuntil(b"\r\n")
            size += len(line)
            if size > 8192:
                raise ValueError("Mod HTTP headers too large")
            if line == b"\r\n":
                return bytes(head) + line
            name, sep, _ = line[:-2].partition(b":")
            if not sep or not re.fullmatch(rb"[A-Za-z0-9-]+", name) or b"\n" in line[:-2] or b"\r" in line[:-2]:
                raise ValueError("invalid Mod HTTP header")
            lower = name.lower()
            if lower not in _PRIVATE and not lower.startswith(b"x-forwarded-"):
                head.extend(line)


async def _reject(writer, status):
    async with asyncio.timeout(2):
        writer.write(f"HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".encode())
        await writer.drain()


async def forward(kind, first, reader, writer, transfer, close):
    if _active[kind] >= _CAPACITY[kind]:
        return await _reject(writer, "429 Too Many Requests")
    _active[kind] += 1
    upstream = None
    try:
        try:
            head = await _header(reader, first)
        except (ValueError, asyncio.IncompleteReadError, asyncio.TimeoutError, asyncio.LimitOverrunError):
            return await _reject(writer, "400 Bad Request")
        try:
            backend, upstream = await asyncio.wait_for(asyncio.open_connection("127.0.0.1", _PORT), 3)
        except (OSError, asyncio.TimeoutError):
            return await _reject(writer, "502 Bad Gateway")
        upstream.write(head)
        await asyncio.wait_for(upstream.drain(), 8)
        if kind == "content":
            await asyncio.wait_for(transfer(backend, writer, 45), 600)
            return
        output = asyncio.create_task(transfer(backend, writer, 90))
        incoming = asyncio.create_task(transfer(reader, upstream, 90))
        try:
            await asyncio.wait((output, incoming), return_when=asyncio.FIRST_COMPLETED)
        finally:
            for task in (output, incoming):
                task.cancel()
            await asyncio.gather(output, incoming, return_exceptions=True)
    finally:
        _active[kind] -= 1
        if upstream is not None:
            with suppress(OSError, asyncio.TimeoutError):
                await close(upstream)
