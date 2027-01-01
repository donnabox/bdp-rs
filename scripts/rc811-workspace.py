"""Exercise one fresh PG17 socket and one mount. Never use a persistent database."""
import http.client
import json
import os
import pathlib
import subprocess
import sys
import urllib.parse
import tempfile

binary, directory, mount = sys.argv[1:]
assert mount in ("/", "/v-bdp/")

pin = "40b9fd053a8f6b827120a3e470c12d34267ca744b187dd327127fecb57e9682c"
start = [binary, "--rc811", "--remote", "rust:pg", "serve", "--mount", mount,
         "--installation", directory, "--extension-sha256", pin, "--allow-writes"]


def sql():
    return subprocess.check_output(["psql", "-XAt", "-v", "ON_ERROR_STOP=1", "-c",
        "select row_to_json(r) from resources r where scope='rc811-bound' order by ordinal"])


def request(path, body=None, status=200, accept="application/json", mime="application/json"):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    headers = {"Accept": accept, "BDP-Version": "0.2.3-rc.8.1.3"}
    if body is not None:
        headers["Content-Type"] = mime
        if not isinstance(body, bytes):
            body = json.dumps(body).encode()
    conn.request("GET" if body is None else "POST", mount + path, body, headers)
    r = conn.getresponse()
    data = r.read()
    conn.close()
    assert r.status == status, (path, r.status, data[:400])
    assert r.getheader("Cache-Control") == "no-store"
    assert r.getheader("BDP-Version") == headers["BDP-Version"]
    kind = r.getheader("Content-Type")
    correlation = body is None and "/-/call" in path and kind == "application/json"
    for field in ["BDP-Cause", "BDP-Call-Id"]:
        values = r.headers.get_all(field)
        if correlation:
            assert len(values) == 1 and isinstance(json.loads(values[0]), str)
        else:
            assert values is None
    if kind in ["application/problem+json", "application/json", "application/json;bdp=page"]:
        return json.loads(data)
    return data


def call(name, args, status=200):
    r = request("sys/packages/core/" + name + "/-/call", {"arguments": args}, status)
    assert r["callId"] and r["cause"]
    if status != 200:
        assert r["outcome"]["kind"] == "fault"
        return r["outcome"]["problem"]["code"]
    return r["outcome"]["value"]


def upload(data, status=200, extra=""):
    return request("-/import?conflict=replace" + extra, data, status, mime="application/jsonl")


def cli(name, args, get=False, code=0):
    cmd = [binary, "--rc811", "--remote", url.geturl(), "core", name, "--output-format", "json",
           "--installation", directory, "--extension-sha256", pin,
           "--arguments", json.dumps(args)]
    result = subprocess.run(cmd + (["--get"] if get else []), capture_output=True, timeout=30)
    assert result.returncode == code, (cmd, result.stderr, result.stdout[:200])
    if code == 1:
        assert not result.stdout
        return
    doc = json.loads(result.stdout)
    outcome = doc if get else doc["outcome"]
    return outcome["problem"]["code"] if code else outcome["value"]


def restore(data, *flags, code=0):
    file = socket / "current.jsonl"
    file.write_bytes(data)
    result = subprocess.run([binary, "--rc811", "--remote", url.geturl(), "import",
                             "--file", str(file), *flags], capture_output=True, timeout=30)
    assert result.returncode == code, result
    if code:
        assert not result.stdout
    else:
        return json.loads(result.stdout)


def check_client(backup):
    """Mutate only loopback responses. Never forward an application write."""
    from http.server import BaseHTTPRequestHandler, HTTPServer
    import threading

    calls = []
    files = []

    class Relay(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            calls.append(self.path)
            files.append(self.rfile.read(int(self.headers["Content-Length"])))
            assert self.headers.get_all("Accept") == ["application/json"]
            if "/-/call" in self.path:
                assert json.loads(files[-1])["outputFormat"] == "json"
            self.send_response(200)
            self.send_header("Content-Length", "100")
            self.send_header("Content-Type", "application/json")
            self.send_header("BDP-Version", "0.2.3-rc.8.1.3")
            self.end_headers()
            self.wfile.write(b"{")

        def do_GET(self):
            assert self.path.startswith(mount)
            assert self.headers.get_all("Accept") == ["application/json"]
            assert not self.headers.get("Content-Length")
            path = self.path[len(mount):]
            conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
            conn.request("GET", self.path, headers={"Accept": "application/json",
                                                    "BDP-Version": "0.2.3-rc.8.1.3"})
            response = conn.getresponse()
            data = response.read()
            conn.close()
            assert response.status == 200
            if path == "-/capabilities" and mode.startswith("offer"):
                caps = json.loads(data)
                caps["intrinsics"].pop("call")
                if mode != "offer-absent":
                    caps["intrinsics"]["call"] = None if mode == "offer-null" else False
                data = json.dumps(caps).encode()
            if self.path.startswith(mount + "sys/packages/core/create?") and mode == "pin":
                row = json.loads(data)
                row["id"]["rev"] += "x"
                data = json.dumps(row).encode()
            if path.startswith("sys/packages/core?") and mode in ("closure", "time"):
                row = json.loads(data)
                if mode == "closure":
                    row["body"]["imports"]["model"]["rev"] = "other"
                else:
                    changed = "2000-01-01T00:00:00Z"
                    row["createdAt"] = row["provenance"]["committedAt"] = changed
                    row["provenance"]["creation"]["committedAt"] = changed
                data = json.dumps(row).encode()
            if path == "-/operations" and mode == "authority":
                rows = json.loads(data)
                rows[0]["body"]["packageAuthority"] = "urn:other"
                data = json.dumps(rows).encode()
            if mode.startswith("atomic:"):
                _, member, where, replacement = mode.split(":")
                point = "sys/packages/core/" + member
                if ((where == "index" and path == "-/operations")
                        or (where == "current" and path == point)
                        or (where == "pinned" and path.startswith(point + "?revision="))):
                    value = json.loads(data)
                    row = next(r for r in value if r["id"]["id"] == point) if where == "index" else value
                    assert row["body"].pop("atomic") is True
                    if replacement != "missing":
                        row["body"]["atomic"] = False if replacement == "false" else "true"
                    data = json.dumps(value).encode()
            if "/-/call" in path:
                calls.append(self.path)
                # Deliberately omit the required correlation headers.
            self.send_response(200)
            self.send_header("BDP-Version", "0.2.3-rc.8.1.3")
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    with HTTPServer(("127.0.0.1", 0), Relay) as server:
        thread = threading.Thread(target=server.serve_forever)
        thread.start()
        try:
            base = f"http://127.0.0.1:{server.server_port}{mount}"
            for mode, read in [(m, r) for m in ("offer-null", "offer-absent", "offer-false")
                               for r in (False, True)] + [
                                   ("authority", False), ("pin", False), ("closure", False), ("time", False),
                                   ("cut", False), ("correlation", True)] + [
                                   (f"atomic:{verb}:{place}:{bad}", False)
                                   for verb in ("create", "update", "delete")
                                   for place in ("index", "current", "pinned")
                                   for bad in ("missing", "false", "string")]:

                calls.clear()
                cmd = [binary, "--rc811", "--remote", base, "--output-format", "json", "core",
                       "list" if read else "create", "--installation", directory,
                       "--extension-sha256", pin]
                cmd += ["--get"] if read else ["--arguments", '{"type":"Bin","body":{"rack":"X"}}']
                result = subprocess.run(cmd, capture_output=True, timeout=30)
                assert result.returncode == 5 and not result.stdout, (mode, result)
                if mode.startswith("offer"):
                    assert not calls and b"Call unavailable" in result.stderr, (mode, calls, result)
                elif mode.startswith("atomic:") or mode in ("authority", "pin", "closure", "time"):
                    assert not calls and b"outcome unknown" not in result.stderr
                    assert b"binding" in result.stderr or b"installation mismatch" in result.stderr
                else:
                    assert len(calls) == 1 and b"Call outcome unknown" in result.stderr
            file = socket / "cut.jsonl"
            file.write_bytes(backup)
            for preview in ("false", "true"):
                calls.clear()
                files.clear()
                cmd = [binary, "--rc811", "--remote", base, "import", "--file", str(file),
                       "--dry-run=" + preview]
                result = subprocess.run(cmd, capture_output=True, timeout=30)
                assert result.returncode == 5 and not result.stdout
                label = b"Import preview" if preview == "true" else b"Import"
                assert label + b" outcome unknown" in result.stderr
                assert files == [backup] and calls == [mount + "-/import?dryRun=" + preview]
        finally:
            server.shutdown()
            thread.join()


# Capture the whole dedicated database including frame and replay tables.
def state():
    return subprocess.check_output(["psql", "-XAt", "-v", "ON_ERROR_STOP=1", "-c",
        ";".join(f"select row_to_json(t) from {table} t order by row_to_json(t)::text"
                 for table in ("resources", "edges", "bdp_call_frames", "bdp_call_replay",
                               "bdp_change_epochs", "bdp_installations"))])


def check_faults(edit, live):
    target = edit["target"]
    stale = {"target": target, "ifRevision": edit["ifRevision"]}
    cases = [
        ("update", edit, 412, "revision-mismatch"),
        ("delete", dict(stale, dryRun=True), 412, "revision-mismatch"),
        ("delete", dict(stale, dryRun=False), 412, "revision-mismatch"),
        ("update", dict(edit, target={"id": "missing"}), 404, "resource-not-found"),
        ("delete", dict(stale, target={"id": "missing"}), 404, "resource-not-found"),
        ("delete", {"target": {"id": "missing"}}, 404, "resource-not-found"),
        ("update", {"target": target, "body": {"kind": "replace", "value": {}}},
         400, "validation-failed"),
    ]
    check_refusals(cases, live)


def check_refusals(cases, live=None):
    import hashlib
    before = state()
    calls = set()
    failures = []
    for member, arguments, status, code in cases:
        reply = request(f"sys/packages/core/{member}/-/call", {"arguments": arguments}, status)
        assert reply["callId"] and reply["callId"] == reply["cause"]
        assert reply["callId"] not in calls and "transaction" not in reply
        calls.add(reply["callId"])
        assert reply["outcome"]["kind"] == "fault"
        problem = reply["outcome"]["problem"]
        assert problem["code"] == code and problem["status"] == status
        expected = "never" if code == "validation-failed" else "after-state-change"
        if problem["retry"] != expected:
            failures.append((member, code, problem["retry"], expected))
        assert state() == before
        if live is not None:
            assert request("a") == live
        else:
            assert request("a", status=410)["code"] == "resource-retired"
        print(mount, member, status, code, problem["retry"], reply["callId"],
              hashlib.sha256(before).hexdigest())
    assert request("sys/packages/core/update/-/call", {"arguments": {}}, 400)["retry"] == "never"
    assert request("-/changes?epoch=invalidated", status=410, accept="application/jsonl")["retry"] == "never"
    assert state() == before
    assert not failures, failures


def installation():
    # Read the actual log, not a filtered List or a reconstructed file.
    data = request("-/export", accept="application/jsonl")
    begin, *rows, end = map(json.loads, data.splitlines())
    protected = [r for r in rows if r["id"]["id"].startswith("sys/")]
    assert len(protected) == 6 and end["count"] == len(rows), (end, len(protected))
    events = list(map(json.loads, request("-/changes", accept="application/jsonl").splitlines()))
    assert begin["changeEpoch"] == events[-1]["epoch"]
    assert begin["changeOrdinal"] == events[-1]["ordinal"]
    assert [e["representation"] for e in events[:6]] == protected
    assert len({e["transaction"] for e in events[:6]}) == 1
    assert [e["lastInTransaction"] for e in events[:6]] == [False]*5 + [True]
    for row in protected:
        id = row["id"]["id"]
        assert row.get("storageClass", "durable") == "durable"
        assert request(id) == request(id+"?revision="+row["id"]["rev"]) == row
        assert request(id+"/-/revisions") == [row]
        assert row["provenance"]["creation"] == {"principals": [], "committedAt": row["createdAt"]}
    return events[5]


def failed_commit():
    # This script owns the whole disposable database. A nontransactional
    # sequence witnesses entry into the deferred constraint at COMMIT.
    def execute(statement):
        return subprocess.check_output(["psql", "-XqAt", "-v", "ON_ERROR_STOP=1", "-c", statement])
    execute("""create sequence attempts;
        create function fail_test() returns trigger language plpgsql as $$
        begin perform nextval('attempts'); raise exception 'test commit failure'; end $$;
        create constraint trigger fail_at_commit after insert on resources
        deferrable initially deferred for each row execute function fail_test()""")
    before = sql()
    try:
        args = {"type":"Bin", "requestedId":{"kind":"exact","value":"uncommitted"}, "body":{"rack":"A"}}
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
        conn.request("POST", mount + "sys/packages/core/create/-/call", json.dumps({"arguments":args}),
                     {"Content-Type":"application/json", "Accept":"application/json", "BDP-Version":"0.2.3-rc.8.1.3"})
        try:
            response = conn.getresponse()
            raise AssertionError(("unexpected settlement", response.status))
        except http.client.RemoteDisconnected:
            pass
        finally:
            conn.close()
        assert execute("select last_value,is_called from attempts").strip() == b"1|t"
        assert sql() == before and request("uncommitted", status=404)["code"] == "resource-not-found"
        print(mount, "deferred commit failed once, no headers or published revision")
    finally:
        execute("drop trigger fail_at_commit on resources; drop function fail_test(); drop sequence attempts")


def exercise():
    assert request("-/capabilities")["intrinsics"]["import"]["atomic"]
    writes = {"create", "update", "delete"}
    for group in ("types", "operations"):
        rows = request("-/" + group)
        assert rows
        for row in rows:
            ref = row["id"]
            assert row == request(ref["id"]) == request(ref["id"] + "?revision=" + ref["rev"])
        if group == "operations":
            actual = {r["body"]["memberName"]: r["body"].get("atomic") for r in rows
                      if r["body"]["memberName"] in writes}
            assert set(actual) == writes and all(v is True for v in actual.values()), (mount, actual)
            print(mount, "inventory, current and pinned write declarations", actual)
    assert request("-/list") == []
    assert len(request("-/list?includeSystem=true")) == 29
    assert len(request("-/list?includeSystem=true&type=PackageDefinition")) == 3
    last = installation()
    initial = sql()
    failed_commit()
    path = "sys/packages/core/create/-/call"
    assert request(path, {"arguments": {}}, 400)["code"] == "invalid-parameter"
    request(path, status=405)
    request(path, {"arguments": {}}, 406, "image/png")
    request(path, b"{}", 415, "image/png", "text/plain")
    create = {"requestedId": {"kind": "exact", "value": "a"}, "type": "Bin"}
    for bad in [None, {}, {"rack": 0}, {"rack": "A", "capacity": None},
                {"rack": "A", "capacity": 1.5}, {"rack": "A", "extra": True}]:
        assert call("create", dict(create, body=bad), 400) == "validation-failed"
    assert sql() == initial
    cli("create", create, True, 1)
    first = cli("create", dict(create, body={"rack": "A"}))
    assert request("a") == first
    invoke = [binary, "--rc811", "--remote", url.geturl(), "call"]
    trust = ["--installation", directory, "--extension-sha256", pin]
    address = "sys/packages/core/list"
    answer = subprocess.check_output(invoke + [address] + trust + ["--arg-json","limit=1"],timeout=20)
    assert json.loads(answer)["outcome"]["value"] == [first]
    for args in [["actions/-"], ["actions/a@b"], ["sys/packages/core/invoke"], ["sys/packages/core/export"],
                 ["sys/packages/core/%6cist"], [address, "--arg-json", "limit=1", "--arg", "limit=1"],
                 [address, "--arg-json", "limit=1,2"], [address, "--arg-json", "limit=1", "--arg-json", "limit=1"]]:
        failed = subprocess.run(invoke + args + trust, capture_output=True, timeout=20)
        assert failed.returncode == 1 and not failed.stdout, failed
    rev = first["id"]["rev"]
    md = [binary, "--rc811", "--remote", url.geturl(), "--output-format=markdown"]
    assert subprocess.check_output(md+["show", "a@"+rev],timeout=20) == request("a",accept="text/markdown")
    assert subprocess.check_output(md+["list"],timeout=20) == request("-/list",accept="text/markdown")
    show = "sys/packages/core/show/-/call?target=a"
    assert request(show)["value"] == first
    for get in (True, False):
        assert cli("show", {"target": first["id"]}, get) == first
        assert cli("list", {"limit": 1, "includeSystem": False}, get) == [first]
    request(show + "@missing", status=404)
    listing = "sys/packages/core/list/-/call"
    assert request(listing)["value"] == call("list", {}) == [first]
    assert request(listing+"?includeSystem=true")["value"] == request("-/list?includeSystem=true")
    assert request(listing, accept="application/json;bdp=page")["items"] == [first]
    assert json.loads(request(listing, accept="application/jsonl")) == first
    sized = listing + "?bdp-page-size=1"
    for payload in (None, {"arguments": {}}):
        for media in ("text/*", "application/json;q=0, */*;q=1", "*/*"):
            assert request(sized, payload, 400, media)["code"] == "invalid-parameter"
        request(sized, payload, 406, "image/png")
        assert request(sized, payload, accept="text/markdown").startswith(b"---")
        assert request(sized, payload, accept="application/json;bdp=page")["items"] == [first]
    assert request(sized + "&bdp-format=markdown", accept="*/*").startswith(b"---")
    assert request(sized, {"arguments": {}, "outputFormat": "markdown"}, accept="*/*").startswith(b"---")
    assert request(listing, accept="text/event-stream").startswith(b"data: ")
    assert request(show, accept="text/markdown").startswith(b"---")
    edit = {"target": {"id": "a"}, "ifRevision": rev,
            "body": {"kind": "merge", "value": {"rack": "B"}}}
    changes = [binary, "--rc811", "--remote", url.geturl(), "changes", "--epoch", last["epoch"], "--after", str(last["ordinal"])]
    import select
    with subprocess.Popen(changes + ["--follow", "--limit", "2", "--output-format", "sse"],
                          stdout=subprocess.PIPE) as reader:
        try:
            assert select.select([reader.stdout], [], [], 10)[0]
            first_id = reader.stdout.readline()
            first_data = reader.stdout.readline()
            assert reader.stdout.readline() == b"\n"
            second = cli("update", edit)
            remaining, _ = reader.communicate(timeout=10)
            assert reader.returncode == 0
        finally:
            if reader.poll() is None:
                reader.terminate()
                reader.wait(timeout=10)
    events = subprocess.check_output(changes + ["--output-format=jsonl"], timeout=10).splitlines()
    assert len(events) == 2
    event = json.loads(events[0])
    assert first_id == f"id: {event['epoch']}:{event['ordinal']}\n".encode()
    assert first_data == b"data: " + events[0] + b"\n"
    assert remaining.splitlines()[1] == b"data: " + events[1]
    resume = changes[:5] + ["--follow", "--epoch", event["epoch"],
                        "--after", str(event["ordinal"]), "--limit", "1"]
    assert subprocess.check_output(resume, timeout=10) == remaining
    check_faults(edit, second)
    before = sql()
    assert cli("update", edit, code=4) == "revision-mismatch"
    assert call("update", edit, 412) == "revision-mismatch"
    delete = {"target": {"id": "a"}, "ifRevision": second["id"]["rev"]}
    assert cli("delete", dict(delete, dryRun=True))["dryRun"]
    assert sql() == before
    tomb = cli("delete", dict(delete, dryRun=False))["affected"][0]["rev"]
    # Core 750–754: retirement precedes guard comparison except for revival.
    check_refusals([
        (member, dict(args, ifRevision=guard), 410, "resource-retired")
        for guard in (second["id"]["rev"], tomb)
        for member, args in (("update", edit), ("delete", dict(delete, dryRun=True)),
                             ("delete", dict(delete, dryRun=False)))
    ])
    assert subprocess.check_output(md+["show","a@"+tomb],timeout=20) == request(
        "a?revision="+tomb,accept="text/markdown")
    third = call("update", dict(edit, type="Bin", upsert=True, ifRevision=tomb))
    assert third["createdAt"] == first["createdAt"]
    data = request("-/export", accept="application/jsonl")
    check_client(data)
    opener, item, *protected, closer = map(json.loads, data.splitlines())
    assert len(protected) == 6 and closer["count"] == 7
    before = sql()
    assert restore(data, "--dry-run=true")["unchanged"] == 7
    assert restore(data)["unchanged"] == 7 and sql() == before
    closer = dict(closer, count=1)
    assert opener.pop("history") is False and opener["changeEpoch"] and opener["changeOrdinal"]
    assert closer["count"] == 1
    def pack(*rows):
        return b"".join(json.dumps(row).encode()+b"\n" for row in rows)
    before = sql()
    for extra in ("&dryRun=true", "&dryRun=false"):
        for invalid in [pack(opener, item), pack(opener, item, dict(closer, count=4))]:
            assert upload(invalid, 400, extra)["code"] == "malformed-request"
        dup = upload(pack(opener, item, item, dict(closer, count=2)), 400, extra)
        assert dup["code"] == "invalid-parameter" and all(i in dup["detail"] for i in "12")
    assert before == sql()
    item["id"]["id"] = "b"
    item["createdAt"] = "1999-02-03T04:05:06Z"
    new = pack(opener, item, closer)
    assert upload(new, extra="&dryRun=true")["created"] == 1 and sql() == before
    restore(pack(opener, item), code=1)
    assert restore(new, "--dry-run=true")["created"] == 1 and sql() == before
    assert restore(new)["created"] == 1
    b = request("b")
    assert b["createdAt"].startswith("1999-02-03T04:05:06")
    assert b["provenance"]["committedAt"] != b["createdAt"]
    item["createdAt"] = "2001-01-01T00:00:00Z"
    item["body"]["rack"] = "C"
    replacement = pack(opener, item, closer)
    initial = sql()
    assert restore(replacement)["imported"] == 0
    assert restore(replacement, "--conflict", "skip")["skipped"] == 1
    assert restore(replacement, "--conflict", "replace", "--dry-run=true")["updated"] == 1
    assert sql() == initial
    assert restore(replacement, "--conflict", "replace", "--dry-run=false")["updated"] == 1
    assert request("b")["createdAt"] == b["createdAt"]
    after = sql()
    assert restore(replacement)["unchanged"] == 1 and sql() == after
    assert upload(replacement)["unchanged"] == 1 and sql() == after
    # Top-level source pins are not assigned or compared as embedded pins.
    import copy
    pkg = next(r for r in protected if r["id"]["id"] == "sys/packages/core")
    other = dict(pkg, id=dict(pkg["id"], rev="source-pin"))
    siblings = [r for r in protected if r is not pkg]
    def file(*rows):
        return pack(opener, *rows, dict(closer, count=len(rows)))
    assert upload(file(other, *siblings))["unchanged"] == 6
    assert request("sys/packages/core") == pkg
    for i in range(6):
        incomplete = protected[:i] + protected[i+1:]
        assert upload(file(*incomplete), 400)["code"] == "invalid-parameter"
    duplicate = upload(file(*protected, protected[0]), 400)
    assert duplicate["code"] == "invalid-parameter" and "7" in duplicate["detail"]
    different = dict(item, body={"rack": "D"})
    mixed = file(other, different, *siblings)
    report = restore(mixed, "--conflict", "skip")
    assert report["unchanged"] == 6 and report["skipped"] == 1
    expected = [{"id":{"id":"b"},"ordinal":2,"reason":"different"}]
    assert report["conflicts"] == expected
    assert restore(mixed)["conflicts"] == expected
    preview = restore(mixed, "--conflict", "replace", "--dry-run=true")
    assert preview["conflicts"] == expected and preview["updated"] == 1
    fresh = dict(item, id={"id": "fresh"})
    for path, value in [
        ("id.id", "sys/packages/unknown"), ("authority", "urn:substituted"),
        ("body.definition.rev", "other"), ("body.imports.model.rev", "other"),
        ("body.imports.model.id", "sys/packages/other"), ("body.members.extra", {"id":"x"}),
        ("metadata", {"unexpected":True}), ("provenance.creation.message", "substituted"),
        ("provenance.committedAt", "2000-01-01T00:00:00Z"), ("extra", "unrecognized")
    ]:
        bad = copy.deepcopy(pkg)
        keys = path.split(".")
        dest = bad
        for key in keys[:-1]:
            dest = dest[key]
        dest[keys[-1]] = value
        for policy in ("fail","skip","replace"):
            for dry in ("true","false"):
                content = file(fresh, bad, *siblings)
                status = 400 if path == "extra" else 403
                error = request("-/import?conflict="+policy+"&dryRun="+dry,
                                content, status, mime="application/jsonl")
                if status == 400:
                    assert error["code"] == "invalid-parameter"
                else:
                    assert error["code"] == "forbidden" and error["retry"] == "after-state-change"
    assert sql() == after
    return after, first, tomb, request("-/list")


def refuse_tampered_reopen():
    # Only after the last listener has exited, on this script's private
    # disposable cluster. No endpoint should be published on corruption.
    def execute(statement):
        subprocess.run(["psql", "-Xq", "-v", "ON_ERROR_STOP=1", "-c", statement], check=True)
    execute("create table original as table resources")
    for mutation in [
        "delete from resources where id='sys/packages/core'",
        """insert into resources(scope,id,rev,category,kind,type_id,properties,op,
           provenance,transaction,created_at)
           select scope,id,'duplicate',category,kind,type_id,properties,op,
           provenance,transaction,created_at from original where id='sys/packages/model'""",
        """update resources set properties=jsonb_set(properties,'{imports,model,rev}',
           to_jsonb('wrong'::text)) where id='sys/packages/core'""",
        "update resources set metadata='{}' where id='sys/packages/model'",
        "update resources set provenance='{}' where id='sys/packages/core'",
    ]:
        execute(mutation)
        before = sql()
        result = subprocess.run(start, capture_output=True, timeout=10)
        assert result.returncode and not result.stdout and b"mismatch" in result.stderr, result
        assert sql() == before
        execute("delete from resources; insert into resources select * from original")


with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
    socket = pathlib.Path(tmp)
    for name in list(os.environ):
        if name.startswith("PG"):
            del os.environ[name]
    os.environ.update(PGHOST=tmp, PGDATABASE="postgres", PGUSER="tester", BDP_PG_SOCKET=tmp)
    cluster = str(socket / "data")
    subprocess.run(["initdb", "-D", cluster, "-A", "trust", "--no-locale", "-E", "UTF8",
                    "-U", "tester"], check=True, stdout=subprocess.DEVNULL)
    subprocess.run(["pg_ctl", "-D", cluster, "-o", f"-c listen_addresses='' -k {tmp}",
                    "-l", str(socket / "server.log"), "-w", "start"], check=True)
    try:
        for opening in [True, False]:
            with subprocess.Popen(start + (["--initialize"] if opening else []),
                                  stdout=subprocess.PIPE, text=True) as server:
                try:
                    url = urllib.parse.urlsplit(server.stdout.readline().strip())
                    assert url.hostname == "127.0.0.1" and url.path == mount
                    port = url.port
                    if opening:
                        saved, first, tomb, heads = exercise()
                        last_event = installation()
                    else:
                        assert installation() == last_event
                        assert request("-/list") == heads and sql() == saved
                        assert request("a?revision=" + first["id"]["rev"]) == first
                        assert request("a?revision=" + tomb)["retired"]
                        assert call("list", {}) == cli("list", {}, True) == heads
                finally:
                    server.terminate()
                    server.wait(timeout=10)
            if opening:
                subprocess.run(["pg_ctl", "-D", str(socket / "data"), "-m", "fast", "-w", "restart",
                                "-l", str(socket / "server.log")], check=True)
        refuse_tampered_reopen()
    finally:
        subprocess.run(["pg_ctl", "-D", cluster, "-m", "fast", "-w", "stop"], check=True)
assert not socket.exists()
print(mount, "installed writes, transfer, restart, pins and cleanup passed")
