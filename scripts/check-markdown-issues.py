"""Exercise installed Issue operations and the sync driver on loopback only."""
from contextlib import contextmanager
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import time

if not __debug__:
    raise SystemExit("Assertions required")


def exchange(port, path, body=None):
    conn = HTTPConnection("127.0.0.1", port, timeout=5)
    try:
        conn.request("POST" if body else "GET", path, json.dumps(body) if body else None,
                     {"Content-Type": "application/json"})
        response = conn.getresponse()
        return response.status, json.loads(response.read())
    finally:
        conn.close()


@contextmanager
def serve(root):
    with subprocess.Popen(["target/debug/bdp", "--scope", "rust:issues:" + str(root),
                           "serve", "--bind", "127.0.0.1:0"], stderr=subprocess.PIPE, text=True) as proc:
        try:
            banner = proc.stderr.readline()
            match = re.search(r"http://127.0.0.1:(\d+)", banner)
            assert match, banner + proc.stderr.read()
            port = int(match[1])
            for _ in range(50):
                try:
                    status, discovery = exchange(port, "/")
                    break
                except ConnectionRefusedError:
                    time.sleep(.02)
            assert status == 200
            status, ops = exchange(port, "/-/operations")
            members = {op["body"]["memberName"]: op for op in ops
                       if op["body"].get("packageAuthority", {}).get("id") == "https://pkg.gastownhall.dev/issue"}
            assert len(members) == 4, list(members)
            assert members["sync/fetchIssues"]["body"]["limits"]["since"] is True

            def call(name, key="read", status=200, fault=False, **args):
                path = "/" + members["sync/" + name]["id"]["id"] + "/-/call"
                code, reply = exchange(port, path, dict(arguments=args, idempotencyKey=key))
                assert code == status, (code, reply)
                if status == 200 or fault:
                    out = reply["outcome"]
                    if fault:
                        assert out["kind"] == "fault", out
                    else:
                        assert "value" in out, out
                        return out["value"]
            yield call, [str(port), discovery["scope"]]
        finally:
            proc.terminate()


def check(base):
    root = base / "issues"
    root.mkdir()
    hand = root / "manual.md"
    hand.write_bytes(b'---\r\ntitle: First\r\ncustom: keep\r\n---\r\n# Body\r\n')
    body = "  \n# Test\n---\n\n**bold** 🐈"
    fields = dict(title="Check: YAML", status="deferred", description=body,
                  labels=["red", "true"], priority=0, assignee=None, issueType="task", blocked=False)
    with serve(root) as (call, scope):
        assert call("fetchIssues")[0]["fields"]["description"] == "# Body\r\n"
        created = call("createIssue", "create", fields=fields)
        assert created["fields"] == fields
        ref = created["ref"]
        path = root / (ref["id"] + ".md")
        header, text = path.read_text().split("\n---\n", 1)
        assert "description:" not in header and text == body
    with serve(root) as (call, again):
        assert again[1] == scope[1]
        assert call("createIssue", "create", fields=fields) == created
        assert len(call("fetchIssues")) == 2
        call("createIssue", "create", status=400, fields=dict(title="different"))
        call("fetchIssues", status=400, since="invalid")
        for file in [hand, path]:
            os.utime(file, (1767225600.5, 1767225600.5))
        assert len(call("fetchIssues", since="2026-01-01T00:00:00Z")) == 2
        assert call("fetchIssues", since="2026-01-01T00:00:01Z") == []
        call("fetchIssue", status=400, target={"id": "../escape"})
        call("updateIssue", "guard", status=501, target=ref, fields=dict(status="open"), ifRevision="old")
        assert call("fetchIssue", target=ref)["fields"] == fields
        path = path.rename(root / "edited.md")
        path.write_text(header + "\n---\nfrom editor")
        assert call("fetchIssue", target=ref)["fields"]["description"] == "from editor"
        for i, desc in enumerate([None, "", body]):
            call("updateIssue", "edit" + str(i), target=ref, fields=dict(description=desc))
            assert call("fetchIssue", target=ref)["fields"] == dict(fields, description=desc)
        manual = dict(id="manual")
        call("updateIssue", "close", target=manual, fields=dict(status="closed", blocked=True))
        assert "custom: keep" in hand.read_text() and hand.read_bytes().endswith(b"# Body\r\n")
        for kind in ["Blocks", "ParentChild"]:
            edge = dict(kind=kind, direction="outgoing", peer=manual)
            inverse = dict(kind=kind, direction="incoming", peer=ref)
            call("updateIssue", kind+"mixed", target=ref, fields=dict(title="bad"), addDependencies=[edge], status=501)
            assert call("updateIssue", kind, target=ref, addDependencies=[edge])["dependencies"] == [edge]
            assert call("fetchIssue", target=manual)["dependencies"] == [inverse]
            if kind == "ParentChild":
                third = root / "third.md"
                third.write_text("---\ntitle: Other parent\n---\n")
                call("updateIssue", "other", target=dict(id="third"), addDependencies=[edge], status=412, fault=True)
                assert call("fetchIssue", target=manual)["dependencies"] == [inverse]
                third.unlink()
            call("updateIssue", kind+"unlink", target=manual, removeDependencies=[inverse])
            assert call("fetchIssue", target=ref)["dependencies"] == []
        bad = root / "bad.md"
        bad.write_text("no front matter")
        call("fetchIssues", status=503, fault=True)
        bad.write_bytes(hand.read_bytes())
        call("fetchIssues", status=503, fault=True)
        bad.unlink()
        bad.symlink_to(hand)
        call("fetchIssues", status=503, fault=True)
        bad.unlink()
        with serve(base / "mirror") as (other, right):
            cmd = ["target/debug/examples/sync", str(base / "journal"), *again, *right, "demo", "--single-writer"]

            def run(expected, *args):
                assert int(subprocess.check_output(cmd + list(args))) == expected
            run(2, "--init")
            run(0)
            row, = [r for r in other("fetchIssues") if r["fields"]["title"] == "First"]
            other("updateIssue", "reopen", target=row["ref"], fields=dict(status="open"))
            run(1)
            assert call("fetchIssue", target=manual)["fields"]["status"] == "open"
            run(0)


if __name__ == "__main__":
    import sys
    sys.dont_write_bytecode = True
    from check_issue_resources import check as check_resources
    with tempfile.TemporaryDirectory() as directory, serve(Path(directory)) as (_, endpoint):
        check_resources("http://127.0.0.1:" + endpoint[0], False)
    with tempfile.TemporaryDirectory() as directory:
        check(Path(directory))
    print("PASS Markdown Issue calls, restart, editor changes and two-store synchronization")
