"""Build the optional Lumen client from a local copy of the pinned Lumen commit."""
import argparse
import os
from pathlib import Path
import subprocess
import tempfile

PIN = "efa2ed107172e3e6ae986d844f6584845acd9abc"
root = Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("lumen", type=Path, help="local Lumen Git checkout")
args = parser.parse_args()


def archive(repo, ref, destination):
    with subprocess.Popen(["git", "-C", repo, "archive", ref], stdout=subprocess.PIPE) as proc:
        subprocess.run(["tar", "-xf", "-", "-C", destination], stdin=proc.stdout, check=True)
        if proc.wait():
            raise SystemExit(f"Cannot export {ref}")


# Cargo resolves even optional Git dependencies during a normal workspace build.
# Keep this manifest and lockfile isolated so public builds work independently.
with tempfile.TemporaryDirectory() as tmp:
    workspace = Path(tmp) / "workspace"
    lumen = Path(tmp) / "lumen"
    workspace.mkdir()
    lumen.mkdir()
    archive(args.lumen, PIN, lumen)
    archive(root, "HEAD", workspace)
    cli = workspace / "crates/bdp-cli"
    manifest = cli / "Cargo.toml"
    deps = "".join(f'{name} = {{ path = "../../../lumen/crates/{name}" }}\n'
                   for name in ("lumen-bdp", "lumen-parse", "lumen-eval"))
    manifest.write_text(manifest.read_text().replace("[dependencies]\n", "[dependencies]\n" + deps))
    (cli / "build.rs").write_text('fn main() { println!("cargo:rustc-cfg=bdp_lumen"); }\n')
    target = root / "target/lumen"
    env = dict(os.environ, CARGO_TARGET_DIR=str(target))
    def cargo(*args):
        subprocess.run(["cargo", *args], check=True, cwd=workspace, env=env)
    cargo("build", "-p", "bdp-cli", "--bin", "bdp")
    cargo("test", "--locked", "-p", "bdp-cli", "--lib", "query::")
    print(target / "debug/bdp")
