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
VERSION = "0.2.3-rc.8.1.2"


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
    # Specialized backup members are never Call targets.
    records = dict(kind="sequence", element=ty("ExportRecord"))
    if name == "export":
        return dict(parameters=[dict(name="history", type=ty("bool"), required=False)], success=records)
    if name == "import":
        return dict(parameters=[dict(name="records", type=records, required=True),
                                dict(name="dryRun", type=ty("bool"), required=False),
                                dict(name="conflict", type=ty("ImportPolicy"), required=False)],
                    success=ty("ImportReport"))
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
                body.update(signature=signature(key), safe=key in ("list", "show", "export"), atomic=True,
                            limitsFor="0.2.3", limits=dict(ifRevision=True) if key in ("update", "delete") else {})
                if key in ("export", "import"):
                    del body["limitsFor"], body["limits"]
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
            raw = self.rfile.read(int(self.headers["Content-Length"]))
            if path == "-/import":
                assert raw == backup and self.headers["Content-Type"] == "application/jsonl"
        status = 200
        if path == "":
            data = dict(version=VERSION)
        elif path == "-/capabilities":
            data = dict(scope=dict(revisionModel="versioned", idModel="permanent", storageClasses=["durable"], provenance=True),
                        intrinsics=dict(types={}, operations={}, call={}, show={}, list={}))
            if mode.startswith("backup"):
                offers = data["intrinsics"]
                del offers["call"]
                offers["import"] = dict(atomic=True, history=False, maxBytes=len(backup), maxRecords=1)
                offers["export"] = dict(history=False, continuation=False)
                if mode == "backup-absent":
                    del offers[operation]
                if mode == "backup-small":
                    offers["import"]["maxBytes"] -= 1
                if mode == "backup-nonatomic":
                    offers["import"]["atomic"] = False
            if mode == "offer":
                del data["intrinsics"]["call"]
        elif path in ("-/types", "-/operations"):
            kind = "BeadType" if path.endswith("types") else "Operation"
            data = [r for r in points.values() if r["type"] == kind]
            if mode == "duplicate" and kind == "Operation":
                data.append(data[0])
        elif path == "-/export":
            assert self.headers["Accept"] == "application/jsonl"
            data = None
        elif path == "-/import":
            assert self.headers["Accept"] == "application/json"
            data = dict(imported=1, created=1, unchanged=0, updated=0, skipped=0, conflicts=[])
        elif path.endswith("/-/call"):
            data = dict(kind="success", value=[])
            if mode.startswith("invoke") and self.command == "POST":
                assert json.loads(raw) == dict(arguments={}, outputFormat="json")
            if mode.startswith("guard"):
                assert json.loads(raw) == dict(arguments=arguments, outputFormat="json")
                if mode == "guard-changed":
                    status = 412
                    problem = dict(type="urn:test:guard", title="Changed", code="precondition-failed",
                                   status=412, retry="after-state-change")
                    data = dict(kind="fault", problem=problem)
                elif path == "moved/update/-/call":
                    data["value"] = dict(id=dict(id="item", rev="r2"), type="Bin", body={})
                else:
                    preview = arguments.get("dryRun", False)
                    data["value"] = dict(dryRun=preview, cascadeRequired=False,
                                         affected=[dict(id="item") if preview else dict(id="item", rev="r2")])
                    if preview and mode != "guard-missing":
                        data["value"]["affectedToken"] = token
            if self.command == "POST":
                data = dict(callId="1", cause="2", outcome=data)
        else:
            data = copy.deepcopy(points[path])
            if sep and query != "revision=" + quote(pin, safe=""):
                data = {}
            if mode == "pin" and path == "installed/model" and sep:
                data["id"]["rev"] = "other"
            if mode == "backup-pin" and sep and path == "moved/" + operation:
                data["body"]["safe"] = None
        payload = backup if path == "-/export" else json.dumps(data).encode()
        if mode == "backup-opener" and path == "-/export":
            payload = payload.replace(b"export-begin", b"other")
        if path == "" and mode == "versions":
            payload = b'{"version":"other",' + payload[1:]
        if path == "-/capabilities" and mode == "offers":
            payload = payload.replace(b'"call": {}', br'"c\u0061ll": false, "call": {}')
        mime = "application/jsonl" if path == "-/export" else "application/json"
        if mode == "projection" and path.endswith("/-/call"):
            assert self.headers["Accept"] == expected_mime
            assert json.loads(raw) == dict(arguments=arguments, outputFormat=fmt)
            mime, payload = expected_mime, presentation
        if mode.startswith("format") and path.endswith("/-/call"):
            assert self.headers["Accept"] == expected_mime
            if self.command == "POST":
                assert json.loads(raw) == dict(arguments={}, outputFormat=fmt)
            else:
                assert not query
            if mode == "format-canceled":
                payload = json.dumps(cancellation).encode()
            elif mode != "format-wrong":
                mime, payload = expected_mime, presentation
        self.send_response(status)
        if path.endswith("/-/call") and self.command == "GET":
            self.send_header("BDP-Call-Id", '"1"')
            self.send_header("BDP-Cause", '"2"')
        self.send_header("Content-Length", str(len(payload)))
        self.send_header("Content-Type", mime)
        self.send_header("BDP-Version", VERSION)
        self.end_headers()
        if mode == "backup-cut" and path in ("-/export", "-/import"):
            payload = payload[:-1]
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
            result = subprocess.run([sys.argv[1], "--rc811", "--remote", base, "core", "list", *binding],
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
                result = subprocess.run([sys.argv[1], "--rc811", "--remote", base, *argv,
                                         "--core-map", path, "--core-map-sha256", "0"*64 if mode == "digest" else sha(data)],
                                        capture_output=True, timeout=20)
                sent = [x for x in seen if x[1].endswith("/-/call")]
                if mode == "positive":
                    ok = result.returncode == 0 and result.stdout and sent == [(verb, "moved/list/-/call", "")]
                    ok = ok and sum(bool(q) for _, _, q in seen) == (4 if computed else len(points) - 1)
                elif "-" in mode or mode in ("scope", "literal", "digest"):
                    ok = result.returncode == 1 and not result.stdout and not seen
                else:
                    ok = result.returncode == 5 and not result.stdout and not sent
                if mode in ("versions", "offers"):
                    ok = ok and len(seen) == (1 if mode == "versions" else 2)
                if not ok:
                    failures.append((prefix, pin, computed, mode, verb, result.returncode, seen[-1:], result.stderr[:120]))
        for mode in ("invoke-hidden", "invoke-absent", "invoke-substitution"):
            points, data = fixture(base, pin, False)
            del points["moved/invoke"]
            if mode == "invoke-absent":
                trust = json.loads(data)
                trust["records"] = [r for r in trust["records"] if r["id"]["id"] != "moved/invoke"]
                for row in trust["records"] + [points["installed/core"]]:
                    if row["id"]["id"] == "installed/core":
                        del row["body"]["members"]["invoke"]
                data = json.dumps(trust).encode()
            if mode == "invoke-substitution":
                points["moved/list"]["body"]["packageAuthority"] = "urn:other"
            path.write_bytes(data)
            for target in ("moved/list", "moved/invoke", "moved/export", "moved/list@r", "list", ""):
                for verb in ("POST", "GET"):
                    seen = []
                    argv = ["core", "invoke"] + ([target] if target else []) + (["--get"] if verb == "GET" else [])
                    result = subprocess.run([sys.argv[1], "--rc811", "--remote", base, *argv,
                                             "--core-map", path, "--core-map-sha256", sha(data)],
                                            capture_output=True, timeout=20)
                    sent = [x for x in seen if x[1].endswith("/-/call")]
                    if target == "moved/list" and mode != "invoke-substitution":
                        ok = result.returncode == 0 and result.stdout and sent == [(verb, target + "/-/call", "")]
                    else:
                        ok = result.returncode != 0 and not result.stdout and not sent
                    if not ok or any(x[1] == "moved/invoke" for x in seen):
                        failures.append((prefix, mode, verb, target, result.returncode, seen[-1:], result.stderr[:120]))
        points, data = fixture(base, pin, False)
        path.write_bytes(data)
        mode = "projection"
        target = dict(id="a", rev="r")
        for select, extra, text, ok in [
            ({"include": []}, {"bodyOmitted": True}, "", True),
            (None, {"bodyOmitted": True}, "", False),
            ({}, {"bodyOmitted": True}, "", False),
            ({"include": []}, {"bodyOmitted": True, "body": None}, "", False),
            ({"include": []}, {"bodyOmitted": True, "bodyProperty": "x"}, "", False),
            ({"include": []}, {"bodyOmitted": True}, " ", False),
            (None, {"bodyProperty": "%40~"}, "  a\r\n---\n  ", True),
            (None, {"bodyProperty": "type"}, "", True),
            (None, {"bodyProperty": "type", "fields": {"type": 0}}, "", False),
            (None, {"bodyProperty": "a/b"}, "", False),
            (None, {"bodyProperty": "x", "id": dict(id="a", rev="old")}, "", False),
        ]:
            arguments = dict(target=target)
            if select is not None:
                arguments["select"] = select
            fmt, expected_mime = "markdown", "text/markdown"
            doc = {"$bdp": dict({"id": target}, **extra), "type": "Note"}
            presentation = ("---\n" + json.dumps(doc) + "\n---\n" + text).encode()
            seen = []
            result = subprocess.run([sys.argv[1], "--rc811", "--remote", base, "core", "show",
                                     "--arguments", json.dumps(arguments), "--output-format", fmt,
                                     "--core-map", path, "--core-map-sha256", sha(data)],
                                    capture_output=True, timeout=20)
            calls = [x for x in seen if x[1].endswith("/-/call")]
            if (calls != [("POST", "moved/show/-/call", "")] or result.returncode != (0 if ok else 5)
                    or result.stdout != (presentation if ok else b"")):
                failures.append((prefix, doc, calls, result.returncode, result.stderr[:120]))
            if extra == {"bodyOmitted": True} and not text:
                fmt, expected_mime = "json", "application/json"
                outcome = dict(kind="success", value=dict(id=target, type="Note"))
                presentation = json.dumps(dict(callId="1", cause="2", outcome=outcome)).encode()
                seen = []
                result = subprocess.run([sys.argv[1], "--rc811", "--remote", base, "core", "show",
                                         "--arguments", json.dumps(arguments), "--output-format", fmt,
                                         "--core-map", path, "--core-map-sha256", sha(data)],
                                        capture_output=True, timeout=20)
                calls = [x for x in seen if x[1].endswith("/-/call")]
                if (calls != [("POST", "moved/show/-/call", "")] or result.returncode != (0 if ok else 5)
                        or result.stdout != (presentation + b"\n" if ok else b"")):
                    failures.append((prefix, fmt, arguments, calls, result.returncode, result.stdout[:180]))
        for fmt, expected_mime in (("page", "application/json;bdp=page"), ("markdown", "text/markdown")):
            for mode in ("format-good", "format-empty", "format-offsite", "format-wrong", "format-cut", "format-opposite", "format-canceled"):
                rows = [] if mode == "format-empty" else [dict(id=dict(id="a", rev="r"), type="Bin", body=2**80)]
                link = ("https://example.invalid/" if mode == "format-offsite" else base) + "-/pages/p"
                use_page = (fmt == "page") != (mode == "format-opposite")
                if mode == "format-offsite" and not use_page:
                    rows[0]["id"]["scope"] = "https://example.invalid/"
                presentation = json.dumps(dict(items=rows, next=link) if use_page else rows).encode()
                if fmt == "markdown":
                    presentation = b"---\n" + presentation + b"\n---\n"
                if mode == "format-cut":
                    presentation = presentation[:-1]
                for verb in ("GET", "POST"):
                    seen = []
                    cancellation = dict(kind="canceled")
                    if verb == "POST":
                        cancellation = dict(callId="1", cause="2", outcome=cancellation)
                    opts = ["--output-format", fmt]
                    argv = (opts + ["core", "list", "--get"] if verb == "GET" else
                            ["core", "invoke", "moved/list"] + opts)
                    result = subprocess.run([sys.argv[1], "--rc811", "--remote", base, *argv,
                                             "--core-map", path, "--core-map-sha256", sha(data)],
                                            capture_output=True, timeout=20)
                    sent = [x for x in seen if x[1].endswith("/-/call") or x[1].startswith("-/pages/")]
                    good = mode in ("format-good", "format-canceled") or (mode == "format-empty" and fmt == "markdown")
                    wanted = json.dumps(cancellation).encode() if mode == "format-canceled" else presentation
                    if (sent != [(verb, "moved/list/-/call", "")] or result.returncode != (0 if good else 5)
                            or result.stdout != (wanted if good else b"")):
                        failures.append((prefix, mode, fmt, verb, sent, result.returncode, result.stderr[:120]))
        for fmt, expected_mime in (("jsonl", "application/jsonl"), ("sse", "text/event-stream")):
            def frame(doc, failure=False):
                line = json.dumps(doc).encode()
                if fmt == "jsonl":
                    return line + b"\n"
                return (b"event: failure\n" if failure else b"") + b"data: " + line + b"\n\n"

            marker = "urn:bdp:stream:error"
            row = frame(dict(id=dict(id="item", rev="r"), type="Doc", body={"$bdp": marker, "n": 2**80}))
            canceled = {"$bdp": marker, "callId": "c", "cause": "d", "outcome": {"kind": "canceled"}}
            problem = dict(type="urn:test:fault", code="revision-mismatch", title="Changed",
                           status=412, retry="after-state-change")
            fault = frame(dict(canceled, outcome=dict(kind="fault", problem=problem)), True)
            cases = [(row, 0), (b"", 0), (row + frame(canceled, True), 0), (row + fault, 4),
                     (row[:-1], 5), (row + row, 5), (fault + row, 5), (fault + fault, 5),
                     (frame(dict(canceled, outcome=dict(kind="success", value=[])), True), 5)]
            if fmt == "sse":
                cases.extend([(frame(canceled), 5), (b"event: failure\n" + row, 5)])
            for presentation, status in cases:
                mode = "format-stream"
                for verb in ("GET", "POST"):
                    seen = []
                    argv = ["core", "list", "--output-format", fmt] + (["--get"] if verb == "GET" else [])
                    result = subprocess.run([sys.argv[1], "--rc811", "--remote", base, *argv,
                                             "--core-map", path, "--core-map-sha256", sha(data)],
                                            capture_output=True, timeout=20)
                    sent = [x for x in seen if x[1].endswith("/-/call")]
                    if (sent != [(verb, "moved/list/-/call", "")] or result.returncode != status
                            or result.stdout != (presentation if status != 5 else b"")):
                        failures.append((prefix, fmt, verb, status, sent, result.returncode, result.stderr[:90]))
        backup = (json.dumps(dict(kind="export-begin", scope=base, cursor="c", history=False)).encode()
                  + b'\n{"id":{"id":"a","rev":"r"},"type":"Bin","body":0}\n{"kind":"export-end","count":1}\n')
        file = pathlib.Path(tmp) / "input"
        for operation in ("export", "import"):
            exporting = operation == "export"
            cases = ["ok", "pin", "cut", "absent", "signature"]
            for case in cases + (["opener"] if exporting else ["small", "nonatomic", "trailer", "commit"]):
                mode = "backup-" + case
                seen = []
                pin = "p"
                points, data = fixture(base, pin, False)
                if case == "signature":
                    trust = json.loads(data)
                    row = next(r for r in trust["records"] if r["id"]["id"] == "moved/" + operation)
                    row["body"]["signature"]["parameters"][0]["required"] = exporting
                    points["moved/" + operation] = row
                    data = json.dumps(trust).encode()
                path.write_bytes(data)
                file.write_bytes(backup.replace(b'"count":1', b'"count":2') if case == "trailer" else backup)
                preview = "false" if case == "commit" else "true"
                flags = (["--history=false", "--output-format", "jsonl"] if exporting else
                         ["--file", file, "--conflict", "replace", "--dry-run=" + preview])
                result = subprocess.run([sys.argv[1], "--rc811", "--remote", base, "core", operation,
                                         *flags, "--core-map", path, "--core-map-sha256", sha(data)],
                                        capture_output=True, timeout=20)
                sent = [x for x in seen if x[1].endswith("/-/call") or x[1] in ("-/export", "-/import")]
                target = (("GET", "-/export", "history=false") if exporting else
                          ("POST", "-/import", "conflict=replace&dryRun=" + preview))
                assert sent == ([target] if case in ("ok", "commit", "opener", "cut") else []), (mode, sent)
                if case in ("ok", "commit"):
                    assert result.returncode == 0, result.stderr
                    assert result.stdout == backup if exporting else json.loads(result.stdout)["created"] == 1
                else:
                    assert result.returncode == (1 if case == "trailer" else 5) and not result.stdout
                    if case == "cut" and not exporting:
                        assert b"Import preview outcome unknown" in result.stderr
        target = {"id": "item"}
        token = "opaque+ /%2F雪"
        guarded = dict(ifRevision="r1", ifAffected=token, dryRun=False)
        check = [{"kind": "has", "field": ["body", "rack"]}]
        for operation, case, controls, limits, status in [
            ("delete", "preview", dict(dryRun=True), dict(ifAffected=True), 0),
            ("delete", "missing", dict(dryRun=True), dict(ifAffected=True), 5),
            ("delete", "unexpected", dict(dryRun=True), dict(ifAffected=False), 5),
            ("delete", "commit", guarded, dict(ifAffected=True), 0),
            ("delete", "changed", guarded, dict(ifAffected=True), 4),
            ("delete", "duplicate", guarded, dict(ifAffected=True), 1),
            ("delete", "implicit", guarded, {}, 5),
            ("delete", "unsupported", guarded, dict(ifAffected=False), 5),
            ("delete", "revision", guarded, dict(ifAffected=True, ifRevision=False), 5),
            ("delete", "both", dict(guarded, precondition=check), dict(ifAffected=True, precondition=True), 0),
            ("delete", "predicate", dict(guarded, precondition=check), dict(ifAffected=True, precondition=False), 5),
            ("update", "absent", dict(upsert=True, ifAbsent=True), dict(ifAbsent=True), 0),
            ("update", "false", dict(ifAbsent=False), dict(ifAbsent=False), 0),
            ("update", "denied", dict(upsert=True, ifAbsent=True), dict(ifAbsent=False), 5),
            ("update", "incompatible", dict(ifAbsent=True, upsert=True, ifRevision="r"), {}, 5),
            ("update", "predicate", dict(precondition=check), {}, 0),
            ("update", "disabled", dict(precondition=check), dict(precondition=False), 5),
        ]:
            mode = "guard-" + case
            seen = []
            points, data = fixture(base, pin, False)
            trust = json.loads(data)
            address = "moved/" + operation
            row = next(r for r in trust["records"] if r["id"]["id"] == address)
            row["body"]["limits"] = limits
            points[address] = row
            data = json.dumps(trust).encode()
            path.write_bytes(data)
            arguments = dict(target=target, **controls)
            raw = json.dumps(arguments)
            if case == "duplicate":
                raw = '{"ifAffected":"other",' + raw[1:]
            result = subprocess.run([sys.argv[1], "--rc811", "--remote", base, "core", operation,
                                     "--arguments", raw, "--core-map", path, "--core-map-sha256", sha(data)],
                                    capture_output=True, timeout=20)
            sent = [x for x in seen if x[1].endswith("/-/call")]
            expected = status in (0, 4) or case in ("missing", "unexpected")
            assert sent == ([("POST", address + "/-/call", "")] if expected else []), (mode, sent)
            assert result.returncode == status and bool(result.stdout) == (status in (0, 4)), (mode, result)
    server.shutdown()
    t.join()
for failure in failures:
    print(failure)
assert not failures, len(failures)
print("Both mounts passed")
