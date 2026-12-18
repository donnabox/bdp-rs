"""Loopback-only GitHub provider exercise for BDP #971. No credentials required."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from http.client import HTTPConnection, RemoteDisconnected
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from threading import Event, Lock, Thread
from time import perf_counter, sleep
from urllib.parse import parse_qs, urlsplit
import json
import os
import subprocess
import sys
import tempfile

if not __debug__:
    sys.exit("Run without -O so checks execute")
artifacts = subprocess.check_output(["cargo", "test", "--locked", "-p", "bdp-trackers", "--example",
                                     "tracker", "--no-run", "--message-format=json"], text=True)
binary, = [a["executable"] for a in map(json.loads, artifacts.splitlines()) if a.get("executable")]


rc6 = os.environ.get("BDP_RC6") == "1"
core_authority = dict(scope="uri", id="https://pkg.gastownhall.dev/core",
                      rev="3cba332cfb16603cc965bd49fcd5eb4846c8948c" if rc6 else "71e0cc743517af5233f83bbafad309e82c92ad11")


class API(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def send(self, data, status=200, more=False):
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        if more:
            self.send_header("Link", '<' + origin + '/next>; rel="next"')
        self.end_headers()
        self.wfile.write(json.dumps(data).encode())

    def row(self, n):
        row = dict(db[n], repository_url=origin + "/repos/" + repo["full_name"],
                   html_url=f"https://example.invalid/{repo['full_name']}/issues/{n}")
        if n == getattr(self.server, "omit_body", None):
            del row["body"]
        return row

    def edge_route(self):
        rest = urlsplit(self.path).path.split("/issues/")
        if len(rest)!=2:
            return None
        parts = rest[1].split("/")
        if len(parts)<2:
            return None
        name = {"dependencies":"Blocks","sub_issue":"ParentChild","sub_issues":"ParentChild"}.get(parts[1],parts[1])
        return int(parts[0]),name

    def do_GET(self):
        if pair := self.edge_route():
            if getattr(self.server, "delay", 0):
                with self.server.lock:
                    self.server.active += 1
                    self.server.peak = max(self.server.peak, self.server.active)
                    self.server.calls += 1
                try:
                    sleep(self.server.delay)
                finally:
                    with self.server.lock:
                        self.server.active -= 1
            if pair == getattr(self.server, "fail_edge", None):
                return self.send({}, 503)
            if pair[1]=="parent":
                parents=[src for src,k,dst in edges if k=="ParentChild" and dst==pair[0]]
                return self.send(self.row(parents[0])) if parents else self.send({},404)
            if urlsplit(self.path).path.endswith("/dependencies/blocking"):
                return self.send([self.row(src) for src,k,dst in edges if k=="Blocks" and dst==pair[0]])
            return self.send([self.row(dst) for src,typ,dst in edges if (src,typ)==pair])
        path = urlsplit(self.path)
        if path.path == "/repositories/77":
            return self.send(repo)
        issues = "/repos/" + repo["full_name"] + "/issues"
        if path.path == "/repos/"+repo["full_name"]+"/labels":
            return self.send([dict(name=n) for n in ["preserved","status::blocked","bug"]])
        if path.path == issues:
            assert parse_qs(path.query)["state"] == ["all"]
            query = parse_qs(path.query)
            since = query.get("since", [None])[0]
            page = int(query["page"][0])
            self.server.queries.append((since,page))
            if page == self.server.fail_page:
                return self.send({}, 503)
            rows = [self.row(n) for n in sorted(db) if n not in hidden]
            if since:
                # Native GitHub is exclusive. Fractions in the previous
                # second can still reach the provider's exact postfilter.
                rows = [r for r in rows if r["updated_at"][:-1] > since[:-1]]
            if getattr(self.server, "repeat_row", False):
                rows.append(dict(rows[0], title="Later page"))
            size = self.server.page_size or 100
            return self.send(rows[(page-1)*size:page*size], more=len(rows)>page*size)
        if path.path.startswith(issues + "/"):
            n = int(path.path.split("/")[-1])
            if n in db and n not in hidden:
                return self.send(self.row(n))
        self.send({}, 404)

    def mutate(self):
        issues = "/repos/" + repo["full_name"] + "/issues"
        fields = json.loads(self.rfile.read(int(self.headers.get("Content-Length",0))) or b"{}")
        if pair := self.edge_route():
            ident = fields.get("issue_id") or fields.get("sub_issue_id") or int(self.path.split("/")[-1])
            dst, = [n for n in db if db[n]["id"]==ident]
            edge = (*pair,dst)
            if self.command=="POST":
                assert edge not in edges
                edges.add(edge)
            else:
                assert self.command=="DELETE"
                edges.remove(edge)
            return self.send(self.row(dst))
        if self.command == "POST":
            assert self.path == issues
            n = max(db) + 1
            db[n] = issue(n, fields["title"])
        else:
            n = int(self.path.split("/")[-1])
            assert self.path == issues + "/" + str(n)
        writes.append((self.command, n))
        if "labels" in fields:
            fields["labels"]=[dict(name=n) for n in fields["labels"]]
        if "assignees" in fields:
            fields["assignees"] = [dict(login=u) for u in fields["assignees"]]
        db[n].update(fields)
        if fields.get("title") == "Overlap":
            started.set()
            assert resume.wait(8)
        if fields.get("title") == "Lost":
            self.close_connection = True
            return
        self.send(self.row(n), 201 if self.command == "POST" else 200)

    do_DELETE = do_PATCH = do_POST = mutate


def issue(n, title, **extra):
    return dict(id=4000+n, number=n, title=title, body="Text", labels=[dict(name="preserved")],
                updated_at="2026-01-01T00:00:00Z", **{"state": "open", **extra})


def exchange(url, path, body=None, etag=None):
    c = HTTPConnection("127.0.0.1", urlsplit(url).port, timeout=60 if "--measure" in sys.argv else 10)
    headers = {"Content-Type": "application/json"}
    if etag:
        headers["If-None-Match"] = etag
    try:
        c.request("GET" if body is None else "POST", path,
                  None if body is None else json.dumps(body), headers)
        r = c.getresponse()
        if r.status == 200 and body is None and path in ("/42", "/sys/capabilities"):
            assert r.headers.get_all("Link") == [f'<{url}>; rel="service"']
        return dict(status=r.status, body=json.loads(r.read() or b"null")), r.getheader("ETag")
    finally:
        c.close()


class DropReply(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        trace["first"], _ = exchange(self.server.target, self.path, data)
        self.close_connection = True


class DoubleServer(ThreadingHTTPServer):
    # Keep the listen backlog above the provider's relationship request bound.
    request_queue_size = 64


@contextmanager
def local(handler):
    with DoubleServer(("127.0.0.1", 0), handler) as server:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield server, f"http://127.0.0.1:{server.server_port}"
        finally:
            server.shutdown()
            thread.join()


@contextmanager
def provider():
    env = dict(PATH=os.environ["PATH"], FIXTURE_JOURNAL=journal, FIXTURE_PORT=str(api.server_port))
    if rc6:
        env["BDP_RC6"] = "1"
    with subprocess.Popen([binary, "serve_fixture", "--ignored", "--nocapture"],
                          env=env, stdout=subprocess.PIPE, text=True) as p:
        try:
            for line in p.stdout:
                if "FIXTURE http://" in line:
                    url = line.split("FIXTURE ")[1].strip()
                    break
            else:
                raise RuntimeError("provider failed to start")
            descriptor = exchange(url, "/")[0]["body"]
            assert descriptor["scope"] == trace["expectedScope"]
            assert descriptor["base"] == url
            assert exchange(url, "/sys/capabilities")[0]["status"] == 200
            trace.setdefault("discovery", descriptor)
            ops = exchange(url, "/-/operations")[0]["body"]
            paths = {m["body"]["memberName"]: "/" + m["id"]["id"] + "/-/call"
                     for m in ops if m["body"].get("packageAuthority") == core_authority}
            assert set(paths) == {"create", "update", "list", "show"}
            yield url, paths
        finally:
            p.terminate()
            p.wait(timeout=10)


def request(key, **arguments):
    return dict(arguments=arguments, idempotencyKey=key)


def invoke(service, op, req, expected=200):
    url, paths = service
    result = exchange(url, paths[op], req)[0]
    assert result["status"] == expected, (op, expected, result)
    return result


def create(title, key):
    return request(key, type="github/issue", body=dict(title=title))


def update(key, **values):
    return request(key, target={"id":"42"}, body=dict(kind="merge", value=values))


def exercise_edges(url):
    catalog = exchange(url, "/-/operations")[0]["body"]
    paths = {m["body"]["memberName"]: "/" + m["id"]["id"] + "/-/call" for m in catalog
             if "stdlib" in m["body"].get("packageAuthority",{}).get("id","")}
    for kind in ("Blocks","ParentChild","Related","Duplicates"):
        def run(op,key,status=200,**args):
            r=invoke((url, paths),"relationship/"+op,request(kind+key,**args),status)
            if status==200:
                return r["body"]["outcome"]["value"]
        args = dict(source={"id":"42"},target={"id":"43"},type="issue/"+kind)
        run("create","foreign",501,**dict(args,target={"id":"43","scope":"elsewhere"}))
        run("create","pinned",501,**dict(args,target={"id":"43","rev":"1"}))
        r=run("create","create",**args)
        assert edges=={(42,kind,43)}
        assert r["body"]==dict(source=args["source"],target=args["target"])
        assert run("list","list")==[r]
        assert run("show","show",target=r["id"])==r
        assert run("delete","preview",target=r["id"])["dryRun"]
        run("delete","guard",501,ifRevision="1",dryRun=False,target=r["id"])
        run("delete","null",501,dryRun=None,target=r["id"])
        assert edges=={(42,kind,43)}
        assert not run("delete","unlink",target=r["id"],dryRun=False)["dryRun"]
        assert not edges
        assert run("create","create",**args)==r and not edges
        assert run("list","empty")==[]
        run("show","missing",404,target=r["id"])
    print("PASS four relationship kinds, installed calls, guards, preview, explicit deletion and replay")


def exercise():
    with provider() as first:
        url, paths = first
        rows = invoke(first, "list", request("read"))["body"]["outcome"]["value"]
        assert sorted((r["body"]["id"], r["body"]["state"]) for r in rows if r["type"]=="github/issue") == [(4042,"open"),(4043,"closed")]
        assert [r["body"]["body"] for r in rows if r["type"]=="github/issue"] == ["Text", "Text"]
        if rc6:
            assert rows == exchange(url, "/-/list")[0]["body"]
            rows = [r for r in rows if r["storageClass"] != "intrinsic"]
        assert len(rows)==3 and any(r["type"]=="github/pull-request" for r in rows)
        for r in rows:
            if r["type"]=="github/issue":
                b=r["body"]
                assert b["native"]["state"]==b["status"] and b["description"]=="Text"
                assert b["labels"]==["preserved"] and "priority" not in b
        if rc6:
            assert not any(m["body"]["memberName"].startswith("relationship/") for m in exchange(url, "/-/operations")[0]["body"])
        else:
            exercise_edges(url)
        before, tag = exchange(url, "/42")
        assert tag and exchange(url, "/42", etag=tag)[0]["status"] == 304
        for title in ("External", "External again"):
            db[42]["title"] = title
            after, changed = exchange(url, "/42", etag=tag)
            assert changed != tag and after["body"]["body"]["title"] == title
            tag = changed
        assert before["body"]["body"]["updated_at"] == after["body"]["body"]["updated_at"]
        db[42]["title"] = "Draft"
        assert exchange(url, "/-/list?limit=1")[0]["body"][0]["id"]["id"] == "42"
        db[41] = issue(41,"Behind")
        ids = lambda suffix: {r["id"]["id"] for r in exchange(url,"/-/list"+suffix)[0]["body"]}
        assert "41" not in ids("?after=42") and "41" in ids("")
        hidden.add(43)
        assert exchange(url,"/43")[0]["status"] == 404 and "43" not in ids("")
        hidden.clear()
        assert exchange(url,"/43")[0]["status"] == 200
        repo["full_name"] = "org/renamed"
        renamed = exchange(url, "/42")[0]["body"]["body"]
        assert renamed["id"] == 4042 and renamed["html_url"] != before["body"]["body"]["html_url"]
        repo.update(id=78,full_name="org/original")
        assert exchange(url,"/42")[0]["status"] == 503
        repo.update(id=77,full_name="org/renamed")
        for case, title in [("match","Draft"),("race","Concurrent")]:
            req = update(case,title="Ready")
            req["arguments"]["precondition"] = [dict(kind="compare",field=["body","title"],op="eq",value="Draft")]
            trace[case+"Request"] = req
            db[42]["title"] = title
            trace[case] = invoke(first,"update",req,501)
            trace["after"+case.title()] = db[42]["title"]
            assert db[42]["title"] == title and not writes
        print("PASS discovery, both states, PR exclusion by type, same-second edits, live boundary, visibility, rename, replacement, guard refusals")
        trace["create"] = create("Original","new")
        with local(DropReply) as (proxy, addr):
            proxy.target = url
            try:
                exchange(addr, paths["create"],trace["create"])
            except RemoteDisconnected:
                pass
            else:
                raise AssertionError("proxy delivered a reply")
        assert writes == [("POST",45)]
        db[45]["title"] = "Modified externally"
        close = update("close", state="closed")
        closed = invoke(first,"update",close)
        assert db[42]["state"] == "closed" and db[42]["labels"] == [dict(name="preserved")]
        db[42]["state"] = "open"
    with provider() as second:
        trace["retryRequest"] = dict(idempotencyKey="new", arguments=dict(body=dict(title="Original"), type="github/issue"))
        trace["retry"] = invoke(second,"create",trace["retryRequest"])
        trace["createdCount"] = sum(method=="POST" for method,_ in writes)
        assert trace["first"] == trace["retry"] and trace["createdCount"] == 1
        assert invoke(second,"update",close)==closed and db[42]["state"]=="open"
        assert invoke(second,"create",create("Changed","new"),400)["body"]["code"] == "invalid-parameter"
        changed = create("Original","new")
        changed["arguments"]["body"]["body"] = None
        invoke(second,"create",changed,400)
        invoke(second,"create",dict(trace["create"], metadata={}),400)
        invoke(second,"update",update("new",title="Other"),400)
        repo["permissions"]["push"] = False
        invoke(second,"create",trace["create"],403)
        invoke(second,"update",close,403)
        repo["permissions"]["push"] = True
        assert len(writes)==2
        for op, req in lost:
            invoke(second,op,req,503)
    with provider() as third, provider() as fourth:
        for op, req in lost:
            unknown = invoke(third,op,req,503)["body"]
            assert unknown["code"]=="temporarily-unavailable" and "outcome" not in unknown
            invoke(third,op,dict(req, metadata={}),400)
        assert writes==[("POST",45),("PATCH",42),("POST",46),("PATCH",42)]
        overlap=create("Overlap","overlap")
        with ThreadPoolExecutor() as pool:
            work=pool.submit(invoke,third,"create",overlap)
            try:
                assert started.wait(5)
                invoke(fourth,"create",overlap,503)
                invoke(fourth,"create",create("Changed","overlap"),400)
            finally:
                resume.set()
            assert work.result()==invoke(fourth,"create",overlap)
        assert writes[-1]==("POST",47) and len(writes)==5
        print("PASS lost client reply, restart, changed context, revoked rights, lost upstream replies, two-process overlap",writes)


issue_authority = dict(scope="uri", id="https://pkg.gastownhall.dev/issue",
                       rev="7d581486a0f4aea5fe69a1b78128886891479a3e")


def measure_inventory():
    db.clear()
    db.update({i: issue(i, f"Row {i}") for i in range(1, 102)})
    api.lock = Lock()
    api.active = api.peak = api.calls = 0
    api.delay = 0.300
    with provider() as (url, _):
        members = exchange(url, "/-/operations")[0]["body"]
        path, = ["/" + m["id"]["id"] + "/-/call" for m in members
                 if m["body"].get("packageAuthority") == issue_authority
                 and m["body"]["memberName"] == "sync/fetchIssues"]
        start = perf_counter()
        result = exchange(url, path, request("measure"))[0]
        elapsed = perf_counter() - start
        assert result["status"] == 200
        rows = result["body"]["outcome"]["value"]
        assert [r["ref"]["id"] for r in rows] == [str(i) for i in sorted(db)]
        assert api.queries == [(None, 1), (None, 2)]
        assert api.calls == 4 * len(db) and not writes
        print(json.dumps(dict(rows=len(rows), pages=len(api.queries), delay_ms=300,
                              requests=api.calls, peak=api.peak, seconds=round(elapsed, 3))))


def exercise_since(folder):
    stamp = "2026-01-01T00:00:00Z"
    earlier = "2025-12-31T23:59:59Z"
    later = "2026-01-01T00:00:01Z"
    with provider() as (url, _):
        members = [m for m in exchange(url, "/-/operations")[0]["body"]
                   if m["body"].get("packageAuthority") == issue_authority]
        paths = {m["body"]["memberName"].split("/")[-1]: "/" + m["id"]["id"] + "/-/call"
                 for m in members}
        assert len(paths) == 4
        lists = next(m["body"] for m in members if m["body"]["memberName"]=="sync/fetchIssues")
        assert lists["limits"]["since"] is True
        assert [(p["name"], p["required"]) for p in lists["signature"]["parameters"]] == [("since", False)]
        if folder:
            folder.mkdir(exist_ok=False)
            (folder/"discovery.json").write_text(json.dumps(dict(
                descriptor=exchange(url,"/")[0]["body"],operations=members),indent=2))

        def run(name, key, expected=200, capture=None, **args):
            req = request("since-"+key, **args)
            reply = invoke((url, paths), name, req, expected)["body"]
            if expected != 200:
                assert isinstance(reply, dict) and "outcome" not in reply and "value" not in reply
                if expected == 503:
                    assert reply["code"] == "temporarily-unavailable"
                if expected == 400:
                    assert reply["code"] == "invalid-parameter"
                return
            assert reply["outcome"]["kind"] == "success"
            if capture and folder:
                (folder/(capture+".json")).write_text(json.dumps(dict(request=req,reply=reply),indent=2))
            return reply["outcome"]["value"]

        def walk(key, **kwargs):
            return run("fetchIssues", key, **kwargs)

        api.queries.clear()
        for i,bad in enumerate([None, 1, True, {}, "", "2026-01-01", stamp.lower(),
                                "0000-01-01T00:00:00Z", "2025-02-29T00:00:00Z",
                                "2026-01-01T24:00:00Z", "2026-01-01T00:00:60Z",
                                "2026-01-01T00:00:00.0Z", "2026-01-01T00:00:00+00:00",
                                stamp+" "]):
            walk("invalid-"+str(i), expected=400, since=bad)
        assert api.queries == []
        api.page_size = 1
        full = walk("full",capture="fetchIssues")
        assert [v["ref"]["id"] for v in full]==["42","43"]
        assert api.queries == [(None,1),(None,2),(None,3)]
        api.queries.clear()
        assert walk("exact",capture="inclusive",since=stamp) == full
        assert api.queries == [(earlier,1),(earlier,2),(earlier,3)]
        assert walk("unchanged",since=stamp) == full
        assert walk("later",since=later) == [] and api.queries[-1]==(stamp,1)
        assert walk("floor",since="0001-01-01T00:00:00Z")==full
        assert api.queries[-1]==(None,3)
        api.repeat_row = True
        repeated = walk("duplicate",since=stamp)
        assert len(repeated)==2 and repeated[0]["fields"]["title"]=="Later page"
        api.repeat_row = False
        api.fail_page = 2
        walk("failed-page",expected=503,since=stamp)
        assert api.queries[-1]==(earlier,2)
        walk("failed-full",expected=503)
        api.fail_page = None
        assert walk("retry",since=stamp) == full
        api.page_size = None
        assert not writes

        point = run("fetchIssue","point",target={"id":"42"},capture="fetchIssue")
        assert point == full[0] and point["updatedAt"] == stamp
        assert point["fields"]["description"] == "Text"
        api.omit_body = 42
        run("fetchIssue","missing",503,target={"id":"42"})
        walk("missing-full",expected=503)
        walk("missing-since",expected=503,since=stamp)
        run("updateIssue","missing-before-write",503,target={"id":"42"},fields={"title":"No"})
        assert not writes and db[42]["body"] == "Text"
        api.omit_body = None
        assert run("fetchIssue","restored",target={"id":"42"}) == point
        db[42]["body"] = None
        assert run("fetchIssue","null",target={"id":"42"})["fields"]["description"] is None
        assert walk("null-list",since=stamp)[0]["fields"]["description"] is None
        db[42]["body"] = "Text"
        print("PASS missing native body refused, nonempty text retained, explicit null observed")

        # More than one buffer of eligible rows, split across three pages.
        for n in range(45, 52):
            db[n] = issue(n, f"Row {n}")
        api.page_size = 4
        api.lock = Lock()
        api.active = api.peak = api.calls = 0
        api.delay = 0.050
        with ThreadPoolExecutor(max_workers=2) as pool:
            first = pool.submit(walk, "overlap-full")
            second = pool.submit(walk, "overlap-since", since=stamp)
            complete = first.result()
            assert complete == second.result()
        assert [r["ref"]["id"] for r in complete] == [str(n) for n in sorted(db) if n != 44]
        assert api.active == 0 and api.calls == 2 * 4 * len(complete)
        assert 4 < api.peak <= 16, api.peak
        api.delay = 0
        api.fail_edge = (51, "parent")
        walk("late-failure", expected=503)
        walk("late-since-failure", expected=503, since=stamp)
        api.fail_edge = None
        api.omit_body = 51
        walk("late-invalid-row", expected=503)
        api.omit_body = None
        assert walk("after-failure") == complete and not writes
        print("PASS concurrent full and incremental walks, peak", api.peak,
              "late failures rejected without partial results, complete retry")
        for n in range(45, 52):
            del db[n]
        api.page_size = None
        db[42]["updated_at"] = "2025-12-31T23:59:59.999Z"
        assert walk("fraction",since=stamp) == full[1:]
        assert walk("rounded")[0]["updatedAt"] == earlier
        db[42]["updated_at"] = None
        walk("unknown-time",expected=503)
        db[42]["updated_at"] = stamp
        db[42]["title"] = "Same second"
        assert walk("edit",since=stamp)[0]["fields"]["title"] == "Same second"
        created = run("createIssue","create",capture="createIssue",
                      fields={"title":"Synthetic","labels":["bug"],"assignee":"fixture-owner"})
        assert created["updatedAt"]==stamp and created["fields"]["assignee"]=="fixture-owner"
        assert created["fields"]["labels"]==["bug"]
        changed = run("updateIssue","clear",capture="updateIssue",target=created["ref"],
                      fields={"assignee":None,"labels":[]})
        assert changed["fields"]["assignee"] is None and changed["fields"]["labels"]==[]
        assert changed["updatedAt"]==stamp and changed in walk("after-edit",since=stamp)
        assert len(writes)==2
    print("PASS full and incremental native queries, tied timestamps, 14 invalid bounds, page failures, labels and assignee")


def exercise_sync():
    def routes(url):
        members = exchange(url, "/-/operations")[0]["body"]
        ops = {m["body"]["memberName"].split("/")[-1]: "/" + m["id"]["id"] + "/-/call"
               for m in members if m["body"].get("packageAuthority") == issue_authority}
        assert set(ops) == {"fetchIssue", "fetchIssues", "createIssue", "updateIssue"}
        return url, ops

    def call(name, key, status=200, **args):
        result = invoke(service, name, request("four-"+key, **args), status)["body"]
        if status != 200:
            assert "outcome" not in result
            if status in (400,501):
                assert result["code"] == {400:"invalid-parameter",501:"capability-not-supported"}[status]
            return
        assert result["outcome"]["kind"] == "success"
        return result["outcome"]["value"]

    target = {"id":"42"}
    dep = dict(kind="Blocks", direction="outgoing", peer={"id":"43"})
    with provider() as (url, _):
        service = routes(url)
        before = list(writes)
        for index,(status,args) in enumerate([
            (400,dict(unknown=True)),(400,dict(fields={})),
            (400,dict(fields={"unknown":True})),(400,dict(fields={"blocked":None})),
            (400,dict(fields={"priority":5})),(400,dict(addDependencies=[dep,dep])),
            (501,dict(fields={"title":"X"},ifRevision="1")),
            (501,dict(fields={"priority":2})),(501,dict(fields={"issueType":"bug"})),
            (501,dict(fields={"status":"deferred"})),(501,dict(fields={"assignee":"other"})),
            (501,dict(fields={"labels":["STATUS::BLOCKED"]})),
            (501,dict(fields={"title":"X"},addDependencies=[dep])),
            (501,dict(addDependencies=[dict(dep,kind="Related")]))]):
            call("updateIssue","bad-"+str(index),status,target=target,**args)
        call("createIssue","initial",501,fields={"title":"X"},dependencies=[dep])
        call("updateIssue","pr",501,target={"id":"44"},fields={"blocked":True})
        call("fetchIssue","pr-read",404,target={"id":"44"})
        call("fetchIssues","unknown",400,foo=1)
        assert writes == before and not edges
        def edit(key, **delta):
            return call("updateIssue",key,target=target,**delta)
        blocked = edit("block", fields={"blocked":True})
        assert blocked["fields"]["labels"] == ["preserved"] and blocked["fields"]["blocked"]
        relabeled = edit("labels",fields={"labels":["bug"]})
        assert relabeled["fields"]["blocked"] and relabeled["fields"]["labels"]==["bug"]
        assert edit("clear",fields={"blocked":False})["fields"]["labels"]==["bug"]
        assert edit("add",addDependencies=[dep])["dependencies"]==[dep]
        assert edit("ensure",addDependencies=[dep])["dependencies"]==[dep]
        rows = call("fetchIssues","read-all")
        assert not any(r["ref"]["id"]=="44" for r in rows)
        other = next(r for r in rows if r["ref"]["id"]=="43")
        assert other["dependencies"] == [dict(dep,direction="incoming",peer=target)]
        assert edit("unlink",removeDependencies=[dep])["dependencies"]==[]
        assert edit("absent",removeDependencies=[dep])["dependencies"]==[]
        created = call("createIssue","new",fields={"title":"Original","description":"text"})
        call("createIssue","lost",503,fields={"title":"Lost"})
        receipt_count = len(writes)
    with provider() as (url, _):
        service = routes(url)
        assert call("createIssue","new",fields={"title":"Original","description":"text"})==created
        assert edit("block",fields={"blocked":True})==blocked
        call("createIssue","new",400,fields={"title":"different"})
        call("createIssue","lost",503,fields={"title":"Lost"})
        assert len(writes)==receipt_count and db[42]["labels"]==[dict(name="bug")]
    print("PASS Issue sync discovery, blocked, labels, dependencies, rejection before writes and restart replay")


if __name__ == "__main__":
    if not __debug__:
        sys.exit("assertions required")
    trace = dict(expectedScope="urn:github:repository:77")
    repo = dict(id=77,full_name="org/original",permissions=dict(push=True,pull=True))
    db = {42:issue(42,"Draft"),43:issue(43,"Closed",state="closed"),44:issue(44,"PR",pull_request={})}
    hidden, writes, edges = set(), [], set()
    lost = [("create",create("Lost","unknown-create")), ("update",update("unknown-update",title="Lost"))]
    started,resume=Event(),Event()
    with tempfile.TemporaryDirectory() as journal, local(API) as (api,origin):
        api.queries, api.page_size, api.fail_page = [], None, None
        if sys.argv[1:] == ["--measure"]:
            measure_inventory()
            sys.exit(0)
        if sys.argv[1:] == ["--serve-since"]:
            with provider() as (url, _):
                print(url, flush=True)
                sys.stdin.readline()
            sys.exit(0)
        exercise()
        exercise_sync()
    db = {42:issue(42,"Draft"),43:issue(43,"Closed",state="closed"),44:issue(44,"PR",pull_request={})}
    hidden, writes, edges = set(), [], set()
    with tempfile.TemporaryDirectory() as journal, local(API) as (api,origin):
        api.queries, api.page_size, api.fail_page = [], None, None
        exercise_since(Path(sys.argv[2]) if len(sys.argv)>2 else None)
    Path(sys.argv[1]).write_text(json.dumps(trace,indent=2)+"\n")
