"""Exercise explicit scope onboarding with a disposable resource-checking helper."""
import hashlib
from http.server import ThreadingHTTPServer
import json
import os
from pathlib import Path
import runpy
import secrets
import subprocess
import sys
import tempfile
import threading


def account(provider, resource):
    return "bd-" + hashlib.sha256((provider + "\0" + resource).encode()).hexdigest()


def helper():
    request = json.loads(os.environ["BEADS_CREDENTIAL_REQUEST"])
    action = sys.argv[1]
    resource = request["resource"]
    config = request["config"]
    state = Path(config["state"])
    policy = json.loads((state / "policy").read_text())
    slot = request["onboarding"]["account"]
    assert config == dict(state=str(state), account="user", newLogin="user")
    assert request["action"] == action
    operation = "refresh" if request["refresh"] else action
    with (state / "events").open("a") as log:
        print(operation, slot, file=log)

    def reply(kind, **fields):
        print(json.dumps(dict(apiVersion="beads.credential/v1", kind=kind, **fields)))
        sys.exit(int(kind == "CredentialError"))

    # The helper independently accepts only exact local test resources.
    if resource not in policy or slot not in policy[resource]:
        reply("CredentialError", error="access_denied")
    mode = (state / "mode").read_text()
    if mode == "unsupported" and action == "login":
        reply("CredentialError", error="unsupported_action")
    echo = {"resource": resource, "onboarding": {"account": slot}}
    if mode == operation + "-legacy":
        del echo["onboarding"]
    if mode == operation + "-account":
        echo["onboarding"]["account"] = "wrong"
    if mode == operation + "-missing":
        echo = {}
    if mode == operation + "-wrong":
        echo["resource"] += "/"
    session = state / slot
    if action == "login":
        session.touch()
    elif action == "logout":
        session.unlink(missing_ok=True)
    else:
        assert action == "get" and session.exists()
        reply("Credential", access_token=policy[resource][slot][int(request["refresh"])], **echo)
    reply("Status", **echo)


def exercise(root, server, binary):
    home = root / "client"
    home.mkdir()
    exe = root / "bd-credential-local"
    exe.write_text("#!" + sys.executable + "\n" + Path(__file__).read_text())
    exe.chmod(0o700)
    catalog = home / "authn.json"
    mode = root / "mode"
    mode.write_text("")
    events = root / "events"
    events.touch()
    base = f"http://127.0.0.1:{server.server_port}"
    a, b = base + "/a", base + "/b"
    policy = {url: {account(id_, url): [secrets.token_hex(24) for _ in range(2)]
                    for id_ in ("studio", "another")} for url in (a, b)}
    (root / "policy").write_text(json.dumps(policy))
    private = [v.encode() for slots in policy.values() for pair in slots.values() for v in pair]
    server.allowed = {url[len(base):]: {"Bearer " + token for pair in slots.values() for token in pair}
                      for url, slots in policy.items()}
    server.reads, server.forbid, server.scope = [], False, None
    env = dict(PATH=os.environ["PATH"], HOME=str(root), BDP_HOME=str(home))
    template = dict(id="studio", helper=str(exe), newLogin=True, config=dict(state=str(root),account="user",newLogin="user"))
    other = dict(template, id="another")

    def cli(*args, fail=False):
        p = subprocess.run([binary, "remote", *args, "--json"], cwd=root, env=env,
                           capture_output=True, timeout=15)
        assert not any(v in p.stdout+p.stderr for v in private+[str(root).encode()])
        assert (p.returncode > 0) == fail, (args, p.returncode)
        return json.loads(p.stdout)

    def calls():
        return events.read_text().splitlines()

    def login(name, provider="studio", fail=False):
        return cli("login", name, "--provider", provider, fail=fail)

    catalog.write_text(json.dumps([template]))
    for name, url in [("one", a), ("shared", a), ("two", b), ("unsupported", a+"/")]:
        cli("add", name, url)
    cli("default", "one")
    assert cli("providers")[0]["newLogin"]
    assert cli("providers", "one")[0]["eligible"]
    listing = subprocess.run([binary, "remote", "providers", "one"], env=env,
                             cwd=root, capture_output=True, timeout=15, check=True)
    assert listing.stdout.splitlines()[0].split() == [b"ID", b"METHOD", b"APPLIES", b"TO"]
    assert b"new login" in listing.stdout and str(root).encode() not in listing.stdout
    cli("login", "one", fail=True)
    cli("login", "--provider", "studio", fail=True)
    cli("login", "--all", "--provider", "studio", fail=True)
    cli("login", "one","two", "--provider", "studio", fail=True)
    cli("status", "--check", fail=True)
    assert "remote providers one" in login("one", "missing", fail=True)["error"]["message"]
    unsafe = login("one", "unsafe-input\nInjected: value", fail=True)
    assert "unsafe-input" not in json.dumps(unsafe) and "remote providers one" in unsafe["error"]["message"]
    for change in [dict(helper="local"), dict(resources=None), dict(resources=[]), dict(resources=[a])]:
        catalog.write_text(json.dumps([dict(template, **change)]))
        login("one", fail=True)
    catalog.write_text(json.dumps([template]))
    exe.chmod(0o722)
    login("one", fail=True)
    exe.chmod(0o700)
    assert not calls() and not server.reads
    catalog.write_text(json.dumps([template, other]))
    login("unsupported", fail=True)
    assert not server.reads
    assert "protocol" not in cli("show", "one")
    login("one")
    verified = cli("show", "one")
    assert verified["protocol"] == "bdp" and verified["protocolPreference"] == "auto"
    assert "protocol" not in cli("show", "shared")
    key = account("studio", a)
    assert calls()[-2:] == ["login "+key, "get "+key]
    registry = home / "remotes.json"
    prior = registry.read_bytes()
    for failure in ["unsupported","login-missing","login-wrong","login-legacy","login-account","get-missing","get-wrong","get-account","get-legacy"]:
        mode.write_text(failure)
        start, reads = len(calls()), len(server.reads)
        login("one", "another", fail=True)
        assert len(calls()) - start == (2 if failure.startswith("get") else 1)
        assert len(server.reads) == reads and registry.read_bytes() == prior
    mode.write_text("")
    assert cli("status","one","--check")["accepted"]
    assert login("shared")[0]["helperLogin"] == "reused"
    assert calls()[-1] == "get "+key
    login("two")
    assert calls()[-1] == "get "+account("studio", b)
    server.allowed["/a"].remove("Bearer "+policy[a][key][0])
    for failure in ["refresh-missing", "refresh-wrong","refresh-account","refresh-legacy"]:
        mode.write_text(failure)
        reads = len(server.reads)
        cli("status","one","--check",fail=True)
        assert len(server.reads) == reads+1 and calls()[-1] == "refresh "+key
    mode.write_text("")
    assert cli("status","one","--check")["accepted"]
    before = calls()
    catalog.write_text(json.dumps([dict(template,config=dict(state=str(root),profile="changed")),other]))
    cli("status","one","--check",fail=True)
    login("one",fail=True)
    assert calls() == before
    catalog.write_text(json.dumps([template, other]))
    prior = registry.read_bytes()
    for failure in ["logout-wrong","logout-account","logout-legacy","logout-missing"]:
        mode.write_text(failure)
        assert not cli("logout","one",fail=True)[0]["removed"]
        assert registry.read_bytes() == prior
    mode.write_text("")
    assert sorted(cli("logout","one")[0]["aliases"]) == ["one","shared"]
    assert cli("status","two","--check")["accepted"]
    cli("login","one",fail=True)
    login("one")
    assert "login "+key in calls()[-3:]
    login("shared")
    before = calls()
    assert not cli("remove","shared")["loginRemoved"]
    assert cli("remove","one","--force")["loginRemoved"]
    assert calls() == before
    assert not any(v in registry.read_bytes() for v in private)
    print("PASS explicit onboarding, exact echoes, resource isolation, rollback, refresh, shared logout")


if __name__ == "__main__":
    if len(sys.argv) > 1:
        helper()
    fixture = runpy.run_path(str(Path(__file__).with_name("check-authn.py")))
    os.umask(0o077)
    with tempfile.TemporaryDirectory() as tmp, ThreadingHTTPServer(("127.0.0.1",0),fixture["Service"]) as server:
        threading.Thread(target=server.serve_forever,daemon=True).start()
        try:
            exercise(Path(tmp),server,fixture["BDP"])
        finally:
            server.shutdown()
