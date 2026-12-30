# Personal remotes in the Rust CLI

See the [remote command appendix](https://github.com/gastownhall/bdp/blob/86ebaeced7f174bc170c5b1416a1ddc9ce4e54f8/extensions/packages/remote/v0.1.0/generated/cli.md), [selection and credential rules](https://github.com/gastownhall/bdp/blob/86ebaeced7f174bc170c5b1416a1ddc9ce4e54f8/extensions/packages/remote/v0.1.0/src/remote.lumen.md) and [directory connections](../../crates/bdp-cli/README.md#directory-connections-and-the-user-fallback).
The Rust client owns the personal registry. An optional [PostgreSQL registry executable](../../crates/bdp-remotes-postgres/README.md) is a separate experiment. A target service never stores personal aliases.

## Select a helper

Rust uses external [beads.credential/v1 helpers](https://github.com/gastownhall/beads/blob/fac8f9107897d8bd51cd23bc1197f2767b5c70a8/engdocs/design/credential-helper-v1.md) exclusively. In a private, absolute `BDP_HOME`, create an owner-only `authn.json` (mode 0600 on Unix). Example for a trusted installation with an account called work:

```json
[
  {
    "id": "work",
    "helper": "/opt/example/bin/bd-credential-example",
    "resources": ["https://example.test:443/v-bdp"],
    "config": {"account": "work", "state": "/private/example/state"}
  }
]
```

Replace the example paths and URL with your own. Use string values and keep secrets out of config. A short helper name selects `bd-credential-NAME` from absolute PATH directories. Prefer absolute executable paths and protect the executable, its dependencies and the catalog. The executable content pin is separate from account identity.

### Allow fresh logins at new endpoints

Add a separate entry to the personal `authn.json` array only if you trust
the executable to authorize new service endpoints independently.

```json
[
  {
    "id": "studio",
    "helper": "/opt/example/bin/bd-credential-studio",
    "newLogin": true,
    "config": {"state": "/private/example/studio"}
  }
]
```

Use an absolute executable path. On Unix the executable must be owned by
the current user or root and must deny group and other writes. Keep
the helper directory and catalog private. Supply only nonsecret string
settings. Omit `resources`, `config.account` and `config.newLogin`.
Ordinary configured profiles keep their endpoint restrictions.

```sh
bdp remote add Lab https://lab.example.test/v-bdp
bdp remote providers Lab
bdp remote login Lab --provider studio
bdp remote status Lab --check
bdp remote logout Lab
```

The offline provider listing distinguishes fresh login offers from
configured endpoints. A fresh login needs a single explicit remote name
and provider ID. A default, directory selection or batch cannot start it.
The client sends `config.newLogin` as the string `"true"` and derives
`config.account` as `bd-` plus the lowercase hexadecimal SHA-256 digest of
the local provider ID, one NUL byte and the canonical request resource
encoded in UTF-8. The exact mount and trailing slash matter.

The helper must deny unsupported resources and isolate its sessions by
resource and account. Its successful login Status and every Credential
reply, including refresh, must include the exact request `resource` at the
top level. Unsupported login or a missing or changed echo stops the flow.
The client verifies protected access before replacing a saved binding.
Aliases of the same verified account can reuse it and share logout.
After logout, select the provider explicitly to start again.

### Inspect a login

Run `bdp remote list` for a table of registrations and `bdp remote show Work`
for the endpoint, defaults and saved login. Both commands work offline.
Use `--quiet` to suppress successful text output. The tables use no color.

A helper may include a display-only `provider` object in a successful
Credential or Status reply, for example
`{"id":"com.gascity.gasworks","name":"Gasworks SSO"}`.
After protected verification, the registry saves the safe display name
and any helper-reported subject with that binding. Without usable provider
metadata, the client uses the resolved helper filename without the
`bd-credential-` prefix. Older registrations can display their configuration
ID until the next login. Logout clears the saved subject for affected aliases.

JSON keeps `provider` as the local configuration ID. `providerName` is the
display label. `providerInfo` is present for reported and built-in metadata.
`remote whoami` distinguishes login state from identity and attributes
`helperSubject` to the helper. A name or subject establishes neither an
authenticated identity nor SSO verification. The client ignores these
labels when selecting an account or deciding which aliases share a login.

### Upgrading a helper

Ordinary reads refuse a changed executable. After verifying an in-place upgrade, explicitly run `bdp remote login Work --provider work` for each affected registration. If the path, account and configuration still match, the client uses noninteractive get and a protected service read before saving the new executable pin. An unsuccessful check leaves the old pin intact.

Earlier records that lack a separate configuration digest can be upgraded by logging in again **before** replacing the executable. If the executable has already changed, or the configuration differs, run `bdp remote logout Work --json` first. This signs out all matching aliases. A result of `helperLogout: skippedUntrusted` means only local removal took place. The client never runs an untrusted executable for cleanup. Check the helper installation before logging in with an explicit provider ID.

```sh
bdp remote add Work https://example.test/v-bdp
bdp remote providers Work --json
bdp remote login Work --provider work --json
bdp -R Work capabilities
bdp remote whoami Work --json
bdp remote logout Work --json
```

The canonical resource here is `https://example.test/v-bdp`. The origin is `https://example.test:443`. Include each allowed mount explicitly. The bare origin and the same URL ending in `/` are separate helper resources, even when they reach the same HTTP service. Plain HTTP is limited to numeric loopback. Registration and provider listing are offline. In the 1.5 stage local selection needs no service metadata. Optional public identity pins are checked independently. The CLI verifies access to the selected BDP service with a protected capabilities read before committing a binding. A failed replacement retains the previous selection. An active account is matched by canonical endpoint, resolved helper path and account string. Reusing it performs a noninteractive get and service check. A different configuration for that same account fails before helper activation. If interaction is required, explicitly run `bdp remote logout Work` before signing in again. Use separate accounts for independent logins. Helpers must isolate their own state by resource and account.

The helper controls interactive sign-in and supplies credentials via get. Method overrides are unsupported. A get-only helper can bind locally after reporting unsupported login. A helper subject is display evidence only. Logout removes the local login for all references sharing the same executable, resource and full configuration, retains the provider choice, and distinguishes unsupported helper logout from success. Issuer revocation is unsupported. Removing a registration never invokes logout.

The client keeps bearer credentials in process memory. A 401 on a GET or HEAD can trigger one refresh and one replay with a different token. A 403 never triggers refresh. Redirects are disabled. Helpers inherit profile settings. The client excludes project variables, BD_, BEADS_ and BDP_ settings, database credentials and variables named by client_secret_env in the catalog. Failed helpers can report bounded, sanitized diagnostics on stderr. Never put sensitive data into helper diagnostics. Interrupting a batch stops further work and reports cancelled rows. Local logout is committed before helper cleanup, so an interrupted logout may require separate helper cleanup. Unix process groups bound noninteractive cleanup. Windows process tree cleanup has not been qualified.

RFC 9728 and RFC 8414 discovery belong to the 1.6 stage. Cloud would publish only its STS as authorization server. This preview implements explicit configuration. Browser, device and workload flows belong to the selected helper.

## Use a personal credentials file

Build both executables with `cargo build --locked -p bdp-cli`. Keep
`bdp-credential-ini` next to `bdp` in a trusted directory. This external
helper handles static bearer passwords and machine grants. For
`method = helper`, the client calls the configured helper directly.
The existing JSON catalog still works. Keep provider IDs unique across
both files and reserve `credentials` for explicit host selection.

Use an owner-only `~/.config/beads/credentials` file (0600 on Unix) or set
`BEADS_CREDENTIALS_FILE` to its absolute path. These examples use the
[Beads #8875 methods](https://github.com/gastownhall/beads/tree/2b4f8046a7a3f14f647be2fc26b696b9c2284bcb/internal/httpclient).

```ini
[example.test:443]
method = helper
helper = /opt/example/bin/bd-credential-example
helper.account = personal

[remote "builder"]
endpoint = https://example.test/v-bdp
method = client_credentials
token_endpoint = https://issuer.example.test/token
client_id = build
client_secret_file = /private/example/build-secret
scope = beads:read
resource = https://audience.example.test/
```

`bdp remote login Work --provider credentials` explicitly selects the host
and effective port for Work. The binding pins Work's exact service endpoint.
`bdp remote login Work --provider builder` selects the named section.
The provider ID is independent of the registration name. The service
`endpoint` and OAuth `resource` have separate meanings. For a static bearer
use only a `password` setting in place of the method and its settings.
Keep the endpoint in named sections. Login verifies access before replacing
the saved selection. Missing or changed settings cannot trigger a fallback.

For static passwords, both the host and named forms reject additional
`user`, `username` or `method` fields. On Unix the adapter and client
check a keyed fingerprint using the owner-only `auth/bdp-pins/password.key`
beside the credentials file. Keep that key private. Initial creation needs
a writable, trusted directory and hard-link support. A password change,
lost key or old unkeyed binding requires a fresh explicit login with
`--provider`. Each alias must verify the replacement before use.
A stale login can still be removed locally with `remote logout`.

The scanner treats `#` as the start of a comment. In legacy host sections
without a method, the first password wins across repeated headers.
For IPv6, `[[::1]:443]` takes precedence over the legacy `[::1:443]`
spelling. Named sections and method sections reject repeated keys.

`bdp remote status Work --json` reads the registry offline. Omit Work to
inspect the selected name. Add `--check` for noninteractive protected
capabilities access. Only a successful protected read proves acceptance.
In text mode the saved source and machine cache policy describe the
selection, without inspecting the token cache. Older bindings may lack
policy information. Use `whoami` separately for helper-reported identity.
Login can show a subject already returned during verification. Logout
does not fetch identity before removing a binding. After logout, offline
status omits the provider and method. A missing secret or failed grant
makes the check unavailable. Only a protected service rejection returns
`accepted: false`. The adapter reports fixed field diagnostics without
printing paths, secret values or issuer responses.

The machine helper defaults to client_secret_basic. For POST authentication
set `token_endpoint_auth_method = client_secret_post`. Use a private absolute
secret file or a single `client_secret_env` variable name. The helper never
requires exporting the file contents. On Unix the default cache stores bearer
tokens in owner-only files under `auth/cc-bdp` beside the credentials file.
Protect this directory and exclude it from backups and version control.
Each selection locks its own entry across processes. Exact mounts, including
trailing slashes, have independent grants and logout. The adapter checks
secret rotation and expiry before reuse. It leaves the unnamed Beads cache
untouched. Unsafe or unavailable storage disables disk reuse.
Use `token_cache = process` to opt out. Logout does not edit the credentials
file or revoke grants at the issuer. Check the helper logout outcome for
skipped or failed cache cleanup.

## Run disposable checks

Use Python 3.9+ and Cargo on Unix. The last two commands require PostgreSQL tools on PATH and a non-root account. They create temporary socket-only clusters. The [test helper](../../scripts/authn-fixture.py) reads disposable plaintext files for loopback resources. Never use it with real accounts.

```sh
cargo build --locked -p bdp-cli
cargo test --locked -p bdp-cli -p bdp-protocol
python3 -B scripts/check-authn.py
python3 -B scripts/check-credential-ini.py
python3 -B scripts/check-new-login.py
python3 -B scripts/check-authn.py --postgres
python3 -B scripts/check-remotes-postgres.py
```

The ordinary test suite checks [53 pinned response fixtures](../../crates/bdp-cli/tests/fixtures/credhelper/README.md) offline. Run just that gate with `cargo test --locked -p bdp-cli --bin bdp upstream_responses`.

## Local services

The [local service transports](https://github.com/gastownhall/bdp/tree/86ebaeced7f174bc170c5b1416a1ddc9ce4e54f8/extensions/local-transports) remain available independently. See [local service examples](../stdio.md).
