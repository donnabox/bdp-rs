"""Lower the pinned Set 1 offline output, keeping all transitive schema refs local."""
import hashlib
import json
from pathlib import Path
import sys
import yaml

source = Path(sys.argv[1])
manifest = (source / "manifest.json").read_bytes()
# The Model source rename changed the manifest, preserving all wire inputs.
if hashlib.sha256(manifest).hexdigest() not in {
    "122dfdcda66e97a8bf6b08bd93fe56d48bb733b678cf65700cb52180be4aae8a",  # 02486238
    "ffe88c925bb27c6fea20246383f27ad609c5f91cc6bb3601a130467fcef00679",  # 57f0fbef
}:
    raise ValueError("expected the 02486238 or 57f0fbef Set 1 build")
manifest = json.loads(manifest)
for filename, digest in manifest["sha256"].items():
    if hashlib.sha256((source / filename).read_bytes()).hexdigest() != digest:
        raise ValueError(filename)
defs = json.loads((source/"set1.schema.json").read_text())["$defs"]
ops = json.loads((source/"operations.json").read_text())
packages = {k: yaml.safe_load((source/f"{k}.yaml").read_text()) for k in ("model","core","stdlib")}


def closed(root):
    closure = {}

    def walk(node):
        if isinstance(node, dict):
            if "$ref" in node:
                key = node["$ref"].removeprefix("#/$defs/")
                if key not in closure:
                    closure[key] = defs[key]
                    walk(defs[key])
            for v in node.values():
                walk(v)
        elif isinstance(node, list):
            for v in node:
                walk(v)
    walk(root)
    return dict(root, **{"$defs": closure}) if closure else root


def schema(root):
    return {"kind":"json-type","jsonSchema":{"kind":"inline","text":json.dumps(closed(root), separators=(",",":"))}}


def member(package, name):
    return {"packageAuthority":manifest["authorities"][package],"memberName":name,
            "address":f"sys/packages/{package}/{name}"}


types = []
for package, bundle in packages.items():
    # Domain types still present in the draft are outside the generic profile.
    if package == "stdlib":
        continue
    for name, spec in bundle["beadTypes"].items():
        t = member(package, name)
        t["about"] = spec.get("$metadata",{}).get("description")
        key = f"{package}.{name}"
        if key == "core.rel":
            key += "__any__any"
        t["bodySchema"] = schema({"$ref":"#/$defs/"+key})
        if "refines" in spec:
            parent = spec["refines"]
            if "." not in parent:
                parent = package + "." + parent
            owner, type_name = parent.split(".")
            t["refines"] = {"authority":manifest["authorities"][owner],"type":owner+"/"+type_name}
        t["abstract"] = spec.get("abstract", False) or name == "Annotation"
        types.append(t)

operations = {}
for path, op in ops.items():
    package, name = path.split("/")
    decl = packages[package]["operations"][name]
    args = defs[op["arguments"].split("/")[-1]]
    result = member(package,name)
    result["parameters"] = []
    for key, node in args["properties"].items():
        p = decl["parameters"][key]
        meta = p.get("$metadata", {})
        ty = schema(node)
        if p.get("type") in ("string","integer","bool","number","SearchMode","Rev","PathString"):
            ty = {"kind":"scalar","of":p["type"] if p["type"] in ("integer","bool","number") else "string"}
        if key == "direction":
            ty = {"kind":"scalar","of":"string"}
        if key == "roots":
            ty = {"kind":"array","element":{"kind":"ref"}}
        if key == "edgeTypes":
            ty = {"kind":"array","element":{"kind":"scalar","of":"string"}}
        result["parameters"].append(dict(name=key, type=ty, required=key in args.get("required",[]),
            about=meta.get("description"), metadata={"extern":{"cli":meta.get("extern.cli",{})}}))
    result["success"] = schema({"$ref":op["success"]})
    result["arguments"] = closed({"$ref":op["arguments"]})
    result["about"] = decl.get("$metadata",{}).get("description")
    operations[path] = result
out = Path(__file__).resolve().parents[1]/"crates/bdp-protocol/src/stdlib/installed.json"
out.write_text(json.dumps({"authorities":manifest["authorities"],"types":types,"operations":operations},indent=2)+"\n")
