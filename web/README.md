# Rust site and browser playground

Run these commands at the repository root with the pinned Rust toolchain,
Python 3, Node 24 and Chrome stable.

```sh
rustup target add wasm32-unknown-unknown
bash web/build.sh
npm ci --prefix web --ignore-scripts
bash web/check.sh
python3 -m http.server --bind 127.0.0.1 --directory web/site 8080
```

Open http://127.0.0.1:8080/playground/. Only web/site is published.
Pull requests build and exercise the result. Main deploys the tested files
to GitHub Pages. Revert the relevant PR to roll back.

The separate Cargo workspace links bdp-primitives and bdp-jsonpatch. It
includes a browser adaptation of the in-memory store, finite HTTP dispatcher
and CLI projection. These are separate copies of parts of the Rust
implementation. Changes to their native counterparts require parity review.
The adapter supplies randomness via Web Crypto. prepare.py checks four
crate archives and removes their wasm_js feature requests so they use
the adapter import. Cargo.lock pins the dependency graph. pack.py embeds
the WASM in an ignored generated module. The YAML parser carries its license.

The browser fixture uses the [RC8.1.3 contract](https://github.com/gastownhall/bdp/tree/55ee8243499dbd1008488333eda929a7bad5044d/specs)
with fixed Model, Core, policies and demo data. Refresh src/contract.json,
catalog.json, demo.json, the Rust and adapter versions and site/playground/contract.js
together when changing that pin. The local store resets on reload.

Track the browser client separately from the WASM service. test.mjs
checks desktop and mobile against the sandbox and an isolated HTTP peer
using the same engine. It covers per-command remotes, link and request
routing, edits, refusal and connection isolation. This does not establish
independent interoperability. Keep cross-implementation runs and shared
client and service suite results separate. Remote access supports only
anonymous CORS reads. There is no native filesystem, persistent login,
live write or streaming support.

On a live connection, try `bdp --help`, then `bdp PACKAGE --help` and
`bdp PACKAGE COMMAND --help` using names from that service. The Rust
projector reads Operations and Packages for the selected mount. Help
uses whole JSON inventories and never invokes the advertised commands.
Alongside intrinsic reads, the browser can run installed domain commands
that declare `safe: true` and accept public arguments via GET. For example,
on a service with the corpus package, try `bdp corpus search --limit 5
--text ATL`. Arguments appear in the URL. Keep private data out of the
playground. Results use JSON. The service must expose `BDP-Call-Id` and
`BDP-Cause` through CORS in addition to `BDP-Version`.

This path requires a versioned service, a visible verified Package binding,
a matching current Operation and no service metadata declarations. It
rejects sensitive inputs, sequence or stream inputs and URLs above the
playground's 8192-byte request path limit. It never retries or switches to
POST. Installed Core execution remains unavailable in live mode.
