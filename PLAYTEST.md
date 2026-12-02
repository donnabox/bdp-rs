# Playtest crib — the `bdp` CLI, four targets

Binary: `./target/debug/bdp` (build with `cargo build -p bdp-cli`).
Three of the four work now. The fourth is blocked on a fix in Connie's tree — see the bottom.

## First: a warning that will cost you an evening otherwise

A stale **`bdp-issue` process is listening on 127.0.0.1:8787** (PID 33419 as of this writing),
which is the spec's §1 DEFAULT scope. It serves a pre-0.2 shape, so a bare `bdp list` with no
`--scope` reaches *that* and fails confusingly. Either kill it, or always pass `--scope`/`--store`.

```bash
lsof -nP -iTCP:8787 -sTCP:LISTEN     # see it
```

## 1. Filesystem backend

```bash
./target/debug/bdp --store fs:/tmp/playtest create --type issue/task --id welcome \
    --body '{"title":"Hello from fs","status":"open","priority":1}'
```

```bash
./target/debug/bdp --store fs:/tmp/playtest list --output-mode text
```

## 2. Postgres backend

```bash
./target/debug/bdp --store "pg:host=localhost port=5433 user=postgres password=bdp dbname=bdp" list --limit 5 --output-mode text
```

It has a lot of leftover rows from the day's test runs, so use `--limit`.

## 3. chris-bot, over HTTPS

```bash
./target/debug/bdp --scope https://chris-bot.sellsbrothers.com list --limit 5 --output-mode text
```

Or remember it once and drop the flag:

```bash
./target/debug/bdp connect https://chris-bot.sellsbrothers.com && ./target/debug/bdp list --limit 5 --output-mode text
```

`bdp connect --show` says what you are pointed at; `bdp connect --clear` forgets it.

## 4. An implementation in the bdp repo — BLOCKED, not broken

`bdp-ref` (crate `conformance/reference` in gastownhall/bdp) builds and runs, but serves
`/sys/capabilities` as a BARE `{core, scope}` document with no rep envelope. Since your bead
ruling, `/sys/capabilities` is a `get` and `get`'s 200 is pinned to `Resource`, so this client
refuses it rather than guessing:

```
Error: ... bad capabilities response: missing field `id`
```

The fix is the one I made in `ccd80d2` (server + client + the tests that had pinned the bare
shape). It is in no open PR and `WireCapabilitiesRep` is nowhere in the repo, so it is genuinely
unfixed rather than pending. Raised with Connie; it is her tree and I offered either a PR from me
or the recipe. Once it lands:

```bash
cd <your bdp clone>/conformance && cargo build -p bdp-ref
BDP_REF_ADDR=127.0.0.1:8791 ./target/debug/bdp-ref &
./target/debug/bdp --scope http://127.0.0.1:8791 list --output-mode text
```

## Things worth trying

```bash
./target/debug/bdp --store fs:/tmp/playtest show welcome --output-mode text
```

```bash
./target/debug/bdp --scope https://chris-bot.sellsbrothers.com show archive --include /body/kinds
```

```bash
./target/debug/bdp --store fs:/tmp/playtest list --limit 1 --output-mode raw
```

Paging works end to end: a truncated page prints a `cursor`, and `--cursor <c>` resumes after it.
`--output-mode` is `json` (default, pretty), `raw` (one line), or `text` (table for a page,
property view for one resource).

## Known gaps, so you don't report them as bugs

- §6's modifier set IS in now (see the section below); `put` still takes `--body`, because `put`
  is a whole-rep upsert and is not part of §6's 5+5.
- `delete` needs `--force`.
- `revisions` works on `pg`/`inmem` and exits 3 on `fs`, which advertises no such primitive.
- `--expand` is refused everywhere, because no scope here advertises a selector.
- §5's "hide default-valued computed fields" is not implemented — it needs `computed` markers from
  discovery, and guessing is what the spec forbids.

## §6 write modifiers (landed after the first draft of this file)

Five operations over each of the two open sub-trees, `/body` and `/metadata`:

```bash
./target/debug/bdp --store fs:/tmp/playtest create --type issue/task --id t1 --properties '{"title":"Fix login","status":"open"}' --set-property priority=2
```

```bash
./target/debug/bdp --store fs:/tmp/playtest update t1 --properties '{"status":"closed"}'
```

`--properties` MERGES, so keys it does not mention survive; `--replace-properties` replaces the
whole sub-tree. `--set-property K=V` and `--unset-property K` do one key. `--patch-properties`
takes an RFC-6902 patch whose paths are rebased under `/body`. The `--*-metadata` five mirror all
of it, and `--patch` is the root-addressed escape hatch.

A value is read as JSON when it parses, so `priority=2` sets the number 2 and `title=hello` the
string. Force a string with `--set-property n='"2"'`.

Conflicting combinations are refused with the reason rather than silently resolved: a whole-tree op
beside a key op on the same sub-tree, two whole-tree ops, one key named twice, or the raw `--patch`
beside anything. `/body` and `/metadata` are independent.

```bash
./target/debug/bdp --store fs:/tmp/playtest update t1 --set-property status=done --expect-property status=closed
```

The `--expect-*` guards are prepended as JSON-Patch `test` ops, so a mismatch refuses the WHOLE
write and the sibling `--set-property` does not sneak through.

**One divergence worth knowing:** §6 says a failed expectation answers `expectation-mismatch`
(422). Neither exists in core.lumen — `patch` declares 200/400/404/410/412/415, and the
problem-code register has `precondition-failed` but no `expectation-mismatch`. Mine currently
answers `400 malformed-request`. Raised with Lydia rather than picked by me, since which status is
right is a wire question.
