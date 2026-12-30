"""Shared black-box checks for a fresh installed Issue scope."""
import json
import subprocess
from http.client import HTTPConnection
from urllib.parse import urlsplit


def check(url, versioned):
    def cli(*args, fails=False):
        r = subprocess.run(["target/debug/bdp", "--remote", url, "--output-format", "json", *args],
                           capture_output=True, text=True, timeout=15)
        assert (r.returncode != 0) == fails, (args, r.stdout, r.stderr)
        if not fails:
            return json.loads(r.stdout)

    def request(path, args=None, key="read", status=200):
        c = HTTPConnection("127.0.0.1", urlsplit(url).port, timeout=10)
        try:
            c.request("GET" if args is None else "POST", path,
                      None if args is None else json.dumps(dict(arguments=args, idempotencyKey=key)),
                      {"Content-Type": "application/json"})
            r = c.getresponse()
            obj = json.loads(r.read())
            assert r.status == status, (path, r.status, obj)
            return obj
        finally:
            c.close()

    ops = request("/-/operations")
    sync = {m["body"]["memberName"]: "/" + m["id"]["id"] + "/-/call" for m in ops
            if m["body"]["memberName"].startswith("sync/")}
    assert len(sync) == 4
    assert request("/sys/local/issues/unknown", status=404)["code"] == "resource-not-found"
    rc6 = not any(m["id"]["id"]=="sys/packages/stdlib/reflect" for m in ops)
    base_rows = request("/-/list") if rc6 else []
    assert all(row["storageClass"] == "intrinsic" for row in base_rows)
    assert cli("list") == base_rows
    first = cli("create", "--body", '{"title":"one","description":"# hello","labels":["important"]}')
    assert first["type"] == "issue/issue"
    one = first["id"]["id"]
    assert cli("show", one) == first
    assert cli("list") == sorted(base_rows + [first], key=lambda row: row["id"]["id"])
    assert request(sync["sync/fetchIssue"], dict(target=dict(id=one)))["outcome"]["value"]["fields"] == first["body"]
    if rc6:
        assert len(ops) == 13
        for kind, rows in (("Operation",ops), ("BeadType",request("/-/types"))):
            for row in rows:
                assert row["type"] == kind
                assert row["authority"] == dict(scope="uri", id="https://pkg.gastownhall.dev/model",
                                                rev="3cba332cfb16603cc965bd49fcd5eb4846c8948c")
                assert row == request("/" + row["id"]["id"])
        assert cli("count") == len(base_rows) + 1
        assert cli("search", "hello")[0]["resource"] == first["id"]
        assert cli("query", "--where", json.dumps(dict(kind="cond", condition=dict(
            kind="compare", field=["body","title"], op="eq", value="one")))) == [first]
        assert request("/sys/packages/stdlib/graph/-/call", {"roots":[{"id":one}]})["outcome"]["value"]["nodes"][0]["depth"] == 0
        cli("update", one, "--body", '{"kind":"merge","value":{"status":"closed"}}')
        assert request(sync["sync/fetchIssue"], dict(target=dict(id=one)))["outcome"]["value"]["fields"]["status"] == "closed"
        assert cli("delete", one, "--dry-run")["dryRun"]
        cli("delete", one)
        assert cli("count") == len(base_rows)
        print("PASS nine Set 1 operations plus four sync operations", "PostgreSQL" if versioned else "Markdown")
        return
    second = cli("stdlib", "create", "issue/Issue", "--properties", '{"title":"two"}')
    two = second["id"]["id"]
    assert cli("count") == 2
    assert len(cli("stdlib", "list")) == 2
    assert len(cli("stdlib", "show", two, one)["found"]) == 2
    edits = cli("stdlib", "update", two, one, "--set", '{"blocked":true}')
    assert [e["resource"]["id"]["id"] for e in edits] == [two, one], edits
    change = '{"kind":"merge","value":{"status":"closed"}}'
    cli("update", one, "--body", change, "--if-revision", "1", fails=True)
    assert cli("show", one)["body"]["status"] == "open"
    latest = cli("update", one, "--body", change)
    assert latest["body"] == dict(first["body"], blocked=True, status="closed")
    if versioned:
        assert request("/" + one + "?revision=1") == first
    request(sync["sync/updateIssue"], dict(target=dict(id=one), fields=dict(title="changed")), "changed")
    assert cli("show", one)["body"]["title"] == "changed"
    assert cli("delete", one, "--dry-run")["dryRun"] is True
    assert cli("show", one)["body"]["title"] == "changed"
    assert cli("stdlib", "delete", two, "--dry-run")[0]["status"] == "would-delete"
    assert cli("stdlib", "delete", two, "--dry-run=false")[0]["status"] == "deleted"
    assert cli("delete", one)["dryRun"] is False
    request("/" + one, status=410)
    if versioned:
        assert request("/" + one + "?revision=1") == first
    assert request(sync["sync/fetchIssues"], {})["outcome"]["value"] == []
    print("PASS Core, Stdlib and sync sharing", "PostgreSQL" if versioned else "Markdown")
