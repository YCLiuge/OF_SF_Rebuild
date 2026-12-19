"""Inspect the bounded UnityFS v8 layout used by the 1.1.12 client artwork."""
import re
import struct
import zlib

MAX_RAW = 64 * 1024 * 1024
ART_TYPES = {28, 142, 213}


def require(condition):
    if not condition:
        raise ValueError("Unsupported Unity sprite bundle layout")


class Reader:
    def __init__(self, data, endian=">"):
        self.data = data
        self.pos = 0
        self.endian = endian

    def raw(self, n):
        require(0 <= n <= len(self.data) - self.pos)
        first = self.pos
        self.pos += n
        return self.data[first:self.pos]

    def fields(self, fmt):
        parser = struct.Struct(self.endian + fmt)
        return parser.unpack(self.raw(parser.size))

    def word(self, fmt):
        return self.fields(fmt)[0]

    def string(self, limit=128):
        end = self.data.find(b"\0", self.pos, self.pos + limit + 1)
        require(end >= self.pos)
        return self.raw(end - self.pos + 1)[:-1]

    def align(self, size):
        self.raw(-self.pos % size)

    def label(self):
        n = self.word("i")
        require(0 < n <= 512)
        value = bytes(self.raw(n))
        self.align(4)
        return value


def unpack(raw, size, mode):
    require(0 < size <= MAX_RAW)
    if mode == 0:
        require(len(raw) == size)
        return raw
    require(mode in (2, 3))
    from plaza_assets import _lz4
    try:
        return _lz4(raw, size)
    except IndexError as exc:
        raise ValueError("Invalid compressed artwork") from exc


def parts(blob):
    head = Reader(blob)
    require(head.string() == b"UnityFS" and head.word("I") == 8)
    require(head.string() == b"5.x.x" and head.string() == b"2021.3.45f2c1")
    file_size, packed, expanded, flags = head.fields("QIII")
    require(file_size == len(blob) and 0 < expanded <= 131072 and flags in (0xc2, 0xc3, 0x242, 0x243, 0x240))
    head.align(16)
    if flags & 0x80:
        info_in = blob[-packed:]
        end = len(blob) - packed
    else:
        info_in = head.raw(packed)
        end = len(blob)
    info = Reader(unpack(info_in, expanded, flags & 63))
    info.raw(16)
    count = info.word("I")
    require(0 < count <= 2048)
    blocks = [info.fields("IIH") for _ in range(count)]
    require(sum(b[0] for b in blocks) <= MAX_RAW)
    if flags & 0x200:
        head.align(16)
    raw = bytearray()
    for size, packed_size, mode in blocks:
        raw.extend(unpack(head.raw(packed_size), size, mode & 63))
    require(head.pos == end)
    nodes = []
    count = info.word("I")
    require(0 < count <= 2)
    for _ in range(count):
        start, length, flags = info.fields("QQI")
        name = info.string()
        require(re.fullmatch(rb"CAB-[a-zA-Z0-9_-]+(?:\.resS)?", name) and 0 < length <= len(raw) - start)
        nodes.append((name, start, length))
    require(info.pos == len(info.data))
    return raw, nodes


def object_table(serial):
    head = Reader(serial)
    require(head.fields("IIII") == (0, 0, 22, 0) and head.raw(4) == bytes(4))
    meta, total, offset = head.fields("IQQ")
    head.raw(8)
    require(total == len(serial) and head.pos + meta <= offset < total)
    table = Reader(serial[head.pos:head.pos + meta], "<")
    require(table.string() == b"2021.3.45f2c1" and table.word("I") == 19)
    tree = table.word("B")
    count = table.word("i")
    require(tree == 1 and count == len(ART_TYPES))
    types = []
    for _ in range(count):
        cls, stripped, script_index = table.fields("iBh")
        require(cls in ART_TYPES and cls not in types and not stripped and script_index == -1)
        types.append(cls)
        table.raw(16)
        nodes, strings = table.fields("ii")
        require(0 < nodes <= 4096 and 0 < strings <= 65536)
        table.raw(nodes * 32 + strings)
        table.raw(table.word("i") * 4)
    count = table.word("i")
    require(0 < count <= 1024)
    objects = {}
    spans = []
    for _ in range(count):
        table.align(4)
        key, start, size, index = table.fields("qQIi")
        require(key not in objects and 0 <= index < len(types) and 0 < size <= total - offset - start)
        spans.append((start, start + size))
        objects[key] = (types[index], serial[offset + start:offset + start + size])
    spans.sort()
    require(all(a[1] <= b[0] for a, b in zip(spans, spans[1:])))
    # Script references, external CAB references, reference types and user information.
    require(table.fields("iii") == (0,0,0) and not table.string() and table.pos == len(table.data))
    return objects


def slots(name):
    from hidden_character_assets import portrait_groups
    from phone_case_assets import CASE_IDS, BUNDLE_NAME, icon_path
    from sprite_manifest import ZONGZI_WHEEL_PATH, ZONGZI_WHEEL_ICONS
    groups = {n: (logical, addresses) for n, logical, addresses in portrait_groups()}
    if name == "phone-case-previews.bundle":
        return BUNDLE_NAME, [icon_path(i) for i in CASE_IDS]
    if name == "zongzi-wheel.bundle":
        return ("assets_development_arts_ui_atlas_cn_resbundle_texture_background_activity_扭蛋机21-浓浓粽意.bundle".encode(),
                [(ZONGZI_WHEEL_PATH + i).encode() for i in ZONGZI_WHEEL_ICONS])
    return groups[name]


def validate(blob, name, crc):
    from sprite_manifest import ART_ROOT
    raw, nodes = parts(blob)
    require(zlib.crc32(raw) == crc)
    cab, start, length = nodes[0]
    require(start == 0 and re.fullmatch(rb"CAB-[0-9a-f]{32}", cab))
    if len(nodes) == 2:
        external, off, size = nodes[1]
        require(external == cab + b".resS" and off == length and off + size == len(raw))
    else:
        require(length == len(raw))
    objs = object_table(raw[:length])
    indices = [payload for typ, payload in objs.values() if typ == 142]
    require(len(indices) == 1)
    logical, paths = slots(name)
    wanted = {bytes(ART_ROOT + path + b".png").decode().lower().encode() for path in paths}
    index = Reader(indices[0], "<")
    require(index.label() == logical)
    n = index.word("i")
    require(n == len(wanted) * 2)
    pool = []
    for _ in range(n):
        lib, key = index.fields("iq")
        require(lib == 0 and key in objs)
        pool.append(key)
    require(len(set(pool)) == len(objs) - 1)
    n = index.word("i")
    require(n == len(wanted) * 2)
    entries = {}
    for _ in range(n):
        path = index.label()
        first, count, lib, key = index.fields("iiiq")
        require(path in wanted and lib == 0 and key in objs and 0 <= first <= len(pool) - count
                and 0 < count <= 2 and key in pool[first:first + count])
        entries.setdefault(path, []).append(objs[key][0])
    require(set(entries) == wanted and all(sorted(types) == [28, 213] for types in entries.values()))
    require(index.fields("iiiq") == (0,0,0,0))
    index.word("I")
    require(index.label() == logical and index.word("i") == 0)
    for cls, payload in objs.values():
        if cls != 28:
            continue
        if len(nodes) == 1:
            require(len(payload) >= 32 and not any(payload[-32:-16]))
        else:
            native_path = b"archive:/" + cab + b"/" + cab + b".resS"
            suffix = struct.pack("<I", len(native_path)) + native_path
            suffix += bytes(-len(suffix) % 4)
            at = payload.rfind(suffix)
            require(at >= 12 and len(payload) - at - len(suffix) in (16, 24))
            offset, size = struct.unpack_from("<QI", payload, at - 12)
            require(size and offset + size <= nodes[1][2])
