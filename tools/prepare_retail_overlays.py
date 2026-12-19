"""Compile stock YooAsset edition templates for a native server. Optionally warm selected calendars."""
import argparse
import hashlib
import json
import os
import sys
import tempfile
from datetime import datetime, timedelta
from pathlib import Path


def boundaries(settings, begin, end):
    """All points where the stock selector can change, including second-inclusive ends."""
    from realm_event_cycles import CN, date, stock_activities, stock_arcades, stock_themes
    from realm_blessings import _replay

    result = {begin, end}
    def add(value):
        if begin < value < end:
            result.add(value)

    midnight = datetime.combine(begin.date(), datetime.min.time(), CN) + timedelta(days=1)
    while midnight < end:
        add(midnight)
        midnight += timedelta(days=1)
    for row in [settings.get("plaza", {}), *settings.get("events", [])]:
        for key, offset in (("opens_at", 0), ("closes_at", 1)):
            if row.get(key):
                add(date(row[key]) + timedelta(seconds=offset))
    for series in [*stock_activities().values(), stock_arcades(), stock_themes(), _replay()]:
        when = begin
        while when < end:
            rows, next_cycle = series.project(when)
            for row in rows.values():
                add(date(row["opening_time"]))
                add(date(row["closing_time"]) + timedelta(seconds=1))
            add(next_cycle)
            when = next_cycle
    return sorted(result)


def private_backup(view, scratch):
    # The stock implementation retains inputs that games may prune. Redirect its
    # private-copy backup to our temporary directory so export never edits an installation.
    import io
    original = view.open_stock
    kept = {}
    view.stock = scratch
    def read(name):
        return io.BytesIO(kept[name]) if name in kept else original(name)
    def preserve(files):
        for name, content in files:
            if Path(name).name != name:
                raise ValueError("invalid backup name")
            kept[name]=bytes(content)
            (scratch/name).write_bytes(content)
    view.preserve_stock = preserve
    view.open_stock = read


def build(args):
    source = Path(args.legacy).resolve()
    tools = Path(__file__).resolve().parent
    compiler = tools / "retail-compiler"
    if not compiler.is_dir():
        # A source checkout uses the same reference files as package_migration.py.
        compiler = tools.parents[1] / "OverField-Server"
    sys.path[:0] = [str(compiler / "app"), str(source / "app"), str(source / "vendor"), str(tools)]
    from game_dispatch import Assets, PREFIX
    from realm_event_cycles import CN
    from realm_blessings import client_plan
    from realm_resource_versions import ReleaseView, PATCH, BUILD, validate

    start = datetime.fromisoformat(args.start).replace(tzinfo=CN) if args.start else datetime.now(CN).replace(hour=0, minute=0, second=0, microsecond=0)
    if not 1 <= args.days <= 366:
        raise ValueError("days must be in 1..366")
    end = start + timedelta(days=args.days)
    settings = [json.loads(p.read_bytes()) for p in args.settings]
    base = Assets(args.client)
    deltas = {}
    for option in args.delta:
        release, name = option.split("=", 1)
        raw = Path(name).read_bytes()
        validate(release, raw)
        deltas[release] = raw
    if deltas and (base.build != BUILD or PATCH not in deltas):
        raise ValueError("pinned views require a TapTap client and its November 7 baseline delta")
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=True)
    if (out / "index.json").exists():
        raise ValueError("choose a new output directory for each index")
    objects = out / "objects"
    objects.mkdir(exist_ok=True)
    generated = set()
    def save(data):
        digest = hashlib.sha256(data).hexdigest()
        if digest not in generated:
            target = objects / digest
            if target.exists():
                if hashlib.sha256(target.read_bytes()).hexdigest() != digest:
                    raise ValueError("existing object content mismatch")
            else:
                with tempfile.NamedTemporaryFile(dir=objects, delete=False) as f:
                    f.write(data)
                os.replace(f.name, target)
            generated.add(digest)
        return digest
    result = {"format":1, "build":base.build, "patch":base.patch, "private_copy":base.private_copy, "views":{}}
    with tempfile.TemporaryDirectory() as tmp:
        scratch = Path(tmp)
        private_backup(base, scratch)
        for release in ["auto", *sorted(deltas)]:
            view = base if release == "auto" else ReleaseView(base, release, deltas[release], deltas.get(PATCH))
            private_backup(view, scratch)
            blobs = {name:save(data) for name,data in getattr(view,"files",{}).items() if name != PREFIX+".version"}
            from retail_recipe import compile_view
            recipe=compile_view(view,save,blobs)
            windows = []
            for policy in settings:
                edges = boundaries(policy, start, end)
                for first, last in zip(edges, edges[1:]):
                    plan = client_plan(policy, first)
                    version = view.select_plaza(plan, instant=first)
                    for name,data in view.plaza_versions.get(version, {}).items():
                        digest = save(data)
                        if name in blobs and blobs[name] != digest:
                            raise ValueError("resource version collision")
                        blobs[name] = digest
                    since, until = int(first.timestamp()), int(last.timestamp())
                    if windows and windows[-1]["until"] == since and windows[-1]["plan"] == plan and windows[-1]["version"] == version:
                        windows[-1]["until"] = until
                    else:
                        windows.append(dict(since=since, until=until, plan=plan, version=version))
            # A pinned release must not expose an unrelated installed release's code bundle.
            result["views"][release] = dict(objects=blobs, windows=windows, recipe=recipe,
                shared=sorted(view._bundles) if release != "auto" else [])
    with (out / "index.json").open("x", encoding="utf-8") as dst:
        json.dump(result,dst,separators=(",", ":"),ensure_ascii=False)
    print(f"{base.build} / {base.patch}, {len(result['views'])} native calendar templates, {len(generated)} unique objects, {len(settings)} prewarmed plans")
    return result


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--legacy",type=Path,default=Path(__file__).resolve().parents[2]/"OverField-Server")
    cli.add_argument("--client",required=True,type=Path)
    cli.add_argument("--output",required=True,type=Path)
    cli.add_argument("--settings",type=Path,action="append",default=[],help="event policy JSON from private_event_config.settings; repeat for live variants")
    cli.add_argument("--delta",action="append",default=[],metavar="RELEASE=ZIP",help="original verified resources.import archive")
    cli.add_argument("--start",help="first inclusive UTC+8 local date or timestamp")
    cli.add_argument("--days",type=int,default=31)
    build(cli.parse_args())
