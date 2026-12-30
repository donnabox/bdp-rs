"""Run the expanded synthetic CLI suite against the ordinary bdp executable."""

import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys

VERSION = "0.2.3-rc.8.1.2"
IDS_SHA256 = "5f4e5d16789cf77aa4651da2913fff54abccf051971db1a778760aea59785bd8"
MOUNTS = ("0-root", "0-mounted")


def require(ok, message):
    if not ok:
        raise ValueError(message)


def unique(pairs):
    obj = dict(pairs)
    require(len(obj) == len(pairs), "duplicate JSON key")
    return obj


def load(raw):
    doc = json.loads(raw, object_pairs_hook=unique)
    require(doc["profile"] == "stress" and doc["seed"] == 812 and type(doc["seed"]) is int,
            "wrong profile or seed")
    return doc


def digest(binary):
    with binary.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def inventory(raw):
    ids = load(raw)["ids"]
    require(isinstance(ids, list) and ids == sorted(set(ids)), "invalid inventory")
    require(hashlib.sha256("\n".join(ids).encode()).hexdigest() == IDS_SHA256,
            "stress inventory changed, review the new cases before updating the pin")
    return ids


def verify(output, binary, sha, ids):
    report = load((output / "report.json").read_bytes())
    require(report["binary"] == str(binary) and report["sha256"] == sha == digest(binary),
            "wrong or changed executable")
    require(report["versions"] == dict.fromkeys(MOUNTS, VERSION), "wrong wire version")
    require(report["results"] == dict.fromkeys(ids, "PASS"), "missing or unsuccessful cases")
    require(report["counts"] == {"PASS": len(ids)} and type(report["counts"]["PASS"]) is int,
            "inconsistent counts")
    observed = []
    for mount in MOUNTS:
        rows = json.loads((output / mount / "observations.json").read_bytes(),
                          object_pairs_hook=unique)
        for name, row in rows.items():
            require(type(row["exit"]) is int and row["errors"] == [] and not row.get("blocked"),
                    f"incomplete observation {mount}/{name}")
            observed.append(f"{mount}/{name}")
    require(sorted(observed) == ids, "observation inventory mismatch")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--suite", type=Path, required=True)
    parser.add_argument("--executable", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    binary = args.executable.resolve(strict=True)
    output = args.output.absolute()
    require(not output.exists() and not output.is_symlink(), "output must be new")
    sha = digest(binary)
    suite = args.suite.resolve(strict=True)
    cmd = [str(suite / "bdp-conformance"), "client", "--profile", "stress", "--seed", "812"]
    ids = inventory(subprocess.check_output([*cmd, "--inventory"], cwd=suite))
    rc = subprocess.run([*cmd, "--executable", str(binary), "--expect-version", VERSION,
                         "--output", str(output)], cwd=suite).returncode
    if rc:
        return 1 if rc == 1 else 2
    verify(output, binary, sha, ids)
    print(f"PASS {len(ids)} CLI stress cases on {VERSION} for {sha}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
