"""Exercise RC7 Common Packages through a real service and fresh client processes."""
import json
import os
import subprocess
import tempfile
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from http.client import HTTPConnection
from pathlib import Path
from urllib.parse import urlsplit
from uuid import uuid4

if not __debug__:
    raise SystemExit("run with assertions enabled")
binary = os.environ.get("BDP", "target/debug/bdp")


@contextmanager
def serve(scope):
    global port
    with subprocess.Popen([binary, "--scope", scope, "serve", "--rc7", "--bind", "127.0.0.1:0"],
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True) as proc:
        try:
            for line in proc.stdout:
                if " on " in line:
                    port = urlsplit(line.split(" on ")[1].split()[0]).port
                    yield
                    return
                print(line.strip())
            raise RuntimeError("service failed")
        finally:
            proc.terminate()


def request(path, data=None, markdown=False, expected=200):
    c = HTTPConnection("127.0.0.1", port, timeout=10)
    try:
        headers = {} if markdown else {"Accept": "application/json"}
        if data is not None:
            headers["Content-Type"] = "application/json"
        c.request("GET" if data is None else "POST", "/" + path,
                  None if data is None else json.dumps(data), headers)
        r = c.getresponse()
        body = r.read().decode()
        assert r.status == expected, (path, r.status, body[:800])
        if markdown:
            assert r.getheader("Content-Type").startswith("text/markdown")
            return body
        return json.loads(body)
    finally:
        c.close()


def call(name, expected=200, **args):
    reply = request("sys/packages/" + name + "/-/call",
                    {"arguments": args, "idempotencyKey": str(uuid4())}, expected=expected)
    if expected == 200:
        assert reply["outcome"]["kind"] == "success", reply
        return reply["outcome"]["value"]


def cli(*args):
    return subprocess.check_output([binary, "--scope", f"remote:http://127.0.0.1:{port}", *args], text=True)


def computed_guards(target, field):
    original = request(target["id"])
    present = dict(kind="compare", field=["body", field], op="eq", value=original["body"][field])
    absent = {"kind": "missing", "field": ["body", field]}
    edit = {"kind": "merge", "value": {"title": "guard passed"}}
    assert field in original["body"]
    kind = {"kind": "is-type", "type": {"type": original["type"]}, "match": "exact"}
    for condition, expected in [(absent, []), (present, [original])]:
        where = {"kind": "all", "of": [dict(kind="cond", condition=c) for c in (kind, condition)]}
        assert call("core/list", where=[kind, condition], limit=1) == expected
        assert call("stdlib/query", where=where, limit=1) == expected
        assert call("stdlib/count", where=where) == len(expected)
    for op, extra in [("update", {"body": edit}), ("delete", {"dryRun": True}),
                      ("delete", {"dryRun": False})]:
        for condition in ([absent], [present, {"kind": "missing", "field": ["body", "title"]}]):
            failure = request(f"sys/packages/core/{op}/-/call", {
                "idempotencyKey": str(uuid4()),
                "arguments": dict(target=target, precondition=condition, **extra)
            }, expected=412)
            assert failure["outcome"]["problem"]["code"] == "precondition-failed", failure
            assert request(target["id"]) == original
    assert call("core/delete", target=target, dryRun=True, precondition=[present])["dryRun"]
    assert request(target["id"]) == original
    updated = call("core/update", target=target, body=edit, precondition=[present])
    assert updated["body"]["title"] == "guard passed"
    assert updated["body"][field] == original["body"][field]


def stores(scope, pg):
    with serve(scope):
        for typ, body in [("memory/Memory", "body"), ("memory/Policy", "body")] + (
                [("issue/Issue", "description"), ("issue/Task", "description")] if pg else []):
            desc = request("sys/packages/" + typ)["body"]
            assert desc["titleProperty"] == "title" and desc["bodyProperty"] == body
        ops = [row["id"]["id"] for row in request("-/operations")]
        assert ("sys/packages/issue/ready" in ops) == pg
        assert ("sys/packages/memory/forget" in ops) == pg
        a, b = {"id": "a"}, {"id": "b"}
        content = "    indented\n\n**test**\n"
        cli("memory", "remember", "Hello", "--key", "a", "--body", content, "--output-format", "json")
        call("memory/remember", key=b, title="Second", body="")
        assert request("a")["body"]["body"] == content
        assert "# Hello" in request("a", markdown=True)
        assert "# Hello" in cli("show", "a")
        assert json.loads(cli("recall", "a", "--json"))["body"] == content
        cli("memory", "supersede", "a", "b")
        assert call("memory/successor", root=a)[0]["ref"] == b
        assert call("memory/successor", root=a, depth=0) == []
        call("memory/reference", source=a, referent=b)
        assert call("memory/references", root=a)[0]["id"]["id"] == "b"
        assert request("a")["body"]["current"] == b
        assert request("b")["body"]["supersedes"] == [a]
        call("memory/supersede", old=b, new=a, expected=400)
        assert "supersededBy" not in request("b")["body"]

        def create(key, kind, **body):
            call("core/create", requestedId={"kind": "exact", "value": key}, type=kind, body=body)
            return {"id": key}

        computed_guards(create("guard", "memory/memory", title="Guard", body="Original"), "current")
        x = create("x", "memory/policy", body="Policy")
        y = create("y", "memory/requirement", body="Requirement")
        call("memory/requires", dependent=x, dependency=y)
        assert request("y")["body"]["requiredBy"] == [x]
        call("memory/requires", dependent=x, dependency=x, expected=400)
        call("memory/requires", dependent=y, dependency=x)
        call("memory/subject-to", subject=b, constraint=x)
        assert {v["ref"]["id"] for v in call("memory/constraints", subject=b)} == {"x", "y"}
        call("core/update", target=x, body={"kind":"merge", "value":{"body":"Updated"}})
        assert "Updated" in request("x", markdown=True)
        call("core/delete", target=x, expected=400)
        assert request("x")["body"]["body"] == "Updated"
        if pg:
            t = create("t", "issue/task", title="Write", description="**Details**")
            u = create("u", "issue/bug", title="Fix")
            assert "# Write\n\n**Details**" in request("t", markdown=True)
            assert call("issue/ready-count") == 2
            assert len(json.loads(cli("ready", "--json"))) == 2
            cli("dep", "add", "t", "u")
            assert len(call("issue/blocking-annotations", issue=t)) == 1
            computed_guards(t, "blockedBy")
            original = request("t")
            call("issue/dep/add", source=t, target=u)
            assert request("t") == original
            assert request("t")["body"]["blockedBy"] == [u]
            before = request("u")
            call("issue/dep/add", source=u, target=t, expected=400)
            assert request("u") == before
            call("issue/close", issue=t, expected=400)
            call("issue/close", issue=u)
            assert request("t")["body"]["ready"]
            call("issue/reopen", issue=u)
            call("issue/dep/remove", source=t, target=u)
            call("issue/dep/add", source=t, target=u, type="parent-child")
            assert request("u")["body"]["children"] == [t]
            call("issue/dep/add", source=u, target=t, expected=400)
            assert request("u")["body"]["children"] == [t]
            cli("claim", "t", "--principal", "urn:demo:lee")
            assert request("t")["body"]["assignee"] == "urn:demo:lee"
            cli("heartbeat", "t", "--principal", "urn:demo:lee")
            assert request("t")["body"]["heartbeatAt"]
            assert call("issue/reclaim") == []
            cli("unclaim", "t", "--principal", "urn:demo:lee")
            assert "leaseExpiresAt" not in request("t")["body"]
            l = create("left", "issue/task", title="Left")
            r = create("right", "issue/task", title="Right")

            def race(pair):
                source, target = pair
                try:
                    call("issue/dep/add", source=source, target=target)
                    return True
                except AssertionError as err:
                    assert err.args[0][1] == 400 and "cycle" in err.args[0][2], err
                    return False

            with ThreadPoolExecutor(2) as pool:
                assert sum(pool.map(race, [(l, r), (r, l)])) == 1
    with serve(scope):
        assert request("a")["body"]["body"] == content
        assert request("b")["body"]["body"] == ""
        assert request("a")["body"]["current"] == b
        assert request("y")["body"]["requiredBy"] == [x]
        if pg:
            assert request("u")["body"]["children"] == [t]
    print("PASS", "PostgreSQL" if pg else "filesystem")


with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
    root = Path(tmp)
    stores(f"rust:fs:{root}/store", False)
    data = root / "pg"
    subprocess.run(["initdb", "-D", data, "-U", "postgres", "--auth-local=trust", "--auth-host=reject"],
                   check=True, stdout=subprocess.DEVNULL)
    ctl = ["pg_ctl", "-D", data, "-w"]
    subprocess.run([*ctl, "-l", root / "pg.log", "-o", f"-k {root} -h '' -p 54781", "start"], check=True)
    try:
        stores(f"rust:pg:host={root} port=54781 dbname=postgres user=postgres", True)
        if os.environ.get("COMMON_TEST_PG") == "1":
            subprocess.run(["cargo", "test", "--locked", "--offline", "-p", "bdp-postgres"],
                           env=dict(os.environ, BDP_PG=f"host={root} port=54781 dbname=postgres user=postgres"),
                           check=True)
    finally:
        subprocess.run([*ctl, "stop", "-m", "fast"], check=True)
