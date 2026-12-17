#!/usr/bin/env python3
"""Build the reflection fixture that `crates/bdp-cli/tests/project.rs` serves.

Lower the proposed catalog or a vendored asdesired snapshot into the shape
returned by `stdlib/reflect`, including whole PackageMember beads, with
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
- A non-root package mount is folded into the command name. Aliases are absolute.
- A type's property hints go to each property's own `metadata` in the BeadType's `bodySchema`.
- Expand named types structurally. Only recursive edges cite a pinned definition. A
  parameter's Lumen spelling distinguishes Core CLI conventions from identical array shapes.

Usage: gen.py <bdp checkout> <bdp commit> <out dir> [<stdlib dir>]
       gen.py <bdp checkout> --bd <out dir> <beads source snapshot>
       gen.py <bdp checkout> <bdp commit> <out dir> --catalog <directory> <routes.json>
"""

import json
import os
from pathlib import Path
import re
import subprocess
import sys

BDP, COMMIT, OUT = sys.argv[1], sys.argv[2], sys.argv[3]
BD = Path(sys.argv[4]) / "internal/httpapi" if COMMIT == "--bd" else None
snapshot = sys.argv[4:5] == ["--catalog"]
if snapshot:
    if len(sys.argv) != 7:
        sys.exit("expected --catalog <directory> <routes.json>")
    vendored = Path(sys.argv[5])
if BD:
    vendored = BD / "bdpcatalog/experimental/asdesired"
    COMMIT = re.search(r"^commit ([0-9a-f]{40})$", (vendored / "PIN").read_text(), re.M)[1]
RAW = "https://raw.githubusercontent.com/gastownhall/bdp/{}/specs/generated/schema/{}.schema.json"


def show(path):
    # bd vendors the catalog and schemas. Take the missing Issue property
    # hints from the same BDP revision as those files.
    if (BD or snapshot) and path != "specs/generated/callables/issue.callables.json":
        return json.loads((vendored / Path(path).name).read_text())
    return json.loads(subprocess.check_output(["git", "-C", BDP, "show", f"{COMMIT}:{path}"]))


if BD or snapshot:
    package = "proposed" if (vendored / "proposed.callables.json").exists() else "asdesired"
else:
    COMMIT = subprocess.check_output(["git", "-C", BDP, "rev-parse", f"{COMMIT}^{{commit}}"], text=True).strip()
    names = subprocess.check_output(["git", "-C", BDP, "ls-tree", "--name-only", f"{COMMIT}:specs/generated/callables"], text=True)
    package = "proposed" if "proposed.callables.json" in names.splitlines() else "asdesired"
CATALOG = show(f"specs/generated/callables/{package}.callables.json")
ISSUE = show("specs/generated/callables/issue.callables.json")
bundles = [package, "issue", "stdlib", "core"]
if snapshot:
    bundles.extend(name for name in ("memory", "ops", "demo") if (vendored / f"{name}.schema.json").exists())
SCHEMA = {
    name: show(f"specs/generated/schema/{name}.schema.json").get("$defs", {})
    for name in bundles
}


def issue_type_words():
    d = SCHEMA["issue"].get("IssueType") or SCHEMA[package].get("IssueType") or {}
    return d.get("enum") or [o.get("const") for o in d.get("oneOf", []) if "const" in o]


def json_type(bundle, name):
    return {"kind": "json-type",
            "jsonSchema": {"kind": "url", "url": RAW.format(COMMIT, bundle)},
            "id": f"#/$defs/{name}"}


def from_json_schema(d, bundle, stack=()):
    """Expand structural definitions, cutting only cycles on the current path."""
    if "$ref" in d:
        file, _, ptr = d["$ref"].partition("#/$defs/")
        target = file.removesuffix(".schema.json") or bundle
        return lower_named(ptr, target, stack)
    if "const" in d or d.get("type") == "null":
        return {"kind": "literal", "value": d.get("const")}
    if "enum" in d:
        return {"kind": "union", "options": [{"kind": "literal", "value": v} for v in d["enum"]]}
    if "oneOf" in d or "anyOf" in d:
        choices = d.get("oneOf", d.get("anyOf"))
        tags = [c.get("properties", {}).get("kind", {}).get("const") for c in choices]
        if all(isinstance(tag, str) and "kind" in c.get("required", []) for tag, c in zip(tags, choices)):
            arms = []
            for tag, c in zip(tags, choices):
                payload = record(c, bundle, stack, discriminator="kind")
                arm = {"tag": tag}
                if payload["properties"] or payload["open"]:
                    arm["payload"] = payload
                arms.append(arm)
            return {"kind": "d-u", "arms": arms}
        return {"kind": "union", "options": [from_json_schema(c, bundle, stack) for c in choices]}
    t = d.get("type")
    of = {"string": "string", "integer": "integer", "number": "number", "boolean": "bool"}.get(t)
    if of:
        s = {"kind": "scalar", "of": of}
        keys = ("minimum", "maximum", "exclusiveMinimum", "exclusiveMaximum",
                "multipleOf", "minLength", "maxLength", "pattern", "format")
    elif t == "array":
        s = {"kind": "array", "element": from_json_schema(d.get("items", {}), bundle, stack)}
        keys = ("minItems", "maxItems", "uniqueItems")
    elif t == "object" and isinstance(d.get("additionalProperties", True), bool):
        return record(d, bundle, stack)
    elif t == "object" and isinstance(d.get("additionalProperties"), dict):
        # An open BeadSchema record cannot constrain arbitrary map values.
        return {"kind": "json-type", "jsonSchema": {"kind": "inline", "text": json.dumps(d)}}
    elif not set(d).difference({"description", "title", "default"}):
        return lower("any")
    else:
        raise ValueError(f"unsupported schema at {stack}: {d}")
    facets = {k: d[k] for k in keys if k in d}
    if facets:
        s["constraints"] = facets
    return s


def record(d, bundle, stack, discriminator=None):
    props = []
    for name, prop in d.get("properties", {}).items():
        if name == discriminator:
            continue
        p = {"name": name, "type": from_json_schema(prop, bundle, stack),
             "required": name in d.get("required", [])}
        if prop.get("description"):
            p["about"] = prop["description"]
        props.append(p)
    return {"kind": "record", "properties": props, "open": d.get("additionalProperties", True)}


def lower_named(name, prefer=None, stack=()):
    for bundle in ([prefer] if prefer else SCHEMA):
        d = SCHEMA[bundle].get(name)
        if d is not None:
            key = (bundle, name)
            if key in stack:
                # A BeadSchema Ref denotes a resource, never a recursive type.
                return json_type(bundle, name)
            return from_json_schema(d, bundle, stack + (key,))
    raise SystemExit(f"no schema for {name}")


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
    return lower_named(t)


def words(path):
    """bdp-cli §6.2: the path without its package, each segment lowered to a dashed word."""
    return " ".join(re.sub(r"(?<!^)(?=[A-Z])", "-", s).lower() for s in path.split("/")[1:])


def command_path(name):
    return "/" + "/".join(name.lstrip("/").split())


def meta(cli):
    return {"extern": {"cli": cli}} if cli else None


def bead(kind, member_id, body, metadata):
    b = {"id": {"id": f"sys/packages/{member_id}"}, "type": kind, "storageClass": "intrinsic", "body": body}
    if metadata:
        b["metadata"] = metadata
    return b


def operation(c):
    h = dict(c.get("metadata", {}).get("extern", {}).get("cli", {}))
    # #922: each parameter carries its own hints; the folded op-level map is the older layout.
    phints = h.pop("parameters", {})
    mount = h.pop("mount", "/").strip("/")
    if mount and "modeOf" not in h:
        h["name"] = " ".join([*mount.split("/"), h.get("name", words(c["path"]))])
    if h.get("name") == words(c["path"]):
        del h["name"]
    if "aliases" in h:
        h["aliases"] = [command_path(a) for a in h["aliases"]]
    params = []
    for p in c["parameters"]:
        d = {"name": p["name"], "type": lower(p["type"])}
        if "required" in p:
            d["required"] = p["required"]
        pcli = p.get("metadata", {}).get("extern", {}).get("cli") or phints.get(p["name"])
        pmeta = {k: v for k, v in p.get("metadata", {}).items() if k != "extern"}  # e.g. bdp.property
        # The interim service mappings in asdesired, "How a service answers stdlib".
        if c["path"] in ("issue/create", "issue/update"):
            pairs = {"acceptance": "acceptanceCriteria", "estimate": "estimatedMinutes",
                     "due": "dueAt", "defer": "deferUntil"}
            if p["name"] in pairs:
                pmeta.setdefault("bdp", {}).setdefault("property", pairs[p["name"]])
        if p["type"] in ("Scope", "FieldPath", "[ FieldPath ]", "[ SortKey ]"):
            pmeta["lumen"] = {"type": p["type"]}
        # The package documents P0-P4. Publish the accepted prefix explicitly
        # so clients can use it without guessing from an integer range.
        if p["type"] == "Priority":
            pmeta.setdefault("bdp", {})["integerPrefix"] = "P"
        if pcli or pmeta:
            d["metadata"] = {**pmeta, **(meta(pcli) or {})}
        if p.get("about"):
            d["about"] = p["about"]
        params.append(d)
    body = {"memberName": c["path"], "signature": {"parameters": params}}
    if c.get("about") or c.get("summary"):
        body["about"] = c.get("about") or c["summary"]
    for k in ("pure", "safe", "idempotent", "atomic"):
        if k in c:
            body[k] = c[k]
    # The member name is the corpus path. Its resource id includes the package root.
    return bead("operation", c["path"], body, meta(h))


def beadtype(pack, t, supertypes, metadata):
    # #922: a type lists its properties, each with its own hints; older catalogs fold them into
    # the type's `metadata.extern.cli.properties`.
    hints = {q["name"]: q["metadata"]["extern"]["cli"] for q in t.get("properties", [])
             if q.get("metadata", {}).get("extern", {}).get("cli")}
    hints = hints or t.get("metadata", {}).get("extern", {}).get("cli", {}).get("properties", {})
    d = SCHEMA["issue"].get(t["type"], {"properties": {}})
    required = set(d.get("required", []))
    props = []
    for name, ps in d["properties"].items():
        p = {"name": name, "type": from_json_schema(ps, "issue"), "required": name in required}
        if name in hints:
            p["metadata"] = meta(hints[name])
        if pack == "issue" and name == "priority":
            p.setdefault("metadata", {}).setdefault("bdp", {})["integerPrefix"] = "P"
        props.append(p)
    path = f"{pack}/{t['type']}"
    body = {"memberName": path, "bodySchema": {"kind": "record", "properties": props, "open": False},
            "supertypes": []}
    # A declared type names its parent (`refines`); the service computes `supertypes` from it.
    if supertypes:
        body["refines"] = {"type": supertypes[0]}
    return bead("beadtype", path, body, metadata)


# GAPS: what a scope's `reflect` would answer that the generated catalog does not carry, filled
# here from the spec so the client is tested on the real carriers. Each is printed, so a sync run
# says what the catalog is missing.
GAPS = []

# asdesired.lumen.md "Type-owned writes": a type's `bdp.create`/`bdp.update` metadata names its
# registered writes, and `reflect` reports them with the type. The catalog exports no type metadata.
REGISTRATIONS = {"Issue": {"create": "issue/create", "update": "issue/update"}}


def word_type(w):
    return w[0].upper() + w[1:]


callables = CATALOG["callables"]
if snapshot:
    # The server's route manifest, not a list of command spellings. A catalog
    # may describe multiple implementations with incompatible CLI names.
    routes = json.loads(Path(sys.argv[6]).read_text())
    if not isinstance(routes, list) or not routes or not all(isinstance(r, str) for r in routes):
        sys.exit("expected a nonempty JSON array of operation paths")
    served = set(routes)
    callables = [c for c in callables if c["path"] in served]
    missing = served - {c["path"] for c in callables}
    if missing:
        sys.exit(f"unrecognized routes: {sorted(missing)}")
    # Demo handlers with their own signatures do not inherit the upstream
    # fixture's provisional type registrations.
    REGISTRATIONS = {}
if BD:
    # Until bd reflects these operations, publish only its actual handler table.
    source = (BD / "bdp_packages.go").read_text()
    table = re.search(r"var bdpServedOps = map\[string\]bdpPackageOp\{(.*?)^\}", source, re.M | re.S)
    if not table:
        sys.exit("cannot identify bd's served operations")
    served = set(re.findall(r'^\s*"([^"]+)":', table[1], re.M))
    callables = [c for c in callables if c["path"] in served]
    if not served or len(callables) != len(served):
        sys.exit(f"check catalog for unrecognized routes: {served - {c['path'] for c in callables}}")
    print(f"bd serves {len(served)} operations from {COMMIT}")
members = [operation(c) for c in callables]
for t in ISSUE.get("types", []):
    reg = {verb: path for verb, path in REGISTRATIONS.get(t["type"], {}).items()
           if any(c["path"] == path for c in callables)}
    if reg and not t.get("metadata", {}).get("bdp"):
        GAPS.append(f"issue/{t['type']}: registrations {reg} (bdp.create/bdp.update) not in the catalog")
    parent = t.get("refines")
    parents = [f"{ISSUE['pack']}/{parent}"] if parent and parent != "Bead" else []
    members.append(beadtype(ISSUE["pack"], t, parents, {"bdp": reg} if reg else None))
# The issue subtypes, one per `IssueType` word (`bug` is declared `issue/Bug`, type path `issue/bug`); each refines `issue/Issue`.
# The catalog exports only `Issue`, so a client could resolve no type word.
known = {t["type"] for t in ISSUE.get("types", [])}
words = issue_type_words()
if not words:
    sys.exit("no IssueType enum in the issue or asdesired schema bundle")
missing = [word_type(w) for w in words if word_type(w) not in known]
if missing:
    GAPS.append(f"issue subtypes not in the catalog: {', '.join(missing)}")
for name in missing:
    members.append(beadtype(ISSUE["pack"], {"type": name, "properties": []}, ["issue/Issue"], None))
os.makedirs(OUT, exist_ok=True)


def write(path, data):
    with open(path, "w", encoding="utf-8") as f:
        json.dump(data, f, indent=1, ensure_ascii=False)
        f.write("\n")
    print(f"Generated {path}")


write(os.path.join(OUT, "members.json"), members)
if not (BD or snapshot) and len(sys.argv) > 4:
    stdlib = sys.argv[4]
    ops = [b for b in members if b["type"] == "operation" and b["body"]["memberName"].startswith("stdlib/")]
    write(os.path.join(stdlib, "members.json"), ops)
    write(os.path.join(stdlib, "authority.json"), lower_named("Authority", "core"))
for g in GAPS:
    print(f"GAP  {g}")
