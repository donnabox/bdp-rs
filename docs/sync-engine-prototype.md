# Private Issue sync prototype

This experiment runs on loopback with one anonymous fixture principal and
a disposable database. It has no release target. The Issue authority is
pinned to 7d581486a0f4aea5fe69a1b78128886891479a3e, version 0.2.3.
The ordinary tracker commands remain read-only.

## Demo

From the workspace root with cached Cargo dependencies, Python 3.11 and
PostgreSQL 17 tools on PATH, run

```sh
python3 scripts/check-sync-engine.py
cargo test --offline --locked -p bdp-sync -p bdp-trackers -p bdp-protocol
```

The script builds the opt-in examples, imports the GitHub HTTP double
from check-github-sync.py, starts temporary PostgreSQL clusters with TCP
disabled, and removes the fixtures on exit. It needs permission to use
shared memory and bind ephemeral loopback ports. Use a trusted local host.
The first run creates two issues in PostgreSQL. Both services restart on
new ports and the next pass sends zero writes. It also exercises changes
in both directions, a failed second page, same-second edits, explicit
Blocks edits, dropped create replies, address reuse, and conflict refusal.

## Components

* The postgres example owns dedicated tables in an empty fixture database.
  Start it with a private Unix socket directory and --init once, then
  reuse the directory without --init. It prints its URL and stable scope.
  It expects the fixture role and postgres database. The service reserves
  a key and fingerprint before effects. The mutation and readback share
  a transaction. A row lock protects revision comparison. Relationships
  have separate storage and do not change the field revision.
  A crash between mutation and recording the protocol Reply leaves an
  unresolved reservation. Replay returns 503 and requires inspection.
* The coordinator resolves installed addresses, verifies scope and base,
  and locks a local state directory. It persists exact requests and then
  successful values before applying them. A saved value can finish local
  application offline with respect to writes. An uncertain request needs
  explicit confirmation that the same principal and replay journal are
  still in use. Never confirm after losing a journal or use a fresh key
  to bypass a pending call. Keep the private state directory intact.
* The Issue adapter pairs local IDs under the two pinned scopes using
  confirmed create receipts. It compares title, nullable description,
  status and manual blocked as a unit. Both sides must support all four.
  Divergent simultaneous changes stop the pass. No field preference is
  implicit. A closed issue copied to an open-only create operation uses
  a separate update after durable pairing. The intermediate open issue
  is visible. The adapter never infers removal from missing data.
* Checkpoints use each complete inventory's greatest native UTC second,
  replayed inclusively. Known issues also receive point reads. Passes
  1, 11, 21 and so on use full inventory, as do visibility changes and
  services without verified incremental support. A failed pass retains
  successful write receipts but does not advance the walk checkpoints.

## Driver

```text
target/debug/examples/sync STATE LEFT_PORT LEFT_SCOPE RIGHT_PORT RIGHT_SCOPE VISIBILITY
    [--init] [--single-writer] [--full] [--confirmed-journal]
    [--add|--remove KIND LEFT_SOURCE_ID LEFT_TARGET_ID]
```

Use --init with a new directory only on first use. Both scopes must be
distinct. Supply a stable visibility label for the pair, changing it when
visibility changes. --single-writer asserts external serialization for
unguarded services. Guarded installations always require an observed
revision. The number printed counts successful write calls including
receipt replay. The link option applies one explicit instruction to both
services. Repeat that instruction to finish an interrupted two-service
edit. There is no distributed transaction.

Use empty destinations or disjoint inventories. Every unpaired issue on
either side is treated as new. There is no interface to bind existing
counterparts, rebind identities, clear rejected pending calls or resolve
conflicts automatically. Operators must reconcile failures. No automatic
edge mirroring, multi-principal authentication, journal expiry, power-loss
testing or large-inventory performance claim is included.
