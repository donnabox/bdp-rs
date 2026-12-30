"""Render the two local RC8.1.2 installation inputs from gastownhall/bdp.

Usage: python3 scripts/rc811-documents.py BDP_CHECKOUT NEW_DIRECTORY
Revision d69a6d4e0e889c91dc8ab1833f101620b5d81f65. No network access.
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
                                  "f8c2817d9d8ed9534f530553587ff5c32ccddede8fff25f5637cb56c98e00122"))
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
