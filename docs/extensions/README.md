# BDP-RS extension drafts

This directory is the source home for experimental packages implemented by the reference clients. Author each contract in a literate `.lumen.md` file named after the package. Keep implementation notes and client projections alongside it. These are opt-in drafts outside the versioned BDP specification.

| Contract | Role |
|---|---|
| [remotes](remotes.lumen.md) | Personal destination registry. [PostgreSQL implementation and tests](../../crates/bdp-remotes-postgres/README.md) |
| [authn](authn.lumen.md) | Authentication provider proposal. Secret handling requires runtime support before use |
| [Client bindings](remote-cli.md) | CLI behavior and Go and Rust interfaces |

Parse a contract with `lumen parse docs/extensions/remotes.lumen.md --bdp --json`. Parsing checks syntax. Publication, package authority and interoperability require separate qualification.
