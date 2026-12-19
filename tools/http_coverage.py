"""The original PC launcher's independently addressable HTTP contracts and their native regression suites."""
from hashlib import sha256
import json
from pathlib import Path


def surfaces():
    import game_dispatch,notice_images,of_contracts,photo_media,realm_accounts,realm_maintenance,realm_resource_versions
    scopes={}
    def add(verbs,paths,suite):
        for verb in verbs.split():
            for path in paths:scopes[verb+" "+path]=suite
    for path in realm_accounts.ROUTES:
        name=path.rsplit("/",1)[-1]
        suite=("personal" if name.startswith("import-") else "profiles" if name=="bind" else "operations" if name=="claim-gift" else "accounts")
        add("POST",[path],suite)
    add("POST",["/local/v1/accounts/prepare","/local/v1/accounts/attach"],"retail")
    add("POST",["/local/v1/profiles","/local/v1/sessions"],"profiles")
    add("GET",["/private/gifts"],"operations")
    add("GET",["/local/v1/region",*of_contracts.ROUTES],"accounts")
    add("GET",["/healthz"],"retail")
    for mount in ("","/private-game"):
        add("POST",[mount+p for p in game_dispatch.ROUTES],"retail")
        add("GET HEAD",[mount+"/Resources/<build>/<file>"],"resources")
    add("GET HEAD",[realm_maintenance.PATH+"<digest>",notice_images.IMAGE_PATH+"<digest>",
        realm_maintenance.NATIVE_IMAGE_PATH+"<digest>","/private/maintenance","/private/plaza",
        realm_resource_versions.PLAN,realm_resource_versions.BASE+"<release>",photo_media.PUBLIC+"<image>",photo_media.NATIVE+"<image>"],"operations")
    return scopes


def audit(manifest):
    native=set(manifest.get("http",()))
    routes=surfaces()
    return {"old_http_routes":len(routes),"old_http_with_rust_path":len(native&routes.keys()),
            "missing_http":sorted(routes.keys()-native),
            "http_routes":[{"request":k,"suite":v,"registered":k in native} for k,v in sorted(routes.items())]}


def verify_evidence(path,binary,rows):
    if path is None:raise ValueError("Provide --http-evidence from tools/verify_native_http.py for this executable")
    doc=json.loads(Path(path).read_bytes())
    expected={s["request"] for s in rows}
    if doc.get("format")!="of-sf-http-verification/1" or doc.get("executable_sha256")!=sha256(binary.read_bytes()).hexdigest():
        raise ValueError("HTTP verification record belongs to a different binary or format")
    tested={route for proof in doc.get("checks",[]) if proof.get("passed") is True for route in proof.get("routes",[])}
    if expected-tested:raise ValueError("HTTP verification is incomplete: "+", ".join(sorted(expected-tested)))
    return doc
