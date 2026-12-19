"""Compare recovered C# signatures, the reference descriptor and the Rust wire types.

Reads the export as text. It never runs a client assembly, opens a socket, or writes
to the export. The descriptor resolves nested and ambiguous scalar types, while
the C# field constants and generated properties are independent observations.
"""
from argparse import ArgumentParser
import ast
import base64
from collections import Counter
import hashlib
import json
from pathlib import Path
import re
import subprocess
from zipfile import ZipFile

from google.protobuf import descriptor_pb2

ROOT = Path(__file__).resolve().parents[1]
SRC = ROOT / "crates/game-server/src"
SCALARS = {1: "double", 2: "float", 3: "int64", 4: "uint64", 5: "int32",
           8: "bool", 9: "string", 12: "bytes", 13: "uint32"}
CS = {"int32": "int", "uint32": "uint", "int64": "long", "uint64": "ulong",
      "bytes": "ByteString"}
# Internal traffic between nodes has no client-side message declaration.
INTERNAL = {"LinkNegotiate", "LinkPacket", "LinkMessage", "ServerAddr", "PlayerInfo"}


# Reviewed deltas in the local export. Two numeric enum properties are now
# raw int32. Both represent their existing values as protobuf varints.
CLIENT_SHAPES = {
    ("MPPlayRoomEvent", 1): ("eventtype", "int"),
    ("MPPlayRoomEvent", 5): ("playmode", "int"),
    ("BlessTreeNotice", 2): ("tress", "mapfield<uint,playerblesstreeinfo>"),
}
ADDITIONS = {
    "EMissionType": {"EMissionType_SFWDungeon": 14},
    "EActivityType": {"EActivityType_HomecomingDaySign": 14},
    "StatusCode": {"StatusCode_INVITE_CODE_IS_SELF": 1515},
}


def norm(name):
    return name.lower().replace("_", "")


def descriptor(path):
    # Read the descriptor literal without importing any application code.
    tree = ast.parse(path.read_text(encoding="utf-8-sig"))
    payload, = [ast.literal_eval(call.args[0]) for call in ast.walk(tree)
                if isinstance(call, ast.Call) and isinstance(call.func, ast.Attribute)
                and call.func.attr == "AddSerializedFile"]
    return descriptor_pb2.FileDescriptorProto.FromString(payload)


def item_type(f):
    return f.type_name.rsplit(".", 1)[-1] if f.type_name else SCALARS[f.type]


def shape(msg, f, client=False):
    def typ(x):
        t = item_type(x)
        return CS.get(t, t) if client else t

    if f.label == f.LABEL_REPEATED:
        nested = next((m for m in msg.nested_type if m.name == item_type(f)), None)
        if nested and nested.options.map_entry:
            key, value = nested.field
            return f"MapField<{typ(key)},{typ(value)}>"
        return f"RepeatedField<{typ(f)}>"
    if f.proto3_optional and not client and f.type != f.TYPE_MESSAGE:
        return f"optional<{typ(f)}>"
    return typ(f)


def cs_source(path):
    # Restored protoc output and the original export use different namespace aliases.
    return re.sub(r"global::(?:Pb|Google\.Protobuf(?:\.Collections|\.Reflection)?)\.|(?:pbc?|pbr)::",
                  "", path.read_text(encoding="utf-8-sig"))


def cs_fields(source):
    properties = {name: re.sub(r"\s+|(?:\w+\.)*Types\.", "", kind)
                  for kind, name in re.findall(
                      r"^\s*public (?!enum )([\w.]+(?:<[^>\n]+>)?) (\w+)(?:\s*=>[^\n]*|\s*\{)", source, re.M)}
    tags = {}
    for name, tag in re.findall(r"public const int (\w+)FieldNumber = (\d+);", source):
        if int(tag) in tags:
            raise ValueError(f"repeated client field number {tag}")
        tags[int(tag)] = (norm(name), norm(properties.get(name, "?")))
    return tags


def rs_fields(block, oneof):
    fields = {}
    block = re.sub(r"///[^\n]*", "", block)
    block = re.sub(r"\n +", " ", block)
    props = re.findall(r'#\[prost\((.+?)\)\]\s*pub (?:r#)?(\w+): (.+?), *(?=#|$)', block)
    for attr, name, ty in props:
        if attr.startswith("oneof"):
            continue
        tag = int(re.search(r'tag = "(\d+)"', attr)[1])
        t = attr.split(",", 1)[0]
        last = re.findall(r"\w+", ty)[-1]
        if t.startswith("map"):
            k, v = re.search(r'map = "(\w+), (\w+)"', attr).groups()
            value = last if v == "message" else v
            t = f"MapField<{k},{value}>"
        elif t.startswith("bytes"):
            t = "bytes"
        elif t.startswith("enumeration"):
            t = t.split('"')[1].split("::")[-1]
        elif t == "message":
            t = last
        if "repeated" in attr:
            t = f"RepeatedField<{t}>"
        elif "optional" in attr and not attr.startswith("message"):
            t = f"optional<{t}>"
        if tag in fields:
            raise ValueError(f"repeated Rust tag {tag}")
        fields[tag] = (norm(name), norm(t))
    if oneof:
        declared = re.search(r'oneof = ".+?", tags = "(.+?)"', block)
        for tag, name, t in re.findall(
                r'#\[prost\(message, tag = "(\d+)"\)\]\s*(\w+)\((?:super::)?(\w+)\)', oneof):
            if int(tag) in fields or int(tag) not in map(int, declared[1].split(",")):
                raise ValueError(f"incorrect Rust oneof tag {tag}")
            fields[int(tag)] = (norm(name), norm(t))
    return fields


def reflected_types(files, errors):
    """Read the client's protoc descriptors when the repair has restored them.

    Property types alone cannot distinguish int32, sint32 and sfixed32.
    """
    messages = {}
    for path in files.glob("*Reflection.cs"):
        text = path.read_text(encoding="utf-8-sig")
        if "FileDescriptor.FromGeneratedCode(" not in text:
            continue
        body = text.split("FromBase64String(", 1)[1].split("descriptor =", 1)[0]
        data = base64.b64decode("".join(re.findall(r'"([A-Za-z0-9+/=]+)"', body)), validate=True)
        proto = descriptor_pb2.FileDescriptorProto.FromString(data)
        if proto.syntax != "proto3":
            errors.append(f"unexpected client protobuf syntax: {proto.name}")
        for msg in proto.message_type:
            if msg.name in messages:
                errors.append(f"repeated reflected client message: {msg.name}")
            messages[msg.name] = msg
    return messages


def wire_contract(msg, client):
    def spec(f):
        # Message-valued fields always have presence, including proto3 optional.
        group = f.oneof_index if f.HasField("oneof_index") and not f.proto3_optional else None
        presence = f.proto3_optional and f.type != f.TYPE_MESSAGE
        name = norm(f.name)
        typ = norm(shape(msg, f))
        if not client:
            if msg.name == "MPPlayRoomEvent" and f.number in (1, 5):
                typ = "int32"
            if msg.name == "BlessTreeNotice" and f.number == 2:
                name = "tress"
        return name, typ, presence, group, (f.options.packed if f.options.HasField("packed") else None)

    return {f.number: spec(f) for f in msg.field}


def check_event_table(text, label, ids, errors):
    pairs = re.findall(r'^\s+(\w+)\s*=\s*(\d+)\s*$', text, re.M)
    have = {name: int(n) for name, n in pairs}
    if len(have) != len(pairs):
        errors.append(f"{label} duplicate event name")
    for name in sorted(have.keys() | ids.keys()):
        if ids.get(name) != have.get(name):
            errors.append(f"{label} {name}: expected {ids.get(name)}, found {have.get(name)}")


def check_bridge(archive, ids, owners, errors):
    """Check the actual portable registration set without importing its Python code."""
    root = "OverField-Server/app/"
    prefix = root + "upstream/handlers/"
    with ZipFile(archive) as z:
        def source(path):
            return z.read(path).decode("utf-8-sig")

        check_event_table(source(root + "upstream/network/msg_id.py"), "PC", ids, errors)
        # The handshake is consumed by remote_realm before the handler gate.
        handshakes = {"VerifyLoginTokenReq", "PlayerLoginReq"}
        bridge = source(root + "remote_realm.py")
        if not all("MsgId." + name in bridge for name in handshakes) or "not in host.handlers" not in bridge:
            errors.append("PC handshake or handler routing changed, review the bridge")
        registered = set()
        for entry in z.namelist():
            if not entry.startswith(prefix) or not entry.endswith(".py") or entry.endswith("/__init__.py"):
                continue
            stem = Path(entry).stem
            name = stem + "Req"
            code = source(entry)
            direct = rf"@packet_handler\(MsgId\.{re.escape(name)}\)"
            factory = rf"""Handler\s*=\s*\w+\(["']{re.escape(stem)}["']"""
            if not re.search(direct, code) and not re.search(factory, code):
                errors.append(f"unrecognized PC handler registration: {stem}")
            if name in registered or name in handshakes:
                errors.append(f"duplicate PC handler: {name}")
            registered.add(name)
        diff = (registered | handshakes) ^ {value["name"] for value in owners.values()}
        if diff:
            errors.append(f"PC/Rust handler set differs: {sorted(diff)}")
        return len(registered)


def audit(game, legacy, binary, player_zip=None):
    root = game / "Assets/Scripts/Assembly-CSharp"
    files = root / "Pb"
    events = (root / "Inutan/NetworkEventIDNew.cs").read_text(encoding="utf-8-sig")
    pb = descriptor(legacy / "app/upstream/proto/net_pb2.py")
    messages = {m.name: m for m in pb.message_type}
    bindings = (SRC / "proto.rs").read_text(encoding="utf-8")
    rust = {norm(k): v for k, v in re.findall(r"^pub struct (\w+) \{([^}]*)\}", bindings, re.M)}
    modules = {norm(k): v for k, v in re.findall(r"^pub mod (\w+) \{(.*?)^\}", bindings, re.M | re.S)}
    routes = json.loads(subprocess.check_output([str(binary.resolve()), "--list-routes"], timeout=30))
    owners = {r["id"]: r for r in routes["game"]}
    pairs = [(k, int(v)) for k, v in re.findall(r"^\s*(\w+)\s*=\s*(\d+)", events, re.M)]
    ids = dict(pairs)
    registry = (SRC / "message_ids.rs").read_text(encoding="utf-8")
    legacy_ids = {int(q): (int(r), name) for q, r, name in re.findall(
        r'(\d+)\s*=>\s*Some\(\((\d+),\s*"(\w+)"\)\)', registry)}
    errors, rows, sources = [], [], {}
    if not pairs or len(ids) != len(pairs) or len(ids) != len(set(ids.values())):
        errors.append("network event table is empty or contains duplicates")
    table = re.search(r"const IDS\s*:[^=]+?=\s*&\[([^]]+)\]", registry)
    if not table or [int(n) for n in re.findall(r"\d+", table[1])] != sorted(ids.values()):
        errors.append("Rust built-in ID table must match all client events in ascending order")
    check_event_table((legacy / "app/upstream/network/msg_id.py").read_text(encoding="utf-8-sig"),
                      "legacy", ids, errors)
    pc_handlers = check_bridge(player_zip, ids, owners, errors) if player_zip else None
    requests = {n: name for name, n in pairs if name.endswith("Req")}
    for name, n in pairs:
        if name not in messages:
            errors.append(f"missing event payload {name}")
        if name.endswith("Req"):
            rsp = name[:-3] + "Rsp"
            if legacy_ids.get(n) != (ids.get(rsp), name) or rsp not in ids:
                errors.append(f"response mismatch at {n} {name}")
            actual = owners.get(n, {})
            if actual and (actual["name"] != name or actual["response"] != ids.get(rsp)):
                errors.append(f"route mismatch at {n} {name}")
            rows.append(dict(request=n, name=name, response=ids.get(rsp),
                             domain=actual.get("domain", "fallback")))
    if legacy_ids.keys() != requests.keys() or owners.keys() - requests.keys() or len(owners) != len(routes["game"]):
        errors.append("request registry mismatch")
    used, pending = set(), [*ids, "PacketHead"]
    while pending:
        name = pending.pop()
        if name in used or name not in messages:
            continue
        used.add(name)
        m = messages[name]
        for part in (m, *m.nested_type):
            pending.extend(item_type(f) for f in part.field if f.type == f.TYPE_MESSAGE)
    if INTERNAL & used:
        errors.append("client contract includes an internal message")

    def compare(where, want, got):
        for k in sorted(want.keys() | got.keys()):
            if got.get(k) != want.get(k):
                errors.append(f"{where} {k}: expected {want.get(k)}, found {got.get(k)}")

    reflected = reflected_types(files, errors)
    total = total_client = 0
    for name, m in messages.items():
        body = rust.get(norm(name))
        if body is None:
            errors.append(f"missing Rust message {name}")
            continue
        total += len(m.field)
        oneof = modules.get(norm(name)) if any(f.HasField("oneof_index") and not f.proto3_optional
                                               for f in m.field) else None
        expected = lambda client: {f.number: (norm(f.name), norm(shape(m, f, client))) for f in m.field}
        compare(f"Rust {name}", expected(False), rs_fields(body, oneof))
        if name in INTERNAL:
            continue
        if reflected:
            if name not in reflected:
                errors.append(f"missing reflected C# type {name}")
            else:
                compare(f"client wire {name}", wire_contract(m, False), wire_contract(reflected[name], True))
        file = files / (name + ".cs")
        if not file.is_file():
            errors.append(f"missing C# payload {name}")
            continue
        source = sources[name] = cs_source(file)
        total_client += len(m.field)
        contract = expected(True)
        for number in contract:
            contract[number] = CLIENT_SHAPES.get((name, number), contract[number])
        compare(f"C# {name}", contract, cs_fields(source))
        for f in m.field:
            if f.proto3_optional and not any(norm(n) == norm(f.name) for n in re.findall(r"public bool Has(\w+)", source)):
                errors.append(f"missing C# presence test {name}.{f.name}")
            if f.HasField("oneof_index") and not f.proto3_optional:
                cases = re.findall(r"enum \w+OneofCase\s*\{([^}]+)\}", source)
                if not any(re.search(rf"=\s*{f.number}\b", case) for case in cases):
                    errors.append(f"missing C# oneof case {name}.{f.name}")
    for extra in sorted(rust.keys() - {norm(n) for n in messages}):
        errors.append("extra Rust payload " + extra)

    enums = [(None, e) for e in pb.enum_type]
    enums.extend((m.name, e) for m in pb.message_type for e in m.enum_type)
    for parent, e in enums:
        label = f"{parent}.{e.name}" if parent else e.name
        body = modules.get(norm(parent), "") if parent else bindings
        pat = r"pub enum (\w+) \{([^}]+)\}\s+impl \1 \{(.*?)\n\s*pub fn from_str_name"
        match = next(((values, keys) for key, values, keys in re.findall(pat, body, re.S)
                      if norm(key) == norm(e.name)), ("", ""))
        numbers = {k: int(n) for k, n in re.findall(r"(\w+)\s*=\s*(-?\d+)", match[0])}
        actual = {v: numbers[k] for k, v in re.findall(r'Self::(\w+) =>\s*(?:\{\s*)?"(\w+)"', match[1])}
        wanted = {v.name: v.number for v in e.value}
        wanted.update(ADDITIONS.get(label, {}))
        compare("Rust " + label, wanted, actual)
        if parent in INTERNAL:
            continue
        src = sources.get(parent, "") if parent else cs_source(files / (e.name + ".cs"))
        actual = {n: int(i) for n, i in re.findall(r'\[OriginalName\("(\w+)"[^]]*\)\]\s*\w+\s*=\s*(-?\d+)', src)}
        compare("C# " + label, wanted, actual)

    extras = sorted(p.stem for p in files.glob("*.cs") if p.stem not in messages and ": IMessage<" in cs_source(p))
    summary = dict(events=len(ids), requests=len(requests), responses=sum(k.endswith("Rsp") for k in ids),
                   notices=sum(k.endswith("Notice") for k in ids), routed=len(owners), pc_handlers=pc_handlers,
                   fallbacks=sorted(requests.keys() - owners.keys()), reachable_messages=len(used),
                   rust_messages=len(rust), rust_fields=total, client_messages=len(sources),
                   reflected_messages=len(reflected), client_fields=total_client, enumerations=len(enums), extra_client_types=len(extras),
                   domains=dict(sorted(Counter(x["domain"] for x in rows).items())), errors=len(errors))
    return dict(summary=summary, enum_additions=ADDITIONS,
                client_aliases={f"{name}.{n}": v for (name, n), v in CLIENT_SHAPES.items()},
                requests=sorted(rows, key=lambda x: x["request"]),
                errors=errors, unbound_client_types=extras, event_sha256=hashlib.sha256(events.encode()).hexdigest())


if __name__ == "__main__":
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("--game", type=Path, default=ROOT.parent / "OF_Game")
    legacy = ROOT.parent / "OverField-Server"
    if not legacy.is_dir():
        legacy = ROOT.parent / "OF_SF/OverField-Server"
    parser.add_argument("--legacy", type=Path, default=legacy)
    parser.add_argument("--player-zip", type=Path, help="also verify the PC launcher bridge in a portable ZIP")
    parser.add_argument("--binary", type=Path, default=ROOT / "target/debug/of-game-server.exe")
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    report = audit(args.game, args.legacy, args.binary, args.player_zip)
    if args.output:
        args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(json.dumps(report["summary"]))
    if report["errors"]:
        raise SystemExit("\n".join(report["errors"][:15]))
