#!/usr/bin/env python3
"""Build the reflection fixture that `crates/bdp-cli/tests/project.rs` serves.

The asdesired package (gastownhall/bdp#871) has no scope that serves it yet, so this lowers its
GENERATED CATALOG into what `stdlib/reflect` would answer for it: whole PackageMember beads, with
every `extern.cli` hint in the metadata bag bdp-cli §6.1 puts it in. The test then serves these
members from a scope, and the client projects its commands from `reflect` alone.

What moves, catalog -> reflection (each one a place the two layouts differ):
- An operation's own hints (`name`, `aliases`, `hidden`, `modeOf`) go to the operation bead's
  `metadata.extern.cli`. `name` is dropped where it equals the words bdp-cli §6.2 derives from
  the path, so the client's derivation is what the test exercises. An alias becomes an absolute
  command path (`view` -> `/view`, `comments add` -> `/comments/add`), as `CliOperationHints`
  declares it.
- Each parameter's hints, which the catalog folds into the operation's
  `metadata.extern.cli.parameters`, go to that parameter's own `metadata.extern.cli`.
- `mount` is dropped. bdp-cli §6.1 puts it in the package's front matter, and `reflect` returns
  members, not packages, so it has no carrier here. Every asdesired operation mounts at `/`, the
  default, so nothing is lost for this corpus.
- A type's property hints go to each property's own `metadata` in the BeadType's `bodySchema`.
- A catalog type, written as Lumen source text, is lowered to a BeadSchema value: scalars,
  arrays, literal unions and refs structurally; a named type from the package's schema bundle by
  its JSON Schema facets; a Core type the structural subset cannot say (Scope, QueryExpr,
  SortKey, ...) by the `JsonType` escape, citing its `$defs` entry in the pinned schema bundle.

Usage: gen.py <bdp checkout> <bdp commit> <out dir>
"""

import json
import os
import re
import subprocess
import sys

BDP, COMMIT, OUT = sys.argv[1], sys.argv[2], sys.argv[3]
RAW = "https://raw.githubusercontent.com/gastownhall/bdp/{}/specs/generated/schema/{}.schema.json"


def show(path):
    return json.loads(subprocess.check_output(["git", "-C", BDP, "show", f"{COMMIT}:{path}"]))


CATALOG = show("specs/generated/callables/asdesired.callables.json")
ISSUE = show("specs/generated/callables/issue.callables.json")
SCHEMA = {
    name: show(f"specs/generated/schema/{name}.schema.json").get("$defs", {})
    for name in ("asdesired", "issue", "stdlib", "core")
}


def json_type(bundle, name):
    return {"kind": "json-type",
            "jsonSchema": {"kind": "url", "url": RAW.format(COMMIT, bundle)},
            "id": f"#/$defs/{name}"}


def from_json_schema(d, bundle, name):
    """A schema-bundle definition, by its facets: the structural subset, else the escape."""
    if "$ref" in d and len(d) <= 2:
        file, _, ptr = d["$ref"].partition("#/$defs/")
        target = file.removesuffix(".schema.json") or bundle
        return lower_named(ptr, target)
    if "enum" in d:
        return {"kind": "union", "options": [{"kind": "literal", "value": v} for v in d["enum"]]}
    t = d.get("type")
    facets = {k: d[k] for k in ("minimum", "maximum", "exclusiveMinimum", "exclusiveMaximum",
                                "multipleOf", "minLength", "maxLength", "pattern", "format") if k in d}
    of = {"string": "string", "integer": "integer", "number": "number", "boolean": "bool"}.get(t)
    if of:
        s = {"kind": "scalar", "of": of}
        if facets:
            s["constraints"] = facets
        return s
    if t == "array" and isinstance(d.get("items"), dict):
        a = {"kind": "array", "element": from_json_schema(d["items"], bundle, name)}
        if d.get("uniqueItems"):
            a["constraints"] = {"uniqueItems": True}
        return a
    return json_type(bundle, name)


def lower_named(name, prefer=None):
    for bundle in ([prefer] if prefer else []) + ["asdesired", "issue", "stdlib", "core"]:
        d = SCHEMA.get(bundle, {}).get(name)
        if d is not None:
            # A FieldPath is structurally `[ string ]`, but a client spells it `status`, not
            # `["body","status"]`, so it must know the type by name: the escape keeps the name.
            if name in CITED:
                return json_type(bundle, name)
            return from_json_schema(d, bundle, name)
    raise SystemExit(f"no schema for {name}")


# Core types a client reads by name (its own spelling of them), so they are cited, not unfolded.
CITED = {"FieldPath", "SortKey"}


def lower(t):
    """A catalog type (Lumen source text) as a BeadSchema value."""
    t = t.strip()
    m = re.fullmatch(r"\[\s*(.+?)\s*\]", t)
    if m:
        return {"kind": "array", "element": lower(m.group(1))}
    if re.fullmatch(r'"[^"]*"(\s*\|\s*"[^"]*")*', t):
        return {"kind": "union",
                "options": [{"kind": "literal", "value": v} for v in re.findall(r'"([^"]*)"', t)]}
    # `unpinned<T>` is `ref<T> { rev?: null }` (core.lumen); a BeadSchema `Ref` has only `to`, so
    # the forbidden `rev` has no carrier and both lower alike.
    m = re.fullmatch(r"(?:ref|unpinned)<\s*(\w+)\s*>", t)
    if m:
        return {"kind": "ref"} if m.group(1) == "any" else {"kind": "ref", "to": {"type": m.group(1)}}
    scalar = {"bool": "bool", "string": "string", "text": "string", "markdown": "string",
              "integer": "integer", "number": "number"}
    if t in scalar:
        return {"kind": "scalar", "of": scalar[t]}
    if t == "any":
        return {"kind": "json-type", "jsonSchema": {"kind": "inline", "text": "{}"}}
    if t == "selector":
        return json_type("core", "selector")
    return lower_named(t)


def words(path):
    """bdp-cli §6.2: the path without its package, each segment lowered to a dashed word."""
    return " ".join(re.sub(r"(?<!^)(?=[A-Z])", "-", s).lower() for s in path.split("/")[1:])


def command_path(name):
    return "/" + "/".join(name.split())


def meta(cli):
    return {"extern": {"cli": cli}} if cli else None


def bead(kind, member_id, body, metadata):
    b = {"id": {"id": member_id}, "type": kind, "storageClass": "intrinsic", "body": body}
    if metadata:
        b["metadata"] = metadata
    return b


def operation(c):
    h = dict(c["metadata"].get("extern", {}).get("cli", {}))
    phints = h.pop("parameters", {})
    h.pop("mount", None)
    if h.get("name") == words(c["path"]):
        del h["name"]
    if "aliases" in h:
        h["aliases"] = [command_path(a) for a in h["aliases"]]
    params = []
    for p in c["parameters"]:
        d = {"name": p["name"], "type": lower(p["type"])}
        if "required" in p:
            d["required"] = p["required"]
        if p["name"] in phints:
            d["metadata"] = meta(phints[p["name"]])
        params.append(d)
    body = {"memberName": c["path"], "signature": {"parameters": params}}
    if c.get("summary"):
        body["about"] = c["summary"]
    for k in ("pure", "safe", "idempotent", "atomic"):
        if k in c:
            body[k] = c[k]
    # The member is called at its path, which is also what the corpus names.
    return bead("operation", c["path"], body, meta(h))


def beadtype(pack, t):
    hints = t["metadata"]["extern"]["cli"].get("properties", {})
    d = SCHEMA["issue"][t["type"]]
    required = set(d.get("required", []))
    props = []
    for name, ps in d["properties"].items():
        p = {"name": name, "type": from_json_schema(ps, "issue", name), "required": name in required}
        if name in hints:
            p["metadata"] = meta(hints[name])
        props.append(p)
    path = f"{pack}/{t['type']}"
    body = {"memberName": path, "bodySchema": {"kind": "record", "properties": props, "open": False},
            "supertypes": []}
    return bead("beadtype", path, body, None)


members = [operation(c) for c in CATALOG["callables"]]
members += [beadtype(ISSUE["pack"], t) for t in ISSUE.get("types", [])]
os.makedirs(OUT, exist_ok=True)
with open(os.path.join(OUT, "members.json"), "w", encoding="utf-8") as f:
    json.dump(members, f, indent=1, ensure_ascii=False)
    f.write("\n")
print(f"{len(members)} members -> {OUT}/members.json")
