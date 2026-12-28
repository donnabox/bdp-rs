# Historical protocol regression harness

This Cargo example preserves disposable test setup and the old argument
convention used by the regression scripts. The installed client has its
own parser. Run the following from the repository root.

    cargo build --locked -p bdp-cli --bin bdp --example rehearsal
    python3 scripts/check-shipping-entry.py target/debug/bdp
    python3 scripts/rc811-reads.py target/debug/examples/rehearsal
    python3 scripts/rc811-operator.py target/debug/examples/rehearsal
    cargo test --locked -p bdp-cli --example rehearsal

With PostgreSQL 17 tools available, the PostgreSQL CI job renders pinned
documents and runs scripts/rc811-workspace.py with this example on fresh
socket-only stores. scripts/rc811-pg-reads.py also accepts the example
path. Use only temporary databases for these scripts.

Keep these results separate from ordinary client and server tests.
scripts/check-pg-kernel.py and scripts/check-pg-installation.py take the
actual bdp binary and use the normal saved target and server configuration.
