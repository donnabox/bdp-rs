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
                           ('b','r4',null,'delete','r3')) as x(id,rev,body,op,prev)""")
        assert cli("show", "a@r1")["body"]["n"] == 900719925474099312345
        a = cli("show", "a")
        assert a["body"]["n"] is False and cli("list", "--limit", "0") == [a]
        assert cli("show", "b@r3")["body"]["n"] == 0
        assert cli("show", "b@r4")["retired"]
        assert check("b", [version], 410)["retry"] == "after-state-change"
        check("b?revision=missing", [version], 404)
        assert run("psql", "-XAtc", "select count(*) from resources") == "4"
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
