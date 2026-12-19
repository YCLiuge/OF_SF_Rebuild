"""Publish the realm's catalog in the existing native recruitment screen."""
import json
from pathlib import Path
import struct

from hidden_character_assets import _field, _parts


def _replace_rows(table, update):
    result = bytearray()
    for field, value, raw in _parts(table):
        if field != 1 or not isinstance(value, bytes):
            result.extend(raw)
            continue
        fields = tuple(_parts(value))
        identifier = next((v for k, v, _ in fields if k == 1 and isinstance(v, int)), None)
        row = update(identifier, fields)
        result.extend(raw if row is None else _field(1, row))
    return bytes(result)


def update_gacha(script, known_items, policy):
    """Reuse the original banner and reward rows appropriate to this edition."""
    groups = {int(group): set(items).intersection(known_items)
              for group, items in policy["groups"].items()}
    selection = policy["selection"]
    tables = list(_parts(script))
    rewards = next(value for key, value, _ in tables if key == 3)
    group_rows = {next(_parts(value))[1] for key, value, _ in _parts(rewards) if key == 1}

    def offer(identifier, fields):
        if identifier != selection["banner"] or not groups.get(selection["group"]) or selection["group"] not in group_rows:
            return None
        return (b"".join(raw for key, _, raw in fields if key not in (26, 27)) +
                _field(26, selection["draws"]) + _field(27, selection["group"]))

    def reward(identifier, fields):
        if not groups.get(identifier):
            return None
        existing = {v for key, member, _ in fields if key == 2 and isinstance(member, bytes)
                    for field, v, _ in _parts(member) if field == 1 and isinstance(v, int)}
        return (b"".join(raw for _, _, raw in fields) +
                b"".join(_field(2, _field(1, item)) for item in sorted(groups[identifier] - existing)))

    return b"".join(
        _field(key, _replace_rows(value, offer if key == 1 else reward)) if key in (1, 3) else raw
        for key, value, raw in tables
    )


def _text_asset(node, name):
    marker = struct.pack("<I", len(name)) + name + bytes(-len(name) % 4)
    start = node.index(marker)
    if node.find(marker, start + len(marker)) >= 0:
        raise ValueError("Ambiguous configuration TextAsset")
    body = start + len(marker) + 4
    length, = struct.unpack_from("<I", node, body - 4)
    if body + length > len(node):
        raise ValueError("Configuration TextAsset length exceeds bundle")
    return start, body, length


def apply(node):
    """Move the expanded TextAsset to the aligned tail of a v22 SerializedFile."""
    if struct.unpack_from(">I", node, 8)[0] != 22 or struct.unpack_from(">Q", node, 24)[0] != len(node):
        raise ValueError("Unsupported configuration file layout")
    policy = json.loads(Path(__file__).with_name("recruit-posters.json").read_bytes())
    _, start_items, size_items = _text_asset(node, b"Item")
    item_rows = next(v for k, v, _ in _parts(bytes(node[start_items:start_items + size_items])) if k == 1)
    known_items = {next(_parts(v))[1] for k, v, _ in _parts(item_rows) if k == 1}
    start, body, length = _text_asset(node, b"Gacha")
    original = bytes(node[body:body + length])
    updated = update_gacha(original, known_items, policy)
    if updated == original:
        return
    data, = struct.unpack_from(">Q", node, 32)
    size = (body + length - start + 3) & ~3
    entry = struct.pack("<QI", start - data, size)
    metadata = node.index(entry, 48, data)
    if node.find(entry, metadata + 1, data) >= 0:
        raise ValueError("Ambiguous recruitment object entry")
    payload = node[start:body - 4] + struct.pack("<I", len(updated)) + updated
    payload += bytes(-len(payload) % 4)
    node.extend(bytes(-len(node) % 8))
    offset = len(node)
    # The old object allocation remains as padding. Erase the old name marker
    # so tools looking up a TextAsset by its name see just the live object.
    node[start:body] = bytes(body - start)
    node.extend(payload)
    struct.pack_into("<QI", node, metadata, offset - data, len(payload))
    struct.pack_into(">Q", node, 24, len(node))
