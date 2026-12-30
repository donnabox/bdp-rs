"""Observe actual CLI requests. The runtime under test uses only Rust."""
from contextlib import contextmanager
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from threading import Thread
import json
import os
import subprocess
import tempfile

if not __debug__:
    raise SystemExit("assertions required")
root = Path(__file__).resolve().parents[1]
binary = root / "target/lumen/debug/bdp"
cases = json.loads((root / "crates/bdp-cli/tests/fixtures/query-client.json").read_text())
env = {"PATH": os.environ["PATH"], "LC_ALL": "C"}


@contextmanager
def server():
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        data = tmp + "/data"
        subprocess.run(["initdb", "-D", data, "-U", "fixture", "-A", "trust", "-E", "UTF8"],
                       env=env, check=True, stdout=subprocess.DEVNULL)
        ctl = ["pg_ctl", "-D", data, "-w"]
        subprocess.run(ctl + ["-l", tmp + "/log", "-o", f"-k {tmp} -h ''", "start"],
                       env=env, check=True)
        try:
            scope = f"rust:pg:host={tmp} user=fixture dbname=postgres"
            with subprocess.Popen([binary, "serve", "--store", scope, "--rc7", "--bind", "127.0.0.1:0"],
                                  env=env, stderr=subprocess.PIPE, text=True) as proc:
                try:
                    line = proc.stderr.readline()
                    assert "serving BDP" in line, line
                    yield line.split("http://")[1].split()[0]
                finally:
                    proc.terminate()
        finally:
            subprocess.run(ctl + ["stop", "-m", "fast"], env=env, check=True)


def exchange(host, method, path, payload=None):
    conn = HTTPConnection(host, timeout=10)
    conn.request(method, path, payload, {"Content-Type": "application/json", "Accept": "application/json"})
    reply = conn.getresponse()
    data = reply.read()
    conn.close()
    return reply.status, data


with server() as backend:
    for id, status, priority in [("yes", "open", 2), ("no", "open", 4), ("closed", "closed", 1)]:
        req = {"arguments": {"type": "issue/Issue", "requestedId": {"kind": "exact", "value": id},
                             "body": {"title": id, "status": status, "priority": priority, "labels": ["bug"]}},
               "idempotencyKey": id}
        code, body = exchange(backend, "POST", "/sys/packages/core/create/-/call", json.dumps(req))
        assert code == 200, body[:300]

    posts = []
    foreign = False

    class Capture(BaseHTTPRequestHandler):
        def forward(self, payload=None):
            code, data = exchange(backend, self.command, self.path, payload)
            if foreign and self.path == "/-/operations":
                ops = json.loads(data)
                for op in ops:
                    if op["body"]["memberName"] == "query":
                        op["body"]["packageAuthority"]["id"] = "urn:other"
                data = json.dumps(ops).encode()
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            self.forward()

        def do_POST(self):
            data = self.rfile.read(int(self.headers["Content-Length"]))
            posts.append((self.path, json.loads(data)))
            self.forward(data)

        def log_message(self, *args):
            pass

    with HTTPServer(("127.0.0.1", 0), Capture) as proxy:
        worker = Thread(target=proxy.serve_forever, daemon=True)
        worker.start()

        def query(source, *options, refuse=False, eval_error=None):
            posts.clear()
            where = [] if source is None else ["--where", source]
            cmd = [binary, "--remote", f"http://127.0.0.1:{proxy.server_port}", "query", *where,
                   "--output-format", "json", *options]
            p = subprocess.run(cmd, env=env, capture_output=True, timeout=12)
            if eval_error is not None:
                assert p.returncode != 0 and b"--eval" in p.stderr and not p.stdout, (p.stderr, p.stdout)
                assert len(posts) == eval_error, posts
                return
            if refuse:
                assert p.returncode != 0 and b"where" in p.stderr and not posts, (source, p.stderr, posts)
                return
            assert p.returncode == 0 and len(posts) == 1, (source, p.stderr[:300], p.stdout[:300], posts)
            assert posts[0][0] == "/sys/packages/stdlib/query/-/call"
            return posts[0][1]["arguments"], json.loads(p.stdout)

        try:
            for case in cases:
                if "where" in case:
                    args, _ = query(case["source"])
                    assert args["where"] == case["where"], args
                else:
                    query(case["source"], refuse=True)
            for unsupported in (
                "body.items[0].name == null", "body.items.0.name == null",
                "body?.items?.[0] == null", "body?.items == null",
                'body.items?.["key"] == null', "body.items[body.key] == null",
                "body.active == true && has(body.items[0])",
            ):
                query(unsupported, refuse=True)
            args, _ = query('body.items["0"].name == null')
            assert args["where"]["condition"]["field"] == ["body", "items", "0", "name"]
            query("has(computed.current)", refuse=True)
            args, rows = query("has(retired)")
            assert args["where"] == {"kind": "cond", "condition": {"kind": "has", "field": ["retired"]}}
            assert rows == [], rows
            options = ["--limit", "3", "--select", '{"include":["/id","/body/title"]}']
            source = cases[0]["source"]
            compiled = query(source, *options)
            literal = query(json.dumps(cases[0]["where"]), *options)
            assert compiled == literal, (compiled, literal)
            args, rows = compiled
            assert args["limit"] == 3 and args["select"]["include"] == ["/id", "/body/title"]
            assert [row["id"]["id"] for row in rows] == ["yes"], rows
            query(source, "--where", "body.status == false", refuse=True)
            assert query(source, *options, "--eval", "rows") == compiled
            assert query(source, *options, "--eval=rows[0].body.title") == (args, "yes")
            assert query(source, *options, "--eval", "count unique rows") == (args, 1)
            # Use the actual PG result order as the projection oracle.
            population = "has(body.priority)"
            remote_args, population_rows = query(population)
            assert len(population_rows) == 3
            titles = [r["body"]["title"] for r in population_rows if r["body"]["priority"] < 3]
            assert sorted(titles) == ["closed", "yes"]
            for expr, expected in [
                ("rows.body.labels", ["bug", "bug", "bug"]),
                ("unique rows.body.labels", ["bug"]),
                ("(rows where body.priority < 3).body.title", titles),
                ('any rows where body.status == "open"', True),
                ("all rows where body.priority >= 0", True),
                ('all rows where body.status == "open"', False),
                ("any rows where body.priority < 0", False),
            ]:
                sent, actual = query(population, "--eval", expr)
                assert sent == remote_args and json.dumps(actual) == json.dumps(expected), (expr, actual, sent)
            active = 'body.status == "open"'
            assert query(active, "--eval", "count rows")[1] == 2
            limited, total = query(active, "--limit", "1", "--eval", "count rows")
            assert total == 1 and limited["limit"] == 1 and "eval" not in limited
            print("PASS PG label projection, unique, filtered titles, any/all and limit before count")
            assert query("has(retired)", "--eval", "count rows")[1] == 0
            query(None, "--limit", "1", "--eval", "count rows", refuse=True)
            query(source, "--eval", "rows[", eval_error=0)
            query(source, "--eval", "rows", "--eval=count rows", eval_error=0)
            query(source, "--eval", "rows[99]", eval_error=1)
            foreign = True
            query(json.dumps(cases[0]["where"]), "--eval", "rows", eval_error=0)
            print("PASS local --eval on selected, limited and empty results, unchanged POST, syntax, duplicate, runtime and foreign controls")
            query(source, refuse=True)
            print("PASS captured 10 predicates, 8 refusals, 7 access refusals, quoted numeric key, retired and computed, duplicate and foreign controls, PG results and explicit AST parity")
        finally:
            proxy.shutdown()
            worker.join()
