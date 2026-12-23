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

## Run disposable checks

Use Python 3.9+ and Cargo on Unix. The last two commands require PostgreSQL tools on PATH and a non-root account. They create temporary socket-only clusters. The [test helper](../../scripts/authn-fixture.py) reads disposable plaintext files for loopback resources. Never use it with real accounts.

```sh
cargo build --locked -p bdp-cli
cargo test --locked -p bdp-cli -p bdp-protocol
python3 -B scripts/check-authn.py
python3 -B scripts/check-authn.py --postgres
python3 -B scripts/check-remotes-postgres.py
```

The ordinary test suite checks [53 pinned response fixtures](../../crates/bdp-cli/tests/fixtures/credhelper/README.md) offline. Run just that gate with `cargo test --locked -p bdp-cli --bin bdp upstream_responses`.

## Local services

The [local service transports](https://github.com/gastownhall/bdp/tree/86ebaeced7f174bc170c5b1416a1ddc9ce4e54f8/extensions/local-transports) remain available independently. See [local service examples](../stdio.md).
