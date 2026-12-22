# Personal remotes in the Rust CLI

The BDP repository owns the [remote command appendix](https://github.com/gastownhall/bdp/blob/dc7cbc3238adb678e2677e87ba95629de08aa5bf/extensions/packages/remote/v0.1.0/generated/cli.md), [authn draft](https://github.com/gastownhall/bdp/blob/dc7cbc3238adb678e2677e87ba95629de08aa5bf/extensions/packages/authn/v0.1.0/src/authn.lumen.md) and [local transport draft](https://github.com/gastownhall/bdp/tree/dc7cbc3238adb678e2677e87ba95629de08aa5bf/extensions/local-transports). These experimental extensions are separate from the core conformance pin. The [current Rust selection commands](../../crates/bdp-cli/README.md#directory-connections-and-the-user-fallback) supersede the earlier placement flags in the pinned appendix.

## Run the checks

Use a non-root account with PostgreSQL tools, Python 3.11 and Cargo on PATH. Both scripts remove their temporary socket-only database clusters on exit.

```sh
cargo build --locked -p bdp-cli
cargo test --locked -p bdp-cli --test remotes --test stdio
python3 scripts/check-remotes-postgres.py
python3 -m venv target/auth-venv
target/auth-venv/bin/python -m pip install h2==4.4.1
target/auth-venv/bin/python scripts/check-authn.py
```

The [private registry executable](../../crates/bdp-remotes-postgres/README.md) is an independent storage experiment. The CLI manages personal registrations locally. An ordinary data scope never receives registry commands. See [local transport examples](../stdio.md) for named child services.

## Use the disposable bearer fixture

Keep all credentials synthetic. Run the following in a disposable shell, with a private temporary directory. The Python fixture uses owner-only plaintext files for test tokens and only accepts loopback targets. It is unsuitable for real accounts.

```sh
umask 077
export BDP_HOME="$(mktemp -d)"
python3 -c 'import secrets; print(secrets.token_hex(32))' >"$BDP_HOME/token"
bdp="$PWD/target/debug/bdp"
"$bdp" --scope rust:inmem: serve --rc7 --bind 127.0.0.1:18787 --bearer-file "$BDP_HOME/token" &
server=$!
url=http://127.0.0.1:18787
target/auth-venv/bin/python scripts/authn-fixture.py install "$url"
"$bdp" remote add west "$url"
"$bdp" connect west
"$bdp" remote providers west
"$bdp" remote login west --provider bearer --with-token <"$BDP_HOME/token"
"$bdp" list --limit 1
"$bdp" remote whoami west
"$bdp" remote logout west
"$bdp" disconnect
kill "$server"
```

Remove the temporary home after testing. The bearer gate also works with `--scope "rust:pg:$DSN"` using a local socket DSN without a password. The gate compares the configured token before dispatch, strips Authorization and allows public RC7 service discovery. Use loopback or a trusted TLS terminator. The server does no OAuth token validation beyond matching the supplied bearer.

## Trust and implementation limits

Treat the personal configuration directory, executable and all runtime dependencies as trusted code. Keep them outside workspaces. The CLI reads an owner-private `authn.json` array beside its personal connection file. The fixture installer demonstrates the format. Each record binds an ID to an absolute pipe or stdio command, executable SHA-256, optional auxiliary file hashes, methods, exact canonical resources and optional trusted issuer. The client clears the environment, checks the installation and live offer, and requests a bearer separately for each transmission. Disable access by removing an installation. A changed pin requires explicit login again. Prefer protected installation directories since a file digest alone cannot prevent concurrent replacement.

Before saving a login, the CLI opens the selected service with the candidate account and reads `GET /sys/capabilities` using normal protected discovery. A successful response establishes access to that read only. A public capabilities document cannot prove that the server validated the credential. Failure leaves the prior selection intact.

An installation may set `freshAccounts` to true only if every completed login creates an independent, unshared account. In that case the CLI requests local logout without revocation for a rejected candidate after checking both the original and latest registry for other uses. By default the client discards the unbound handle and leaves provider storage alone because another client may use the account.

The test provider implements a draft operation inventory using nominal parameter and result names. The fixture runs authorization code with PKCE and a loopback callback, device polling with simulated approval and client credentials. The test issuer returns the bearer configured on the test service. Browser UI, production issuer integration, renewal, DPoP and issuer revocation are outside this fixture. Opaque credentials yield unknown identity. Unsupported revocation fails even after local deletion. External providers cannot read caller token variables.

## Local follow-up checks

The [qualified operand draft](https://github.com/gastownhall/bdp/blob/474ae7c4408e3e911e2fb936ec59347323be3162/extensions/packages/remote/v0.1.0/src/remote.lumen.md#qualified-operands) and [provider inventory](https://github.com/gastownhall/bdp/blob/84e8b99daeef4cdb830fbc69fea0a42f1d33ad9f/extensions/packages/authn/v0.1.0/src/authn.lumen.md) are separate from the merged appendix above.

Registration and reference expansion work offline. On first use, anonymous discovery establishes available scope and project pins for that registration. A later missing or changed pin stops the request. A service returning only a challenge cannot supply a logical identity pin. Multiple registrations at one URL keep independent credentials.

For a service projecting Core operations, use one qualified write target. A revision suffix is a read selector. Use the write operation's own guard for conditional edits. The installed Core Edit argument includes a kind and a value.

```sh
bdp show //west/folder/doc@r1 //east/folder/doc --json
bdp update //west/folder/doc --body '{"kind":"merge","value":{"title":"edited"}}' --json
bdp delete --target=//west/folder/doc --json
```

Declared references use HTTP(S) base URLs including the mount. Local process endpoints cannot be embedded. The CLI recognizes direct references, arrays and sets of references, and ResourceRef or [ResourceRef] metadata. Arbitrary nested JSON stays literal. The direct Call adapter accepts `--legacy-array` only for explicitly selected services expecting name/value rows. It sends one request and never switches argument formats after an error.

Run the following after the build and private venv setup above. The standalone script runs an independent synthetic issuer, client, service and provider, then terminates both servers and deletes its temporary home. The fault test uses a private copy of the provider. The PostgreSQL check exercises both approved and denied grants.

```sh
python3 scripts/check-remote-pins.py
bash scripts/check-authn-standalone.sh "$PWD/target/debug/bdp"
target/auth-venv/bin/python -B scripts/check-authn-failures.py
target/auth-venv/bin/python -B scripts/check-login-batch.py
target/auth-venv/bin/python -B scripts/check-authn.py
```

For another client, start `scripts/authn_issuer.py RESOURCE TOKEN_FILE --workload-file NEW_FILE` with the fixture Python. The resource must use 127.0.0.1. Supply the disposable service's owner-only token file and an unused workload path. The single stdout line is the issuer URL. Set TEST_ISSUER to that URL for fixture installation, then move the workload file to `$BDP_HOME/machine/workload` before machine login. Use `--deny` to simulate refusal. Keep the provider command, ordered signatures and HTTP/2 framing unchanged. The bearer and machine fixtures use a Unix socket pair via BDP_USP_FD. The OAuth fixture uses stdio. Terminate the issuer and service and remove the disposable home after testing.
