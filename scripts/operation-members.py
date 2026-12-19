"""Generate reflected BeadSchemas and test inputs from the pinned operation draft."""
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile

PIN = "63ade99586917dedf9af39ca06947dab9013f307"
bdp = Path(sys.argv[1]).resolve()
here = Path(__file__).resolve().parent
if subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=bdp, text=True).strip() != PIN:
    raise SystemExit("expected gastownhall/bdp at " + PIN)
with tempfile.TemporaryDirectory() as tmp:
    path = Path(tmp) / "schema.json"
    subprocess.run(["node", "scripts/operation/check.cjs", path], cwd=bdp, check=True)
    defs = json.loads(path.read_text())["$defs"]


def inline(value):
    # Keep recursive schemas closed over their own definitions. No network resolver.
    closure = {}

    def include(schema):
        for name in re.findall(r'#/\$defs/(\w+)', json.dumps(schema)):
            if name not in closure:
                closure[name] = defs[name]
                include(defs[name])

    include(value)
    text = json.dumps({"$defs": closure, **value}, separators=(",", ":"))
    return dict(kind="json-type", jsonSchema=dict(kind="inline", text=text))


def properties(schema, seen=(), skip=()):
    return [dict(name=k, type=lower(v, seen), required=k in schema.get("required", []))
            for k, v in schema["properties"].items() if k not in skip]


def lower(schema, seen=()):
    if "$ref" in schema:
        name = schema["$ref"].split("/")[-1]
        if name == "ResourceRef":  # All ref<T> occurrences in this draft target Operation.
            return dict(kind="ref", to={"type": "Operation"})
        if name == "Signature" or name in seen:
            return inline(schema)
        return lower(defs[name], (*seen, name))
    if "oneOf" in schema:
        return {"kind": "d-u", "arms": [
            dict(tag=a["properties"]["kind"]["const"],
                 payload=dict(kind="record", properties=properties(a, seen, ["kind"]), open=False))
            for a in schema["oneOf"]]}
    if not schema:
        return {"kind": "any"}
    if schema["type"] == "array":
        return dict(kind="array", element=lower(schema["items"], seen))
    if schema["type"] == "string":
        constraints = {k: v for k, v in schema.items() if k != "type"}
        return dict(kind="scalar", of="string", **({"constraints": constraints} if constraints else {}))
    if schema["type"] == "object":
        if isinstance(schema["additionalProperties"], dict) or "propertyNames" in schema:
            return inline(schema)
        return dict(kind="record", properties=properties(schema, seen), open=schema["additionalProperties"])
    raise ValueError(schema)


doc = (bdp / "specs/src/packages/operation/examples.lumen.md").read_text()
examples = {name: json.loads(data) for name, data in re.findall(
    r"^## (\w+)\n[^#]*?```json\n([\s\S]*?)\n```", doc, re.M)}
assert set(examples) == {"eval", "exec", "lambda", "cond", "map"}
members = {name: dict(parameters=properties(defs["Args_" + name]), success=lower(defs["Success_" + name]))
           for name in examples}
out = here.parent / "crates/bdp-protocol/src/server/operation/members.json"
out.write_text(json.dumps(members, indent=2) + "\n")
(here / "operation-examples.json").write_text(json.dumps(examples, indent=2) + "\n")
