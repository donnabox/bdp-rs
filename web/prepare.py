"""Use the browser adapter's random import instead of a second wasm-bindgen runtime."""
from pathlib import Path
import hashlib
import tarfile
from urllib.request import urlopen
from io import BytesIO

pins = {
    "ahash-0.8.15": "3019c0b8d883a8a17df3129e417ef463c087807d245e8881a31d583dee1c0519",
    "jsonschema-0.64.1": "c6721332ada72b7f5856796590e1b2f99983663135c59dd8e151989f4d7ecdb3",
    "jsonschema-value-0.64.1": "74afb691bf8e8dbd9b4aba7734be50012862ac330497c0d77df58509d48963db",
    "referencing-0.64.1": "eaa17476671ba3b2a03813bd53e8bc71bfa749a617abf5ab6f7fbdbbd6bbae63",
}
for crate, digest in pins.items():
    name = crate.rsplit('-', 1)[0]
    archive = crate + '.crate'
    cached = next((Path.home()/'.cargo/registry/cache').glob('*/'+archive), None)
    raw = cached.read_bytes() if cached else urlopen(f'https://static.crates.io/crates/{name}/{archive}', timeout=45).read()
    if hashlib.sha256(raw).hexdigest() != digest:
        raise ValueError(crate)
    root = Path('deps') / name
    with tarfile.open(fileobj=BytesIO(raw)) as tar:
        for member in tar:
            if member.isfile():
                rel = Path(member.name).relative_to(crate)
                if '..' in rel.parts:
                    raise ValueError(member.name)
                path = root / rel
                path.parent.mkdir(exist_ok=True, parents=True)
                path.write_bytes(tar.extractfile(member).read())
    manifest = root/'Cargo.toml'
    text = manifest.read_text()
    start = text.index("""[target.'cfg(target_arch = "wasm32")'.dependencies.getrandom]""")
    end = text.index('\n', text.index('features = ["wasm_js"]', start))
    manifest.write_text(text[:start] + text[end+1:])
