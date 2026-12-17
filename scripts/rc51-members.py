"""Generate opt-in RC5.1 bindings from the pinned offline check-writes.cjs --downstream bundle."""
from pathlib import Path
import json
import hashlib
import sys

source = Path(sys.argv[1])
manifest = (source / "manifest.json").read_bytes()
assert hashlib.sha256(manifest).hexdigest() == "37f4ffc8bc69a35bf56836df1042c03ce85713e87d41f2a46570e59ce5b191d1"
manifest = json.loads(manifest)
for path, digest in manifest["sha256"].items():
    assert hashlib.sha256((source / path).read_bytes()).hexdigest() == digest
ops = json.loads((source / "operations.json").read_text())
defs = json.loads((source / "split.schema.json").read_text())["$defs"]


def schema(node):
    # Keep inline schemas resolvable without a network fetch or an implicit base.
    used = {}

    def visit(v):
        if isinstance(v, list):
            for i in v:
                visit(i)
        if isinstance(v, dict):
            if "$ref" in v:
                key = v["$ref"].removeprefix("#/$defs/")
                if key not in used:
                    used[key] = defs[key]
                    visit(defs[key])
            for i in v.values():
                visit(i)
    visit(node)
    return {"kind": "json-type", "jsonSchema": {"kind": "inline",
            "text": json.dumps({**node, "$defs": used}, separators=(",", ":"))}}


catalog = {}
for path, op in ops.items():
    name = path.split("/")[1]
    args = defs[op["arguments"].split("/")[-1]]
    assert op["transport"] == ("GET" if name == "show" else "Call")
    params = [{"name": k, "required": k in args.get("required", []), "type": schema(v)}
              for k, v in args["properties"].items()]
    catalog[name] = {"parameters": params, "success": schema({"$ref": op["success"]})}
out = Path(__file__).resolve().parents[1] / "crates/bdp-protocol/src/rc51.json"
out.write_text(json.dumps({"authority": manifest["packageAuthority"], "members": catalog}, indent=2) + "\n")
