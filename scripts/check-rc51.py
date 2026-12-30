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
from urllib.parse import urlencode
import uuid

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("binary", type=Path)
parser.add_argument("--schema", type=Path, help="Validate against the split.schema.json or RC6 set1.schema.json")
profile = parser.add_mutually_exclusive_group()
profile.add_argument("--discovery-experiment", action="store_true", help="Run only provisional discovery Call checks outside RC6 grading")
profile.add_argument("--rc6", action="store_true", help="Exercise the Set 1 four-read draft")
parser.add_argument("--no-pg", action="store_true")
options = parser.parse_args()
binary = options.binary.resolve()
if options.schema:
    from jsonschema import Draft202012Validator
    definitions = json.loads(options.schema.read_text())["$defs"]


def validate(name, value):
    if options.schema:
        if options.rc6 and "." not in name:
            if name.startswith("Success_"):
                name = "core." + name.removeprefix("Success_") + ".success"
            else:
                name = ("model." if name in ("Operation","BeadType") else "core.") + name
        Draft202012Validator({"$defs": definitions, "$ref": "#/$defs/" + name}).validate(value)

pgbin = Path(os.environ.get("PGBIN", "/opt/homebrew/opt/postgresql@17/bin"))


def exercise(tmp, store, fixture=None):
    env = dict(PATH=os.environ['PATH'], HOME=str(tmp), BDP_HOME=str(tmp))
    if fixture:
        env["BDP_RC6_FIXTURE"] = fixture
    if options.discovery_experiment:
        env["BDP_EXPERIMENTAL_DISCOVERY"] = "1"
    cmd = [binary, "serve", "--store", store, "--rc6" if options.rc6 or options.discovery_experiment else "--rc51", "--bind", "127.0.0.1:0"]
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
                if options.rc6 and status == 200:
                    validate(name.replace("/", ".") + ".success", result["outcome"]["value"])
                elif name.startswith("core/") and status == 200:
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
            types = request("/-/types")
            assert types == request("/-/types", media="application/jsonl")
            if options.rc6 and options.schema:
                for kind, rows in (("Operation", ops), ("BeadType", types)):
                    for row in rows:
                        validate("Resource", row)
                        validate(kind, row["body"])
                        assert request("/" + row["id"]["id"]) == row
            def population(kind, ordinary):
                # Follow even a short page until the terminal empty page.
                params = {"limit": 7}
                rows = []
                while True:
                    page = request("/-/list?" + urlencode(params))
                    if not page:
                        break
                    cursor = page[-1]["id"]["id"]
                    assert cursor > params.get("after", "")
                    params["after"] = cursor
                    rows.extend(page)
                intrinsic = sorted(types + ops + [request("/sys/capabilities")], key=lambda r:r["id"]["id"])
                assert rows == sorted(intrinsic + ordinary, key=lambda r:r["id"]["id"])
                for condition, expected in [
                    (None, rows),
                    (dict(kind="compare",field=["storageClass"],op="eq",value="intrinsic"), intrinsic),
                    ({"kind":"is-type","type":{"type":kind},"match":"exact"}, ordinary),
                ]:
                    pred = {"kind":"cond","condition":condition} if condition else {"kind":"all","of":[]}
                    assert core("list", {"where":[condition]} if condition else {}) == expected
                    assert call("stdlib/query", {"where":pred}) == expected
                    assert call("stdlib/count", {"where":pred} if condition else {}) == len(expected)
                print(store.split(":")[1], len(rows), "visible resources, 9/9 population checks")

            if options.rc6 and not fixture:
                if store.startswith("rust:issues:"):
                    population("issue/issue", [])
                    item = core("create", dict(type="issue/issue",body={"title":"only ordinary item"}))
                    population("issue/issue", [item])
                    return
                if not store.startswith("rust:git:"):
                    population("note", [])
            if fixture:
                assert (len(types),len(ops)) == ((0,0) if fixture=="empty" else (11,9))
                if options.discovery_experiment:
                    for name, rows in (("types",types), ("operations",ops)):
                        path = "sys/packages/core/" + name
                        target = "/" + path + "/-/call"
                        reply = request(target, {"arguments":{}})
                        assert reply["callId"] and reply["outcome"]["value"] == rows
                        request(target, {"arguments":{"limit":1}}, 400)
                        request(target, {"arguments":{}, "idempotencyKey":"explicit"}, 501)
                        output = subprocess.check_output([binary,"--remote",url,"call",path,"--output-format","json"],cwd=tmp,env=env)
                        result = json.loads(output)
                        if isinstance(result,dict):
                            result = result.get("outcome",result)["value"]
                        assert result == rows
                    print(fixture, "passed experimental inventory Calls outside RC6")
                    return
                if fixture=="empty":
                    assert types == ops == []
                if fixture=="issues":
                    for title,extra in [("present",{"closedAt":None}),("missing",{})]:
                        core("create",dict(type="issue/task",body=dict(title=title,**extra)))
                    parent = {"kind":"is-type","type":{"type":"issue/issue"},"match":"is-a"}
                    absent = {"kind":"missing","field":["body","closedAt"]}
                    assert len(core("list",{"where":[parent]})) == 2
                    assert core("list",{"where":[dict(parent,match="exact")]}) == []
                    assert [r["body"]["title"] for r in core("list",{"where":[parent,absent]})] == ["missing"]
                else:
                    core("create",dict(type="note"),404)
                print(fixture, "passed inventory GET JSON and JSONL", len(types), "types,", len(ops), "operations")
                return
            if options.rc6:
                model = dict(scope="uri", id="https://pkg.gastownhall.dev/model",
                             rev="3cba332cfb16603cc965bd49fcd5eb4846c8948c")
                for kind, rows in (("Operation", ops), ("BeadType", types)):
                    for row in rows:
                        assert row["type"] == kind and row["authority"] == model, row["id"]
                report = subprocess.check_output([binary, "--remote", url, "reflect"], cwd=tmp, env=env, text=True)
                for row in ops + types:
                    assert row["id"]["id"] in report, row["id"]
            if store.startswith("rust:git:"):
                paths = {m["id"]["id"].removeprefix("sys/packages/") for m in ops}
                assert paths == {"core/show","core/list","stdlib/query","stdlib/search","stdlib/graph","stdlib/count"}
                for m in types + ops:
                    assert request("/"+m["id"]["id"]) == m
                file = request("/files/example.md")
                population("git/File", [file])
                for op in ("create","update","delete"):
                    core(op, {}, 404)
                assert request("/files/example.md") == file
                print("git passed installed reads and write refusals")
                return
            if options.rc6:
                assert {m["id"]["id"].removeprefix("sys/packages/") for m in ops} == {
                    "core/show","core/list","core/create","core/update","core/delete",
                    "stdlib/query","stdlib/search","stdlib/graph","stdlib/count"}
                assert len(types) == 9
                for m in ops + types:
                    assert m["body"]["packageAuthority"]["rev"] == "3cba332cfb16603cc965bd49fcd5eb4846c8948c"
                    assert m == request("/" + m["id"]["id"])
                call("stdlib/reflect", {}, 404)
            else:
                for kind, rows in [("operation", ops), ("type", types)]:
                    assert rows == sorted(call("stdlib/reflect", {"memberType": kind}), key=lambda m: m["id"]["id"])
                assert sorted(ops + types, key=lambda m: m["id"]["id"]) == sorted(call("stdlib/reflect", {}), key=lambda m: m["id"]["id"])
            assert {"Alias","rel","RelationshipType","Capabilities"} <= {m["body"]["memberName"] for m in types}
            for m in types:
                assert m == request("/" + m["id"]["id"])
            members = {m["body"]["memberName"]: m for m in ops if m["id"]["id"].startswith("sys/packages/core/")}
            for name in ("show", "list", "create", "update", "delete"):
                validate("Operation", members[name]["body"])
                validate("Resource", members[name])
                assert members[name] == request("/sys/packages/core/" + name)
            assert members["list"]["body"]["limitsFor"] == "0.2.3"
            core("show", {"target":{"id":"x"}}, 405)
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
            if options.rc6:
                population("note", [created])
                assert call("stdlib/query", {"where":{"kind":"cond","condition":cond[0]}}) == [created]
                hits = call("stdlib/search", {"text":"FIRST"})
                assert created["id"] in [hit["resource"] for hit in hits]
                notes = {"kind":"cond","condition":{"kind":"is-type","type":{"type":"note"},"match":"exact"}}
                hits = call("stdlib/search", {"text":"FIRST", "where":notes})
                assert [hit["resource"] for hit in hits] == [created["id"]]
                assert call("stdlib/graph", {"roots":[target]}) == {
                    "nodes":[{"resource":created["id"],"depth":0}], "edges":[]}
                for command in (["count"], ["search","first"], ["list"], ["show",target["id"]]):
                    output = subprocess.check_output([binary,"--remote",url,*command,"--json"],cwd=tmp,env=env)
                    assert json.loads(output)
                if "rev" not in created["id"]:
                    assert core("delete", dict(target=target, ifRevision="wrong"), 501)["code"]=="capability-not-supported"
                    assert request(path) == created
            change = dict(target=target, precondition=cond, body=dict(kind="merge", value={"title": "second"}),
                          metadata=dict(kind="merge", value={"y": 2}))
            updated = core("update", change)
            assert updated["metadata"] == {"x": 1, "y": 2} and updated["body"]["title"] == "second"
            assert core("list", {}) == (request("/-/list") if options.rc6 else [updated])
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
                output = subprocess.check_output([binary, "--remote", url, surface, "core", "show", "--target",
                                                  json.dumps(target), "--json"], cwd=tmp, env=env)
                assert json.loads(output) == updated
            assert not core("delete", dict(target=target, dryRun=False))["dryRun"]
            request(path, status=410 if "rev" in created["id"] else 404)
            assert core("list", {}) == (request("/-/list") if options.rc6 else [])
            core("update", dict(target=target, upsert=True, type="fresh", precondition=cond),
                 410 if "rev" in created["id"] else 404)
            revived = core("update", dict(target=target, type="fresh", upsert=True,
                                          body=dict(kind="merge", value={"new": True})))
            assert revived["body"] == {"new": True} and revived["type"] == "fresh"
            assert request(path) == revived
            if options.rc6:
                def check_membership(ref, expected):
                    c = {"kind":"is-type", "match":"is-a", "type":ref}
                    args = {"where":{"kind":"cond","condition":c}}
                    assert core("list", {"where":[c]}) == expected
                    assert call("stdlib/query", args) == expected
                    assert call("stdlib/count", args) == len(expected)
                    return [c]

                base_row = core("create", dict(type="shape", body={"title":"base"}))
                guard = check_membership({"type":"shape"}, [base_row])
                for method, extra in [
                    ("update", {"body":{"kind":"merge","value":{"marker":True}}}),
                    ("delete", {"dryRun":True}),
                    ("delete", {"dryRun":False}),
                ]:
                    before = core("create", dict(type="shape/extra", body={"title":"decoy"}))
                    ref = {"id":before["id"]["id"]}
                    check_membership({"type":"shape"}, [base_row])
                    failed = core(method, dict(target=ref, precondition=guard, **extra), 412)
                    assert failed["outcome"]["problem"]["code"] == "precondition-failed"
                    assert request("/" + ref["id"]) == before
                assert core("delete", dict(target={"id":base_row["id"]["id"]},
                                           precondition=guard, dryRun=True))["dryRun"]
                parent = request("/sys/packages/model/Operation")["body"]["supertypes"][0]
                assert parent["type"] == "model/PackageMember"
                check_membership(parent, sorted(ops + types, key=lambda m:m["id"]["id"]))
                check_membership(dict(parent, authority=dict(parent["authority"],rev="wrong")), [])
                for key, value in [
                    ("far", {"scope":"https://remote.invalid/store", "id":"far"}),
                    ("pinned", {"scope":"https://remote.invalid/store", "id":"pinned", "rev":"r3"}),
                    ("data", {"id":"data","caption":"plain"}),
                    ("ordinary", {"id":"ordinary"}),
                ]:
                    payload = {"link":value}
                    args = dict(type="note", requestedId=dict(kind="exact", value=key), body=payload)
                    row = core("create", args, key="ref-"+key)
                    assert row["body"] == payload and request("/" + key) == row
                    assert core("create", args, key="ref-"+key) == row
                print(store.split(":")[1], "passed same-ID foreign and ordinary JSON round trips")
                if store.startswith("rust:pg:"):
                    owners = [dict(scope=f"https://{side}.example/", id="types") for side in ("one","two")]
                    leaves = [core("create", dict(type="example/Leaf", authority=owner, body={})) for owner in owners]
                    for owner, leaf in zip(owners, leaves):
                        cond = check_membership(dict(type="example/Leaf", authority=owner), [leaf])
                        ref = {"id":leaves[0]["id"]["id"]}
                        status = 200 if leaf == leaves[0] else 412
                        core("delete", dict(target=ref, precondition=cond, dryRun=True), status)
                        assert request("/" + ref["id"]) == leaves[0]
                print(store.split(":")[1], "passed atomic type guards and reflected ancestry")
            if options.rc6 and store.startswith("rust:inmem:"):
                create = "/sys/packages/core/create/-/call"
                request(create, dict(arguments=args, idempotencyKey=None), 400)
                unkeyed = dict(arguments=dict(type="note", body={"title":"peer"}))
                other = request(create, unkeyed)["outcome"]["value"]
                another = request(create, unkeyed)["outcome"]["value"]
                assert other["id"]["id"] != another["id"]["id"]
                peer = {"id":other["id"]["id"]}
                link = core("create", dict(type="rel", body={"source":target, "target":peer}))
                for start, end, direction in ((target,peer,"out"), (peer,target,"in")):
                    graph = call("stdlib/graph", {"roots":[start], "direction":direction})
                    assert [n["resource"]["id"] for n in graph["nodes"]] == [start["id"],end["id"]]
                    assert [n["depth"] for n in graph["nodes"]] == [0,1]
                    assert [e["edge"] for e in graph["edges"]] == [link["id"]]
            print(store.split(":")[1], "passed discovery, paging, projections, edits, guards, replay and preview")
        finally:
            service.terminate()
            service.wait(timeout=10)
            print(service.stderr.read(), file=sys.stderr)


with tempfile.TemporaryDirectory(dir="/tmp") as directory:
    root = Path(directory)
    if options.discovery_experiment:
        for fixture in ("empty", "issues"):
            exercise(root, "rust:inmem:demo", fixture)
        sys.exit(0)
    exercise(root, "rust:inmem:demo")
    exercise(root, f"rust:fs:{root}/store")
    if options.rc6:
        exercise(root, f"rust:issues:{root}/issues")
        for fixture in ("empty","issues"):
            exercise(root, "rust:inmem:demo", fixture)
        repo = root / "git"
        repo.mkdir()
        (repo/"example.md").write_text("test file")
        for args in (["init","-q"],["add","example.md"],["commit","-qm","Fixture"]):
            subprocess.run(["git","-c","user.name=Fixture","-c","user.email=fixture@example.org",
                            "-c","core.hooksPath=/dev/null","-c","commit.gpgSign=false",*args], cwd=repo, check=True)
        exercise(root, "rust:git:"+str(repo))
    if options.no_pg:
        sys.exit(0)
    data = root / "pg"
    subprocess.run([shutil.which("initdb") or pgbin / "initdb", "-D", data, "-U", "postgres",
                    "--auth-local=trust", "--auth-host=reject"], check=True, stdout=subprocess.DEVNULL)
    ctl = [shutil.which("pg_ctl") or pgbin / "pg_ctl", "-D", data, "-w"]
    subprocess.run([*ctl, "-l", root / "pg.log", "-o", f"-k {root} -h '' -p 54781", "start"], check=True)
    try:
        exercise(root, f"rust:pg:host={root} port=54781 dbname=postgres user=postgres")
    finally:
        subprocess.run([*ctl, "stop", "-m", "fast"], check=True)
