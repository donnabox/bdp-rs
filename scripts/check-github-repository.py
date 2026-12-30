"""Read-only GitHub repository through the actual Rust adapter, server and CLI."""
import json
import os
import subprocess
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit
from urllib.error import HTTPError
from urllib.request import Request, urlopen


class Repository(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        url = urlsplit(self.path)
        root = "/repos/test/repo"
        repo = f"http://127.0.0.1:{self.server.server_port}{root}"
        rows = []
        for n in range(1, 5):
            row = dict(number=n, id=500+n, title=f"Item {n}", body=f"**Details** for {n}" if n < 3 else None,
                       created_at="2026-01-01T00:00:00Z", updated_at="2026-01-01T00:00:00Z",
                       html_url=f"https://example.invalid/{n}", repository_url=repo,
                       labels=[dict(name="bug")], assignees=[dict(login="Ada")],
                       state="closed" if n > 2 else "open")
            if n % 2 == 0:
                row["pull_request"] = {"url": f"{repo}/pulls/{n}"}
            rows.append(row)
        more = False
        if url.path == root + "/issues":
            page = int(parse_qs(url.query)["page"][0])
            assert parse_qs(url.query)["state"] == ["all"]
            if page == self.server.fail_page:
                return self.send_error(503)
            value, more = rows[page-1:page], page < len(rows)
        elif url.path.startswith(root + "/issues/"):
            value = rows[int(url.path.split("/")[-1])-1]
        elif url.path == root + "/pulls/2":
            value = dict(number=2, title="Item 2", state="open", merged=False, draft=True,
                         head=dict(ref="work", sha="abc", repo=dict(url="https://example.invalid/fork")),
                         base=dict(ref="main", sha="def", repo=dict(url=repo+self.server.suffix)))
        else:
            return self.send_error(404)
        self.send_response(200)
        if more:
            self.send_header("Link", f'<{repo}/issues?page={page+1}>; rel="next"')
        self.end_headers()
        self.wfile.write(json.dumps(value).encode())


def check(url, api):
    def get(path, accept="application/json"):
        with urlopen(Request(url+path, headers={"Accept": accept}), timeout=10) as response:
            return json.load(response)

    def cli(*args, fails=False):
        p = subprocess.run(["target/debug/bdp", "--remote", url, *args, "--json"],
                           timeout=15, capture_output=True, text=True)
        assert bool(p.returncode) == fails, (args, p.stderr, p.stdout[:200])
        if not fails:
            return json.loads(p.stdout)

    ops = get("/-/operations")
    types = get("/-/types")
    for row in ops + types:
        assert get("/" + row["id"]["id"]) == row
    addresses = {op["id"]["id"] for op in ops}
    assert {p for p in addresses if "/core/" in p} == {"sys/packages/core/list", "sys/packages/core/show"}
    assert {"sys/packages/github/" + n for n in ("listIssues", "showIssue", "listPullRequests", "getPullRequest")} <= addresses
    assert {"sys/packages/github/Issue", "sys/packages/github/PullRequest"} <= {t["id"]["id"] for t in types}
    rows = [r for r in cli("list") if r["storageClass"] != "intrinsic"]
    assert len(rows) == 4
    assert {r["id"]["id"] for r in rows} == {"issue/1", "issue/3", "pr/2", "pr/4"}
    for t in types:
        if t["id"]["id"].startswith("sys/packages/github/"):
            assert t["body"]["titleProperty"] == "title" and t["body"]["bodyProperty"] == "body"
    for r in rows:
        key = r["id"]["id"]
        assert r == cli("show", key) == get("/"+key) == get("/"+key, "*/*")
        with urlopen(url+"/"+key, timeout=10) as response:
            assert response.headers.get_content_type() == "text/markdown"
            assert "accept" in response.headers["Vary"].lower()
            markdown = response.read().decode()
            rendered = subprocess.check_output(
                ["target/debug/bdp", "--remote", url, "show", key, "--output-format", "markdown"],
                text=True, timeout=15)
            assert rendered.rstrip("\n") == markdown.rstrip("\n")
            _, front, text = markdown.split("---\n", 2)
            rest = dict(r["body"])
            expected = "# " + rest.pop("title")
            if rest["body"] is not None:
                expected += "\n\n" + rest.pop("body")
            assert text == expected and json.loads(front) == rest, (text, expected)
        assert r["type"] == ("github/issue" if r["body"]["number"] % 2 else "github/pull-request")
    for key in ("issue/2", "pr/1", "1", "pr/02", "issue/0", "issue/1/2"):
        try:
            get("/"+key)
            raise AssertionError(key)
        except HTTPError as e:
            assert e.code == 404, (key, e.code)
    def numbers(command, *args):
        items = cli("github", command, "list", *args)["items"]
        assert all(row["id"]["id"] == f'{command}/{row["body"]["number"]}' for row in items)
        return [r["body"]["number"] for r in items]
    for kind in ["issue", "pr"]:
        # GitHub-specific list returns a page record. Only Core list is an array.
        refused = subprocess.run(["target/debug/bdp", "--remote", url, "github", kind,
                                  "list", "--output-format=jsonl"], capture_output=True, timeout=15)
        assert refused.returncode != 0
    lines = subprocess.check_output(["target/debug/bdp", "--remote", url, "list", "--output-format=jsonl"],
                                    text=True, timeout=15)
    assert [r for r in map(json.loads, lines.splitlines()) if r["storageClass"] != "intrinsic"] == rows
    assert numbers("issue") == [1, 3]
    assert numbers("pr") == [2, 4]
    assert numbers("pr", "--state", "closed", "--label", "bug", "--assignee", "ada") == [4]
    assert numbers("issue", "--state", "open") == [1]
    assert numbers("pr", "--limit", "1") == [2]
    assert cli("github", "issue", "show", "3")["state"] == "closed"
    cli("github", "issue", "show", "2", fails=True)
    assert cli("github", "get-issue", "2")["number"] == 2
    predicate = dict(kind="cond", condition={"kind":"is-type","type":{"type":"github/pull-request"},"match":"exact"})
    assert cli("count", "--where", json.dumps(predicate)) == 2
    pr = cli("github", "pr", "show", "2")
    assert pr["draft"] and not pr["merged"] and pr["head"]["ref"] == "work"
    cli("github", "pr", "show", "1", fails=True)
    cli("github", "pr", "list", "--state", "bogus", fails=True)
    api.suffix = "-foreign"
    cli("github", "pr", "show", "2", fails=True)
    api.fail_page = 3
    cli("github", "pr", "list", fails=True)
    print("PASS repository inventory, mixed list/show, paged issue and PR filters, fork head, foreign base and late failure")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("assertions required")
    subprocess.run(["cargo", "build", "--locked", "-p", "bdp-cli"], check=True)
    artifacts = subprocess.check_output(["cargo", "test", "--locked", "-p", "bdp-trackers", "--example",
                                         "tracker", "--no-run", "--message-format=json"], text=True)
    binary, = [a["executable"] for a in map(json.loads, artifacts.splitlines()) if a.get("executable")]
    with ThreadingHTTPServer(("127.0.0.1", 0), Repository) as api:
        api.suffix, api.fail_page = "", None
        threading.Thread(target=api.serve_forever, daemon=True).start()
        with subprocess.Popen([binary, "repository_fixture", "--ignored", "--nocapture"],
                              env=dict(PATH=os.environ["PATH"], FIXTURE_PORT=str(api.server_port)),
                              stdout=subprocess.PIPE, text=True) as server:
            try:
                line = next(line for line in server.stdout if "Read-only tracker at " in line)
                check(line.split()[-1], api)
            finally:
                server.terminate()
                api.shutdown()
