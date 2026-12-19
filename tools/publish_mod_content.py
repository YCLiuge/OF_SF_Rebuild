"""Sign and verify an immutable, offline release for the native Mod content service."""
import argparse
from contextlib import contextmanager
import getpass
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import sys
import tempfile
import time

from cryptography.exceptions import InvalidSignature
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec, utils


MAX_SEQUENCE = (1 << 53) - 1
MAX_MANIFEST = 256 * 1024
MAX_OBJECTS = 512
MAX_OBJECT = 512 * 1024 * 1024
MAX_ALL_OBJECTS = 2 * 1024 * 1024 * 1024
KINDS = {"host", "module", "media", "data"}
MANAGED_ABI = "overfield-melon-net6-1ff9d52-ofsf-v1"
MANAGED_RESOURCE_SUFFIXES = (
    ".png", ".jpg", ".jpeg", ".gif", ".webp", ".ogg", ".mp3",
    ".wav", ".json", ".txt", ".bundle", ".bytes", ".dat", ".bin",
)
RESERVED = {"CON", "PRN", "AUX", "NUL", *(f"COM{i}" for i in range(1, 10)), *(f"LPT{i}" for i in range(1, 10))}
SPEC_KEYS = {"schema", "realm", "channel", "sequence", "generation", "host_abi", "expires_at", "files"}
WIRE_KEYS = {"schema", "realm", "channel", "sequence", "release_id", "host_abi", "issued_at", "expires_at", "objects"}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def absolute(path):
    return Path(os.path.abspath(path))


def stat_regular_path(path, allow_missing=False):
    """Reject symbolic links, junctions and other reparse points in the full path."""
    for item in (*reversed(path.parents), path):
        try:
            info = item.lstat()
        except FileNotFoundError:
            if allow_missing:
                return None
            raise
        require(not stat.S_ISLNK(info.st_mode) and not (
            getattr(info, "st_file_attributes", 0) & getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x400)
        ), f"link or reparse point in {item}")
    return info


def directory(path):
    stat_regular_path(path, allow_missing=True)
    path.mkdir(parents=True, exist_ok=True)
    require(stat.S_ISDIR(stat_regular_path(path).st_mode), f"expected directory: {path}")
    return path


@contextmanager
def read_file(path):
    before = stat_regular_path(path)
    require(stat.S_ISREG(before.st_mode), f"expected regular file: {path}")
    flags = os.O_RDONLY | getattr(os, "O_BINARY", 0) | getattr(os, "O_NOFOLLOW", 0)
    with os.fdopen(os.open(path, flags), "rb") as file:
        original = os.fstat(file.fileno())
        require(os.path.samestat(before, original), f"file was replaced: {path}")
        yield file
        after = os.fstat(file.fileno())
        require((original.st_size, original.st_mtime_ns) == (after.st_size, after.st_mtime_ns)
                and os.path.samestat(after, stat_regular_path(path)), f"file changed while reading: {path}")


def read_small(path, limit):
    with read_file(path) as file:
        raw = file.read(limit + 1)
    require(len(raw) <= limit, f"file exceeds metadata limit: {path}")
    return raw


def write_exclusive(path, data):
    flags = os.O_CREAT | os.O_EXCL | os.O_WRONLY | getattr(os, "O_BINARY", 0)
    with os.fdopen(os.open(path, flags, 0o600), "wb") as file:
        file.write(data)
        file.flush()
        os.fsync(file.fileno())


def sync_directory(path):
    if os.name != "nt":
        fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)


def rename_release(source, destination):
    if os.name == "nt":
        import ctypes
        from ctypes import wintypes

        move = ctypes.WinDLL("kernel32", use_last_error=True).MoveFileExW
        move.argtypes = (wintypes.LPCWSTR, wintypes.LPCWSTR, wintypes.DWORD)
        move.restype = wintypes.BOOL
        write_through = 0x00000008
        if not move(str(source), str(destination), write_through):
            raise ctypes.WinError(ctypes.get_last_error())
    else:
        source.rename(destination)
        sync_directory(destination.parent)


@contextmanager
def publish_lock(path):
    stat_regular_path(path, allow_missing=True)
    with path.open("a+b") as handle:
        handle.seek(0)
        if os.name == "nt":
            import msvcrt
            msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield
        # Closing the handle releases the OS lock even after an interruption.


def segment(value):
    return (
        isinstance(value, str) and len(value) <= 96
        and re.fullmatch(r"[A-Za-z0-9_.-]+", value) is not None
        and not value.endswith(".") and value.split(".", 1)[0].upper() not in RESERVED
    )


def install_path(value):
    require(isinstance(value, str) and len(value) <= 250 and all(map(segment, value.split("/"))),
            f"unsafe install path: {value!r}")
    return value.casefold()


def managed_resource(kind, path):
    # The stock installer applies the same boundary. install_path has already
    # checked every component, including reserved names and traversal.
    if kind not in {"media", "data"} or not path.startswith("Resources/"):
        return False
    leaf = path.rsplit("/", 1)[-1].casefold()
    return (leaf not in {"config.json", "appsettings.json", "manifest.json"}
            and not any(mark in leaf for mark in (".exe.", ".dll.", ".bat.", ".cmd.", ".ps1.", ".com."))
            and leaf.endswith(MANAGED_RESOURCE_SUFFIXES))


def source_path(value):
    require(isinstance(value, str) and value and "\\" not in value and ":" not in value,
            f"unsafe source path: {value!r}")
    parts = value.split("/")
    for part in parts:
        require(part and part not in (".", "..") and not part.endswith((".", " "))
                and part.split(".", 1)[0].upper() not in RESERVED
                and all(ord(char) >= 32 and char not in '"<>|?*\x7f' for char in part),
                f"unsafe source path: {value!r}")
    return parts


def hex_value(value, length):
    return isinstance(value, str) and len(value) == length and re.fullmatch("[0-9a-f]+", value) is not None


def integer(value, low, high):
    return type(value) is int and low <= value <= high


def read_json(data):
    def unique(pairs):
        require(len(pairs) == len({key for key, _ in pairs}), "duplicate JSON member")
        return dict(pairs)

    return json.loads(data.decode("utf-8"), object_pairs_hook=unique)


def metadata(data, keys, generation):
    require(isinstance(data, dict) and data.keys() == keys, "unexpected release metadata fields")
    require(integer(data["schema"], 1, 1), "unsupported release schema")
    require(all(segment(data[key]) for key in ("realm", "channel", generation, "host_abi")),
            "unsafe realm, channel, release ID or host ABI")
    require(integer(data["sequence"], 1, MAX_SEQUENCE), "sequence must be a positive exact JSON integer")
    require(integer(data["expires_at"], 1, MAX_SEQUENCE) and data["expires_at"] > int(time.time()),
            "release has expired or expires_at is invalid")


def records(rows, expected, host_abi):
    require(isinstance(rows, list) and 1 <= len(rows) <= MAX_OBJECTS,
            f"expected 1 to {MAX_OBJECTS} reviewed files")
    paths = set()
    module_ids = set()
    managed_paths = set()
    has_logic = False
    for row in rows:
        require(isinstance(row, dict) and expected <= row.keys()
                and row.keys() <= expected | {"module_id", "priority"}, "unexpected file record fields")
        require(hex_value(row["sha256"], 64), "invalid reviewed SHA-256")
        require(isinstance(row["type"], str) and row["type"] in KINDS, "invalid component type")
        path = install_path(row["path"])
        require(path not in paths, f"duplicate install path: {row['path']}")
        paths.add(path)
        if "module_id" in row:
            name = row["module_id"]
            require(row["type"] == "module" and segment(name), "module_id must name a module")
            require(name.casefold() not in module_ids, f"duplicate module_id: {name}")
            module_ids.add(name.casefold())
        if "priority" in row:
            require(row["type"] == "module" and "module_id" in row
                    and integer(row["priority"], -(1 << 31), (1 << 31) - 1),
                    "priority must be a signed 32-bit integer for a named module")
        if host_abi == MANAGED_ABI:
            if row["type"] == "module":
                relative = row["path"].removeprefix("ManagedModules/")
                require(relative != row["path"] and segment(relative) and relative.endswith(".dll")
                        and "module_id" in row and ("size" not in row or row["size"] != 0),
                        "managed module requires a module_id and a ManagedModules/*.dll path")
                has_logic |= row["module_id"] == "logic_main"
            elif (row["type"], row["path"]) in {
                ("host", "Mods/mod.dll"), ("data", "UserLibs/Chat.Client.dll"),
            }:
                managed_paths.add(row["path"])
            else:
                require(managed_resource(row["type"], row["path"]),
                        f"unsupported managed install path: {row['path']}")
    if host_abi == MANAGED_ABI:
        require(has_logic and managed_paths == {"Mods/mod.dll", "UserLibs/Chat.Client.dll"},
                "managed release requires its host, logic_main and Chat.Client.dll")
    for path in paths:
        parts = path.split("/")
        require(not any("/".join(parts[:i]) in paths for i in range(1, len(parts))),
                f"file and directory share an install path: {path}")
    return rows


def secret(env, *, confirm=False):
    if env:
        require(bool(os.environ.get(env)), "specified passphrase environment variable is empty")
        return os.environ[env].encode("utf-8")
    password = getpass.getpass("Signing key passphrase: ")
    if confirm:
        require(password == getpass.getpass("Repeat passphrase: "), "passphrases differ")
    require(bool(password), "empty signing key passphrase")
    return password.encode("utf-8")


def outside(private, *roots):
    for root in roots:
        require(not private.is_relative_to(root), "private key must be outside the content and release directories")


def outside_service_root(path):
    for root in (path, *path.parents):
        serving = (root / "legacy-index.json").is_file() or (
            (root / "manifests").is_dir() and (root / "objects").is_dir()
        )
        require(not serving, f"path is inside an existing content service root: {root}")


def generate(args):
    private = absolute(args.private_key)
    public = absolute(args.public_key)
    outside(private, absolute(args.publish_root))
    require(private != public, "choose distinct private and public key paths")
    for path in (private, public):
        outside_service_root(path)
        require(stat_regular_path(path, allow_missing=True) is None, f"key file already exists: {path}")
        require(stat.S_ISDIR(stat_regular_path(path.parent).st_mode), "prepare the key directory first")
    key = ec.generate_private_key(ec.SECP256R1())
    encoded = key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
                                serialization.BestAvailableEncryption(secret(args.passphrase_env, confirm=True)))
    point = key.public_key().public_bytes(serialization.Encoding.X962, serialization.PublicFormat.UncompressedPoint)
    write_exclusive(private, encoded)
    write_exclusive(public, point.hex().encode("ascii") + b"\n")
    print("Wrote an encrypted P-256 signing key and its public point.")


def read_private(path, env):
    raw = read_small(path, 64 * 1024)
    password = secret(env) if env or raw.startswith(b"-----BEGIN ENCRYPTED PRIVATE KEY-----") else None
    try:
        key = serialization.load_pem_private_key(raw, password)
    except (ValueError, TypeError) as exc:
        raise ValueError("unable to open signing key with supplied passphrase") from exc
    require(isinstance(key, ec.EllipticCurvePrivateKey) and isinstance(key.curve, ec.SECP256R1), "signing key must use P-256")
    return key


def read_public(path):
    point = read_small(path, 512).decode("ascii").strip()
    require(hex_value(point, 130) and point.startswith("04"), "expected lower-hex uncompressed P-256 public point")
    return ec.EllipticCurvePublicKey.from_encoded_point(ec.SECP256R1(), bytes.fromhex(point))


def digest_file(path, destination=None):
    h = hashlib.sha256()
    size = 0
    with read_file(path) as source:
        require(os.fstat(source.fileno()).st_size <= MAX_OBJECT, f"object exceeds download limit: {path}")
        while chunk := source.read(1024 * 1024):
            size += len(chunk)
            require(size <= MAX_OBJECT, f"object exceeds download limit: {path}")
            h.update(chunk)
            if destination is not None:
                destination.write(chunk)
    return h.hexdigest(), size


def check_history(channel_root, sequence, generation):
    for entry in channel_root.iterdir():
        if entry.name == ".publish.lock" or entry.name.startswith(".staging-"):
            continue
        number, delimiter, old_generation = entry.name.partition("-")
        require(stat.S_ISDIR(stat_regular_path(entry).st_mode) and delimiter and number.isdecimal()
                and segment(old_generation), f"unexpected entry in publication archive: {entry.name}")
        require(sequence > int(number), "sequence must exceed every published generation in this channel")
        require(old_generation.casefold() != generation.casefold(), "release generation already exists in this channel")


def stage_objects(source_root, stage, rows):
    objects = stage / "objects"
    objects.mkdir()
    signed = []
    sizes = {}
    total = 0
    for row in sorted(rows, key=lambda item: item["path"].casefold()):
        input_path = source_root.joinpath(*source_path(row["source"]))
        incoming = objects / ".incoming"
        with incoming.open("xb") as destination:
            sha256, size = digest_file(input_path, destination)
            destination.flush()
            os.fsync(destination.fileno())
        require(sha256 == row["sha256"], f"reviewed digest does not match: {row['source']}")
        if sha256 in sizes:
            incoming.unlink()
        else:
            sizes[sha256] = size
            total += size
            require(total <= MAX_ALL_OBJECTS, "release exceeds aggregate download limit")
            incoming.rename(objects / sha256)
        object = {field: value for field, value in row.items() if field != "source"}
        object["size"] = size
        signed.append(object)
    return signed


def entries(path, expected):
    require(stat.S_ISDIR(stat_regular_path(path).st_mode), f"expected directory: {path}")
    require({item.name for item in path.iterdir()} == set(expected), f"unexpected files under {path}")


def verify_release(root, key):
    entries(root, ("manifests", "objects"))
    manifests = root / "manifests"
    require(stat.S_ISDIR(stat_regular_path(manifests).st_mode), "missing manifests directory")
    realms = list(manifests.iterdir())
    require(len(realms) == 1 and segment(realms[0].name), "expected one realm")
    require(stat.S_ISDIR(stat_regular_path(realms[0]).st_mode), "missing realm directory")
    channels = list(realms[0].iterdir())
    require(len(channels) == 1 and segment(channels[0].name), "expected one channel")
    entries(channels[0], ("current.json", "current.sig"))
    raw = read_small(channels[0] / "current.json", MAX_MANIFEST)
    signature = read_small(channels[0] / "current.sig", 256).decode("ascii").strip()
    require(hex_value(signature, 128), "expected lower-hex P-256 P1363 signature")
    r, s = int(signature[:64], 16), int(signature[64:], 16)
    key.verify(utils.encode_dss_signature(r, s), raw, ec.ECDSA(hashes.SHA256()))
    manifest = read_json(raw)
    metadata(manifest, WIRE_KEYS, "release_id")
    require((manifest["realm"], manifest["channel"]) == (realms[0].name, channels[0].name),
            "manifest realm or channel does not match release directory")
    require(integer(manifest["issued_at"], 1, int(time.time()) + 300)
            and manifest["issued_at"] < manifest["expires_at"], "invalid issue time")
    wanted = {}
    for object in records(manifest["objects"], {"sha256", "size", "type", "path"}, manifest["host_abi"]):
        digest, size = object["sha256"], object["size"]
        require(integer(size, 0, MAX_OBJECT) and wanted.setdefault(digest, size) == size, "invalid object size")
    require(sum(wanted.values()) <= MAX_ALL_OBJECTS, "aggregate object size exceeds limit")
    entries(root / "objects", wanted)
    for digest, size in wanted.items():
        require(digest_file(root / "objects" / digest) == (digest, size), f"object bytes do not match: {digest}")
    return manifest, hashlib.sha256(raw).hexdigest()


def publish(args):
    spec = read_json(read_small(absolute(args.spec), MAX_MANIFEST))
    metadata(spec, SPEC_KEYS, "generation")
    rows = records(spec["files"], {"source", "path", "type", "sha256"}, spec["host_abi"])
    source = absolute(args.source_root)
    root = absolute(args.publish_root)
    private = absolute(args.private_key)
    outside(private, source, root)
    outside_service_root(private)
    outside_service_root(root)
    require(stat.S_ISDIR(stat_regular_path(source).st_mode), "expected reviewed source directory")
    require(not root.is_relative_to(source) and not source.is_relative_to(root),
            "use separate reviewed source and release archive directories")
    directory(root)
    key = read_private(private, args.passphrase_env)
    realm, channel = spec["realm"], spec["channel"]
    sequence, generation = spec["sequence"], spec["generation"]
    channel_root = directory(root / realm / channel)
    final = channel_root / f"{sequence}-{generation}"
    with publish_lock(channel_root / ".publish.lock"):
        check_history(channel_root, sequence, generation)
        require(stat_regular_path(final, allow_missing=True) is None, "release directory already exists")
        with tempfile.TemporaryDirectory(prefix=".staging-", dir=channel_root) as temp:
            stage = Path(temp)
            objects = stage_objects(source, stage, rows)
            path = directory(stage / "manifests" / realm / channel)
            wire = {field: spec[field] for field in ("schema", "realm", "channel", "sequence", "host_abi", "expires_at")}
            wire.update(release_id=generation, issued_at=int(time.time()), objects=objects)
            raw = json.dumps(wire, separators=(",", ":"), sort_keys=True).encode("utf-8")
            require(len(raw) <= MAX_MANIFEST, "signed manifest exceeds Launcher limit")
            r, s = utils.decode_dss_signature(key.sign(raw, ec.ECDSA(hashes.SHA256())))
            write_exclusive(path / "current.json", raw)
            write_exclusive(path / "current.sig", (r.to_bytes(32, "big") + s.to_bytes(32, "big")).hex().encode("ascii"))
            _, digest = verify_release(stage, key.public_key())
            for folder in (path, path.parent, path.parent.parent, stage / "objects", stage):
                sync_directory(folder)
            rename_release(stage, final)
    print(f"Published {realm}/{channel} sequence {sequence} at {final}")
    print(f"Manifest SHA-256 {digest}")


def main(argv=None):
    argv = list(sys.argv[1:] if argv is None else argv)
    if argv and argv[0] == "--generate-key":
        argv[0] = "generate-key"
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="operation", required=True)
    generate_key = commands.add_parser("generate-key", help="explicitly create a new encrypted signing key")
    release = commands.add_parser("publish", help="sign and publish one reviewed generation")
    verify = commands.add_parser("verify", help="verify a release with its public point and object files")
    for command in (generate_key, release):
        command.add_argument("--private-key", type=Path, required=True)
        command.add_argument("--publish-root", type=Path, required=True)
        command.add_argument("--passphrase-env", help="read the passphrase from this environment variable")
    for command in (generate_key, verify):
        command.add_argument("--public-key", type=Path, required=True)
    release.add_argument("--source-root", type=Path, required=True)
    release.add_argument("--spec", type=Path, required=True)
    verify.add_argument("--release-root", type=Path, required=True)
    args = parser.parse_args(argv)
    try:
        if args.operation == "generate-key":
            generate(args)
        elif args.operation == "publish":
            publish(args)
        else:
            manifest, digest = verify_release(absolute(args.release_root), read_public(absolute(args.public_key)))
            print(f"Verified {manifest['realm']}/{manifest['channel']} sequence {manifest['sequence']}")
            print(f"Manifest SHA-256 {digest}")
        return 0
    except InvalidSignature:
        print("Release signature does not match the supplied public key.", file=sys.stderr)
    except (OSError, ValueError) as exc:
        print(f"Mod content release failed: {exc}", file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())
