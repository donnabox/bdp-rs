"""Exercise both installed writers. Starts only isolated, private stores."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import urllib.error
import urllib.request
import uuid

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("binary", type=Path)
parser.add_argument("--schema", type=Path, help="Validate against the pinned downstream split.schema.json")
options = parser.parse_args()
binary = options.binary.resolve()
if options.schema:
    from jsonschema import Draft202012Validator
    definitions = json.loads(options.schema.read_text())["$defs"]


def validate(name, value):
    if options.schema:
        Draft202012Validator({"$defs": definitions, "$ref": "#/$defs/" + name}).validate(value)

pgbin = Path(os.environ.get("PGBIN", "/opt/homebrew/opt/postgresql@17/bin"))


def exercise(tmp, store):
    env = dict(PATH=os.environ['PATH'], HOME=str(tmp), BDP_HOME=str(tmp))
    cmd = [binary, "--scope", store, "serve", "--rc51", "--bind", "127.0.0.1:0"]
    with subprocess.Popen(cmd, env=env, cwd=tmp, stderr=subprocess.PIPE, text=True) as service:
        try:
            first = service.stderr.readline()
            assert " on http://" in first, first
            url = first.split(" on ")[1].split()[0]

            def request(path, body=None, status=200, media="application/json"):
                req = urllib.request.Request(url + path, None if body is None else json.dumps(body).encode(),
                                             {"Content-Type": "application/json", "Accept": media})
                try:
                    response = urllib.request.urlopen(req, timeout=15)
                except urllib.error.HTTPError as error:
                    response = error
                with response:
                    data = response.read()
                    assert response.status == status, (path, response.status, data[:500])
                    if media.endswith("jsonl"):
                        return [json.loads(row) for row in data.splitlines()]
                    return json.loads(data)

            def call(name, args, status=200, key=None):
                result = request("/sys/packages/" + name + "/-/call",
                                 dict(arguments=args, idempotencyKey=key or str(uuid.uuid4())), status)
                if name.startswith("core/") and status == 200:
                    validate("Success_" + name.split("/")[1], result["outcome"]["value"])
                return result["outcome"]["value"] if status == 200 else result

            def core(name, *args, **kwargs):
                return call("core/" + name, *args, **kwargs)

            caps = request("/sys/capabilities")["body"]
            assert "basis" in caps and "core" not in caps
            for endpoint in ("/-/changes", "/-/export", "/sys/capabilities/-/revisions", "/-/import?dryRun=true"):
                assert request(endpoint, {} if "import" in endpoint else None, 501)["code"] == "capability-not-supported"
            assert "bodyFormSpill" not in caps["scope"]
            validate("Capabilities", caps)
            validate("ServiceDescriptor", request("/"))
            ops = request("/-/operations")
            assert ops == request("/-/operations", media="application/jsonl")
            assert ops == sorted(call("stdlib/reflect", {}), key=lambda m: m["id"]["id"])
            members = {m["body"]["memberName"]: m for m in ops}
            for name in ("show", "list", "create", "update", "delete"):
                validate("Operation", members[name]["body"])
                validate("Resource", members[name])
                assert members[name] == request("/sys/packages/core/" + name)
            assert members["list"]["body"]["limitsFor"] == "0.2.3"
            core("show", {}, 405)
            core("list", {"scope": None}, 400)
            for bad in ({"limit": 51}, {"limit": -1}, {"select": {}}, {"where": [{"kind":"has","field":["body","x"]}]}):
                assert core("list", bad, 400)["code"] == "invalid-parameter"
            args = dict(type="note", body={"title": "first"}, metadata={"x": 1})
            created = core("create", args, key="one")
            assert created == core("create", args, key="one")
            target = {"id": created["id"]["id"]}
            path = "/" + target["id"]
            assert request(path) == created
            projected = request(path + "?select=%7B%22include%22%3A%5B%5D%7D")
            validate("Success_show", projected)
            assert projected == {"id": created["id"], "type": "note"}
            core("update", dict(target=target, type=None), 400)
            assert request(path) == created
            page = request("/-/list")
            ids = [r["id"]["id"] for r in page]
            assert ids == sorted(set(ids)) and "sys/capabilities" in ids and target["id"] in ids
            assert request("/-/list?after=sys%2Fcapabilities&limit=1") == [next(r for r in page if r["id"]["id"] > "sys/capabilities")]
            request("/-/list?limit=0", status=400)
            request("/-/list?limit=1&limit=2", status=400)
            cond = [dict(kind="compare", field=["body", "title"], op="eq", value="first")]
            change = dict(target=target, precondition=cond, body=dict(kind="merge", value={"title": "second"}),
                          metadata=dict(kind="merge", value={"y": 2}))
            updated = core("update", change)
            assert updated["metadata"] == {"x": 1, "y": 2} and updated["body"]["title"] == "second"
            assert core("list", {}) == [updated]
            assert core("list", {"where": cond}) == []
            assert core("update", change, 412)["outcome"]["problem"]["code"] == "precondition-failed"
            broken = dict(target=target, body=dict(kind="replace", value={}),
                          metadata=dict(kind="jsonpatch", operations=[dict(op="remove", path="/missing")]))
            core("update", broken, 400)
            assert request(path) == updated
            core("delete", dict(target=target, precondition=cond, dryRun=True), 412)
            core("delete", dict(target=target, dryRun=None), 400)
            preview = core("delete", dict(target=target, dryRun=True, cascade=False))
            assert preview["dryRun"] and request(path) == updated
            if "rev" in created["id"]:
                assert request(path + "?revision=" + created["id"]["rev"]) == created
                core("delete", dict(target=target, ifRevision=created["id"]["rev"]), 412)
            else:
                request(path + "?revision=unknown", status=400)
            for surface in ("asdesired", "reflected"):
                output = subprocess.check_output([binary, "--scope", url, surface, "core", "show", "--target",
                                                  json.dumps(target), "--json"], cwd=tmp, env=env)
                assert json.loads(output) == updated
            assert not core("delete", dict(target=target, dryRun=False))["dryRun"]
            request(path, status=410 if "rev" in created["id"] else 404)
            assert core("list", {}) == []
            core("update", dict(target=target, upsert=True, type="fresh", precondition=cond),
                 410 if "rev" in created["id"] else 404)
            revived = core("update", dict(target=target, type="fresh", upsert=True,
                                          body=dict(kind="merge", value={"new": True})))
            assert revived["body"] == {"new": True} and revived["type"] == "fresh"
            assert request(path) == revived
            print(store.split(":")[1], "passed discovery, paging, projections, edits, guards, replay and preview")
        finally:
            service.terminate()
            service.wait(timeout=10)
            print(service.stderr.read(), file=sys.stderr)


with tempfile.TemporaryDirectory(dir="/tmp") as directory:
    root = Path(directory)
    exercise(root, f"rust:fs:{root}/store")
    data = root / "pg"
    subprocess.run([shutil.which("initdb") or pgbin / "initdb", "-D", data, "-U", "postgres",
                    "--auth-local=trust", "--auth-host=reject"], check=True, stdout=subprocess.DEVNULL)
    ctl = [shutil.which("pg_ctl") or pgbin / "pg_ctl", "-D", data, "-w"]
    subprocess.run([*ctl, "-l", root / "pg.log", "-o", f"-k {root} -h '' -p 54781", "start"], check=True)
    try:
        exercise(root, f"rust:pg:host={root} port=54781 dbname=postgres user=postgres")
    finally:
        subprocess.run([*ctl, "stop", "-m", "fast"], check=True)
