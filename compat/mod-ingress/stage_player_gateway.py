"""Write a separate patched copy of a verified player_gateway.py."""

import argparse
from hashlib import sha256
from pathlib import Path


def replace_once(source, marker, replacement):
    if source.count(marker) != 1:
        raise ValueError("unsupported player_gateway source or existing Mod hook")
    return source.replace(marker, replacement, 1)


def stage(existing):
    source = existing.decode("utf-8").replace("\r\n", "\n")
    if "player_gateway_mod" in source:
        raise ValueError("Mod hook already present")
    source = replace_once(source, "import asyncio\n", "import asyncio\nimport player_gateway_mod\n")
    account_tail = '"import-preview", "import-apply", "import-undo"'
    already_allowed = account_tail + ', "mod-bind", "mod-revoke")}'
    if already_allowed not in source:
        source = replace_once(source, account_tail + ')}', already_allowed)
    source = replace_once(source, "        self.connected += 1\n", "        self.connected += 1\n        native_slot = True\n")
    first_line = '            route = await asyncio.wait_for(reader.readuntil(b"\\n"), 7)\n'
    source = replace_once(source, first_line, first_line + '''            mod_route = player_gateway_mod.classify(route)
            if mod_route:
                self.connected -= 1
                native_slot = False
                await player_gateway_mod.forward(mod_route, route, reader, writer, transfer, close)
                return
''')
    source = replace_once(source, '        finally:\n            self.connected -= 1\n',
                          '        finally:\n            if native_slot:\n                self.connected -= 1\n')
    compile(source, "player_gateway.py", "exec")
    if b"\r\n" in existing:
        source = source.replace("\n", "\r\n")
    return source.encode("utf-8")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("destination", type=Path)
    parser.add_argument("--sha256", required=True, help="Expected SHA-256 of the source gateway")
    args = parser.parse_args()
    source = args.source.read_bytes()
    if sha256(source).hexdigest() != args.sha256.lower():
        parser.error("source player gateway fingerprint does not match")
    data = stage(source)
    with args.destination.open("xb") as output:
        output.write(data)
    print(sha256(data).hexdigest())
