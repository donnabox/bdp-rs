"""Render the two local RC8.1.3 installation inputs from gastownhall/bdp.

Usage: python3 scripts/rc811-documents.py BDP_CHECKOUT NEW_DIRECTORY
Revision 55ee8243499dbd1008488333eda929a7bad5044d. No network access.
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


def render(root, dest, *, source_sections=False):
    generated = root / "specs/generated/combined"
    manifest = json.loads(verified(generated / "manifest.json",
                                  "7bc488d0c084f4b3658027e5c4de85beb14881f9ba12f62b915a809e38359909"))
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
            raw = verified(root / key, manifest["sources"][key])
            parts.append(raw if source_sections else raw.split(b"\n---\n", 1)[1])
        # Independent client trust inputs. This alternate assembly retains
        # publication front matter. Do not use it for PG provisioning.
        separator = b"" if source_sections else b"\n"
        documents[package] = b"---\n" + mapping + b"---\n" + separator.join(parts)
    dest.mkdir()
    for package, data in documents.items():
        path = dest / (package + ".md")
        path.write_bytes(data)
        print(hashlib.sha256(data).hexdigest(), path)


if __name__ == "__main__":
    if sys.argv[3:] not in ([], ["--source-sections"]):
        raise SystemExit("expected CHECKOUT DIRECTORY [--source-sections]")
    render(Path(sys.argv[1]), Path(sys.argv[2]), source_sections=bool(sys.argv[3:]))
