"""Run with the bdp executable as argv[1] and PG17 commands on PATH."""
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
        [binary, "--rc811", "--scope", "rust:pg", "serve", "--mount", mount],
        stdout=subprocess.PIPE, text=True)
    try:
        base = server.stdout.readline().strip()
        url = urllib.parse.urlsplit(base)
        assert url.hostname == "127.0.0.1" and url.path == mount

        def cli(*args):
            return json.loads(run(binary, "--rc811", "--scope", base, *args))

        def check(route, versions, status, prefix=mount, hosts=None):
            conn = http.client.HTTPConnection(url.hostname, url.port, timeout=5)
            conn.putrequest("GET", prefix + route, skip_host=hosts is not None)
            for host in hosts or []:
                conn.putheader("Host", host)
            conn.putheader("Accept", "application/json")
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

        version = "0.2.3-rc.8.1.1"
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
        if mount != "/":
            check("-/list", [version], 404, "/")
        else:
            assert cli("list") == []
            # SQL fixtures only. No write API is involved.
            run("psql", "-X", "-v", "ON_ERROR_STOP=1", "-c", """
              insert into resources(scope,id,rev,category,kind,properties,op,
                                    provenance,prev_rev,transaction,created_at)
              select 'rc811-local',id,rev,'bead','Document',body::jsonb,op,
                     '{"principals":[],"inception":"create"}'::jsonb,prev,rev,now()
              from (values ('a','r1','{"n":900719925474099312345}','create',null),
                           ('a','r2','{"n":false}','update','r1'),
                           ('b','r3','{"n":0}','create',null),
                           ('b','r4',null,'delete','r3'),
                           ('c','r5','{"n":1}','create',null),
                           ('d','r6','{"n":2}','create',null)) as x(id,rev,body,op,prev)""")
        assert cli("show", "a@r1")["body"]["n"] == 900719925474099312345
        a = cli("show", "a")
        assert a["body"]["n"] is False and cli("list", "--limit", "1") == [a]
        assert cli("show", "b@r3")["body"]["n"] == 0
        assert cli("show", "b@r4")["retired"]
        assert check("b", [version], 410)["retry"] == "after-state-change"
        check("b?revision=missing", [version], 404)
        assert run("psql", "-XAtc", "select count(*) from resources") == "6"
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
            run("psql", "-X", "-v", "ON_ERROR_STOP=1", "-c", """
                insert into resources(scope,id,rev,category,kind,properties,op,
                                      provenance,prev_rev,transaction,created_at)
                select scope,id,'late',category,kind,'{"n":42}','update',
                       provenance,rev,'late',created_at from resources where rev='r2'""")
            assert len(cli("revisions", "a")) == 3
        for _ in range(2):
            assert json.loads(get(successor.replace("limit=1", "limit=4"))[1]) == [a]
        print(mount, "passed")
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
            exercise(sys.argv[1], "/")
            run("pg_ctl", "-D", data, "-m", "fast", "-l", directory + "/server.log",
                "-w", "restart")
            exercise(sys.argv[1], "/v-bdp/")
        finally:
            run("pg_ctl", "-D", data, "-m", "fast", "-w", "stop")
    print("cleaned")
