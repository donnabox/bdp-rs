from pathlib import Path
import base64
b=Path('target/wasm32-unknown-unknown/release/play.wasm').read_bytes()
Path('site/playground/session.js').write_text(Path('adapter.src').read_text().replace("EMBEDDED_WASM",base64.b64encode(b).decode()))
