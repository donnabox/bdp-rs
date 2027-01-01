"""Run with the rehearsal example as argv[1] and PG17 commands on PATH."""
import http.client
import json
import os
import subprocess
import sys
import tempfile
import urllib.parse


def run(*args):
    return subprocess.check_output(args, text=True).strip()


def exercise(binary, mount):
    server = subprocess.Popen(
        [binary, "--rc811", "--remote", "rust:pg", "serve", "--mount", mount],
        stdout=subprocess.PIPE, text=True)
    try:
        base = server.stdout.readline().strip()
        url = urllib.parse.urlsplit(base)
        assert url.hostname == "127.0.0.1" and url.path == mount

        def cli(*args):
            return json.loads(run(binary, "--rc811", "--remote", base, *args))

        def check(route, versions, status, prefix=mount, hosts=None, fields=()):
            conn = http.client.HTTPConnection(url.hostname, url.port, timeout=5)
            conn.putrequest("GET", prefix + route, skip_host=hosts is not None)
            for host in hosts or []:
                conn.putheader("Host", host)
            conn.putheader("Accept", "application/json")
            for name, value in fields:
                conn.putheader(name, value)
            for version in versions:
                conn.putheader("BDP-Version", version)
            conn.endheaders()
            response = conn.getresponse()
            value = json.loads(response.read())
            assert response.status == status, (route, status, value)
            assert "BDP-Version" in response.getheader("Vary")
            assert response.getheader("BDP-Cause") is None
            if status >= 400:
                assert value["status"] == status and "outcome" not in value
            conn.close()
            return value

        version = "0.2.3-rc.8.1.3"
        pair = cli("scope")
        assert pair["service"]["version"] == version
        assert base + "-/capabilities" in pair["service"]["about"]
        assert pair["capabilities"]["scope"]["provenance"] is True
        assert cli("operations") == cli("types") == []
        assert check("", [], 200) == pair["service"]
        assert check("", ["0.2.3-rc.8.1"], 406)["code"] == "unsupported-version"
        check("", ["oops"], 400)
        for hosts in ([], ["example.org"], [url.netloc, url.netloc]):
            check("", [version], 400, hosts=hosts)
        check("http://example.org/", [version], 400, prefix="", hosts=[url.netloc])
        check("", [version, version], 400)
        check("-/list?limit=1&limit=1", [version], 400)
        assert pair["capabilities"]["intrinsics"]["changes"] == {"sse": True}
        epoch = run("psql", "-XAtc", "select epoch from bdp_change_epochs where scope='rc811-local'")

        assert pair["capabilities"]["intrinsics"]["export"] == {"history": False, "continuation": False}

        def backup(query="", status=200):
            conn = http.client.HTTPConnection(url.hostname, url.port, timeout=5)
            conn.request("GET", mount + "-/export" + query)
            result = conn.getresponse()
            assert result.status == status, (query, result.status)
            if status != 200:
                assert json.loads(result.read())["code"] == (
                    "capability-not-supported" if status == 501 else "invalid-parameter")
                conn.close()
                return
            assert result.getheader("Content-Type") == "application/jsonl"
            assert result.getheader("Cache-Control") == "no-store"
            assert result.getheader("Link") is None
            return result

        def restore_input(r, ordinal, expected):
            data = r.read()
            assert data.endswith(b"\n") and int(r.getheader("Content-Length")) == len(data)
            opening, *items, end = [json.loads(line) for line in data.splitlines()]
            assert opening.pop("cursor")
            assert opening == {"scope": base, "kind": "export-begin", "history": False,
                               "changeEpoch": epoch, "changeOrdinal": ordinal}
            assert items == expected
            assert end == {"kind": "export-end", "count": len(expected)}

        def feed(query="", status=200):
            conn = http.client.HTTPConnection(url.hostname, url.port, timeout=5)
            conn.request("GET", mount + "-/changes" + query)
            result = conn.getresponse()
            data = result.read()
            conn.close()
            assert result.status == status, (query, result.status, data)
            if status != 200:
                assert json.loads(data)["code"] == ("cursor-expired" if status == 410 else "invalid-parameter")
                return
            assert result.headers.get_all("BDP-Change-Epoch") == [epoch]
            assert result.getheader("Content-Type") == "application/jsonl"
            assert result.getheader("Content-Length") == str(len(data))
            assert not data or data.endswith(b"\n")
            return [json.loads(line) for line in data.splitlines()]

        def follow(query, last=(), status=200):
            conn = http.client.HTTPConnection(url.hostname, url.port, timeout=5)
            conn.putrequest("GET", mount + "-/changes" + query)
            conn.putheader("Accept", "text/event-stream")
            for value in last:
                conn.putheader("Last-Event-ID", value)
            conn.endheaders()
            r = conn.getresponse()
            assert r.status == status, (query, r.status)
            if status == 200:
                assert r.headers.get_all("BDP-Change-Epoch") == [epoch]
                assert r.getheader("Content-Type") == "text/event-stream"
                return r
            assert json.loads(r.read())["code"] == ("cursor-expired" if status == 410 else "invalid-parameter")
            conn.close()

        def delivered(r):
            data = r.read()
            assert data.endswith(b"\n\n")
            for pair in data[:-2].split(b"\n\n"):
                key, payload = pair.split(b"\n")
                assert payload.startswith(b"data: ")
                value = json.loads(payload[6:])
                assert key == f'id: {epoch}:{value["ordinal"]}'.encode()
                yield value

        if mount != "/":
            check("-/list", [version], 404, "/")
        else:
            assert cli("list") == [] and feed() == []
            restore_input(backup(), 0, [])
            pending = follow("?limit=1")
            feed("?after=1&epoch=" + epoch, 400)
            # SQL fixtures only. No write API is involved.
            run("psql", "-X", "-v", "ON_ERROR_STOP=1", "-c", """
              insert into resources(scope,id,rev,category,kind,properties,op,
                                    provenance,prev_rev,transaction,created_at,committed_at)
              select 'rc811-local',id,rev,'bead','Document',body::jsonb,op,
                     '{"principals":[],"inception":"create"}'::jsonb,prev,case when rev='r6' then 'r5' else rev end,now(),now()
              from (values ('a','r1','{"n":900719925474099312345}','create',null),
                           ('a','r2','{"n":false}','update','r1'),
                           ('b','r3','{"n":0}','create',null),
                           ('b','r4',null,'delete','r3'),
                           ('c','r5','{"n":1}','create',null),
                           ('d','r6','{"n":2}','create',null)) as x(id,rev,body,op,prev)""")
        assert cli("show", "a@r1")["body"]["n"] == 900719925474099312345
        a = cli("show", "a")
        assert a["body"]["n"] is False and cli("list", "--limit", "1") == [a]
        assert check("-/list?type=Document&body.n=false", [], 200) == [a]
        assert check("-/list?type=Other&body.n=false", [], 200) == []
        assert check("-/list?body.missing=null", [], 200) == []
        assert check("-/list?body.n=2.0&limit=1", [], 200) == [cli("show", "d")]
        for predicate in ["body.n=false&body.%6E=true", "body.n=01", "body.n=[]", "body.=1", "type="]:
            check("-/list?" + predicate, [], 400)
        assert cli("show", "b@r3")["body"]["n"] == 0
        assert cli("show", "b@r4")["retired"]
        assert check("b", [version], 410)["retry"] == "after-state-change"
        check("b?revision=missing", [version], 404)
        assert run("psql", "-XAtc", "select count(*) from resources") == "6"
        events = feed()
        def client_changes(*args):
            return subprocess.check_output([binary,"--rc811","--remote",base,"changes",*args])
        raw = client_changes()
        assert raw.endswith(b"\n") and [json.loads(line) for line in raw.splitlines()] == events
        assert client_changes("--after","0") == raw
        assert client_changes("--limit","1") == raw.splitlines(keepends=True)[0]
        assert not client_changes("--epoch",epoch,"--after",str(events[-1]["ordinal"]))
        assert [row["kind"] for row in events] == ["created", "updated", "created", "deleted", "created", "created"]
        assert [row["lastInTransaction"] for row in events] == [True]*4 + [False, True]
        assert all(row["epoch"] == epoch and row["subject"]["rev"] == f"r{i}" for i, row in enumerate(events, 1))
        assert events[-2]["at"] == events[-1]["at"]
        assert events[-2]["transaction"] == events[-1]["transaction"]
        positions = [row["ordinal"] for row in events]
        assert positions == sorted(set(positions)) and positions[0] > 0
        assert events[0]["representation"] == cli("show", "a@r1")
        assert events[1]["content"] == {"kind": "full", "representation": a}
        assert events[3]["provenance"] == cli("show", "b@r4")["provenance"]
        assert feed("?limit=5&after=0") == events[:5]
        heads = cli("list")
        assert len(heads) == 3 and all(v["id"]["id"] != "b" for v in heads)
        restore_input(backup(), positions[-1], heads)
        for flags in ([], ["--history=false"]):
            file = subprocess.check_output([binary, "--rc811", "--remote", base, "export", *flags])
            opening, *rows, closing = [json.loads(line) for line in file.splitlines()]
            assert rows == heads and closing["count"] == len(heads)
            assert (opening["changeEpoch"],opening["changeOrdinal"]) == (epoch,positions[-1])
        restore_input(backup("?history=false"), positions[-1], heads)
        backup("?history=true", 501)
        for bad in ("history=0", "limit=1", "after=x", "history=false&history=true"):
            backup("?"+bad, 400)
        check("-/export", [version], 406)
        for i, row in enumerate(events):
            assert feed(f'?epoch={epoch}&after={row["ordinal"]}') == events[i+1:]
        if mount == "/":
            assert list(delivered(pending)) == events[:1]
        assert list(delivered(follow("?limit=2"))) == events[:2]
        assert list(delivered(follow("?epoch=wrong&after=999999&limit=1",
                                     [f"{epoch}:{positions[-2]}"]))) == events[-1:]
        for invalid_ids in (["x"], [":1"], [epoch+":-1"], [epoch+":1:2"], [epoch+":0"]*2):
            follow("?limit=1", invalid_ids, 400)
        follow("?limit=1", ["stale:0"], 410)
        for bad in ("after=1", "after=-1", "limit=0", "limit=1.2", "epoch=a.b", "epoch="+"e"*129,
                    "after=0&after=0", "epoch="+epoch+"&after=999999"):
            feed("?"+bad, 400)
        for suffix in ("", "&after=0", "&after=999999"):
            feed("?epoch=stale"+suffix, 410)
        check("-/changes", [version], 406)

        def get(path, accept=None, status=200):
            conn = http.client.HTTPConnection(url.hostname, url.port, timeout=5)
            headers = {} if accept is None else {"Accept": accept}
            conn.request("GET", prefix_path(path), headers=headers)
            r = conn.getresponse()
            data = r.read()
            conn.close()
            assert r.status == status, (path, accept, r.status, data)
            if status == 200 and "/-/revisions" not in path and (path.startswith("-/capabilities") or path.startswith(("a", "b"))):
                assert r.headers.get_all("Link") == [f'<{base}>; rel="service"']
            return r.getheader("Content-Type"), data

        def prefix_path(path):
            if path.startswith(base):
                path = path[len(base):]
            return mount + path

        def front(path, accept=None):
            content, raw = get(path, accept)
            assert content == "text/markdown" and raw.startswith(b"---\n")
            fields, body = raw[4:].split(b"\n---\n", 1)
            return json.loads(fields), body.decode()

        machine = "application/json;bdp=page"
        for accept in (None, "*/*", "text/markdown"):
            fields, body = front("", accept)
            assert fields["$bdp"]["bodyProperty"] == "about" and body == pair["service"]["about"]
            assert front("-/capabilities", accept)[0] == pair["capabilities"]
            for index in ("types", "operations"):
                assert front("-/" + index, accept)[0] == []
            assert front("-/list", accept)[0]["items"][0] == a
        assert front("a?revision=r1")[0]["n"] == 900719925474099312345
        def selected(path, selector):
            return path + "&select=" + urllib.parse.quote(json.dumps(selector), safe="")

        projection = selected("a?revision=r1", {"include": [], "expand": []})
        original = cli("show", "a@r1")
        assert check(projection, [version], 200) == {k: original[k] for k in ("id", "type")}
        assert front(projection)[0]["$bdp"] == {"id": original["id"], "bodyOmitted": True}
        number = selected("a?revision=r1", {"include": ["/body/n"]})
        assert check(number, [version], 200)["body"]["n"] == 900719925474099312345
        assert front(number)[0]["n"] == 900719925474099312345
        check(selected("a?revision=r1", {"expand": ["owner"]}), [version], 501)
        check(selected("a?revision=r1", {"omit": ["/~3"]}), [version], 400)
        check(projection + "&select=%7B%7D", [version], 400)
        assert front("b?revision=r4")[0]["$bdp"]["body"] is None
        assert json.loads(get("a", "*/*")[1]) == a
        assert json.loads(get("a?bdp-format=json", "text/markdown")[1]) == a
        get("a?bdp-format=", status=400)
        get("a?bdp-format=sse", status=406)
        get("a", "application/json;q=0,text/markdown;q=0", 406)
        get("-/list?bdp-page-size=2", "application/json", 400)
        get("-/list?bdp-page-size=0", machine, 400)
        assert json.loads(get("-/types?bdp-page-size=" + "9"*400, machine)[1]) == {"items": []}
        assert get("-/types", "application/jsonl")[1] == b""
        lines = get("-/list", "application/jsonl")[1]
        assert lines.endswith(b"\n") and len(lines.splitlines()) == 3
        page = cli("list", "--page-size", "1")
        assert page["items"] == [a] and page["next"].startswith(base + "-/pages/")
        next_url = page["next"]
        second = cli("page", next_url)
        assert second["items"][0]["id"]["id"] == "c"
        alternate = front(next_url, "text/markdown")[0]
        assert alternate["items"] == second["items"] and alternate["next"] != second["next"]
        assert json.loads(get(next_url)[1]) == second
        assert front(alternate["next"])[0] == cli("page", second["next"])
        assert cli("page", next_url) == second
        get(next_url + "?bdp-format=json", status=406)
        assert json.loads(get(next_url + "?bdp-format=%70age")[1])["items"] == second["items"]
        assert front(next_url + "?%62dp-format=markdown")[0]["items"] == second["items"]
        for query in ("bdp-format=%ZZ", "bdp-format=%ff", "bdp-format=",
                      "bdp-format=page&%62dp-format=page", "bdp-page-size=2"):
            get(next_url + "?" + query, status=400)
        assert front("-/list?bdp-format=markdown&bdp-page-size=1")[0]["next"].endswith("?bdp-format=markdown")
        retired = cli("revisions", "b")
        assert retired == [cli("show", "b@r3"), cli("show", "b@r4")]
        assert json.loads(get("b/-/revisions")[1]) == retired
        lines = get("b/-/revisions", "application/jsonl")[1]
        assert lines.endswith(b"\n") and list(map(json.loads, lines.splitlines())) == retired
        get("b/-/revisions?limit=0", status=400)
        get("missing/-/revisions", status=404)
        conn = http.client.HTTPConnection(url.hostname, url.port, timeout=5)
        conn.request("GET", mount + "a/-/revisions?limit=1")
        r = conn.getresponse()
        assert json.loads(r.read()) == [cli("show", "a@r1")]
        link, = r.headers.get_all("Link")
        conn.close()
        successor = link.removeprefix("<").removesuffix('>; rel="next"')
        assert successor.startswith(base + "a/-/revisions?after=") and successor.endswith("&limit=1")
        get(successor.replace("/a/-/", "/b/-/"), status=400)
        if mount != "/":
            retained = backup()
            run("psql", "-X", "-v", "ON_ERROR_STOP=1", "-c", """
                insert into resources(scope,id,rev,category,kind,properties,op,
                                      provenance,prev_rev,transaction,created_at)
                select scope,id,'late',category,kind,'{"n":42}','update',
                       provenance,rev,'late',created_at from resources where rev='r2'""")
            assert len(cli("revisions", "a")) == 3
            checkpoint = f'?epoch={epoch}&after={positions[-1]}'
            later, = feed(checkpoint)
            assert later["subject"]["rev"] == "late"
            restore_input(retained, positions[-1], heads)
            restore_input(backup(), later["ordinal"], cli("list"))
            unpinned = follow("?limit=8")
            for event in [*events, later]:
                assert unpinned.readline() == f'id: {epoch}:{event["ordinal"]}\n'.encode()
                assert json.loads(unpinned.readline().removeprefix(b"data: ")) == event
                assert unpinned.readline() == b"\n"
            pending = follow(f'?epoch={epoch}&after={later["ordinal"]}&limit=1')
            run("psql", "-X", "-v", "ON_ERROR_STOP=1", "-c",
                "update bdp_change_epochs set epoch='replacement' where scope='rc811-local'")
            for stream in (unpinned, pending):
                try:
                    stream.read()
                    raise AssertionError("clean stream end after log replacement")
                except http.client.IncompleteRead as error:
                    assert not error.partial
            feed(checkpoint, 410)
            epoch = "replacement"
            assert feed("?after=0")[0]["epoch"] == epoch
        for _ in range(2):
            assert json.loads(get(successor.replace("limit=1", "limit=4"))[1]) == [a]
        print(mount, "passed")
        return events
    finally:
        server.terminate()
        server.wait(timeout=5)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(dir="/tmp") as directory:
        for name in list(os.environ):
            if name.startswith("PG"):
                del os.environ[name]
        os.environ.update(PGHOST=directory, PGDATABASE="postgres", PGUSER="tester",
                          BDP_PG_SOCKET=directory)
        data = directory + "/db"
        run("initdb", "-D", data, "-A", "trust", "--no-locale", "-E", "UTF8", "-U", "tester")
        run("pg_ctl", "-D", data, "-o", f"-c listen_addresses='' -k {directory}",
            "-l", directory + "/server.log", "-w", "start")
        try:
            original = exercise(sys.argv[1], "/")
            run("pg_ctl", "-D", data, "-m", "fast", "-l", directory + "/server.log",
                "-w", "restart")
            assert exercise(sys.argv[1], "/v-bdp/") == original
        finally:
            run("pg_ctl", "-D", data, "-m", "fast", "-w", "stop")
    print("cleaned")
