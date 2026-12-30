# Rust compatibility with Core 0.2.3 RC6

This pass targets [Core 334454a4](https://github.com/gastownhall/bdp/tree/334454a4).
The Rust branch stacks on the RC5 stdlib work. No release is stamped here.

## Try the Git provider

Build with `cargo build --locked -p bdp-cli`. In a disposable repository run
`/path/to/target/debug/bdp serve --store "rust:git:$PWD" --bind 127.0.0.1:47400`.
In another shell set `BDP_REMOTE=http://127.0.0.1:47400` and try
`bdp reflect`, `bdp show files/README.md` and `bdp versions files/README.md`.
The [Git package](heads/git.lumen.md) describes first-parent history, deleted files,
binary data and partial clones. The service exposes committed history, including
old secrets if the repository contains any. Only use a repository suitable for the audience.

## Verification

| Check | Observation |
| --- | --- |
| Reflected CLI argument corpus | 93/93 at the root and 93/93 under asdesired |
| Full grid | 618 passed across nine subjects, including 36 expected refusals |
| Live schema checks | 26 in-memory, 23 filesystem, 40 PostgreSQL, 20 Git |
| Read-only tracker checks | 16 operations per service against GitHub and Linear, 51 and 49 schema checks respectively |
| Replay | A keyed stdlib create repeated before and after restart returned the same reply, one mutation and two call boundaries on filesystem and PostgreSQL |
| Concurrent writes | Two PostgreSQL writers racing with one prior revision yielded one success |
| Core read/write kit | 62 passed, nine inapplicable and one disputed failure per versioned store |

Of 102 grid skips, 54 concern unadvertised primitives (18 apply, 12 resolve,
24 revisions), 39 depend on the identity or revision model, and nine concern
evaluate outside Core. Tracker revision reads and filesystem revision reads
are unadvertised. Live tracker writes were excluded.

## Reproduce the independent check

Use a **fresh disposable** Rust service. The read/write kit mutates its target.
Start one with `target/debug/bdp serve --store rust:inmem: --bind 127.0.0.1:47412`.
From a checkout of Core at the pin above, run the following with `BDP_RS` set
to the absolute path of this Rust checkout.

```sh
node scripts/current-provider-kit.mjs --spec v0.2 --profile read-write \
  --scope http://127.0.0.1:47412/ --allow-writes \
  --subject "$BDP_RS/scripts/rc6-subject.json"
```

The subject uses an open note and the installed stdlib reflect operation.
For PostgreSQL repeat against a new empty database with a separate service.
The sole failure is `core.import.chunked`. The [kit](https://github.com/gastownhall/bdp/blob/334454a4/scripts/v02-provider-kit/read-write/history.mjs#L1176-L1184)
requires an absent window to exercise chunking. [ImportCaps](https://github.com/gastownhall/bdp/blob/334454a4/specs/generated/core.md#L4376)
defines an absent window as one-shot only. These providers omit the window
and refuse resumable imports before writing. A one-shot import counts both
boundary records in acceptedThrough and only data records in the resource tallies.

## Remaining limits

* In-memory and v0 retry records live for one server process. PostgreSQL and
  filesystem reservations survive restart. Interrupted reservations block a
  second attempt when the result is unknown. Persistent records have no automatic
  expiry. Treat the replay store as sensitive application data.
* The v0 bridge does not settle the upstream metadata carrier question in
  [Core issue 675](https://github.com/gastownhall/bdp/issues/675).
* The Git index pins HEAD when opened. Reopen it to pick up new commits.
  A blob missing locally returns metadata and `available: false`.
