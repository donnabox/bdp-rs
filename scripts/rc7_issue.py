"""Behavioral checks for the private PostgreSQL Issue console."""
from itertools import count
import json
from pathlib import Path


def check_issue(call, restart):
    fixture = Path(__file__).resolve().parents[1] / "crates/bdp-postgres/examples/rc7/issue.json"
    assert call(**json.loads(fixture.read_text())) == {"generation": 1}
    keys = count()

    def run(op, id=None, error=None, **args):
        if id is not None:
            args["id"] = id
        if op not in ("show", "list", "depList", "ready", "blocked", "tree", "cycles"):
            args.setdefault("key", str(next(keys)))
            args["generation"] = 1
        return call(op, scope="issue", error=error, **args)

    def create(id, **fields):
        return run("create", id, type="Issue", body=dict(title=id, **fields))

    def add(id, target, kind="blocks", error=None, **fields):
        return run("depAdd", id, error, dependency=dict(target={"id": target}, kind=kind, **fields))

    p = create("P")
    assert p == run("show", "P")
    create("C", parent={"id": "P"})
    create("B")
    assert run("show", "P")["computed"]["children"] == [{"id": "C"}]
    run("close", "P", "open children")
    add("P", "B", threadId="t", metadata={"test": False})
    assert run("depList", "B", direction="up") == run("depList", "P") == [
        dict(source={"id": "P"}, target={"id": "B"}, kind="blocks", metadata={"test": False}, threadId="t")]
    assert [x["id"] for x in run("blocked")] == ["C", "P"]
    assert [x["id"] for x in run("ready")] == ["B"]
    assert run("show", "C")["computed"]["blockers"] == []
    assert run("close", "C", ifRev=1)["body"]["status"] == "closed"
    run("close", "P", "direct blockers")
    snapshot = run("list")
    add("B", "C", "conditional-blocks", error="cycle")
    add("B", "missing", error="unknown target")
    run("update", "P", "readonly", body={"dependsOn": []})
    run("close", "P", "revision conflict", force=True, ifRev=1)
    assert run("list") == snapshot
    closed = run("close", "B", reason="done", key="close-b")
    assert not run("blocked")
    assert run("close", "B", reason="done", key="close-b") == closed
    run("reopen", "B", ifRev=2)
    assert run("show", "P")["computed"]["blocked"]
    run("depRemove", "P", target={"id": "B"})
    run("reopen", "C")
    run("update", "C", body={"parent": None})
    assert run("show", "P")["computed"]["children"] == []
    print("PASS Issue parents, dependency reads, mixed cycle, rollback, direct and inherited closure, reopen and replay")

    def revs():
        return [run("show", id)["rev"] for id in ("P", "C")]

    base = revs()
    run("relate", "P", target={"id": "C"})
    assert revs() == [v + 1 for v in base]
    assert run("depList", "C") == [dict(source={"id": "C"}, target={"id": "P"}, kind="relates-to")]
    run("relate", "C", target={"id": "P"})
    assert revs() == [v + 1 for v in base]
    run("unrelate", "C", target={"id": "P"})
    assert revs() == [v + 2 for v in base]
    assert run("depList", "C") == run("depList", "P") == []
    add("C", "P", "parent-child")
    assert run("show", "C")["body"]["parent"] == {"id": "P"}
    snap = run("list")
    add("C", "B", "parent-child", error="already has parent")
    run("relate", "P", "invalid dependency target", target={"id": "C"})
    assert run("list") == snap
    run("depRemove", "C", target={"id": "P"})
    assert "parent" not in run("show", "C")["body"]
    add("C", "P")
    snap = run("list")
    run("relate", "P", "target already used", target={"id": "C"})
    run("unrelate", "C", "not related", target={"id": "P"})
    assert run("list") == snap
    run("depRemove", "C", target={"id": "P"})
    print("PASS symmetric relates-to, reverse removal, collisions, revisions and parent projection")

    create("W")
    add("C", "P", "parent-child")
    add("P", "B", "conditional-blocks")
    assert run("tree", "C") == [{"id": "C", "depth": 0}, {"id": "P", "depth": 1}, {"id": "B", "depth": 2}]
    assert run("tree", "B", direction="up")[-1] == {"id": "C", "depth": 2}
    add("B", "P", "waits-for", metadata={"gate": "all-children"})
    assert run("cycles") == []
    assert run("show", "B")["computed"]["blocked"]
    run("close", "C")
    assert not run("show", "B")["computed"]["blocked"]
    create("E", parent={"id": "P"})
    assert run("show", "B")["computed"]["blocked"]
    add("B", "P", "waits-for", metadata={"gate": "any-children"})
    assert not run("show", "B")["computed"]["blocked"]
    run("claim", "W", assignee="reader")
    run("claim", "W", "already claimed", assignee="other")
    run("close", "W", "not assignee", viewer="other")
    run("release", "W", "not assignee", viewer="other")
    assert run("release", "W")["body"]["status"] == "open"
    assert run("defer", "W", until="2099-01-01T00:00:00Z")["computed"]["ready"] is False
    run("update", "W", body={"status": "open"})
    before = run("list")
    first = {"op": "update", "id": "W", "body": {"title": "Edited"}}
    run("bulk", error="open children", commands=[first, {"op": "close", "id": "P"}])
    assert run("list") == before
    cmds = [first, {"op": "close", "id": "W"}]
    result = run("bulk", commands=cmds, key="group")
    assert result[0]["body"]["title"] == "Edited" and result[1]["body"]["status"] == "closed"
    assert run("bulk", commands=cmds, key="group") == result
    run("bulk", commands=[first], key="group", error="key conflict")
    run("close", "P", "unsupported", dryRun=True)
    print("PASS tree, waits-for gates, claim, release, defer, bulk rollback and replay")

    from concurrent.futures import ThreadPoolExecutor
    from threading import Barrier

    def race(attempts, error):
        gate = Barrier(2)

        def attempt(fn):
            gate.wait(timeout=5)
            try:
                fn()
                return True
            except AssertionError as exc:
                if error not in str(exc):
                    raise
                return False

        with ThreadPoolExecutor(max_workers=2) as pool:
            assert sorted(pool.map(attempt, attempts)) == [False, True]

    create("X")
    create("Y")
    race([lambda: add("X", "Y"), lambda: add("Y", "X", "conditional-blocks")], "cycle")
    assert len(run("depList", "X")) + len(run("depList", "Y")) == 1
    race([lambda: run("reopen", "W", ifRev=result[1]["rev"]),
          lambda: run("update", "W", body={"title": "Other"}, ifRev=result[1]["rev"])], "revision conflict")
    assert run("show", "W")["rev"] == result[1]["rev"] + 1
    print("PASS opposing scheduling writes and competing revision guards")

    final = run("list")
    restart()
    assert run("bulk", commands=cmds, key="group") == result
    assert run("list") == final
    print("PASS Issue restart, immutable replay and unchanged heads")
