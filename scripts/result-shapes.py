"""Extract shallow result checks for offline citations from the pinned BDP checkout."""
import json
from pathlib import Path
import subprocess
import sys

pin = Path(__file__).with_name("spec-pin").read_text().strip()
source = subprocess.check_output([
    "git", "-C", sys.argv[1], "show",
    f"{pin}:specs/generated/schema/proposed.schema.json",
])
schema = json.loads(source)
shapes = {
    name: {k: definition[k] for k in ("type", "required") if k in definition}
    for name, definition in schema["$defs"].items()
    if isinstance(definition.get("type"), str)
}
print(json.dumps({"id": schema["$id"], "definitions": shapes}, sort_keys=True, indent=2))
