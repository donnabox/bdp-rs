"""Offline integration tests. The GitHub double and PG cluster die with this run."""
from contextlib import contextmanager
from importlib.util import module_from_spec, spec_from_file_location
from pathlib import Path
from urllib.parse import urlsplit
import json
import os
import subprocess
import sys
import tempfile

if not __debug__:
    sys.exit("assertions required")
os.environ["CARGO_NET_OFFLINE"] = "true"
sys.dont_write_bytecode = True
spec = spec_from_file_location("double", Path(__file__).with_name("check-github-sync.py"))
gh = module_from_spec(spec)
spec.loader.exec_module(gh)


@contextmanager
def database():
    with tempfile.TemporaryDirectory(dir="/tmp") as root:
        data = root + "/data"
        env = dict(PATH=os.environ["PATH"], LC_ALL="C")
        subprocess.run(["initdb", "-D", data, "-U", "fixture", "-A", "trust", "-E", "UTF8"],
                       env=env, check=True, stdout=subprocess.DEVNULL)
        ctl = ["pg_ctl", "-D", data, "-w"]
        subprocess.run(ctl + ["-l", root + "/log", "-o", f"-k {root} -h ''", "start"],
                       env=env, check=True)
        try:
            yield root
        finally:
            subprocess.run(ctl + ["stop", "-m", "fast"], env=env, check=True)


@contextmanager
def postgres(root, init=False):
    with subprocess.Popen(["target/debug/examples/postgres", root] + (["--init"] if init else []),
                          stdout=subprocess.PIPE, text=True) as proc:
        try:
            url, scope = proc.stdout.readline().split()
            assert gh.exchange(url, "/")[0]["body"]["scope"] == scope
            yield url, scope
        finally:
            proc.terminate()


def call(url, name, key, status=200, **args):
    ops = gh.exchange(url, "/-/operations")[0]["body"]
    path, = [op["id"]["id"] for op in ops if op["body"].get("packageAuthority") == gh.issue_authority
             and op["body"]["memberName"] == "sync/" + name]
    reply = gh.exchange(url, "/" + path + "/-/call", gh.request(key, **args))[0]
    assert reply["status"] == status, reply
    return reply["body"]


def check_postgres(root):
    with postgres(root, True) as (url, scope):
        def run(name, key, **args):
            return call(url, name, key, **args)["outcome"]["value"]

        assert run("fetchIssues", "empty") == []
        call(url, "fetchIssues", "bad", 400, since="2025-02-29T00:00:00Z")
        call(url, "createIssue", "unsupported", 501, fields=dict(title="a", priority=2))
        receipt = call(url, "createIssue", "first", fields=dict(title="A"))
        row = receipt["outcome"]["value"]
        assert row["fields"] == dict(title="A", description=None, blocked=False, status="open")
        assert run("fetchIssues", "ties", since=row["updatedAt"]) == [row]
        assert run("fetchIssues", "future", since="9999-12-31T23:59:59Z") == []
        target = dict(id="1")
        call(url, "fetchIssue", "missing", 404, target=dict(id="99"))
        call(url, "fetchIssue", "pin", 400, target=row["ref"])
        call(url, "updateIssue", "empty-edit", 400, target=target)
        edit = dict(target=target, ifRevision="1", fields=dict(blocked=True))
        updated = call(url, "updateIssue", "edit", **edit)
        stale = call(url, "updateIssue", "stale", 412, **edit)
        assert stale["outcome"]["problem"]["code"] == "precondition-failed"
        run("createIssue", "second", fields=dict(title="B"))
        link = dict(kind="Blocks", direction="incoming", peer=dict(id="2"))
        assert run("updateIssue", "link", target=target, addDependencies=[link])["dependencies"] == [link]
        assert run("fetchIssue", "other", target=dict(id="2"))["dependencies"] == [
            dict(kind="Blocks", direction="outgoing", peer=target)]
        assert run("updateIssue", "unlink", target=target, removeDependencies=[link]) == updated["outcome"]["value"]
    with postgres(root) as (url, again):
        assert again == scope
        assert call(url, "createIssue", "first", fields=dict(title="A")) == receipt
        assert call(url, "updateIssue", "edit", **edit) == updated
        call(url, "createIssue", "first", 400, fields=dict(title="X"))
        assert len(run("fetchIssues", "all")) == 2
    print("PASS PostgreSQL discovery, limits, guarded edits, links, inclusive reads and replay")


class DropCreate(gh.BaseHTTPRequestHandler):
    """Forward discovery and reads. Lose the successful reply after PG commits."""
    def log_message(self, *_):
        pass

    def forward(self, request=None):
        reply = gh.exchange(self.server.target, self.path, request)[0]
        if self.path == "/":
            reply["body"]["base"] = f"http://127.0.0.1:{self.server.server_port}"
        if self.path.endswith("/createIssue/-/call"):
            self.server.receipt = reply["body"]["outcome"]["value"]
            self.server.request = request
            self.close_connection = True
            return
        self.send_response(reply["status"])
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(json.dumps(reply["body"]).encode())

    def do_GET(self):
        self.forward()

    def do_POST(self):
        self.forward(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))


def check_engine(root):
    gh.trace = dict(expectedScope="urn:github:repository:77")
    gh.repo = dict(id=77, full_name="org/original", permissions=dict(push=True, pull=True))
    gh.db = {42:gh.issue(42,"Draft"), 43:gh.issue(43,"Closed",state="closed"), 44:gh.issue(44,"PR",pull_request={})}
    gh.hidden, gh.writes, gh.edges = set(), [], set()
    gh.journal = root + "/journal"
    os.mkdir(gh.journal)
    state = Path(root) / "client"
    file = state / "state.json"

    def run(*flags, expected=0, single=True, context="fixture"):
        cmd = ["target/debug/examples/sync", str(state), str(urlsplit(left).port), gh.trace["expectedScope"],
               str(urlsplit(right).port), scope, context, *flags]
        if single:
            cmd.append("--single-writer")
        result = subprocess.run(cmd, text=True, capture_output=True)
        if isinstance(expected, str):
            assert result.returncode and expected in result.stderr, result
        else:
            assert result.returncode == 0 and result.stdout.strip() == str(expected), result

    def rows():
        return call(right, "fetchIssues", "read")["outcome"]["value"]

    with gh.local(gh.API) as (gh.api, gh.origin):
        gh.api.queries, gh.api.page_size, gh.api.fail_page = [], None, None
        with postgres(root, True) as (right, scope), gh.provider() as (left, _):
            run("--init", single=False, expected="single-writer")
            run("--init", expected=2)
            assert [r["fields"]["title"] for r in sorted(rows(), key=lambda r:r["ref"]["id"])] == ["Draft","Closed"]
            assert not gh.writes
        with postgres(root) as (right, scope), gh.provider() as (left, _):
            gh.api.queries.clear()
            run()
            assert gh.api.queries == [("2025-12-31T23:59:59Z", 1)]
            assert len(rows()) == 2 and not gh.writes
            gh.db[42].update(title="Edited", body=None, state="closed", labels=[dict(name="status::blocked"),dict(name="preserved")])
            gh.api.page_size, gh.api.fail_page = 1, 2
            before = file.read_bytes()
            run(expected="503")
            assert file.read_bytes() == before
            gh.api.page_size, gh.api.fail_page = None, None
            run(expected=1)
            target = dict(id="1")
            row = call(right, "fetchIssue", "read", target=target)["outcome"]["value"]
            assert row["fields"] == dict(title="Edited",description=None,status="closed",blocked=True)
            call(right, "updateIssue", "back", target=target, fields=dict(title="Back", description="New", status="open",blocked=False))
            run(expected=1)
            assert gh.db[42]["title"] == "Back" and gh.db[42]["body"] == "New"
            assert gh.db[42]["state"] == "open" and gh.db[42]["labels"] == [dict(name="preserved")]
            run("--add", "Blocks", "42", "43", expected=2)
            run("--add", "Blocks", "42", "43")
            assert gh.edges == {(42, "Blocks", 43)}
            run("--remove", "Blocks", "42", "43", expected=2)
            assert not gh.edges
            assert all(not row["dependencies"] for row in rows())
            call(right, "createIssue", "reverse", fields=dict(title="Reverse",description="from PG",status="closed"))
            run(expected=2)
            run()
            assert gh.db[45]["title"]=="Reverse" and gh.db[45]["state"]=="closed"
            gh.hidden.add(42)
            before = file.read_bytes()
            run("--full", expected="404")
            assert file.read_bytes() == before and len(rows()) == 3
            gh.hidden.clear()
            gh.db[42]["id"] += 1
            run(expected="reused address")
            gh.db[42]["id"] -= 1
            gh.db[42]["title"]="Left"
            call(right,"updateIssue","right",target=target,fields=dict(title="Right"))
            run(expected="conflict")
            assert file.read_bytes() == before
            gh.db[42]["title"]="Right"
            run()
            gh.api.queries.clear()
            run(context="new visibility")
            assert gh.api.queries == [(None,1)]
            for n in (46, 47):
                gh.db[n] = gh.issue(n, f"Interrupted {n}")
                with gh.local(DropCreate) as (proxy, address):
                    proxy.target, right = right, address
                    run(expected="Error:", context="new visibility")
                    right = proxy.target
                    interrupted = json.loads(file.read_text())
                    assert interrupted["pending"]["request"] == proxy.request
                    assert interrupted["pending"]["receipt"] is None
                    assert len(rows()) == n - 42
                    run(expected="verify journal continuity", context="new visibility")
                    if n == 46:
                        run("--confirmed-journal", expected=1, context="new visibility")
                    else:
                        # Reconstruct the next crash boundary, after receipt fsync.
                        interrupted["pending"]["receipt"] = proxy.receipt
                        file.write_text(json.dumps(interrupted))
                        run(context="new visibility")
                    run(context="new visibility")
                    assert len(rows()) == n - 42
    print("PASS dropped create reply, same-key replay and local recovery from saved receipt")
    print("PASS paired restart, inclusive ties, failed walk, bidirectional edits, links, reverse create, visibility and conflict")


if __name__ == "__main__":
    subprocess.run(["cargo", "build", "--locked", "-p", "bdp-sync", "--examples"], check=True)
    from check_issue_resources import check as check_resources
    subprocess.run(["cargo", "build", "--locked", "-p", "bdp-cli"], check=True)
    with database() as root, postgres(root, True) as (url, _):
        check_resources(url, True)
    with database() as root:
        check_postgres(root)
    with database() as root:
        check_engine(root)
