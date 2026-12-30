"""Exercise browser uploads and both announcement projections in rust_native_management."""
from contextlib import closing
from hashlib import sha256
from http.client import HTTPConnection
import json
import secrets
import struct
import zlib


def png_bytes(width, height):
    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    scanlines = (b"\0" + b"\x62\xc4\xe2" * width) * height
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr)
            + chunk(b"IDAT", zlib.compress(scanlines, 0)) + chunk(b"IEND", b""))


def exercise(api, op, manager, http, owner, worker, public_get, png, jpeg):
    path = "/admin/v1/notice-images"
    origin = f"http://127.0.0.1:{manager}"

    def upload(raw, mime, role=None, source=origin):
        with closing(HTTPConnection("127.0.0.1", manager, timeout=12)) as client:
            headers = {"Content-Type": mime, "Origin": source}
            if role:
                headers["Cookie"] = role
            else:
                headers["Authorization"] = "Bearer " + owner
            client.request("POST", path, raw, headers)
            response = client.getresponse()
            return response.status, json.loads(response.read())

    def current():
        return op("maintenance.list", token=owner)[1]["result"]["notices"][0]

    def native(nid):
        with closing(HTTPConnection("127.0.0.1", http, timeout=10)) as client:
            client.request("POST", "/private-game/dispatch/get_notice_list", b"{}",
                           {"Content-Type": "application/json"})
            response = client.getresponse()
            assert response.status == 200
            entries = json.loads(response.read())["data"]
            return next(item for item in entries if item["noticeId"] == nid)["content"]

    name = "notice-editor"
    password = secrets.token_urlsafe(32)
    editor = api("/admin/v1/operators", dict(username=name, password=password,
                 operations=["maintenance.list", "notice.edit", "notice.publish"]), token=owner)
    assert editor[0] == 200
    code, _, cookie = api("/admin/v1/auth/login", dict(username=name, password=password))
    assert code == 200 and cookie
    delegated_paths = api("/admin/v1/openapi.json", cookie=cookie)[1]["paths"]
    assert path not in delegated_paths and path + "/{sha256}" in delegated_paths
    root_paths = api("/admin/v1/openapi.json", token=owner)[1]["paths"]
    assert root_paths[path]["post"]["x-max-input-bytes"] == 4 * 1024 * 1024
    assert upload(png.read_bytes(), "image/png", role=cookie)[0] == 403
    assert upload(png.read_bytes(), "image/png", source="https://other.invalid")[0] == 403
    assert upload(png.read_bytes(), "application/octet-stream")[0] == 415
    assert upload(png.read_bytes(), "image/jpeg")[0] == 400
    assert upload(png.read_bytes()[:-1], "image/png")[0] == 400
    assert upload(png_bytes(4097, 1), "image/png")[0] == 400
    assert upload(jpeg.read_bytes()[:-2], "image/jpeg")[0] == 400
    raw = png_bytes(256, 96)
    assert len(raw) > 64 * 1024
    code, payload = upload(raw, "image/png")
    assert code == 200, payload
    first = payload["result"]
    assert first == dict(width=256, height=96, mime="image/png", size=len(raw), sha256=sha256(raw).hexdigest())
    code, payload = upload(jpeg.read_bytes(), "image/jpeg")
    assert code == 200, payload
    second = payload["result"]
    assert (second["width"], second["height"], second["mime"]) == (8, 4, "image/png")
    refs = [{"sha256": entry["sha256"]} for entry in (first, second)]
    old_image = path + "/" + first["sha256"]
    game_image = "/private/notice-images/" + first["sha256"]
    assert api(old_image)[0] == 401
    assert api(old_image, cookie=worker)[0] == 403
    assert api(old_image, cookie=cookie)[0] == 404
    assert api(old_image, token=owner, origin="https://other.invalid")[0] == 403
    assert api(old_image, token=owner)[:2] == (200, raw)
    assert public_get(game_image, True)[0] == 404
    assert not public_get("/private/maintenance")[1]["notices"]
    blocks = [{"text": "首段"}, {"image": 0}, {"text": "尾段"}, {"image": 1}]
    draft = dict(title="图文", body="首段\n\n尾段", images=refs, blocks=blocks)
    assert op("notice.publish", draft, cookie=cookie)[0] == 403
    assert op("notice.publish", dict(draft, images=refs * 3), token=owner)[0] == 400
    assert op("notice.publish", dict(draft, blocks=blocks[:-1]), token=owner)[0] == 400
    assert op("notice.publish", dict(draft, images=[{"sha256": "a" * 64}]), token=owner)[0] == 404
    assert not public_get("/private/maintenance")[1]["notices"]
    code, message, _ = op("notice.publish", draft, token=owner)
    assert code == 200, message
    nid = message["result"]["id"]
    saved = current()
    assert saved["content"] == draft["body"] and saved["blocks"] == blocks
    assert public_get("/private/maintenance")[1]["notices"][0]["content"] == draft["body"]
    assert public_get(game_image, True) == (200, raw)
    assert api(old_image, cookie=cookie)[:2] == (200, raw)
    contents = native(nid)
    assert [item["orderId"] for item in contents] == [1, 2, 3, 4]
    assert [item["text"] for item in contents] == ["首段", "", "尾段", ""]
    assert contents[1]["imageUrl"].endswith("/private-game" + game_image)
    assert contents[3]["imageUrl"].endswith(second["sha256"])
    assert op("notice.edit", dict(id=nid, images=refs), cookie=cookie)[0] == 403
    assert op("notice.edit", dict(id=nid, body="不匹配", blocks=blocks), token=owner)[0] == 400
    assert current() == saved
    assert op("notice.edit", dict(id=nid, title="改标题"), token=owner)[0] == 200
    assert current()["blocks"] == blocks
    edited = [{"image": 0}, {"text": "正文"}, {"image": 1}]
    assert op("notice.edit", dict(id=nid, body="正文", blocks=edited), cookie=cookie)[0] == 200
    assert [img["sha256"] for img in current()["images"]] == [r["sha256"] for r in refs]
    assert op("notice.edit", dict(id=nid, images=[refs[1], str(png)], blocks=edited), token=owner)[0] == 200
    assert native(nid)[0]["imageUrl"].endswith(second["sha256"])
    assert api(old_image, token=owner)[0] == 404 and public_get(game_image, True)[0] == 404
    assert op("notice.edit", dict(id=nid, body="旧格式"), token=owner)[0] == 200
    assert "blocks" not in current() and native(nid)[0]["text"] == "旧格式"
    assert op("notice.edit", dict(id=nid, images=[]), cookie=cookie)[0] == 200
    assert "images" not in current() and len(native(nid)) == 1
    assert op("notice.withdraw", dict(id=nid), token=owner)[0] == 200
    assert not public_get("/private/maintenance")[1]["notices"]
    assert api("/admin/v1/operators/delete", dict(username=name, revision=editor[1]["result"]["revision"]),
               token=owner)[0] == 200
