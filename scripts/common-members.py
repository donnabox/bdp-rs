"""Extract stored fields and supported operation parameters from the pinned RC7 draft."""
import json
from pathlib import Path
import re
import subprocess
import sys

PIN = "09735a434b8b27b2ba24a3f703f29b99836d0df1"
ROOT = Path(__file__).resolve().parents[1]
ISSUE = set("""listReadyWork countReadyWork listBlockedIssues getStats getContext claimIssue
claimNextIssue releaseIssue heartbeatIssue closeIssue reopenIssue deferIssue addDependency
removeDependency listDependencies countDependencyEdges listRelatedIssues getDependencyTree
listDependencyCycles listBlockingAnnotations reclaimIssues compareAndSetMetadata""".split())


def read(pack, name):
    path = f"{PIN}:specs/src/packages/{pack}/rc7/{name}.lumen.md"
    return subprocess.check_output(["git", "-C", sys.argv[1], "show", path], text=True)


def fields(text):
    result = []
    hints = {}
    for line in text.splitlines():
        line = line.strip()
        if line.startswith("---extern.cli."):
            key, val = line[14:].split(":", 1)
            if key in ("flag", "positional", "short", "default"):
                val = val.strip()
                hints[key] = int(val) if val.isdigit() else val.strip('"')
        m = re.match(r"(readonly )?(\w+)(\??):\s*([^,=]+)", line)
        if m:
            ro, name, opt, ty = m.groups()
            result.append(dict(name=name, ty=ty.strip(), required=not opt and "=" not in line,
                               readonly=bool(ro), cli=hints))
            hints = {}
    return result


data = {}
for pack in ("memory", "issue"):
    types = {}
    source = read(pack, pack)
    selectors = {role + "Property": field for role, field in re.findall(
        r"---extern.bdp.(title|body): true\s+(?:---[^\n]*\s+)*(\w+)\??:", source)}
    if set(selectors) != {"titleProperty", "bodyProperty"}:
        raise ValueError(f"missing Markdown designations in {pack}")
    for block in re.findall(r"```lumen!\n(.*?)```", source, re.S):
        for abstract, name, parent, body in re.findall(
                r"(abstract )?type (\w+) is (\w+) \{(.*?)(?:^\}|(?<=\{)\})", block, re.S | re.M):
            types[name] = dict(parent=parent, abstract=bool(abstract), fields=fields(body))
    operations = {}
    for block in re.findall(r"```lumen!\n(.*?)```", read(pack, "operations"), re.S):
        m = re.search(r"(?m)^(readonly |idempotent )?operation (\w+)\((.*?)\)\s*\n.*?  -> ([^\n]+)", block, re.S)
        if not m:
            continue
        mode, name, args, result = m.groups()
        if pack == "issue" and name not in ISSUE:
            continue
        cmd = re.search(r'extern.cli.name: "([^"]+)"', block)[1]
        cli = dict(name=cmd, mount=pack if pack == "memory" else "")
        if "extern.cli.aliases:" in block:
            cli["aliases"] = [cmd]
        path = re.search(r"---bdp.path: (\S+)", block)[1]
        operations[name] = dict(path=path, cli=cli, safe=mode == "readonly ", args=fields(args),
                                result=result, about=block.splitlines()[0].removeprefix("---: "))
    data[pack] = dict(selectors=selectors, types=types, operations=operations)
    print(pack, list(types), len(operations), ISSUE - operations.keys() if pack == "issue" else "")
(ROOT/"crates/bdp-common/src/catalog.json").write_text(json.dumps(data, indent=2)+"\n")
