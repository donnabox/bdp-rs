#!/usr/bin/env python3
"""Reproduce the two upstream snapshots or verify every byte without a network."""
import argparse
import hashlib
import json
import re
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DEST = ROOT / "third_party/bdp"
TAG = "bdp-core-0.2.3-rc6"
TAG_ID = "a8ab96e002e927e6e3c51b35098b5fea5e927d39"
COMMIT = "18a819a45d7d5a73072bb27a7b81c7f0684201e1"
NAMED = "334454a4fbece71f7b3c6ec14532acecd91de4b7"
KIT = "c9a97525f098e87250567b6c10da07e649b2ee11"  # upstream #966, named profile
V3 = "conformance/v3/"
SERVICE = V3 + "service/"
CLIENT = V3 + "client/"


def sha(data):
    return hashlib.sha256(data).hexdigest()


def lock(files):
    rows = ["repository https://github.com/gastownhall/bdp", f"tag {TAG} {TAG_ID}",
            f"commit {COMMIT}", f"named {NAMED}", f"kit {KIT}"]
    for path, data in sorted(files.items()):
        blob = hashlib.sha1(f"blob {len(data)}\0".encode() + data).hexdigest()
        rows.append(f"file {len(data)} {sha(data)} {blob} {path}")
    body = ("\n".join(rows) + "\n").encode()
    return body + f"lock {sha(body)}\n".encode()


def upstream(repo):
    def git(*args):
        return subprocess.check_output(["git", "-C", repo, *args])

    def oid(ref):
        return git("rev-parse", "--verify", ref).decode().strip()

    if oid("refs/tags/" + TAG) != TAG_ID or oid(TAG_ID + "^{commit}") != COMMIT:
        raise ValueError("unexpected BDP tag or target")
    paths = git("ls-tree", "-r", "--name-only", COMMIT, V3).decode().splitlines()
    kit = {"scripts/current-provider-kit.mjs", "scripts/v02-provider-kit.mjs",
           "specs/generated/core.lumen", "specs/generated/core.md"}
    selected = {"LICENSE", CLIENT + "rc6-lock.json", SERVICE + "GET.md",
                SERVICE + "pyproject.toml", SERVICE + "pin.json", SERVICE + "fixtures/regression/identity-keys.json",
                SERVICE + "fixtures/rc6/set1.schema.json", SERVICE + "fixtures/rc6/operations.json"}
    kit.update(git("ls-tree", "-r", "--name-only", KIT,
                        "scripts/v02-provider-kit").decode().splitlines())
    for path in paths:
        if path.startswith((CLIENT + "witness/", SERVICE + "witness/", SERVICE + "bdp_provider/")):
            if path.endswith(".py"):
                selected.add(path)
        elif path in {CLIENT + "requirements.txt", SERVICE + "requirements.txt"}:
            selected.add(path)
    files = {"spec/" + p: git("cat-file", "blob", COMMIT + ":" + p) for p in selected}
    if oid(KIT + "^") != NAMED:
        raise ValueError("unexpected kit parent")
    files.update({"kit/" + p: git("cat-file", "blob", KIT + ":" + p) for p in kit})
    frozen = json.loads(files["spec/" + CLIENT + "rc6-lock.json"])
    if frozen["pin"] != NAMED:
        raise ValueError("client contract drift")
    for path, digest in frozen["hashes"].items():
        if not re.fullmatch(r"specs/[a-zA-Z0-9./_-]+", path) or ".." in path:
            raise ValueError(path)
        data = git("cat-file", "blob", NAMED + ":" + path)
        if sha(data) != digest:
            raise ValueError(path)
        files["named/" + path] = data
    return files


def local():
    files = {}
    for path in DEST.rglob("*"):
        if path.is_symlink():
            raise ValueError(f"symlink in vendor tree: {path}")
        if not path.is_dir():
            files[path.relative_to(DEST).as_posix()] = path.read_bytes()
    return files


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", metavar="BDP_REPO")
    parser.add_argument("--write", metavar="BDP_REPO")
    args = parser.parse_args()
    if args.write and args.check:
        parser.error("choose --write or --check")
    if (ROOT / "scripts/spec-pin").read_text().strip() != NAMED[:8]:
        raise ValueError("legacy cross-check pin drift")
    if args.write or args.check:
        files = upstream(args.write or args.check)
        files["bdp.pin"] = lock(files)
        if args.write:
            extra = local().keys() - files.keys()
            if extra:
                raise ValueError(f"remove obsolete vendor files explicitly: {sorted(extra)}")
            for path, data in files.items():
                target = DEST / path
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(data)
        if local() != files:
            raise ValueError("vendor differs from upstream")
    files = local()
    pin = files.pop("bdp.pin")
    if not files.get("spec/LICENSE") or lock(files) != pin:
        raise ValueError("BDP lock mismatch: check additions, removals, edits and upstream pin")
    print(f"Verified {len(files)} files from {TAG} and named profile {NAMED[:8]} with kit {KIT[:8]}")


if __name__ == "__main__":
    main()
