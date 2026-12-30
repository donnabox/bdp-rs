"""Disposable credential file and OAuth client credentials integration tests."""
import base64
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import runpy
import secrets
import subprocess
import tempfile
import threading
from http.server import ThreadingHTTPServer
from urllib.parse import parse_qs

fixture = runpy.run_path(str(Path(__file__).with_name("check-authn.py")))
binary = fixture["BDP"]


class Issuer(fixture["Service"]):
    def do_POST(self):
        s = self.server
        form = parse_qs(self.rfile.read(int(self.headers["Content-Length"])).decode())
        s.grants += 1
        expected = dict(grant_type=["client_credentials"], scope=["read write"],
                        audience=["independent"], resource=["urn:example:oauth"])
        if self.path == "/post":
            expected.update(client_id=["second"], client_secret=[s.secret])
            valid = "Authorization" not in self.headers
        else:
            valid = self.headers.get("Authorization") == "Basic "+base64.b64encode(
                ("machine:"+s.secret).encode()).decode()
        if not valid or expected != form or s.deny:
            return self.send_error(401)
        token = getattr(s, "repeat", None) or secrets.token_hex(24)
        s.last = token
        s.private.add(token)
        for audience in ([] if getattr(s,"reject_new",False) else s.allowed.values()):
            audience.add("Bearer "+token)
        data = json.dumps(dict(access_token=token, token_type="Bearer", expires_in=300)).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def exercise(root, s):
    home = root/"bdp"
    path = root/".config/beads/credentials"
    path.parent.mkdir(parents=True)
    state = root/"state"
    state.mkdir()
    host = "127.0.0.1:"+str(s.server_port)
    base = "http://"+host
    s.secret, password, rejected = [secrets.token_hex(24) for _ in range(3)]
    s.private = {s.secret, password, rejected}
    s.allowed = {"/a": {"Bearer "+password}, "/b": set()}
    s.reads, s.grants, s.scope, s.forbid, s.deny = [], 0, None, False, False
    secret = root/"secret"
    secret.write_text(s.secret)
    env = dict(HOME=str(root), BDP_HOME=str(home), PATH=os.environ["PATH"],
               MACHINE_KEY=s.secret, BEADS_HTTP_TOKEN=host+"="+password)
    def cli(*args, fail=False, human=False, diagnostic=None):
        p = subprocess.run([binary,"remote",*args] + ([] if human else ["--json"]), capture_output=True,
                           env=env, cwd=root, timeout=20)
        assert all(v.encode() not in p.stdout+p.stderr for v in s.private)
        assert (p.returncode > 0) == fail, (args,p.returncode)
        if diagnostic:
            assert diagnostic.encode() in p.stderr and str(root).encode() not in p.stderr
        if human:
            text = p.stdout.decode()
            assert not any(item in text for item in (str(root), "MACHINE_KEY", "urn:example", "\u202e", "\x1b"))
            return text.strip()
        return json.loads(p.stdout)

    def login(name, provider, fail=False):
        return cli("login",name,"--provider",provider,fail=fail)[0]

    def machine(name, mount, post=False):
        secret_field = "client_secret_env = MACHINE_KEY" if post else "client_secret_file = "+str(secret)
        return f'''
[remote "{name}"]
endpoint = {base}/{mount}
method = client_credentials
token_endpoint = {base}/{'post' if post else 'basic'}
client_id = {'second' if post else 'machine'}
{secret_field}
scope = read write
resource = urn:example:oauth
audience = independent
token_endpoint_auth_method = client_secret_{'post' if post else 'basic'}
{'token_cache = process' if post else ''}
'''
    original = f'''[{host}]
password = {password}
'''
    path.write_text(original)
    for name, mount in [("one","a"),("two","b"),("spare","a"),("linked","a")]:
        cli("add",name,base+"/"+mount)
    cli("login","one",fail=True)
    cli("status",fail=True)
    # Listing a static provider must not provision even the local pin key.
    cli("providers","one")
    pin = path.parent/"auth/bdp-pins/password.key"
    assert not pin.exists()
    for key in ["user", "username", "method"]:
        path.write_text(original + key + " = password\n")
        cli("login","one","--provider","credentials",fail=True)
    path.write_text(original)
    assert login("one","credentials")["bound"]
    assert pin.stat().st_mode & 0o077 == 0
    rotated = secrets.token_hex(24)
    s.allowed["/a"].add("Bearer "+rotated)
    s.private.add(rotated)
    for provider, prefix in [("credentials", original), ("personal", f'[remote "personal"]\nendpoint = {base}/a\npassword = {password}\n')]:
        path.write_text(prefix)
        if provider == "personal":
            assert login("one",provider)["bound"]
        path.write_text(prefix.replace(password,rotated))
        reads = len(s.reads)
        assert "accepted" not in cli("status","one","--check",fail=True)
        cli("login","one",fail=True)
        assert len(s.reads) == reads
        assert login("one",provider)["bound"]
        assert cli("status","one","--check")["accepted"]
    path.write_text(original)
    assert login("one","credentials")["bound"]
    cli("default","one")
    status = cli("status")
    assert status["name"]=="one" and status["provider"]=="credentials" and status["method"]=="password" and not status["checked"]
    assert status["providerName"] == "Static password"
    assert cli("status","one","--check")["accepted"]
    assert "accepted" not in cli("status","two","--check",fail=True)
    login("two","credentials",fail=True)
    original += machine("bot","a")+machine("twin","b")+machine("post","a",True)
    original += f'''
[remote "human"]
endpoint = {base}/a
method = helper
helper = {fixture["HELPER"]}
helper.account = fixture
helper.state = {state}
[remote "wrong"]
endpoint = {base}/a
password = {rejected}
'''
    path.write_text(original)
    fixture["slot"](state,"fixture",base+"/a").write_text(password)
    for field in ["id","direct","sanitized"]:
        (state/"echo-field").write_text(field)
        row = login("linked","human")
        assert row["providerName"]=="authn-fixture.py" and "providerInfo" not in row
        assert "helperSubject" not in cli("whoami","linked")[0]
        assert "helperSubject" not in cli("show","linked")
        assert password.encode() not in (home/"remotes.json").read_bytes()
        cli("logout","linked")
        fixture["slot"](state,"fixture",base+"/a").write_text(password)
    (state/"echo-field").unlink()
    (state/"session-info").touch()
    assert cli("login","linked","--provider","human", human=True) == "Logged in to linked with Session Demo as fixture (helper-reported)."
    events = (state/"events").read_bytes()
    assert cli("list","--quiet", human=True) == ""
    assert "Session Demo" in cli("list", human=True)
    assert "fixture (helper-reported)" in cli("show","linked",human=True)
    assert (state/"events").read_bytes() == events
    assert cli("whoami","linked", human=True).splitlines()[1].split() == ["linked","Session","Demo","fixture","helper-reported"]
    assert cli("whoami","one", human=True).splitlines()[1].split() == ["one","Static","password","unknown","unknown"]
    assert "credentials file (host and port)" in cli("status","one", human=True)
    events = (state/"events").read_bytes()
    assert cli("status","linked")["method"] == "helper"
    assert (state/"events").read_bytes() == events
    assert cli("status","linked","--check")["accepted"]
    assert cli("logout","linked", human=True) == "Logged out of linked with Session Demo as fixture (helper-reported)."
    assert "helperSubject" not in cli("show","linked")
    cli("login","two","--provider","bot",fail=True)
    assert cli("status","linked") == dict(name="linked", checked=False)
    assert s.grants == 0
    for name, provider in [("one","bot"),("two","twin"),("spare","post")]:
        assert login(name,provider)["bound"]
    assert s.grants == 3
    assert cli("status","one", human=True).splitlines() == [
        "Remote: one", "Provider: OAuth 2.0", "Configuration: bot", "Method: client_credentials",
        "Credential source: credentials file (named section)", "Grant: Client credentials",
        "Cache policy: private disk when available", "Access: not checked"]
    assert "Cache policy: process only" in cli("status","spare", human=True)
    assert "Access: accepted" in cli("status","one","--check", human=True)
    cache = path.parent/"auth/cc-bdp"
    assert len(list(cache.glob("*.json"))) == 2
    for p in [cache.parent, cache, *cache.iterdir()]:
        assert p.stat().st_mode & 0o077 == 0
    for name in ["one","two","one"]:
        assert cli("status",name,"--check")["accepted"]
    assert s.grants == 3
    assert cli("status","spare","--check")["accepted"]
    assert s.grants == 4
    registry = home/"remotes.json"
    before = registry.read_bytes()
    assert all(v.encode() not in before for v in s.private)
    assert b"client_secret" not in before and b"token_endpoint" not in before
    secret.unlink()
    reads = len(s.reads)
    assert cli("status","one")["method"] == "client_credentials"
    assert len(s.reads)==reads and s.grants == 4
    assert "accepted" not in cli("status","one","--check",fail=True)
    assert "Access: unavailable" in cli("status","one","--check", human=True, fail=True, diagnostic="client_secret_file unavailable")
    secret.write_text(s.secret)
    s.deny=True
    assert cli("login","one","--provider","post",fail=True,diagnostic="token_endpoint grant unavailable")[0]["error"]["code"]=="unavailable"
    s.deny=False
    login("one","wrong",fail=True)
    assert registry.read_bytes() == before
    assert cli("status","one","--check")["accepted"]
    s.forbid=True
    assert cli("status","one","--check",fail=True)["accepted"] is False
    assert "Access: rejected" in cli("status","one","--check", human=True, fail=True)
    s.forbid=False
    for changed in [original.replace("scope = read write","scope = new"),original.replace('"bot"','"lost"'),
                    original.replace("token_cache = process","client_id = duplicate"),
                    original.replace("token_cache = process","Scope = mixed"),
                    original.replace("token_cache = process","client_secret = inline")]:
        path.write_text(changed)
        count = s.grants
        assert "accepted" not in cli("status","one","--check",fail=True)
        assert s.grants==count
    path.write_text(original)
    s.allowed["/a"].clear()
    count = s.grants
    assert cli("status","one","--check")["accepted"]
    assert s.grants == count+1
    s.secret = secrets.token_hex(24)
    s.private.add(s.secret)
    secret.write_text(s.secret)
    with ThreadPoolExecutor(2) as pool:
        assert all(pool.map(lambda _: cli("status","one","--check")["accepted"], range(2)))
    assert s.grants == count+2
    assert cli("status","two","--check")["accepted"]
    assert s.grants == count+3
    assert cli("logout","one")[0]["aliases"]==["one"]
    assert secret.read_text()==s.secret and path.read_text()==original
    assert "accepted" not in cli("status","one","--check",fail=True)
    assert cli("status","two","--check")["accepted"]
    assert login("one","bot")["bound"]
    assert s.grants == count+4
    for p in cache.glob("*.json"):
        entry = json.loads(p.read_text())
        entry["issued"] -= 300
        p.write_text(json.dumps(entry))
    assert cli("status","one","--check")["accepted"]
    assert s.grants == count+5
    s.reject_new = True
    s.allowed["/a"].clear()
    assert cli("status","one","--check",fail=True)["accepted"] is False
    assert s.grants == count+6
    # The second 401 evicts only its own token, without a third request.
    assert len(list(cache.glob("*.json"))) == 1
    s.reject_new = False
    assert cli("status","one","--check")["accepted"]
    assert s.grants == count+7
    # An issuer may return the same rejected token. Keep the service's
    # rejection, never replay it and do not leave that token in the cache.
    s.repeat = s.last
    s.allowed["/a"].clear()
    reads = len(s.reads)
    result = cli("status","one","--check",fail=True)
    assert result["accepted"] is False and result["error"]["code"] == "rejected"
    assert s.grants == count+8 and len(s.reads) == reads+1
    assert len(list(cache.glob("*.json"))) == 1
    s.repeat = None
    cache.chmod(0o755)
    try:
        assert cli("status","one","--check")["accepted"]
        assert len(list(cache.glob("*.json"))) == 1
    finally:
        cache.chmod(0o700)
    assert login("one","bot")["bound"]
    assert login("spare","bot")["bound"]
    assert s.grants == count+10
    assert sorted(cli("logout","one")[0]["aliases"]) == ["one","spare"]
    assert len(list(cache.glob("*.json"))) == 1
    (home/"authn.json").write_text(json.dumps([dict(id="credentials",helper=str(fixture["HELPER"]),
        config=dict(account="fixture"),resources=[base+"/a"])]))
    assert cli("login","one","--provider","credentials",fail=True)["error"]["code"]=="conflict"
    print("PASS offline and protected status, credential file, helper, Basic and POST grants, isolation, rollback, logout and stale selection")


if __name__ == "__main__":
    os.umask(0o077)
    with tempfile.TemporaryDirectory() as tmp, ThreadingHTTPServer(("127.0.0.1",0),Issuer) as server:
        threading.Thread(target=server.serve_forever,daemon=True).start()
        try:
            exercise(Path(tmp),server)
        finally:
            server.shutdown()
