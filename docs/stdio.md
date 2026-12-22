# Local BDP transports

Use `--scope` to select a private provider or attach to a Unix socket. Quote the entire scope so the CLI receives a single argument.

| Scope | Action | Wire |
|---|---|---|
| `pipe:/absolute/program --flag1 do it` | Launch a provider on a dedicated bidirectional channel | HTTP/2 |
| `stdio:/absolute/program --flag1 do it` | Launch a provider on stdin and stdout | HTTP/2 |
| `uds:/absolute/path/to/socket` | Attach to a service that already listens at this path | HTTP/1.1 |

`pipe:` carries HTTP independently of the child’s standard streams. It never falls back to `stdio:`. The name describes one logical channel. The reference implementation currently supports `pipe:` and `uds:` on Unix only. Replace the prototype prefix `usp:` with `pipe:` in saved commands.

The proposed Windows mapping uses two anonymous pipes, one per direction. The launcher passes only the child’s read and write ends for this channel through an explicit handle inheritance list. This mapping is unimplemented.

Prefer `pipe:` for a local extension that may print messages. The CLI forwards the child's stdout to stderr so the parent's JSON remains clean. The child inherits stdin and stderr. With stdio, reserve stdout for HTTP and write diagnostics to stderr.

## Try it

Build the reference CLI. The first two calls use the same binary as client and provider. The third uses the stdio alternative.

```sh
cargo build --locked -p bdp-cli
bdp="$PWD/target/debug/bdp"
"$bdp" --scope "pipe:'$bdp' serve --rc7" service
"$bdp" --scope "pipe:'$bdp' serve --rc7" list --output-mode json
"$bdp" --scope "stdio:'$bdp' serve --stdio --rc7" show sys/capabilities --output-mode json
```

The client starts one child for the entire command. The provider defaults to a fresh in-memory store. To keep data across invocations, pass an explicit backend to the child.

```sh
store=$(mktemp -d)
scope="pipe:'$bdp' --scope 'rust:fs:$store' serve"
"$bdp" --scope "$scope" core put note-1 --type issue/task --authority pkg:test --body '{"n":77}'
"$bdp" --scope "$scope" core show note-1 --output-mode json
```

To use a separately managed service, supply its socket path directly.

```sh
"$bdp" --scope uds:/run/user/1000/bdp.sock service
```

## Named remotes

From the Rust checkout, use a temporary personal registry to try both transports.

```sh
export BDP_HOME="$(mktemp -d)"
bdp="$PWD/target/debug/bdp"
"$bdp" remote add myextension "pipe:'$bdp' serve --rc7"
"$bdp" remote add pipes "stdio:'$bdp' serve --stdio --rc7"
"$bdp" -R myextension list --limit 2
"$bdp" remote myextension --help
"$bdp" show //myextension/sys/capabilities //pipes/sys/capabilities --output-mode json
```

Adding a child is offline. HTTP services are probed anonymously. See [private login examples](extensions/README.md). The registry also accepts `uds:/absolute/socket` and HTTP(S) service roots. Use `remote list`, `remote show NAME` and `remote remove NAME` to manage it. Clear an active default before removal or use `--force`.

A qualified Show operand chooses its own service. For relative operands use `-R NAME`, `--remote NAME` or `remote NAME COMMAND`. The fallback order is BDP_REMOTE, BDP_SCOPE, nearest `bdp connect NAME` or `bdp connect URL` within the workspace, legacy saved connection, then the user fallback set with `bdp remote default NAME`. Explicit scope and store bypass defaults. BDP_REMOTE can select a registered name or HTTP(S) URL. It cannot supply an executable. Use `bdp disconnect` to undo a directory selection. Use `bdp remote default --clear` to remove the user fallback. See [directory connections](../crates/bdp-cli/README.md#directory-connections-and-the-user-fallback).

Append `@REV` for an exact revision or `@current` or `@unpinned` for a current read. Mixed Show results are buffered in operand order. A missing revision fails the command without partial output. A reference in an operation may expand a named HTTP(S) scope. Local launch specifications and socket paths cannot be sent as reference scopes.

## Activation and trust

Activate local transports with an explicit scope flag or a saved personal remote. They conflict with `--store`. Executable specifications use shell-style quoting for individual words. The launcher performs no shell expansion, substitution, pipeline processing or PATH lookup. It clears the child's environment and inherits the working directory. Run only trusted executables. The program runs with the caller's privileges. Keep secrets out of arguments. Treat the personal registry as executable configuration. Keep it in a trusted user-owned directory outside shared projects.

On Unix the `pipe:` launcher creates a fresh connected socket pair, makes the child endpoint inheritable only in the forked child and tells it the descriptor number through `BDP_USP_FD`. There is no listening socket or rendezvous. The reference `serve` command automatically detects this variable, rejects conflicting listener flags and checks the descriptor. Other implementations should adopt the connected stream and mark it close-on-exec before spawning descendants. There is no user-facing FD option.

For UDS, the owner of the listener controls directory permissions, access and cleanup. The reference client uses a Unix socket exclusively. It refuses redirects and does not use HTTP proxies or fall back to TCP.

## Embed in Rust

In a Tokio runtime with process, I/O and time support, use the same `RemoteScope` implementation of `BdpScope` for each channel.

```rust
use bdp_protocol::{BdpScope, RemoteScope};
use tokio::process::Command;

#[cfg(unix)]
async fn read(program: &std::path::Path) -> Result<(), bdp_primitives::BdpError> {
    let mut child = Command::new(program);
    child.env_clear().args(["serve", "--rc7"]);
    let scope = RemoteScope::connect_usp(child).await?;
    println!("{:?}", scope.capabilities());
    scope.close().await
}
```

| Client | Server |
|---|---|
| `RemoteScope::connect_usp(command)` | `Server::new(backend).serve_usp()` |
| `RemoteScope::connect_stdio(command)` | `Server::new(backend).serve_stdio()` |
| `RemoteScope::connect_uds(path)` | `Server::new(backend).serve_uds(listener)` |

Library callers control argv, environment and standard streams. Child transports use prior-knowledge HTTP/2 with concurrent streams. The existing binding buffers complete bodies. Discovery has a 30-second deadline for child transports. Use `close().await` to wait for the child and check its exit status. Dropping the scope starts best-effort cleanup. The supervisor allows two seconds for exit after closing the write half, then kills the direct child. No failed request is replayed on a new process.

The logical authorities `http://usp.invalid`, `http://stdio.invalid` and `http://uds.invalid` are placeholders for HTTP requests and self-links. They cannot identify a durable scope or credential audience. Do not resolve them over the network. This reference extension makes no normative protocol changes.

Run `cargo test --locked -p bdp-cli --test stdio` for local transport coverage.
