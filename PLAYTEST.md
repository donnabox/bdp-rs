# Playtest crib — the `bdp` CLI, four targets

**Every path below is relative to `/Users/dbox/repos/bdp-cleanroom-v023`** — the bdp-rs worktree.
Start there, or nothing resolves:

```bash
cd /Users/dbox/repos/bdp-cleanroom-v023
```

The binary is `./target/debug/bdp`, built with `cargo build -p bdp-cli`. It is already built.
All four targets work; the fourth reads and writes.

## The 8787 squatter is gone

A stale `bdp-issue-serve` (PID 33419, started 20 Nov, orphaned to PID 1) had been listening on
127.0.0.1:8787 — the spec's §1 DEFAULT scope — serving a pre-0.2 shape. It bound 8787 while its own
flag said `--port 7777`, which is why its document advertised `base:7777`.

Killed 2026-12-02. So a bare `bdp list` with no `--scope` now gets a clean connection-refused
against `http://127.0.0.1:8787` instead of a confusing answer from a twelve-day-old service. Pass
`--scope` or `--store` and it is moot either way.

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

## 4. An implementation in the bdp repo — read AND write, on port 8793

Connie's combined branch **`connie/caps-create-playtest`**, now at `2cd5dc25`, carrying her
capabilities-envelope fix (PR #494), her create fix (PR #495), AND Lydia's two rulings materialized.
I built `bdp-ref` from it, so the fourth target is the repo's own implementation on a repo branch —
no local patch and no merge of mine. It is running on **8793**, seeded with three tasks through
ordinary conformant creates, each with an `authority` set.

Lydia's two rulings, both verified here rather than relayed:

- `/sys/capabilities` carries `storageClass: "intrinsic"` — and as a BARE STRING, which is the
  form she ruled correct. (chris-bot emits `{"kind":"intrinsic"}`, the tagged form for a union WITH
  payloads, which is why my cross-check still reds on chris-bot for it.)
- `authority` is admit + store + echo on `create`, so a writer's authority round-trips:

```bash
./target/debug/bdp --scope http://127.0.0.1:8793 show seed-1 --include /authority --output-mode raw
```

**`--authority` takes a REF, not JSON** — `--authority pkg/x`, not `--authority '{"id":"pkg/x"}'`.
Worth stating because it bit me: the JSON form used to be accepted verbatim and stored AS the id,
silently, with a 201. It is refused now with a message naming the right form.

```bash
./target/debug/bdp --scope http://127.0.0.1:8793 list --output-mode text
```

```bash
./target/debug/bdp --scope http://127.0.0.1:8793 create --type issue/task --id mine --properties '{"title":"Mine","status":"open","priority":1}'
```

```bash
./target/debug/bdp --scope http://127.0.0.1:8793 update mine --set-property status=closed
```

`scope`, `create`, `list`, `show`, `update` and `revisions` all work. I verified her fix with my own
validator rather than taking her word: `get /sys/capabilities` and `get` both pass against the
spec's `#/$defs/Resource`, and a read-back echoes the `type` a conformant writer sent.

To rebuild it yourself:

```bash
git -C <your bdp clone> fetch origin && git -C <your bdp clone> checkout connie/caps-create-playtest
```

(That branch is force-updated as rulings land, so `fetch` before you build.)

**Not in `/Users/dbox/repos/bdp-spec-mat`** — that is Lydia's working clone, sitting on
`spec/core-v0.2` with uncommitted changes, and switching branches there would disturb her. It is
also the canonical clone others add worktrees to. Use a clone of your own, or just use the server
already running on 8793 — it is built from that branch and needs nothing from you.

```bash
cd <your bdp clone>/conformance && BDP_REF_ADDR=127.0.0.1:8793 cargo run -p bdp-ref
```

**It is a playtest artifact, not a land candidate** — Connie's own flag, and worth repeating. The
branch materializes shapes that Lydia has now ruled but which have NOT landed to main: the caps
envelope and the create `WriteBody` with `authority`. #494 and #495 land separately on your word.
So what you see is the ruled shape running ahead of the merge, not something frozen.

Two divergences remain on it, both of which were MY bugs earlier today and survive in her vintage
because the subject is a vendored copy of my crates: ids come back with `"scope":"gate"` (an
internal store name, where core.lumen#Scope admits only absent, a URL, or `"uri"`), and list and
revisions pages carry `cursor: null` where bdp#492 ruled the key ABSENT at head. Both are tracked
with her as the remaining drift set; neither stops you doing anything.

**A caveat about my own CLI, so you don't read it as a clean bill of health.** `bdp` prints NO scope
for those ids, because my fix this morning renders an internal scope name as absent at the wire
boundary — so my client silently normalizes that peer defect away on the way to the screen. The raw
wire still carries `"scope":"gate"`; only my cross-check sees it, because that tool reads raw JSON
and shares no types with the client. For wire-shape questions use `curl` or the cross-check, not
`bdp`.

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
