"""Disposable HTTP probes for the explicit RC8 read profile. Standard library only."""
from contextlib import closing
import hashlib
import http.client
import json
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
from urllib.parse import urlsplit

BDP = Path(sys.argv[1] if len(sys.argv) > 1 else "target/debug/bdp").resolve()
VERSION = "0.2.3-rc.8"
PAGE = "application/json;bdp=page"
ROWS = [{"id": {"id": name}, "type": "Note", "body": {"n": 900719925474099312345}}
        for name in ["a/one", "b/-", "c/three"]]
CAPS = {"scope": {"revisionModel": "unversioned", "idModel": "reusable",
                  "storageClasses": ["ephemeral"], "provenance": False},
        "intrinsics": {"show": {}, "list": {}, "types": {}, "operations": {}}}


def cli(base, *args, code=0):
    result = subprocess.run([BDP, "--rc8-read", "--scope", base, *args],
                            capture_output=True, text=True, timeout=15)
    print(json.dumps([args, result.returncode, result.stdout, result.stderr]))
    assert result.returncode == code, result
    if code == 5:
        assert not result.stdout
        return
    return json.loads(result.stdout)


def peer(mount):
    # Record exact native traffic independently of the Rust service.
    seen = []

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            seen.append((self.command, self.path, self.headers.get_all("BDP-Version"),
                         self.headers.get("Accept")))
            status, media = 200, "application/json"
            if self.path == mount:
                value = {"version": "0.2.3" if mode == "old" else VERSION}
                if mode == "unsupported":
                    status, value = 406, problem(status=406, code="unsupported-version")
            elif self.path == mount + "-/capabilities":
                value = CAPS
            elif self.path == mount + "a/one":
                value = ROWS[0]
                if mode == "denied":
                    status, value = 403, problem(403, "forbidden")
            elif self.path == mount + "-/list?bdp-page-size=1":
                media, value = PAGE, {"items": [], "next": next_url}
            elif self.path == mount + "-/pages/xyz":
                media, value = PAGE, {"items": ROWS[:1]}
            else:
                self.send_error(404)
                return
            self.send_response(status)
            self.send_header("Content-Type", media if status == 200 else "application/problem+json")
            if mode not in ("missing", "unsupported"):
                self.send_header("BDP-Version", VERSION)
            if mode == "duplicate":
                self.send_header("BDP-Version", VERSION)
            self.end_headers()
            self.wfile.write(json.dumps(value).encode())

    def problem(status, code):
        return dict(status=status, code=code, retry="after-state-change" if status == 403 else "never", title=code,
                    type="tag:bdp.dev,2026:problem/" + code)

    with HTTPServer(("127.0.0.1", 0), Handler) as server:
        base = f"http://127.0.0.1:{server.server_port}{mount}"
        next_url = base + "-/pages/xyz"
        thread = threading.Thread(target=server.serve_forever)
        thread.start()
        try:
            for mode, args, code, paths in [
                ("old", ["show", "a/one"], 5, [""]),
                ("unsupported", ["list"], 4, [""]),
                ("missing", ["list"], 5, [""]),
                ("duplicate", ["list"], 5, [""]),
                ("denied", ["show", "a/one"], 4, ["", "-/capabilities", "a/one"]),
                ("show", ["show", "a/one"], 0, ["", "-/capabilities", "a/one"]),
                ("list", ["list", "--page-size", "1"], 0,
                 ["", "-/capabilities", "-/list?bdp-page-size=1"]),
                ("page", ["page", next_url], 0, ["", "-/capabilities", "-/pages/xyz"]),
                ("escape", ["page", base + "../other/-/pages/xyz"], 5, ["", "-/capabilities"]),
            ]:
                seen.clear()
                answer = cli(base, *args, code=code)
                print(json.dumps(seen))
                assert seen == [("GET", mount+p, [VERSION], PAGE if p.startswith("-/list")
                                 or p.startswith("-/pages") else "application/json") for p in paths]
                if mode == "show":
                    assert answer == ROWS[0]
                elif mode == "list":
                    assert answer == {"items": [], "next": next_url}
                elif mode == "page":
                    assert answer == {"items": ROWS[:1]}
        finally:
            server.shutdown()
            thread.join()


def service(mount, seed):
    with subprocess.Popen([BDP, "--rc8-read", "serve", seed, "--mount", mount],
                          stdout=subprocess.PIPE, text=True) as proc:
        try:
            base = proc.stdout.readline().strip()
            url = urlsplit(base)
            assert url.hostname == "127.0.0.1" and url.path == mount

            def get(path, status=200, versions=(VERSION,), accept="application/json"):
                with closing(http.client.HTTPConnection(url.hostname, url.port, timeout=5)) as conn:
                    conn.putrequest("GET", mount + path)
                    for version in versions:
                        conn.putheader("BDP-Version", version)
                    conn.putheader("Accept", accept)
                    conn.endheaders()
                    r = conn.getresponse()
                    value = json.load(r)
                    print(json.dumps([mount+path, versions, accept, r.status, r.getheaders(), value]))
                    assert r.status == status
                    assert "BDP-Version" in r.getheader("Vary")
                    if status != 200:
                        assert r.getheader("Cache-Control") == "no-store"
                        assert value["retry"] == ("after-state-change" if status == 404 else "never")
                    if status == 200:
                        assert r.headers.get_all("BDP-Version") == [VERSION]
                        if path in ("a/one", "-/capabilities"):
                            assert r.getheader("Link") == f'<{base}>; rel="service"'
                    return value

            assert get("", versions=())["version"] == VERSION
            assert get("-/capabilities")["intrinsics"] == CAPS["intrinsics"]
            assert get("a/one")["body"] == ROWS[0]["body"]
            assert get("b/%2D")["id"]["id"] == "b/-"
            get("b/-", 404)
            assert get("", 406, ("0.2.3",))["code"] == "unsupported-version"
            get("", 400, ("bad",))
            get("", 400, ("",))
            get("a/one", 406, ("0.2.3",))
            get("-/list", 406, ("0.2.3",))
            assert get("-/types") == get("-/operations") == []
            get("", 400, (VERSION, VERSION))
            get("-/list?limit=1&limit=1", 400)
            assert len(get("-/list?limit=0")) == 3
            first = get("-/list?bdp-page-size=1", accept=PAGE)
            path = first["next"].removeprefix(base)
            assert path.startswith("-/pages/")
            assert get(path) == get(path, accept=PAGE)
            get(path, 400, ("0.2.3",))
            assert cli(base, "scope")["scope"] == CAPS["scope"]
            assert cli(base, "show", "b/-") == get("b/%2D")
            assert cli(base, "show", "absent", code=4)["code"] == "resource-not-found"
            one = cli(base, "list", "--limit", "2", "--page-size", "1")
            two = cli(base, "page", one["next"])
            assert "next" not in two
            assert one["items"] + two["items"] == get("-/list?limit=2")
        finally:
            proc.terminate()
            proc.wait(timeout=5)


if __name__ == "__main__":
    print("bdp sha256", hashlib.sha256(BDP.read_bytes()).hexdigest())
    with tempfile.TemporaryDirectory() as directory:
        seed = Path(directory) / "rows.json"
        seed.write_text(json.dumps(ROWS))
        for prefix in ["/", "/v-bdp/"]:
            peer(prefix)
            service(prefix, seed)
    print("RC8 JSON read checks passed")
