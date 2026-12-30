#!/usr/bin/env python3
"""Run the upstream V3 witnesses against this build on disposable loopback stores."""
import argparse
import contextlib
import hashlib
import io
import json
import os
import shutil
from pathlib import Path
import subprocess
import sys
import tempfile
from collections import Counter

ROOT = Path(__file__).resolve().parents[1]
SERVICE = ROOT / "third_party/bdp/spec/conformance/v3/service"
ADAPTER = ROOT / "scripts/ci-adapter"


def check(condition, message):
    if not condition:
        raise RuntimeError(message)


def write(path, value):
    path.write_text(json.dumps(value, indent=2) + "\n")


def kit(binary, backend, out):
    # No remote URL option. The upstream kit can mutate only this fresh store.
    from witness.operation_probe import postgres
    from witness.service_smoke import launch
    db = postgres() if backend == "pg" else contextlib.nullcontext("demo")
    with db as store, tempfile.TemporaryDirectory() as home, launch(
        [str(binary), "serve", "--store", f"rust:{backend}:{store}", "--bind"],
        home, {"HOME": home, "PATH": os.environ["PATH"]},
    ) as port:
        result = subprocess.run([
            "node", ROOT / "third_party/bdp/kit/scripts/current-provider-kit.mjs",
            "--spec", "v0.2", "--profile", "read-write", "--allow-writes",
            "--subject", ROOT / "scripts/rc6-subject.json",
            "--scope", f"http://127.0.0.1:{port}/",
        ], capture_output=True, timeout=180)
        (out / "provider-kit.json").write_bytes(result.stdout)
        (out / "provider-kit.log").write_bytes(result.stderr)
        report = json.loads(result.stdout)
        states = Counter(row["state"] for row in report["obligations"])
        print(backend, states)
        check(states == {"pass": 62, "not-applicable": 10}, f"kit coverage changed: {states}")
        check(result.returncode == report["exitCode"] == 0 and report["qualificationComplete"],
              "read-write kit failed")


def service(binary, backend, out):
    sys.dont_write_bytecode = True
    sys.path[:0] = [str(ADAPTER), str(SERVICE)]
    if backend.startswith("kit-"):
        return kit(binary, backend[4:], out)
    import bdp_provider
    from witness.identity_matrix import CASES, exercise, roundtrip, server

    # The upstream historical matrix entry point accepts one archived Mach-O
    # hash. Run its case functions directly against the current build instead.
    baseline = json.loads((SERVICE / "fixtures/regression/identity-keys.json").read_bytes())
    defs = json.loads((SERVICE / "fixtures/rc6/set1.schema.json").read_bytes())["$defs"]
    with server(str(binary), backend) as port:
        capture = io.StringIO()
        with contextlib.redirect_stdout(capture):
            code = bdp_provider.main([f"http://127.0.0.1:{port}/", "--json", "--read-calls"])
        report = json.loads(capture.getvalue())
        write(out / "bdp-check.json", report)
        for row in report["results"]:
            print(row["status"], row["case"], row["detail"], flush=True)
        expected = {"GET / json", "GET /sys/capabilities json", "core/show GET"}
        expected.update(f"GET /-/{path} {media}" for media in ("json", "jsonl")
                        for path in ("types", "operations", "list?limit=2"))
        calls = {"core/list", "stdlib/count", "stdlib/query", "stdlib/graph", "stdlib/search"}
        expected.update(name + " Call" for name in calls)
        expected.update(name + " declaration" for name in calls | {
            "core/show", "core/create", "core/update", "core/delete"})
        passed = {row["case"] for row in report["results"] if row["status"] == "pass"}
        check(code == report["exit"] == 0 and expected == passed,
              f"bdp-check failed or incomplete: {sorted(expected ^ passed)}")
        if backend != "fs":
            result = exercise(port)
            write(out / "identity.json", result)
            checks = result["checks"]
            check(len(checks) == 82 and checks.keys() == set(baseline["checks"])
                  and result["trace"].keys() == set(baseline["trace"]), "identity coverage drift")
            failed = [k for k, v in checks.items() if not v]
            check(not failed, f"identity failures: {failed}")
            print(f"{backend}: {len(checks)} identity and guarded mutation checks passed")

    # Use a new store so the exact-ID replay fixtures have no prior history.
    with server(str(binary), backend) as port:
        model = "unversioned" if backend == "fs" else "versioned"
        results = {key: roundtrip(port, defs, key, link, model) for key, link in CASES.items()}
        write(out / "replay.json", results)
        check(len(results) == 4 and all(v["passed"] for v in results.values()), "replay failed")
        print(f"{backend}: {len(expected)} provider checks and {len(results)} keyed replays passed")


def client(binary, out):
    env = dict(os.environ, PYTHONDONTWRITEBYTECODE="1", PYTHONPATH=str(ADAPTER))
    run = out / "client"
    suite = subprocess.run([sys.executable, "-m", "witness.client_suite", "--bdp", binary,
                            "--out", run], cwd=out, env=env)
    with (out / "gate.json").open("w") as log:
        gate = subprocess.run([sys.executable, "-m", "witness.client_gate", run],
                              cwd=out, env=env, stdout=log)
    report = (out / "gate.json").read_text()
    print(report)
    check(suite.returncode == gate.returncode == 0, "strict projected CLI gate failed")
    totals = {k: v["passed"] for k, v in json.loads(report)["jobs"].items()}
    check(totals == {"bdp.projected": 12, "bdp.cli_package": 357, "bdp.cli_values": 459},
          f"client coverage changed: {totals}")


def stage_witnesses(destination):
    """Adapt only the RC6 launch selectors after verification of the vendor tree."""
    shutil.copytree(SERVICE.parent, destination)
    backend = '"rust:" + name + ":" + ("demo" if name == "inmem" else db),'
    sep = "\n                "
    for module, old, new in (
        ("client/witness/projected.py", 'env["BDP_SCOPE"] = url', 'env["BDP_REMOTE"] = url'),
        ("client/witness/cli_package.py", 'env["BDP_SCOPE"] = url', 'env["BDP_REMOTE"] = url'),
        ("service/witness/identity_matrix.py",
         sep.join(('"--scope",', backend, '"serve",')),
         sep.join(('"serve",', '"--store",', backend))),
    ):
        path = destination / module
        source = path.read_bytes()
        check(source.count(old.encode()) == 1, f"unexpected launcher in {module}")
        path.write_bytes(source.replace(old.encode(), new.encode()))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("job", choices=["client", "inmem", "pg", "fs", "kit-inmem", "kit-pg"])
    parser.add_argument("--binary", type=Path, default=ROOT / "target/debug/bdp")
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    subprocess.run([sys.executable, ROOT / "scripts/bdp-vendor.py"], check=True)
    binary = args.binary.resolve(strict=True)
    out = args.out.resolve()
    out.mkdir(parents=True, exist_ok=False)
    with binary.open("rb") as stream:
        sha = hashlib.file_digest(stream, "sha256").hexdigest()
    write(out / "build.json", {"job": args.job, "sha256": sha,
          "source": subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()})
    os.environ.update(V3_CORE_PROFILE="named", BDP_V3_SUITE="client" if args.job == "client" else "service")
    with tempfile.TemporaryDirectory() as tmp:
        staged = Path(tmp) / "v3"
        stage_witnesses(staged)
        os.environ["BDP_V3_LAUNCHERS"] = str(staged)
        if args.job == "client":
            client(binary, out)
        else:
            service(binary, args.job, out)
    with binary.open("rb") as stream:
        check(hashlib.file_digest(stream, "sha256").hexdigest() == sha, "binary changed during run")


if __name__ == "__main__":
    main()
