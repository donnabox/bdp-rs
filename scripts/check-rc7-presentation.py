"""Check the opt-in RC7 media profile with the real HTTP server and bdp CLI."""
from contextlib import contextmanager
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import socket
import subprocess
from urllib.parse import urlencode

if not __debug__:
    raise SystemExit("assertions required")
binary = Path(__file__).resolve().parents[1] / "target/debug/bdp"
J, L, M = "application/json", "application/jsonl", "text/markdown"


@contextmanager
def server(flags, empty=False, public=None):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        host = "127.0.0.1:%d" % sock.getsockname()[1]
    mount = "/tenant/test"
    base = "http://" + host + (mount if "--rc7" in flags else "")
    env = {"PATH": os.environ["PATH"]}
    if empty:
        env["BDP_RC6_FIXTURE"] = "empty"
    proc = subprocess.Popen([binary, "serve", "--store", "rust:inmem:demo", "--bind", host,
                             "--base-url", public or base, *flags], stderr=subprocess.PIPE, env=env)
    try:
        line = proc.stderr.readline()
        assert b"serving BDP" in line, line

        def request(path, accept=None, *, data=None, tag=None, status=200, expected=None):
            headers = {}
            if accept is not None:
                headers["Accept"] = accept
            if tag:
                headers["If-None-Match"] = tag
            if data is not None:
                headers["Content-Type"] = J
            h = HTTPConnection(host, timeout=10)
            h.request("GET" if data is None else "POST", (mount if "--rc7" in flags else "") + path,
                      json.dumps(data) if data is not None else None, headers)
            response = h.getresponse()
            body = response.read()
            h.close()
            assert response.status == status, (path, accept, response.status, body[:400])
            if expected:
                assert response.getheader("Content-Type").split(";")[0] == expected, (path, body[:200])
                if "--rc7" in flags:
                    assert "accept" in response.getheader("Vary", "").lower()
            return body, response.getheader("ETag")

        def cli(*args):
            p = subprocess.run([binary, "--remote", base, *args], capture_output=True, env=env, timeout=12)
            assert p.returncode == 0, (args, p.stderr[:400])
            return p.stdout

        yield base, request, cli
    finally:
        proc.terminate()
        proc.wait(timeout=5)


with server(["--rc7", "--presentation-fixture"]) as (base, get, cli):
    for path, cmd in [("/", "service"), ("/sys/capabilities", "capabilities"),
                      ("/-/types", "types"), ("/-/operations", "operations")]:
        md, mt = get(path, expected=M)
        assert md.startswith(b"# ")
        if cmd == "service":
            for link in ("/-/types", "/-/operations", "/sys/capabilities"):
                assert (base + link).encode() in md
        if cmd == "capabilities":
            assert b"maxLimit" in md and b"1000" in md
        assert cli(cmd, "--output-format", "markdown") == md
        if cmd in ("types", "operations"):
            assert cli("core", cmd, "--output-format", "markdown") == md
        raw, jt = get(path, "*/*", expected=J)
        assert jt != mt
        assert json.loads(cli("--output-format", "json", cmd)) == json.loads(raw)
        assert json.loads(cli(cmd, "--output-format", "raw")) == json.loads(raw)
        assert cli(cmd, "--output-format", "text") == cli(cmd) == md
        assert get(path, M, tag=mt, status=304)[0] == b""
        assert get(path, J, tag=mt, expected=J)[0] == raw
        assert get(path, "text/*;q=0.9, application/*;q=0.4", expected=M)[0] == md
        get(path, "text/markdown;q=0,*/*", expected=J)
        get(path, "application/xml", status=406)
        if path.startswith("/-/"):
            lines, _ = get(path, "application/json;q=0.1,application/jsonl", expected=L)
            assert lines == cli(cmd, "--output-format", "jsonl")
            assert list(map(json.loads, lines.splitlines())) == json.loads(raw)
            for row in json.loads(raw):
                address = "/" + row["id"]["id"]
                assert (base + address).encode() in md
                assert json.loads(get(address, J)[0]) == row
                assert get(address, expected=M)[0].startswith(b"---")
        else:
            get(path, L, status=406)
    get("/-/list", expected=J)
    get("/-/list", L, expected=L)
    get("/-/list", M, status=406)
    for name, kind, field in [("memo", "memory/Policy", "body"), ("work", "issue/Issue", "description")]:
        props = {"title": "A\r\n*B*", field: "**details**\n---\n", "other": None}
        data = {"arguments": {"type": kind, "body": props, "requestedId": {"kind": "exact", "value": name}},
                "idempotencyKey": name}
        get("/sys/packages/core/create/-/call", data=data)
        path = "/" + name
        md, tag = get(path, expected=M)
        assert md == b'---\n{"other":null}\n---\n# A \\*B\\*\n\n**details**\n---\n', md
        doc = json.loads(get(path, "*/*", expected=J)[0])
        assert doc["body"] == props
        assert get(path+"?"+urlencode({"revision": doc["id"]["rev"]}), expected=M)[0] == md
        projected = get(path+"?"+urlencode({"select":json.dumps({"omit":["/body/title"]})}), expected=M)[0]
        assert b"# " not in projected and b"**details**" in projected
        get(path, L, status=406)
        assert cli("show", name, "--output-format", "markdown") == md
        assert json.loads(cli("show", name, "--output-format", "json")) == doc
        assert cli("core", "show", name, "--output-format", "markdown") == md
        assert cli("show", name) == cli("--output-format=text", "show", name) == md
        assert cli("core", "show", name, "--output-format", "text") == md
    route = "/sys/packages/core/list/-/call"
    request = {"arguments":{"limit":1}, "metadata":{"outputMode":"jsonl"}}
    stream, _ = get(route, data=request, expected=L)
    item, terminal = stream.split(b"\n")
    assert json.loads(item)["id"] and json.loads(terminal)["outcome"] == {"kind":"success","value":None}
    get(route, J, data=request, status=400)
    get(route, M, data={"arguments":{}, "metadata":{"outputMode":"markdown"}}, status=406)
    rows = list(map(json.loads, cli("list", "--output-format", "jsonl").splitlines()))
    assert {"memo", "work"}.issubset({row["id"]["id"] for row in rows})
    print("PASS mounted discovery, indexes, projected reads, validators and CLI modes")

with server(["--rc6"]) as (_, get, cli):
    for path in ["/", "/sys/capabilities", "/-/types", "/-/operations", "/sys/packages/core/show"]:
        get(path, expected=J)
    assert cli("show", "sys/packages/core/show") and cli("types")
    print("PASS original RC6 JSON defaults and text rendering")

with server(["--rc7"], empty=True) as (_, get, cli):
    for name in ["types", "operations"]:
        assert b"No installed" in get("/-/" + name, expected=M)[0]
        assert cli(name, "--output-format", "jsonl") == b""
    print("PASS empty indexes")

# A direct wire capture distinguishes an explicit JSON request from a client
# accidentally receiving the same result because its HTTP stack sent */*.
from http.server import BaseHTTPRequestHandler, HTTPServer
from threading import Thread
from urllib.parse import urlsplit

# The descriptor must advertise the actual public listener. Keep the
# upstream private and relay its response bytes without modifying links.
with HTTPServer(("127.0.0.1", 0), BaseHTTPRequestHandler) as proxy:
    public = f"http://127.0.0.1:{proxy.server_port}"
    seen = []
    context = []

    class Capture(BaseHTTPRequestHandler):
        def do_GET(self):
            seen.append((self.path, self.headers.get_all("Accept")))
            assert not self.headers.get_all("BDP-Metadata") and not self.headers.get_all("BDP-Meta-outputMode")
            context.append(None)
            upstream = HTTPConnection(urlsplit(base).netloc, timeout=10)
            upstream.request("GET", self.path, headers={"Accept": self.headers.get("Accept", "")})
            reply = upstream.getresponse()
            self.send_response(reply.status)
            self.send_header("Content-Type", reply.getheader("Content-Type"))
            data = reply.read()
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
            upstream.close()

        def do_POST(self):
            data = self.rfile.read(int(self.headers["Content-Length"]))
            request = json.loads(data)
            seen.append((self.path, self.headers.get_all("Accept")))
            assert not self.headers.get_all("BDP-Metadata") and not self.headers.get_all("BDP-Meta-outputMode")
            context.append(request.get("metadata"))
            assert "outputMode" not in request["arguments"]
            upstream = HTTPConnection(urlsplit(base).netloc, timeout=10)
            upstream.request("POST", self.path, data,
                             {"Accept": self.headers["Accept"], "Content-Type": J})
            reply = upstream.getresponse()
            self.send_response(reply.status)
            self.send_header("Content-Type", reply.getheader("Content-Type"))
            data = reply.read()
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
            upstream.close()

        def log_message(self, *args):
            pass

    proxy.RequestHandlerClass = Capture
    with server(["--rc7", "--presentation-fixture"], public=public) as (base, get, cli):
        worker = Thread(target=proxy.serve_forever, daemon=True)
        worker.start()
        try:
            for argv, expected in [
                    (["types", "--output-format", "jsonl"], L),
                    (["show", "sys/packages/core/show"], M + ", application/json;q=0.5"),
                    (["operations", "--output-format", "text"], M),
                    (["core", "list", "--output-format", "jsonl", "--limit", "1"], L),
                    (["operations", "--output-format", "markdown"], M),
                    (["show", "sys/packages/core/show", "--output-format", "markdown"], M),
                    (["list"], J),
                    (["list", "--output-format", "jsonl"], L),
                    (["list", "--json"], J),
                    (["call", "sys/packages/core/list", "--output-format", "json"], J),
                    (["show", "sys/packages/core/show", "--output-format", "raw"], J),
                    (["core", "show", "sys/packages/core/show", "--output-format", "json"], J)]:
                seen.clear()
                context.clear()
                subprocess.run([binary, "--remote", public, *argv],
                               stdout=subprocess.DEVNULL, check=True, timeout=12)
                if argv[0] in ("types", "operations"):
                    assert seen == [("/", [J]), ("/sys/capabilities", [J]), ("/-/" + argv[0], [expected])], seen
                elif argv[0] == "core":
                    assert seen[:2] == [("/", [J]), ("/sys/capabilities", [J])] and len(seen) == 3, seen
                elif argv[0] in ("show", "list"):
                    assert seen[:4] == [("/", [J]), ("/sys/capabilities", [J]),
                                        ("/-/operations", [J]), ("/-/types", [J])], seen
                    assert len(seen) == 5, seen
                elif argv[0] == "call":
                    assert seen == [("/", [J]), ("/sys/capabilities", [J]),
                                    ("/" + argv[1] + "/-/call", [expected])], seen
                else:
                    raise AssertionError(argv)
                assert seen[-1][1] == [expected], seen
                mode = {J:"json", L:"jsonl", M:"markdown"}[expected.split(",")[0]]
                last = {"outputMode":mode} if seen[-1][0].endswith("/-/call") and argv != ["list"] else None
                assert context == [None] * (len(seen)-1) + [last], (argv, context)
                assert all(header == [J] for _, header in seen[:-1]), seen
        finally:
            proxy.shutdown()
            worker.join()
    print("PASS captured Accept and outputMode metadata for GET, projected and direct Calls")
