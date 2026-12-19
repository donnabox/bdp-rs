"""Run the isolated RC7 storage example against an empty, socket-only PostgreSQL."""
from concurrent.futures import ThreadPoolExecutor
from copy import deepcopy
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

if not __debug__:
    sys.exit("checks require assertions")

sys.dont_write_bytecode = True
ROOT = Path(__file__).resolve().parents[1]
EXAMPLE = ROOT / "crates/bdp-postgres/examples/rc7"
BINARY = ROOT / "target/debug/examples/rc7"
ENV = dict(PATH=os.environ["PATH"], LC_ALL="C")


def client(binary, socket):
    def call(op, error=None, **args):
        cmd = dict(scope="sample", viewer="reader", op=op) | args
        result = subprocess.run([binary, socket], input=json.dumps(cmd), text=True,
                                capture_output=True, env=ENV, timeout=10)
        if error:
            assert result.returncode == 1 and error in result.stderr, (cmd, result)
            return
        assert result.returncode == 0, (cmd, result)
        return json.loads(result.stdout) if result.stdout else None

    return call


def check(socket, restart):
    call = client(BINARY, socket)
    call("init")
    from rc7_issue import check_issue
    check_issue(call, restart)
    snapshot = json.loads((EXAMPLE / "catalog.json").read_text())
    assert call(**snapshot) == {"generation": 1}
    one = snapshot["bindings"][2]["member"]
    other = dict(one, authority="https://example.org/two")
    for arg in ["Foo", "review/Foo", "team/review/Foo", "/sys/types/3", one]:
        assert call("resolve", type=arg) == dict(type=one, generation=1)
    for arg in ["oo", "foo", "run", "/sys/actions/5", "/unknown/Foo", other]:
        call("resolve", "unknown type", type=arg)
    call("resolve", "invalid qualified type", type=dict(one, rev="old"))

    for defect, error in [
            ("parent", "unknown parent"), ("cycle", "parent cycle"),
            ("imports", "unlocked parent"), ("missing", "missing import"),
            ("title", "duplicate title"), ("body", "duplicate body"),
            ("computed", "stored string"), ("number", "stored string"),
            ("virtual", "stored string"), ("collision", "field collision"),
            ("root", "authority conflict"), ("includes", "authority conflict"),
            ("requirements", "authority conflict"), ("uri", "invalid package")]:
        bad = deepcopy(snapshot)
        base, package, _ = bad["definitions"]
        entry, leaf = package["types"]
        field = entry["fields"][0]
        if defect == "parent":
            leaf["parent"]["type"] = "missing"
        elif defect == "cycle":
            entry["parent"] = one
        elif defect == "imports":
            package["imports"] = []
        elif defect == "missing":
            package["imports"].append("urn:demo:unknown")
        elif defect in ("title", "body"):
            leaf["fields"] = [{"name": "second", "type": "string", "stored": True,
                               "extern.bdp." + defect: True}]
        elif defect == "computed":
            field["computed"] = True
        elif defect == "virtual":
            field["stored"] = False
        elif defect == "number":
            field["type"] = "number"
        elif defect == "collision":
            field["name"] = "summary"
        elif defect == "uri":
            base["authority"] = "relative"
        else:
            base[defect] = {"root": "changed", "includes": {"more": "x"},
                            "requirements": ["different"]}[defect]
        call(error=error, **bad)
    assert call("resolve", type="Foo")["generation"] == 1
    print("PASS resolution, immutable closures and inherited designation checks")

    body = dict(summary="Greeting", text="Complete text", extra=[None, False])
    create = dict(op="create", generation=1, key="first", id="a", type="Foo", body=body)
    a = call(**create)
    assert a["title"] == "Greeting" and a["bodyText"] == body["text"] and a["body"] == body
    call(error="invalid designated value", **dict(create, id="bad", key="bad", body={"text": 5}))
    b = call(**dict(create, id="b", key="second", type="Card/extra"))
    assert "title" not in b and "bodyText" not in b
    for selector, error in [("summary", "distinct"), ("nested.text", "unknown selector")]:
        bad = deepcopy(snapshot)
        bad["definitions"][1]["types"][1]["bodyProperty"] = selector
        call(error=error, **bad)
    for i, (original, front, text) in enumerate([
            ({}, {}, ""),
            ({"summary": None, "text": None}, {"summary": None, "text": None}, ""),
            ({"summary": "", "text": ""}, {"summary": ""}, ""),
            ({"summary": "Title", "text": ""}, {}, "# Title"),
            ({"summary": None, "text": "---\n*literal*"}, {"summary": None}, "---\n*literal*"),
            ({"summary": "A\r\n\n*B*", "text": "# Hi\n---\n", "extra": [None]},
             {"extra": [None]}, "# A \\*B\\*\n\n# Hi\n---\n")]):
        args = dict(scope="presentation", id=str(i))
        if i == 0:
            call(**dict(snapshot, scope="presentation"))
        doc = call(**dict(create, **args, key=str(i), body=original))
        if original.get("text") is None:
            assert "bodyText" not in doc
        else:
            assert doc["bodyText"] == original["text"]
        if not original.get("summary"):
            assert "title" not in doc
        rendered = call("markdown", **args)
        start, raw, end, content = rendered.split("\n", 3)
        assert start == end == "---" and json.loads(raw) == front and content == text
        assert call("show", **args)["body"] == doc["body"] == original

    strict = deepcopy(snapshot)
    strict["scope"] = "strict"
    package = strict["definitions"][1]
    package["authority"] = "urn:demo:strict"
    leaf = package["types"][1]
    leaf["parent"]["authority"] = package["authority"]
    leaf["titleProperty"] = "caption"
    leaf["fields"] = [{"name": "caption", "type": "string", "stored": True}]
    for binding in strict["bindings"][2:]:
        binding["member"]["authority"] = package["authority"]
    call(**strict)
    strict_create = dict(create, scope="strict")
    for invalid in [{}, {"caption": None}, {"caption": 3}]:
        call(error="invalid designated value", **dict(strict_create, body=invalid))
    call(**dict(strict_create, body={"summary": "old", "caption": "new"}))
    assert call("markdown", scope="strict", id="a") == '---\n{"summary":"old"}\n---\n# new'
    print("PASS direct distinct selectors, overrides, optional, nullable and empty strings, Markdown and JSON")

    changed = deepcopy(snapshot)
    changed["bindings"][3].update(member=other, viewers=["reader"])
    assert call(**changed)["generation"] == 2
    assert call(**dict(snapshot, scope="second")) == {"generation": 1}
    assert call("count", scope="second") == 0
    assert call("resolve", scope="second", type="Foo")["type"] == one
    call("resolve", "ambiguous type", type="Foo")
    assert call("resolve", type="Foo", viewer="guest")["type"] == one
    call("resolve", "unknown type", type=other, viewer="guest")
    assert call("resolve", type="/sys/types/4")["type"] == other
    call(error="stale catalog", **dict(create, key="stale", id="c"))
    restart()
    assert call(**create) == a
    call(error="key conflict", **dict(create, body={}))
    c = call(**dict(create, generation=2, key="third", id="c", type=other))
    assert c["type"] == other and "title" not in c
    print("PASS visible binding ambiguity, stale generation refusal and restart replay")

    parent = {"type": "Card"}
    for pred, expected in [(parent, [a]), (dict(parent, match="exact"), []),
                           (dict(parent, negate=True), [b, c]), ({"type": one}, [a]),
                           ({"type": other}, [c])]:
        for op in ["list", "query", "count"]:
            assert call(op, filter=pred) == (len(expected) if op == "count" else expected)
    for item in [b, c]:
        for op in ["update", "previewDelete", "delete"]:
            args = dict(id=item["id"], generation=2, key=op, guard=parent)
            call(op, "412 precondition-failed", **args)
            call(op, "revision conflict", **args, ifRev=99)
            assert call("show", id=item["id"]) == item
            call("show", "unknown id", id=item["id"], rev=2)
    write = dict(id="a", generation=2, guard=parent, ifRev=1)
    call("update", "unsupported predicate", **dict(write, guard=dict(parent, extra=True)), key="bad")
    call("delete", "unsupported argument", **write, key="bad", dryRun=True)
    call("update", "invalid authority", **write, key="bad", type=None)

    def race(key):
        try:
            return call("update", **write, key=key, body={"summary": key})
        except AssertionError as exc:
            if "revision conflict" in str(exc):
                return None
            raise

    with ThreadPoolExecutor(max_workers=2) as pool:
        results = list(pool.map(race, ["left", "right"]))
    assert results.count(None) == 1
    winner = next(doc for doc in results if doc)
    assert winner["rev"] == 2 and winner["type"] == one and "bodyText" not in winner
    write.update(ifRev=2)
    assert call("previewDelete", key="preview", **write) == call("show", id="a") == winner
    assert call("delete", key="retire", **write)["retired"]
    assert call("previewDelete", key="preview", **write) == winner
    assert call("show", id="a", rev=1) == a
    assert call("count", filter=parent) == 0
    removed = deepcopy(snapshot)
    removed["definitions"].pop(1)
    removed["bindings"] = removed["bindings"][:2]
    assert call(**removed)["generation"] == 3
    call("resolve", "unknown type", type=one)
    assert call("show", id="a", rev=1) == a
    print("PASS shared membership, unchanged false guards, competing writers and pinned history")


    from rc7_memory import check_memory

    def sql(query):
        return subprocess.check_output(["psql", "-XAt", "-h", socket, "-U", "fixture",
                                        "-d", "postgres", "-v", "ON_ERROR_STOP=1", "-c", query],
                                       env=ENV)

    def stored():
        return sql("SELECT row_to_json(h) FROM rc7.history h WHERE scope='memory' ORDER BY id,rev;"
                   "SELECT row_to_json(r) FROM rc7.replays r WHERE scope='memory' ORDER BY key")

    def break_link():
        sql("UPDATE rc7.history SET body=jsonb_build_object('body','','supersededBy',"
            "jsonb_build_object('id','gone')) WHERE scope='memory' AND id='A' AND rev=2")

    return check_memory(call, restart, stored, break_link)


def filesystem():
    from rc7_memory import check_memory
    with tempfile.TemporaryDirectory() as root:
        directory = Path(root) / "store"
        directory.mkdir()

        def reopen():
            # All operations already run in fresh processes. Move the entire
            # directory as well to catch dependence on an absolute path.
            nonlocal directory
            directory = directory.rename(Path(root) / "reopened")

        def call(*args, **kwargs):
            return client(BINARY.with_name("rc7_memory"), directory)(*args, **kwargs)

        def stored():
            return {file.name: file.read_bytes() for file in directory.glob("*.json")}

        def break_link():
            for file in directory.glob("*.json"):
                record = json.loads(file.read_bytes())
                if record["doc"]["id"] == "A":
                    record["doc"]["body"]["supersededBy"] = {"id": "gone"}
                    file.write_text(json.dumps(record))
                    return
            raise AssertionError("missing A")

        return check_memory(call, reopen, stored, break_link)


if __name__ == "__main__":
    if sys.argv[1:] == ["--filesystem"]:
        filesystem()
        sys.exit(0)
    if sys.argv[1:] not in ([], ["--both"]):
        sys.exit("expected --filesystem or --both")
    with tempfile.TemporaryDirectory(dir="/tmp") as root:
        data = root + "/data"
        subprocess.run(["initdb", "-D", data, "-U", "fixture", "-A", "trust", "-E", "UTF8"],
                       env=ENV, check=True, stdout=subprocess.DEVNULL)
        ctl = ["pg_ctl", "-D", data, "-w", "-l", root + "/log"]
        opts = ["-o", f"-k {root} -h ''"]
        subprocess.run(ctl + opts + ["start"], env=ENV, check=True)
        try:
            pg = check(root, lambda: subprocess.run(ctl + opts + ["restart", "-m", "fast"],
                                               env=ENV, check=True))
        finally:
            subprocess.run(ctl + ["stop", "-m", "fast"], env=ENV, check=True)
    if sys.argv[1:] == ["--both"]:
        assert pg == filesystem()
        print("PASS identical PostgreSQL and filesystem Memory snapshots")
