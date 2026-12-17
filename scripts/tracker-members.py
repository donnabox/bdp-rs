"""Lower the two literate tracker contracts using the Lumen parser. Run with --check in CI."""
import argparse
import json
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[1]


def schema(t):
    if "ArrayType" in t:
        return dict(kind="array", element=schema(t["ArrayType"]["element"]))
    if "UnionType" in t:
        return dict(kind="union", options=[schema(o) for o in t["UnionType"]["options"]])
    if "RecordType" in t:
        fields = [field(f) for f in t["RecordType"]["fields"]]
        return dict(kind="record", open=True, properties=fields)
    name, = t["TypeRef"]["name"]["path"]
    if name == "null":
        return dict(kind="literal", value=None)
    if name not in ("string", "number", "integer", "bool"):
        raise ValueError(f"Unhandled tracker field type {name}")
    return dict(kind="scalar", of=name)


def field(f):
    return dict(name=f["name"], type=schema(f["type"]), required=not f["optional"])


def package(parser, name):
    source = ROOT / f"docs/heads/{name}.lumen.md"
    ast = json.loads(subprocess.check_output([parser, "parse", source, "--json"]))
    module, = [item["Declaration"]["ModuleBlockDeclaration"] for item in ast["items"]
               if "Declaration" in item]
    if module["name"] != name:
        raise ValueError(f"Wrong module in {source}")
    types = {}
    operations = {}
    for element in module["elements"]:
        if "TypeDeclaration" in element:
            t = element["TypeDeclaration"]
            # Return records describe derived values, not independently addressable beads.
            if t["name"] not in ("Issue", "PullRequest"):
                continue
            record, = t["conformance"]
            types[t["name"]] = schema(record)
        else:
            fn = element["FunctionDeclaration"]
            params = []
            for index, arg in enumerate(fn["parameters"]):
                param = field(arg)
                key = param["name"]
                hints = {}
                if param["required"] or key == "dimension":
                    hints["positional"] = index
                if key == "text":
                    hints["flag"] = "query"
                if key in ("limit", "depth", "days"):
                    hints["short"] = "n" if key == "limit" else "d"
                    hints["default"] = {"limit": 100 if fn["name"] == "ready" else 50, "depth": 3, "days": 30}[key]
                if key == "direction":
                    hints["default"] = "down"
                param["metadata"] = {"extern": {"cli": hints}}
                params.append(param)
            operations[fn["name"]] = params
    lookup = {"github": "getIssue", "linear": "issue"}[name]
    return dict(types=types, lookup=lookup, operations=operations)


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--lumen", default="lumen")
    cli.add_argument("--check", action="store_true")
    args = cli.parse_args()
    for name in ["github", "linear"]:
        path = ROOT / f"crates/bdp-trackers/src/{name}.json"
        data = json.dumps(package(args.lumen, name), indent=2) + "\n"
        if args.check:
            if data != path.read_text():
                raise SystemExit(f"Stale tracker declarations: {path}")
        else:
            path.write_text(data)
