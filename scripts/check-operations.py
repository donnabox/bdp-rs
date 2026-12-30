"""Run the operation draft against disposable local stores and two GitHub doubles."""
import importlib.util
import json
import os
import subprocess
import tempfile
import threading
from contextlib import contextmanager
from http.client import HTTPConnection
from pathlib import Path
from urllib.parse import urlsplit
from uuid import uuid4

if not __debug__:
    raise SystemExit("run with assertions enabled")
HERE = Path(__file__).resolve().parent
# gastownhall/bdp 63ade995 specs/src/packages/operation/examples.lumen.md
EXAMPLES = json.loads((HERE / "operation-examples.json").read_text())
PREFIX = "sys/packages/operation/"


def load(name):
    spec = importlib.util.spec_from_file_location(name, HERE / (name + ".py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


@contextmanager
def launch(command, marker, **env):
    with subprocess.Popen(command, env=dict(PATH=os.environ["PATH"], **env),
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True) as process:
        try:
            for line in process.stdout:
                if marker in line:
                    yield urlsplit(line.split(marker)[1].split()[0]).port
                    return
                print(line.strip())
            raise RuntimeError("server exited before listening")
        finally:
            process.terminate()


def local(scope, enabled=True):
    return launch([binary, "serve", "--store", scope, "--rc6", "--bind", "127.0.0.1:0",
                   *(["--operations"] if enabled else [])], " on ")


def send(port, path, data=None):
    c = HTTPConnection("127.0.0.1", port, timeout=20)
    try:
        c.request("GET" if data is None else "POST", "/" + path,
                  None if data is None else json.dumps(data),
                  {"Accept": "application/json", "Content-Type": "application/json"})
        r = c.getresponse()
        return r.status, json.loads(r.read())
    finally:
        c.close()


def call(port, name, args, key=None, fault=False):
    path = PREFIX + name if name in EXAMPLES else name
    code, reply = send(port, path + "/-/call", dict(arguments=args, idempotencyKey=key or uuid4().hex))
    if fault:
        assert reply["outcome"]["kind"] == "fault", (code, reply)
        return reply["outcome"]["problem"]
    assert code == 200 and reply["outcome"]["kind"] == "success", (code, reply)
    return reply["outcome"]["value"]


def lit(value):
    return dict(kind="literal", value=value)


def ref(name, *path):
    return dict(kind="bindingRef", name=name, path=path)


def step(label, name, **values):
    return dict(label=label, call=dict(op={"id": "sys/packages/" + name},
                                      arguments={k: lit(v) for k, v in values.items()}))


def exercise(port, label):
    cli = [binary, "--remote", f"http://127.0.0.1:{port}", "operation"]
    usage = subprocess.check_output([*cli, "--help"], text=True, timeout=20)
    for name in EXAMPLES:
        assert "operation " + name in usage
    result = subprocess.check_output([*cli, "eval", "--expr", json.dumps(lit(3)), "--json"],
                                     text=True, timeout=20)
    assert json.loads(result) == 3
    before = send(port, "-/operations")[1]
    installed = [d for d in before if d["id"]["id"].startswith(PREFIX)]
    assert sorted(d["body"]["memberName"] for d in installed) == sorted(EXAMPLES)
    for d in installed:
        assert send(port, d["id"]["id"]) == (200, d)
    assert call(port, "eval", EXAMPLES["eval"]) is True
    assert json.dumps(call(port, "exec", EXAMPLES["exec"])) == '{"seen": [false, null]}'
    assert call(port, "cond", EXAMPLES["cond"]) is None
    missing_op = dict(kind="operation", op={"id": "sys/packages/absent/missing"})
    assert call(port, "cond", {"test": lit(False), "then": missing_op}) is None
    assert call(port, "map", {"items": lit([]), "apply": missing_op}) == []
    unsafe = dict(kind="call", op={"id": "sys/packages/core/list"}, arguments={})
    assert call(port, "eval", {"expr": unsafe}, fault=True)["code"] == "invalid-parameter"
    status, err = send(port, PREFIX + "lambda/-/call", dict(arguments={
        "signature": {}, "body": {"kind": "expression", "expr": ref("outside")}}))
    assert status == 400 and err["code"] == "invalid-parameter"
    for value in (True, 1):
        problem = call(port, "cond", dict(EXAMPLES["cond"], test=lit(value)), fault=True)
        assert problem["code"] == "invalid-parameter"
    assert json.dumps(call(port, "map", EXAMPLES["map"])) == json.dumps(EXAMPLES["map"]["items"]["value"])
    assert call(port, "map", dict(EXAMPLES["map"], items=lit([]))) == []
    key = uuid4().hex
    op = call(port, "lambda", EXAMPLES["lambda"], key)
    assert call(port, "lambda", EXAMPLES["lambda"], key) == op
    assert send(port, op["id"])[1]["body"]["signature"] == EXAMPLES["lambda"]["signature"]
    assert call(port, op["id"], {"x": 2}) is True
    status, err = send(port, op["id"] + "/-/call", dict(arguments={"x": False}))
    assert status == 400 and err["code"] == "invalid-parameter"
    assert call(port, "map", dict(items=lit([4, 2, 2]), item="x",
                                   apply=dict(kind="operation", op=op))) == [False, True, True]
    block = call(port, "lambda", dict(signature={}, body=dict(kind="block", **EXAMPLES["exec"])))
    assert call(port, block["id"], {}) == {"seen": [False, None]}
    assert send(port, "-/operations")[1] == before
    ids = call(port, "map", dict(items=dict(kind="call", op={"id": "sys/packages/core/list"}, arguments={}),
                                 apply=dict(kind="block", body=dict(steps=[], result=ref("item", "id", "id")))))
    assert op["id"] not in ids and block["id"] not in ids
    assert PREFIX + "exec" in ids
    ordinary = [i for i in ids if not i.startswith("sys/")]
    if label == "repository":
        assert len(ordinary) == 4
        name = next(i for i in ordinary if send(port, i)[1]["type"] == "github/issue")
        create = step("bad", "core/create", type="github/issue", body={"title": "no"})
        call(port, "exec", dict(body=dict(steps=[create])), fault=True)
    elif label == "markdown":
        name = "manual"
    elif label == "sync":
        name = "42"
    else:
        name = "demo"
        create = step("new", "core/create", type="note", body={"title": "first"},
                      requestedId={"kind": "exact", "value": name})
        call(port, "exec", dict(body=dict(steps=[create, create])), fault=True)
        assert send(port, name)[0] == 404
        call(port, "exec", dict(body=dict(steps=[create])))
    target = {"id": name}
    show = step("seen", "core/show", target=target)
    read = dict(body=dict(steps=[show], result=ref("seen")))
    first = call(port, "exec", read)
    assert first == send(port, name)[1]
    if label != "repository":
        update = step("edited", "core/update", target=target, body=dict(kind="merge", value={"title": "changed"}))
        missing = step("missing", "core/show", target={"id": "99999"})
        skip = step("skipped", "core/update", target=target, body=dict(kind="merge", value={"title": "wrong"}))
        args = dict(body=dict(steps=[update, missing, skip]))
        key2 = uuid4().hex
        error = call(port, "exec", args, key2, fault=True)
        assert error["code"] == "resource-not-found", error
        after = send(port, name)[1]
        assert after["body"]["title"] == "changed"
        assert call(port, "exec", args, key2, fault=True) == error
        assert send(port, name)[1] == after
        if label in ("postgres", "filesystem", "markdown"):
            guard = [dict(kind="compare", field=["body", "title"], op="eq", value="wrong")]
            deletion = step("guarded", "core/delete", target=target, precondition=guard)
            refused = call(port, "exec", dict(body=dict(steps=[deletion])), fault=True)
            assert refused["code"] == "precondition-failed", refused
            assert send(port, name)[1] == after
        if label == "postgres":
            pinned = step("old", "core/show", target=first["id"])
            assert call(port, "exec", dict(body=dict(steps=[pinned], result=ref("old")))) == first
    print("PASS", label, "five examples, discovery, transient lambdas, replay, nested Core and failures")
    return op, key


def stores(scope, label):
    with local(scope) as port:
        op, key = exercise(port, label)
    with local(scope) as port:
        assert send(port, op["id"])[0] == 404
        assert call(port, "lambda", EXAMPLES["lambda"], key) == op
        assert send(port, op["id"])[0] == 404
    print("PASS", label, "restart expiry and durable replay")


def github(root):
    repo = load("check-github-repository")
    sync = load("check-github-sync")
    with repo.ThreadingHTTPServer(("127.0.0.1", 0), repo.Repository) as api:
        api.suffix, api.fail_page = "", None
        threading.Thread(target=api.serve_forever, daemon=True).start()
        try:
            with launch([sync.binary, "repository_fixture", "--ignored", "--nocapture"],
                        "Read-only tracker at ", FIXTURE_PORT=str(api.server_port), BDP_OPERATIONS="1") as port:
                exercise(port, "repository")
        finally:
            api.shutdown()
    sync.repo = dict(id=77, full_name="org/original", permissions=dict(push=True, pull=True))
    sync.db = {42: sync.issue(42, "Draft")}
    sync.hidden, sync.writes, sync.edges = set(), [], set()
    with sync.local(sync.API) as (api, sync.origin):
        api.queries, api.page_size, api.fail_page = [], None, None
        with launch([sync.binary, "serve_fixture", "--ignored", "--nocapture"], "FIXTURE ",
                    FIXTURE_PORT=str(api.server_port), FIXTURE_JOURNAL=str(root), BDP_RC6="1",
                    BDP_OPERATIONS="1") as port:
            exercise(port, "sync")
            assert sync.writes == [("PATCH", 42)], sync.writes


if __name__ == "__main__":
    artifacts = subprocess.check_output(["cargo", "build", "--locked", "-p", "bdp-cli",
                                         "--bin", "bdp", "--message-format=json"], text=True)
    binary, = [a["executable"] for a in map(json.loads, artifacts.splitlines()) if a.get("executable")]
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        root = Path(tmp)
        fs = f"rust:fs:{root}/store"
        with local(fs, False) as port:
            assert not any(d["id"]["id"].startswith(PREFIX) for d in send(port, "-/operations")[1])
        stores(fs, "filesystem")
        issues = root / "issues"
        issues.mkdir()
        doc = issues / "manual.md"
        doc.write_text("---\ntitle: original\n---\n# Original body\n")
        stores(f"rust:issues:{issues}", "markdown")
        assert "changed" in doc.read_text() and "# Original body" in doc.read_text()
        github(root)
        data = root / "pg"
        subprocess.run(["initdb", "-D", data, "-U", "postgres", "--auth-local=trust", "--auth-host=reject"],
                       check=True, stdout=subprocess.DEVNULL)
        ctl = ["pg_ctl", "-D", data, "-w"]
        subprocess.run([*ctl, "-l", root / "pg.log", "-o", f"-k {root} -h '' -p 54781", "start"], check=True)
        try:
            stores(f"rust:pg:host={root} port=54781 dbname=postgres user=postgres", "postgres")
        finally:
            subprocess.run([*ctl, "stop", "-m", "fast"], check=True)
