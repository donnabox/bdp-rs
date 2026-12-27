"""Local-only binding controls. Synthetic descriptors, no actual operation effects."""
import copy
import hashlib
import json
import pathlib
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import quote

MODEL, CORE = "urn:test:foundation", "urn:test:ordinary"
VERSION = "0.2.3-rc.8.1.1"


def sha(b):
    return hashlib.sha256(b).hexdigest()


def ty(word):
    if word in ("any", "ref"):
        return dict(kind=word)
    if word in ("bool", "integer", "string"):
        return dict(kind="scalar", of=word)
    if word.endswith("?"):
        return dict(kind="union", options=[ty(word[:-1]), dict(kind="literal", value=None)])
    if word == "rep":
        return dict(kind="rep", body=ty("any"))
    if word.startswith("["):
        return dict(kind="array", element=ty(word[1:-1]))
    name, _, arg = word.partition(":")
    t = dict(kind="type-ref", id=dict(authority=MODEL if name.startswith(".") else CORE,
                                      memberName=name.lstrip(".")))
    if arg:
        t["arguments"] = [ty(arg)]
    return t


def signature(name):
    # Only the ordinary members are callable. Other records are opaque sentinels.
    params, result = {
        "show": ("target=ref select=selector", "ProjectedResource"),
        "list": ("where=Filter sort=[SortKey] limit=integer select=selector includeSystem=bool", ""),
        "create": ("type=.PathString authority=.Authority? body=any metadata=.Metadata requestedId=RequestedId", "rep"),
        "update": ("target=unpinned:any type=.PathString? authority=.Authority? body=Edit:any "
                   "metadata=Edit:.Metadata ifRevision=.Rev precondition=Filter upsert=bool ifAbsent=bool", "rep"),
        "delete": ("target=unpinned:any ifRevision=.Rev precondition=Filter cascade=bool ifAffected=string dryRun=bool", "DeleteResult"),
    }.get(name, ("", "any"))
    args = []
    for pair in params.split():
        k, v = pair.split("=")
        arg = dict(name=k, type=ty(v), required=k in ("target", "type") and name != "update")
        if name == "update" and k == "target":
            arg["required"] = True
        if k == "includeSystem":
            arg["default"] = False
        args.append(arg)
    return dict(parameters=args, success=ty(result) if result else dict(kind="sequence", element=ty("ProjectedResource")))


def fixture(base, pin, computed):
    points = {}
    refs = []
    for n, authority in [("model", MODEL), ("core", CORE)]:
        definition = dict(id="docs/" + n, rev=pin)
        package = dict(id="installed/" + n, rev=pin)
        members = {}
        imports = {} if n == "model" else dict(model=points["installed/model"]["id"])
        points[definition["id"]] = dict(id=definition, type="PackageDefinition", authority=MODEL,
                                        body=dict(packageAuthority=authority, document="example " + n), storageClass="durable")
        points[package["id"]] = dict(id=package, type="Package", authority=MODEL, storageClass="durable",
                                     body=dict(name=n, definition=definition, version="0.2.3", members=members,
                                               packageAuthority=authority, imports=imports))
        names = ("Bead Type GraphType BeadType RelationshipType Operation Package PackageMember PackageDefinition"
                 if n == "model" else "Alias show list create update delete changes types operations revisions invoke export import")
        for key in names.split():
            address = "moved/" + key
            members[key] = dict(id=address)
            identity = dict(id=address) if computed else dict(id=address, rev=pin)
            body = dict(definition=definition, memberName=key, packageAuthority=authority)
            op = key.islower()
            if op:
                body.update(signature=signature(key), safe=key in ("list", "show"), atomic=True,
                            limitsFor="0.2.3", limits=dict(ifRevision=True) if key in ("update", "delete") else {})
            else:
                refs.append(identity)
            points[address] = dict(id=identity, body=body, type="Operation" if op else "BeadType", authority=MODEL,
                                   storageClass="intrinsic" if computed else "durable")
    trust = dict(scope=base, version=VERSION, core="installed/core", typeRefs=refs, records=[])
    for original in points.values():
        row = copy.deepcopy(original)
        if row["type"] == "PackageDefinition":
            row["body"]["documentSha256"] = sha(row["body"].pop("document").encode())
        if row["type"] != "BeadType":
            trust["records"].append(row)
        if row["type"] in ("Package", "PackageDefinition"):
            stamp = "2026-01-01T00:00:00Z"
            evidence = dict(committedAt=stamp, principals=[])
            original.update(createdAt=stamp, provenance=dict(evidence, inception="create", creation=evidence))
    return points, json.dumps(trust).encode()


class Peer(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        assert self.path.startswith(prefix)
        path, sep, query = self.path[len(prefix):].partition("?")
        seen.append((self.command, path, query))
        if self.command == "POST":
            self.rfile.read(int(self.headers["Content-Length"]))
        if path == "":
            data = dict(version=VERSION)
        elif path == "-/capabilities":
            data = dict(scope=dict(revisionModel="versioned", idModel="permanent", storageClasses=["durable"], provenance=True),
                        intrinsics=dict(types={}, operations={}, call={}, show={}, list={}))
            if mode == "offer":
                del data["intrinsics"]["call"]
        elif path in ("-/types", "-/operations"):
            kind = "BeadType" if path.endswith("types") else "Operation"
            data = [r for r in points.values() if r["type"] == kind]
            if mode == "duplicate" and kind == "Operation":
                data.append(data[0])
        elif path.endswith("/-/call"):
            data = dict(kind="success", value=[])
            if self.command == "POST":
                data = dict(callId="1", cause="2", outcome=data)
        else:
            data = copy.deepcopy(points[path])
            if sep and query != "revision=" + quote(pin, safe=""):
                data = {}
            if mode == "pin" and path == "installed/model" and sep:
                data["id"]["rev"] = "other"
        payload = json.dumps(data).encode()
        if path == "" and mode == "versions":
            payload = b'{"version":"other",' + payload[1:]
        if path == "-/capabilities" and mode == "offers":
            payload = payload.replace(b'"call": {}', br'"c\u0061ll": false, "call": {}')
        self.send_response(200)
        if path.endswith("/-/call") and self.command == "GET":
            self.send_header("BDP-Call-Id", '"1"')
            self.send_header("BDP-Cause", '"2"')
        self.send_header("Content-Length", str(len(payload)))
        self.send_header("Content-Type", "application/json")
        self.send_header("BDP-Version", VERSION)
        self.end_headers()
        self.wfile.write(payload)

    do_POST = do_GET


failures = []
with tempfile.TemporaryDirectory() as tmp, HTTPServer(("127.0.0.1", 0), Peer) as server:
    t = threading.Thread(target=server.serve_forever, daemon=True)
    t.start()
    for prefix in ("/", "/v-bdp/"):
        base = f"http://127.0.0.1:{server.server_port}{prefix}"
        seen = []
        for binding in (["--installation", tmp, "--extension-sha256", "0"*64],
                        ["--core-map", pathlib.Path(tmp) / "absent", "--core-map-sha256", "0"*64]):
            result = subprocess.run([sys.argv[1], "--rc811", "--scope", base, "core", "list", *binding],
                                    capture_output=True, timeout=20)
            assert result.returncode == 5 and not result.stdout and not seen
        for pin, computed, mode in [(x, c, "positive") for x in ("r 1", "r+1", "r%201") for c in (True, False)] + [
                ("r", False, m) for m in ("versions", "offers", "unknown", "null", "offer", "document", "member", "authority",
                                          "signature", "limits", "duplicate", "pin", "scope", "digest", "literal",
                                          *(verb + "-" + fault for verb in ("create", "update", "delete")
                                            for fault in ("missing", "false", "string")))]:
            points, data = fixture(base, pin, computed)
            path = pathlib.Path(tmp) / "manifest"
            if mode == "scope":
                data = data.replace(base.encode(), b"http://127.0.0.1:1/different/")
            if "-" in mode:
                name, fault = mode.split("-")
                # Even matching peer and re-attested file cannot weaken a Core write.
                trust = json.loads(data)
                address = "moved/" + name
                row = next(r for r in trust["records"] if r["id"]["id"] == address)
                for item in (row, points[address]):
                    if fault == "missing":
                        del item["body"]["atomic"]
                    else:
                        item["body"]["atomic"] = False if fault == "false" else "true"
                data = json.dumps(trust).encode()
            path.write_bytes(data)
            if mode in ("unknown", "null"):
                points["moved/Type"]["storageClass"] = None if mode == "null" else "invented"
            if mode == "document":
                points["docs/core"]["body"]["document"] += " "
            if mode == "member":
                points["installed/core"]["body"]["members"]["list"]["id"] = "other"
            op = points["moved/list"]["body"]
            if mode == "authority":
                op["packageAuthority"] = "urn:other"
            if mode == "signature":
                op["signature"]["parameters"][-1]["default"] = True
            if mode == "limits":
                op["limits"]["selector"] = False
            for verb in ("GET", "POST"):
                seen = []
                argv = ["core", "list"] if verb == "POST" else ["call", "moved/list", "--get"]
                if mode == "literal":
                    argv = ["call", "sys/packages/core/list"]
                result = subprocess.run([sys.argv[1], "--rc811", "--scope", base, *argv,
                                         "--core-map", path, "--core-map-sha256", "0"*64 if mode == "digest" else sha(data)],
                                        capture_output=True, timeout=20)
                sent = [x for x in seen if x[1].endswith("/-/call")]
                if mode == "positive":
                    ok = result.returncode == 0 and result.stdout and sent == [(verb, "moved/list/-/call", "")]
                    ok = ok and sum(bool(q) for _, _, q in seen) == (4 if computed else len(points))
                elif "-" in mode or mode in ("scope", "literal", "digest"):
                    ok = result.returncode == 1 and not result.stdout and not seen
                else:
                    ok = result.returncode == 5 and not result.stdout and not sent
                if mode in ("versions", "offers"):
                    ok = ok and len(seen) == (1 if mode == "versions" else 2)
                if not ok:
                    failures.append((prefix, pin, computed, mode, verb, result.returncode, seen[-1:], result.stderr[:120]))
    server.shutdown()
    t.join()
for failure in failures:
    print(failure)
assert not failures, len(failures)
print("Both mounts passed")
