# PostgreSQL provider for the private remotes registry

[Rust client and extension references](../../docs/extensions/README.md)

This crate builds a separate executable. It exports no Rust library. A client uses the BDP transport and never imports this provider. The registry has no public listener. It is independent of the normal Postgres data scope, migrations, resource log and exports.

## Install and launch

Build with `cargo build --locked -p bdp-remotes-postgres`. Run [src/remotes.sql](src/remotes.sql) once as the administrator in a trusted database. Grant SELECT, INSERT and UPDATE on public.bdp_personal_remotes to individual registry logins. Use ordinary login roles without schema ownership, superuser or row-security bypass privileges. Administrators are trusted. Deprovision rows when retiring database roles to avoid stale state if an OID is reused.

Use a local PostgreSQL socket with peer authentication. Arguments in order are the absolute socket directory, database, PostgreSQL login role and port. No password argument. Use one authenticated PostgreSQL login per user. A shared pool login gives callers the same registry. SET ROLE does not change the session identity.

Example launch descriptors for a client using the private BDP child transports on Unix:

```text
pipe:/opt/bdp/bin/bdp-remotes-postgres /var/run/postgresql settings donna 5432
stdio:/opt/bdp/bin/bdp-remotes-postgres /var/run/postgresql settings donna 5432
```

The provider adopts BDP_USP_FD when present, otherwise it uses stdio. The host owns executable approval, path canonicalization, workspace conflicts and endpoint trust. Never put secrets in arguments, labels, account handles or endpoint URIs. This store cannot detect arbitrary secrets in free text.

## Private storage calls

These implementation-specific addresses belong only to this optional executable. The public client command package is singular `remote`.

Use named arguments at sys/packages/remotes/snapshot and sys/packages/remotes/apply. Tags use the Lumen kind discriminator. Request a snapshot with empty arguments. Submit an edit with the revision you received.

```json
{"arguments":{"revision":"REPLACE_WITH_SNAPSHOT_REVISION","edit":{"kind":"add","remote":{"name":"work","destination":{"endpoint":{"uri":"https://example.org/tasks","protocol":"bdp","allowPlaintext":false}}},"makeDefault":{"kind":"user"}}}}
```

A single conditional UPDATE changes revision and JSONB document together. A competing edit with the old revision receives PreconditionFailed. Read again and reconsider the edit. Never replay a login automatically.

The reference provider uses this branch's RC6 transport mode and open record descriptors. Published distribution, fully generated reflection and CLI configuration selection remain separate work.

## Verification

Run `python3 scripts/check-remotes-postgres.py` as a non-root user with PostgreSQL utilities, Python 3 and Cargo on PATH. It creates and removes a private temporary cluster with Unix sockets only. Tests cover registry edits, persistence, two competing writers and separate PostgreSQL logins. An independent Rust process test writes over `pipe:` and reads the same snapshot from a fresh stdio child. The harness also runs ordinary PostgreSQL data-scope tests. For the pure edit cases alone use `cargo test --locked -p bdp-remotes-postgres`.
