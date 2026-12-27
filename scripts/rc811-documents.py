"""Render the two local RC8.1.1 installation inputs from gastownhall/bdp.

Usage: python3 scripts/rc811-documents.py BDP_CHECKOUT NEW_DIRECTORY
Revision f9dc15d225461f46b4ef4541e45037a500ef97cb. No network access.
"""
import hashlib
import json
from pathlib import Path
import sys


def verified(path, digest):
    data = path.read_bytes()
    if hashlib.sha256(data).hexdigest() != digest:
        raise ValueError(f"wrong input: {path}")
    return data


def render(root, dest):
    generated = root / "specs/generated/combined"
    manifest = json.loads(verified(generated / "manifest.json",
                                  "9ce698ea57428172cb49aa380dd808f33a99519890a9ba0bc73d11ed46718847"))
    verified(Path(__file__).resolve().parents[1] / "crates/bdp-protocol/src/rc811/contract.json",
             manifest["sha256"]["set1.schema.json"])
    documents = {}
    for package, sections in {"model": ["model", "values", "expressions", "distribution"],
                              "core": ["core", "wire"]}.items():
        source = package + ".yaml"
        mapping = verified(generated / source, manifest["sha256"][source])
        parts = []
        for section in sections:
            key = f"specs/src/packages/{package}/{section}.lumen.md"
            parts.append(verified(root / key, manifest["sources"][key]).split(b"\n---\n", 1)[1])
        documents[package] = b"---\n" + mapping + b"---\n" + b"\n".join(parts)
    dest.mkdir()
    for package, data in documents.items():
        path = dest / (package + ".md")
        path.write_bytes(data)
        print(hashlib.sha256(data).hexdigest(), path)


if __name__ == "__main__":
    render(Path(sys.argv[1]), Path(sys.argv[2]))
