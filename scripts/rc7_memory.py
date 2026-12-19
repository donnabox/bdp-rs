"""Shared behavior checks. Every command starts a new client process."""
import json
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from threading import Barrier


def check_memory(call, restart, stored, break_link):
    fixture = Path(__file__).resolve().parents[1] / "crates/bdp-postgres/examples/rc7/memory.json"
    snapshot = json.loads(fixture.read_text())
    assert call(**snapshot) == {"generation": 1}

    def read(id):
        return call("show", id=id, scope="memory")

    def write(id, kind=None, error=None, rev=None, key=None, **fields):
        args = dict(scope="memory", id=id, generation=1, key=key or f"{id}-{rev}",
                    body={"body": "", **fields})
        if kind:
            args["type"] = kind
        if rev:
            args["ifRev"] = rev
        return call("create" if kind else "update", error=error, **args)

    def ref(id):
        return {"id": id}

    def refs(ids):
        return list(map(ref, ids))

    write("abstract", "Constraint", error="abstract")
    write("empty", "Memory", title="", error="invalid Memory")
    call("create", scope="memory", id="missing", key="missing", generation=1,
         body={}, type="Memory", error="invalid designated")
    for name in "ABCD":
        write(name, "Memory")
    write("other", "Bead")
    write("P", "Policy", title="Policy", body="**policy**", status="draft")
    for name, kind in zip("RST", ["Requirement", "Scenario", "Specification"]):
        write(name, kind)
    assert call("markdown", scope="memory", id="P").endswith("# Policy\n\n**policy**")
    assert call("count", scope="memory", filter={"type": "Constraint"}) == 4
    assert call("count", scope="memory", filter={"type": "Memory"}) == 8
    assert read("A")["computed"] == {"current": ref("A"), "supersedes": []}
    write("A", rev=1, supersededBy=ref("B"))
    a = read("A")
    assert a["computed"]["current"] == ref("B")
    write("B", rev=1, supersededBy=ref("C"))
    write("D", rev=1, supersededBy=ref("C"))
    for id, incoming in zip("ABCD", ["", "A", "BD", ""]):
        doc = read(id)
        assert doc["computed"] == {"current": ref("C"), "supersedes": refs(incoming)}
        assert doc["rev"] == (1 if id == "C" else 2)
        assert not (doc["body"].keys() & {"current", "supersedes"})
    assert read("A")["body"] == a["body"]
    assert call("list", scope="memory", filter={"type": "Memory"}) == list(map(read, "ABCDPRST"))
    write("R", rev=1, requirements=refs("PS"), subrequirementOf=ref("P"))
    write("P", rev=1, requirements=refs("R"), subrequirementOf=ref("T"))
    assert read("P")["computed"]["requiredBy"] == refs("R")
    assert read("P")["computed"]["subrequirements"] == refs("R")
    assert read("R")["computed"]["requiredBy"] == refs("P")
    assert read("T")["computed"]["subrequirements"] == refs("P")
    assert read("S")["computed"]["requiredBy"] == refs("R")
    original = stored()
    before = call("list", scope="memory")
    for id, error, fields in [
            ("C", "cycle", dict(supersededBy=ref("A"))),
            ("C", "cycle", dict(supersededBy=ref("C"))),
            ("T", "cycle", dict(subrequirementOf=ref("R"), requirements=refs("S"))),
            ("T", "wrong target", dict(subrequirementOf=ref("A"))),
            ("T", "wrong target", dict(requirements=refs("PA"))),
            ("T", "duplicate", dict(requirements=refs("RR"))),
            ("T", "unresolved", dict(requirements=refs("PZ"))),
            ("C", "wrong target", dict(supersededBy=ref("other"))),
            ("C", "unresolved", dict(supersededBy=ref("unknown"))),
            ("C", "local floating", dict(supersededBy=dict(id="A", rev=1))),
            ("C", "local floating", dict(supersededBy=dict(id="A", scope="x"))),
            ("C", "computed", dict(current=ref("C"))),
            ("C", "unsupported", dict(requirements=[]))]:
        write(id, rev=1, error=error, **fields)
    call("delete", scope="memory", id="A", key="del", generation=1, error="deletion unsupported")
    call("show", scope="memory", id="C", rev=1, error="pins unsupported")
    assert before == call("list", scope="memory")
    restart()
    assert before == call("query", scope="memory")
    assert stored() == original
    assert write("A", rev=1, supersededBy=ref("B"))["rev"] == 2
    assert stored() == original
    write("R", rev=2, requirements=[])
    assert read("P")["computed"]["requiredBy"] == read("P")["computed"]["subrequirements"] == []
    assert read("S")["rev"] == 1 and read("S")["computed"]["requiredBy"] == []
    write("B", rev=2)
    assert read("C")["computed"]["supersedes"] == refs("D")
    assert read("A")["computed"]["current"] == ref("B")
    assert read("A")["rev"] == a["rev"]

    def race(pairs, failure):
        barrier = Barrier(2)

        def attempt(pair):
            source, target = pair
            barrier.wait(timeout=5)
            try:
                write(source, rev=1, key=pair, supersededBy=ref(target))
            except AssertionError as exc:
                if failure not in str(exc):
                    raise
                return False
            return True

        with ThreadPoolExecutor(max_workers=2) as pool:
            assert sorted(pool.map(attempt, pairs)) == [False, True]

    for id in "XYZ":
        write(id, "Memory")
    race(["XY", "YX"], "cycle")
    assert read("X")["rev"] + read("Y")["rev"] == 3
    assert read("X")["computed"]["current"] == read("Y")["computed"]["current"]
    race(["ZX", "ZY"], "revision conflict")
    assert read("Z")["rev"] == 2
    break_link()
    call("show", id="A", scope="memory", error="unresolved target")
    print("PASS Memory and Constraint chains, inverses, rollback, refusal, restart and races")
    return before
