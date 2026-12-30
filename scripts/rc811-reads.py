"""Run with the path to the rehearsal example. No external services or saved scopes."""
import json
import subprocess
import sys
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer

VERSION = "0.2.3-rc.8.1.2"
JSON = "application/json"
PAGE = JSON + ";bdp=page"
CAPS = {"scope": {"revisionModel": "unversioned", "idModel": "reusable",
                  "storageClasses": ["ephemeral"], "provenance": False},
        "intrinsics": {k: {} for k in ("types", "operations", "show", "list")}}
ROW = {"id": {"id": "a/one"}, "type": "Note", "body": {"n": 900719925474099312345}}


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        self.server.trace.append((self.path, self.headers.get_all("BDP-Version"),
                                  self.headers.get_all("Accept")))
        status, media, version, body, *links = self.server.answers.pop(0)
        raw = isinstance(body, bytes)
        data = body if raw else json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", media)
        self.send_header("BDP-Version", version)
        if raw:
            for key, value in links:
                self.send_header(key, value)
        else:
            for link in links:
                self.send_header("Link", link)
            self.send_header("Content-Length", str(len(data)))
        if status == 401:
            self.send_header("WWW-Authenticate", "Bearer")
        self.end_headers()
        self.wfile.write(data)


def exercise(server, mount):
    base = f"http://127.0.0.1:{server.server_port}{mount}/"
    root = (200, JSON, VERSION, {"version": VERSION, "about": "Sample",
                                 "metadata": {"example.org": {"n": 900719925474099312345}}})
    caps = (200, JSON, VERSION, CAPS)

    def check(argv, path=None, body=None, exit_code=0, media=JSON, status=200,
              bootstrap=(root, caps), page=False):
        server.answers = list(bootstrap)
        targets = [("", JSON), ("-/capabilities", JSON)][:len(bootstrap)]
        if path is not None:
            server.answers.append((status, media, VERSION, body))
            targets.append((path, media if media == "text/markdown" else PAGE if page else JSON))
        expected = server.answers[-1][-1] if server.answers else None
        if argv == ["scope"] and exit_code == 0:
            expected = {"service": root[-1], "capabilities": caps[-1]}
        server.trace = []
        result = subprocess.run([sys.argv[1], "--rc811", "--remote", base, *argv],
                                capture_output=True, timeout=8)
        assert result.returncode == exit_code, (argv, result)
        assert not server.answers and server.trace == [
            (mount + "/" + p, [VERSION], [accept]) for p, accept in targets
        ], (argv, server.trace)
        if exit_code in (1, 5):
            assert not result.stdout
        elif media == "text/markdown":
            assert result.stdout == expected
        else:
            assert json.loads(result.stdout) == expected

    check(["scope"])
    check(["scope"], exit_code=5, bootstrap=((200, JSON, VERSION, {"version": "0.2.3"}),))
    denied = {"status": 401, "code": "unauthenticated", "title": "Credentials required",
              "retry": "after-state-change", "type": "tag:bdp.dev,2026:problem/unauthenticated"}
    check(["scope"], exit_code=4, bootstrap=(root, (401, "application/problem+json", VERSION, denied)))
    check(["scope"], exit_code=5, bootstrap=(root, (200, JSON, "0.2.3", CAPS)))
    for name in ("types", "operations"):
        check([name], "-/" + name, [])
    check(["show", "a/one"], "a/one", ROW)
    for prefix in [True, False]:
        def formatted(action, fmt):
            flag = ["--output-format", fmt]
            return flag + action if prefix else action + flag
        check(formatted(["show", "a/one"], "json"), "a/one", ROW)
        check(formatted(["list", "--page-size", "1"], "page"), "-/list?bdp-page-size=1",
              {"items": [ROW]}, media=PAGE, page=True)
        check(formatted(["show", "a/one"], "page"), exit_code=1, bootstrap=())
    check(["--output-format=page", "list", "--output-format=json"], exit_code=1, bootstrap=())
    check(["list", "--output-mode", "json"], exit_code=1, bootstrap=())
    check(["--output-format", "json", "list", "--output-format", "json"], exit_code=1, bootstrap=())
    versioned = dict(CAPS, scope=dict(CAPS["scope"], revisionModel="versioned",
                                    idModel="permanent", provenance=True))
    pin = "x+y z@r"
    pinned = dict(ROW, id={"id": "a/one", "rev": pin})
    foreign = "https://other.invalid/store/"
    for scope, code in [(None, 0), (base, 0), (base + "other/", 5), (foreign, 5), ("uri", 5)]:
        local = dict(ROW, id=dict(ROW["id"], scope=scope))
        check(["show", "a/one"], "a/one", local, code)
        check(["list"], "-/list", [local], code)
        check(["show", "a/one@" + pin], "a/one?revision=x%2By%20z%40r",
              dict(pinned, id=dict(pinned["id"], scope=scope)), code,
              bootstrap=(root, (200, JSON, VERSION, versioned)))
    for value, code in [(pinned, 0), (dict(pinned, retired=True, body=None), 0), (ROW, 5)]:
        check(["show", "a/one@" + pin], "a/one?revision=x%2By%20z%40r", value,
              code, bootstrap=(root, (200, JSON, VERSION, versioned)))
    check(["list", "--include-system", "--limit", "0"],
          "-/list?includeSystem=true&limit=0", [ROW])
    check(["list"], "-/list", [ROW, dict(ROW, body=None)], 5)
    check(["list"], "-/list", [ROW], 5, PAGE)
    for bad in ({"type": "Note", "id": ROW["id"]}, dict(ROW, body=None),
                dict(ROW, id={"id": "a/one", "rev": None})):
        check(["show", "a/one"], "a/one", bad, 5)
    for val in (False, 0, {"k": None}):
        check(["show", "a/one"], "a/one", dict(ROW, body=val))
    for invalid in ("-", "a/..", "a@", "a//b"):
        check(["show", invalid], exit_code=1, bootstrap=())
    check(["list"], exit_code=5, bootstrap=((200, JSON, VERSION, {"version": "0.2.3"}),))
    check(["list"], exit_code=5, bootstrap=((200, JSON, "0.2.3", root[-1]),))
    check(["list"], exit_code=5, bootstrap=(root, (200, JSON, VERSION, {})))
    link = base + "-/pages/p%2Fq?k=a+b"
    check(["list", "--page-size", "1"], "-/list?bdp-page-size=1",
          {"items": [ROW], "next": link}, media=PAGE, page=True)
    system = dict(ROW, id={"id": "sys/a"})
    def front(v):
        return ("---\n" + json.dumps(v) + "\n---\n").encode()
    for control, prose, code in [
        ({"bodyOmitted": True}, b"", 5),
        ({"bodyProperty": "%40~"}, b"  x\r\n---\n ", 0),
        ({"bodyProperty": "type"}, b"", 0),
        ({"bodyProperty": "$bdp", "fields": {"$bdp": 1}}, b"", 5),
    ]:
        doc = {"$bdp": dict({"id": ROW["id"]}, **control), "type": "Note"}
        check(["show", "a/one", "--output-format=markdown"], "a/one",
              front(doc) + prose, code, "text/markdown")
    for row, profile, code in [
        (pinned, CAPS, 5), (ROW, versioned, 5),
        (dict(ROW, id={"id":"a/one","rev":""}), versioned, 5),
        (dict(ROW, id={"id":"a/one","rev":None}), versioned, 5),
        (dict(ROW, id={"id":"a/one","rev":None}), CAPS, 5),
        (dict(ROW, storageClass="intrinsic"), versioned, 0),
        (pinned, versioned, 0), (ROW, CAPS, 0)
    ]:
        boot = (root,(200,JSON,VERSION,profile))
        for argv, path, doc, md in [
            (["show", "a/one"], "a/one", row, dict(row["body"], type=row["type"],
                **{"$bdp":{k:v for k,v in row.items() if k not in ("body","type")}})),
            (["list"], "-/list", [row], {"items":[row]}),
            (["page", link], "-/pages/p%2Fq?k=a+b", {"items":[row]}, {"items":[row]})
        ]:
            is_page = argv[0] == "page"
            check(argv,path,doc,code,PAGE if is_page else JSON,bootstrap=boot,page=is_page)
            check(argv+["--output-format=markdown"],path,front(md),code,"text/markdown",bootstrap=boot)
    for rows in [[ROW, ROW], [system]]:
        check(["list"], "-/list", rows,5)
        check(["list","--output-format=markdown"], "-/list",front({"items":rows}),5,"text/markdown")
    check(["list","--include-system"], "-/list?includeSystem=true", [system])
    check(["page",link], "-/pages/p%2Fq?k=a+b", {"items":[system]},media=PAGE,page=True)
    check(["page",link], "-/pages/p%2Fq?k=a+b", {"items":[ROW,ROW]},5,PAGE,page=True)
    check(["page", link], "-/pages/p%2Fq?k=a+b", {"items": []}, media=PAGE, page=True)
    # Only List continuations are exposed by this command. An empty List
    # page must end the walk, even when the next URL is otherwise valid.
    for argv, path in [(["list", "--page-size", "2"], "-/list?bdp-page-size=2"),
                       (["page", link], "-/pages/p%2Fq?k=a+b")]:
        check(argv, path, {"items": []}, media=PAGE, page=True)
        check(argv, path, {"items": [ROW], "next": base + "-/pages/b"}, media=PAGE, page=True)
        check(argv, path, {"items": [], "next": base + "-/pages/b"}, 5, PAGE, page=True)
    two = [ROW, dict(ROW, id={"id": "b"})]
    check(["list", "--limit", "1"], "-/list?limit=1", two, 5)
    for limit, size in [(1, 1), (1, 2), (2, 1), (0, 1)]:
        check(["list", "--limit", str(limit), "--page-size", str(size)],
              f"-/list?limit={limit}&bdp-page-size={size}", {"items": two}, 5, PAGE, page=True)
    check(["list", "--limit", "1", "--page-size", "1"], "-/list?limit=1&bdp-page-size=1",
          {"items": [ROW], "next": link}, 5, PAGE, page=True)
    capped = dict(CAPS, pages={"maxPageSize": 1, "minLifetimeSeconds": 300})
    check(["list", "--page-size", "2"], "-/list?bdp-page-size=2", {"items": two},
          5, PAGE, bootstrap=(root, (200, JSON, VERSION, capped)), page=True)
    check(["list", "--limit", "0", "--page-size", "2"], "-/list?limit=0&bdp-page-size=2",
          {"items": two}, media=PAGE, page=True)
    for bad in ("-/pages/a/b", "../-/pages/x", "-/pages/x#frag"):
        check(["page", base + bad], exit_code=5)
    problem = {"status": 404, "retry": "after-state-change", "title": "Missing",
               "type": "tag:bdp.dev,2026:problem/resource-not-found", "code": "resource-not-found"}
    check(["show", "missing"], "missing", problem, 4, "application/problem+json", 404)
    history = dict(versioned, intrinsics=dict(CAPS["intrinsics"], revisions={}))
    first = dict(ROW, id={"id": "a/one", "rev": "before"})
    last = dict(first, id={"id": "a/one", "rev": "last"}, body=None, retired=True)
    route = "a/one/-/revisions"
    step = route + "?after=opaque&limit=1"
    for initial, link, second, code in [
        (dict(first, id=dict(first["id"], scope=foreign)), base + step, None, 5),
        (first, base + step, [dict(ROW, id={"id": "a/one", "rev": "next", "scope": foreign})], 5),
        (dict(first, id=dict(first["id"], scope=None)), base + step,
         [dict(last, id=dict(last["id"], scope=None))], 0),
    ] + [(first, *case) for case in [
        (base + step, [last], 0), (mount + "/" + step, [first], 5),
        ("?after=opaque&limit=1", problem, 4),
        (base + "b/-/revisions?after=x", None, 5),
        (base + route + "?limit=1", None, 5),
        ("http://127.0.0.1:1/" + step, None, 5)
    ]]:
        server.trace = []
        server.answers = [root, (200, JSON, VERSION, history),
                          (200, JSON, VERSION, [initial], f'<{link}>; rel="next"')]
        paths = ["", "-/capabilities", route]
        if second is not None:
            paths.append(step)
            server.answers.append((404, "application/problem+json", VERSION, problem)
                                  if second == problem else (200, JSON, VERSION, second))
        run = subprocess.run([sys.argv[1], "--rc811", "--remote", base,
                              "revisions", "a/one"], capture_output=True, timeout=10)
        assert run.returncode == code and not server.answers, (link, run, server.trace)
        assert [v[0] for v in server.trace] == [mount + "/" + x for x in paths]
        if code == 5:
            assert not run.stdout
        else:
            assert json.loads(run.stdout) == (problem if code else [initial, *second])
    changes = dict(versioned, intrinsics=dict(CAPS["intrinsics"], changes={"sse": False}))
    for args in (["--after", "1"], ["--epoch", "bad!"], ["--limit", "0"]):
        check(["changes", *args], exit_code=1, bootstrap=())
    check(["changes"], exit_code=5)
    event = {"kind": "created", "subject": first["id"], "representation": first,
             "transaction": "tx", "lastInTransaction": True, "epoch": "one",
             "ordinal": 3, "at": "2026-01-02T00:00:00Z"}
    def line(**kwargs):
        return json.dumps(dict(event, **kwargs)).encode() + b"\n"

    def changes_case(data, code, epochs=("one",), framing=0, args=(), query="", media="application/jsonl"):
        headers = [("BDP-Change-Epoch", e) for e in epochs]
        if framing is not None:
            headers.append(("Content-Length", str(len(data) + framing)))
        server.trace = []
        server.answers = [root, (200, JSON, VERSION, changes), (200, media, VERSION, data, *headers)]
        result = subprocess.run([sys.argv[1], "--rc811", "--remote", base, "changes", *args],
                                capture_output=True, timeout=8)
        assert result.returncode == code and result.stdout == (data if code == 0 else b""), result
        assert not server.answers and len(server.trace) == 3
        assert server.trace[-1] == (mount + "/-/changes" + query, [VERSION], ["application/jsonl"])

    changes_case(b"", 0)
    changes_case(line(subject=dict(first["id"], scope=None)), 0)
    changes_case(line(subject=dict(first["id"], scope=base)), 0)
    changes_case(line(representation=dict(first, id=dict(first["id"], scope=foreign))), 5)
    changes_case(line().replace(b'"ordinal": 3', b'"ordinal": 2,"ordinal": 3'), 5)
    changes_case(line(), 0, args=["--after", "0"], query="?after=0")
    changes_case(line(), 0, args=["--epoch", "one", "--after", "2"], query="?epoch=one&after=2")
    changes_case(line(), 5, args=["--epoch", "one", "--after", "3"], query="?epoch=one&after=3")
    changes_case(line(), 5, args=["--epoch", "other"], query="?epoch=other")
    changes_case(line()+line(ordinal=4), 5, args=["--limit", "1"], query="?limit=1")
    for epochs in ((), ("one","one"), ("bad!",)):
        changes_case(b"", 5, epochs=epochs)
    for framing in (None, 1):
        changes_case(line(), 5, framing=framing)
    changes_case(line(), 5, media=JSON)
    for bad in (line()[:-1], line(ordinal=4,epoch="two"), line(ordinal=4,kind="other"),
                line(ordinal=4,subject=dict(first["id"],scope=foreign)), line(),
                line(ordinal=4,representation=pinned), b'{"kind":"created","kind":"created"}\n'):
        changes_case(line()+bad, 5)
    backups = dict(changes, intrinsics=dict(changes["intrinsics"], export={"history": False}))
    opening = {"kind": "export-begin", "scope": base, "cursor": "snap",
               "metadata": {"custom": [False, None]}, "changeEpoch": "one", "changeOrdinal": 7}
    end = {"kind": "export-end", "count": 1, "metadata": {"custom": "é"}}

    def backup(rows, code, *links, explicit=False, cut=False):
        data = b"".join(json.dumps(v, ensure_ascii=False).encode() + b"\n" for v in rows)
        server.trace = []
        server.answers = [root, (200, JSON, VERSION, backups),
                          (200, "Application/JsonL", VERSION, data,
                           ("Content-Length", str(len(data)+int(cut))), *(("Link", s) for s in links))]
        flags = ["--history=false"] if explicit else []
        run = subprocess.run([sys.argv[1], "--rc811", "--remote", base, "export", *flags],
                             capture_output=True, timeout=10)
        assert run.returncode == code and run.stdout == (data if code == 0 else b""), run
        assert len(server.trace) == 3 and not server.answers
        assert server.trace[-1] == (mount + "/-/export" + ("?history=false" if explicit else ""),
                                    [VERSION], ["application/jsonl"])

    valid = [opening, first, end]
    backup(valid, 0)
    backup(valid, 0, "<other>; rel=alternate", explicit=True)
    backup(valid, 0, '<a,b>; title="copy, v1; rel=next"; rel=alternate')
    backup(valid, 5, '<a,b>; title="copy, v1"; rel=alternate, <page>; rel=next')
    backup(valid, 5, "<other>; rel=alternate", '<?after=x>; REL="other next"')
    backup(valid, 5, cut=True)
    for invalid in (valid[:-1], valid+[end], [opening, first, dict(end, count=2)],
                    [opening, first, first, dict(end, count=2)], [opening, last, end]):
        backup(invalid, 5)
    for key in ("changeEpoch", "changeOrdinal", "both"):
        missing = dict(opening)
        for name in ("changeEpoch", "changeOrdinal"):
            if key in (name, "both"):
                del missing[name]
        backup([missing, first, end], 5)
    print(base, "passed")


with HTTPServer(("127.0.0.1", 0), Handler) as listener:
    thread = threading.Thread(target=listener.serve_forever, daemon=True)
    thread.start()
    try:
        for prefix in ("", "/v-bdp"):
            exercise(listener, prefix)
    finally:
        listener.shutdown()
        thread.join()
