//! `bdp` end-to-end tests — the CLI driven as a PROCESS, the way a person drives it.
//!
//! This crate had no tests at all. Everything known about its behaviour came from hand-driving it,
//! which is how the postgres RFC-3339 timestamp defect was found: a round-trip test could not see it
//! (the value matched itself in both directions) and nothing in the workspace read the CLI's actual
//! output. So these tests assert on PRINTED OUTPUT and EXIT CODES, not on the trait underneath —
//! the trait already has 398 conformance rows, and repeating them here would buy nothing.
//!
//! WHY `fs:` IS THE BACKBONE. Every invocation is a fresh process, so an `inmem:` store is gone
//! before the next command runs — a put/show pair over `inmem:` can only ever print `null`. `fs:`
//! persists, so it is the only store that can test what a person actually does: run one command,
//! read the output, run another. Each test gets its own directory under `CARGO_TARGET_TMPDIR`.
//!
//! WHAT RUNS AGAINST POSTGRES. Only the timestamp test, and only when `BDP_PG` is set — that is
//! where the defect this file exists for actually lived.

use std::path::PathBuf;
use std::process::{Command, Output};

/// Exit codes this CLI uses: 0 ok, 1 an error (anyhow out of `main`), 3 the store does not offer
/// the op (`unimpl`). The 3 is a deliberate distinction and worth holding onto.
const EXIT_UNIMPLEMENTED: i32 = 3;

fn store_dir(name: &str) -> String {
    let mut p = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    p.push(format!("bdp-{name}"));
    // A stale directory from an earlier run would make a "fresh store" test read old state.
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).expect("creating the store dir");
    format!("fs:{}", p.display())
}

fn bdp(store: &str, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bdp"))
        // ISOLATED FROM THE MACHINE'S REMEMBERED CONNECTION. `--store` is optional now, so a
        // developer who has run `bdp connect` has a file that would otherwise be read by every test
        // here. These tests all pass `--store` explicitly and so are unaffected in behaviour — but
        // "unaffected because every caller happens to override it" is a property no test states,
        // and the next test that omits `--store` would silently talk to whatever that file names.
        .env("BDP_HOME", bdp_home())
        .arg("--store")
        .arg(store)
        .args(args)
        .output()
        .expect("running bdp")
}

/// A per-run config dir, so `connect` state never leaks between tests or in from the machine.
fn bdp_home() -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("bdp-cli-home-{}", std::process::id()));
    p
}

/// `bdp` with NO `--store`, which is what exercises the remembered connection.
fn bdp_bare(home: &PathBuf, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bdp"))
        .env("BDP_HOME", home)
        .args(args)
        .output()
        .expect("running bdp")
}

fn out_of(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn err_of(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[track_caller]
fn ok_json(o: &Output) -> serde_json::Value {
    assert!(
        o.status.success(),
        "expected success, got {:?}\nstdout: {}\nstderr: {}",
        o.status.code(),
        out_of(o),
        err_of(o)
    );
    serde_json::from_str(&out_of(o)).unwrap_or_else(|e| {
        panic!("stdout is not JSON ({e}); the CLI's output is its contract:\n{}", out_of(o))
    })
}

/// A failing command must exit nonzero AND name the wire code. `be()` renders every fault as
/// "<title> (<status> <code>): <detail>", so the CLI's failure text carries the same
/// machine-readable code a client would branch on. Asserting the code and not the prose is what
/// keeps this from being a test of the wording.
#[track_caller]
fn fails_with(o: &Output, status: u16, code: &str) {
    assert!(
        !o.status.success(),
        "expected a failure, got success\nstdout: {}",
        out_of(o)
    );
    let text = format!("{}{}", out_of(o), err_of(o));
    assert!(
        text.contains(&format!("({status} {code})")),
        "expected the fault to carry ({status} {code}), got:\n{text}"
    );
}

fn put(store: &str, id: &str, body: &str) -> Output {
    bdp(store, &["put", id, "--type", "issue", "--body", body])
}

// ---- the cross-process property, which is the whole reason this file exists -------

/// A write in one process is readable by the next one.
///
/// Nothing else in the workspace tests this. The conformance grid holds ONE scope object across a
/// whole column, so it cannot distinguish "written to the store" from "written to this process's
/// memory" — which is exactly the difference between `fs:` and `inmem:` here.
#[test]
fn put_then_show_round_trips_in_a_separate_process() {
    let store = store_dir("roundtrip");
    let put = ok_json(&put(&store, "a1", r#"{"status":"open","n":1}"#));
    assert_eq!(put["id"], "a1", "put prints the ref it wrote: {put}");

    let shown = ok_json(&bdp(&store, &["show", "a1"]));
    assert_eq!(shown["id"]["id"], "a1");
    assert_eq!(shown["type"], "issue");
    assert_eq!(shown["body"]["status"], "open");
    assert_eq!(shown["body"]["n"], 1);
}

/// `show` prints the 0.2.3 ROOT-ADDRESSED representation, and nothing from before it.
///
/// The pre-0.2.3 document was `{properties, metadata}`; 0.2.3 is `{id, type, authority, createdAt,
/// body, metadata}`. A `properties` key reappearing is the regression this guards, and it would be
/// invisible to any test that reads fields by name instead of checking the SET of them.
#[test]
fn show_prints_the_root_addressed_representation() {
    let store = store_dir("shape");
    put(&store, "a1", r#"{"status":"open"}"#);
    let shown = ok_json(&bdp(&store, &["show", "a1"]));

    let obj = shown.as_object().expect("a representation is an object");
    assert!(obj.contains_key("body"), "the payload rides in `body`: {shown}");
    assert!(!obj.contains_key("properties"), "`properties` is the pre-0.2.3 name: {shown}");

    let known = [
        "id", "type", "authority", "body", "metadata", "provenance", "createdAt", "storageClass",
    ];
    for k in obj.keys() {
        assert!(known.contains(&k.as_str()), "unexpected member `{k}` in a representation: {shown}");
    }
}

/// `createdAt` is strict RFC 3339.
///
/// THE DEFECT THIS FILE EXISTS FOR. postgres once emitted `2026-11-23 17:17:01.352115+00` — a
/// space where RFC 3339 requires `T`, and a bare `+00` for an offset. Every round-trip test passed,
/// because the value matched itself in both directions; it was caught only by reading the CLI's
/// output by hand. So the check is on the SPELLING, and it is deliberately not a round trip.
#[test]
fn created_at_is_strict_rfc_3339() {
    let store = store_dir("timestamps");
    put(&store, "a1", r#"{"n":1}"#);
    let shown = ok_json(&bdp(&store, &["show", "a1"]));
    let ts = shown["createdAt"].as_str().expect("a representation carries createdAt");
    assert_rfc3339(ts, "fs");

    // The same assertion where the defect actually was. Skipped rather than faked when there is no
    // database to ask: a test that silently passes without its subject is worse than one that is
    // visibly not running.
    if let Ok(conn) = std::env::var("BDP_PG") {
        let pg = format!("pg:{conn}");
        // A uuid, not the PID. This writes a real resource into a real database that nothing
        // truncates, and `put` over an id that already exists is an UPDATE, not a fault -- so a
        // reused PID would quietly read back the FIRST run's `createdAt`. The assertion would still
        // pass, on a stale value, while the thing under test here IS `createdAt`. Honest by
        // accident: the check survives the collision by not being able to see it.
        let id = format!("cli-ts-{}", uuid::Uuid::new_v4());
        put(&pg, &id, r#"{"n":1}"#);
        let shown = ok_json(&bdp(&pg, &["show", &id]));
        let ts = shown["createdAt"].as_str().expect("postgres carries createdAt");
        assert_rfc3339(ts, "postgres");
    }
}

/// The two things that were actually wrong, checked by SPELLING rather than by parsing — a lenient
/// parser accepting the bad form is how this got through the first time.
fn rfc3339_ok(ts: &str) -> bool {
    let b = ts.as_bytes();
    if b.len() < 20 || b[10] != b'T' {
        return false;
    }
    ts.ends_with('Z')
        || {
            let off = &ts[ts.len() - 6..];
            (off.starts_with('+') || off.starts_with('-')) && off.as_bytes()[3] == b':'
        }
}

#[track_caller]
fn assert_rfc3339(ts: &str, who: &str) {
    assert!(
        rfc3339_ok(ts),
        "{who}: {ts:?} is not strict RFC 3339 — it needs a `T` separator and either `Z` or a full \
         ±HH:MM offset"
    );
}

/// The detector's own positive control. `created_at_is_strict_rfc_3339` passed the first time it
/// ran, which proves nothing about whether it CAN fail — so this pins the predicate against the
/// exact string postgres used to emit, and against the form it emits now.
#[test]
fn the_timestamp_check_rejects_the_form_that_shipped() {
    assert!(!rfc3339_ok("2026-11-23 17:17:01.352115+00"), "the historical bad value must fail");
    assert!(!rfc3339_ok("2026-11-23 17:17:01.352115Z"), "a space separator must fail");
    assert!(!rfc3339_ok("2026-11-23T17:17:01+00"), "a bare +00 offset must fail");
    assert!(rfc3339_ok("2026-11-23T17:17:01.352115Z"), "the correct form must pass");
    assert!(rfc3339_ok("2026-11-23T17:17:01.352115+00:00"), "a full offset must pass");
}

// ---- faults, which are the CLI's other half of output ----------------------------

/// A fault names its wire status and code, so hand-driving tells you the same thing a client sees.
#[test]
fn a_fault_carries_the_wire_status_and_code() {
    let store = store_dir("missing");
    fails_with(&bdp(&store, &["show", "nope"]), 404, "resource-not-found");
}

/// Patching the immutable envelope is refused, and refused as 400 `malformed-request`.
///
/// Two things at once, and only this file can see either. The envelope guard lives in
/// `bdp-jsonpatch` and is exercised by the conformance grid, but nothing checked it through the
/// CLI; and `malformed-request` moved from 422 to 400 by a ruling, which no test outside
/// `bdp-protocol`'s own unit tests observes end to end.
#[test]
fn patching_the_immutable_envelope_reports_400_malformed_request() {
    let store = store_dir("envelope");
    put(&store, "a1", r#"{"n":1}"#);
    let o = bdp(
        &store,
        &["update", "a1", "--patch", r#"[{"op":"replace","path":"/id","value":"stolen"}]"#],
    );
    fails_with(&o, 400, "malformed-request");

    // REFUSED MEANS UNCHANGED, read back through the CLI rather than asserted in-process.
    let shown = ok_json(&bdp(&store, &["show", "a1"]));
    assert_eq!(shown["id"]["id"], "a1", "the refused patch moved the id: {shown}");

    // The positive control: a legal patch through the same path must succeed, or this test would
    // pass just as well against a CLI whose `patch` is broken outright.
    let o = bdp(
        &store,
        &["update", "a1", "--patch", r#"[{"op":"replace","path":"/body/n","value":2}]"#],
    );
    assert!(o.status.success(), "a legal patch failed: {}", err_of(&o));
    let shown = ok_json(&bdp(&store, &["show", "a1"]));
    assert_eq!(shown["body"]["n"], 2);
}

/// `--if-absent` reaches the backend as a guard, and a collision is `identity-taken`.
///
/// The guard flags are the part of this CLI most likely to be silently dropped — they are parsed
/// into `Guards` in one place and threaded through three commands, and a flag that never arrives
/// looks exactly like a successful write.
#[test]
fn if_absent_on_an_occupied_id_reports_409_identity_taken() {
    let store = store_dir("ifabsent");
    put(&store, "a1", r#"{"n":1}"#);
    let o = bdp(
        &store,
        &["put", "a1", "--type", "issue", "--body", r#"{"n":2}"#, "--if-absent"],
    );
    fails_with(&o, 409, "identity-taken");

    // And the write did not land, so the flag refused rather than merely complained.
    let shown = ok_json(&bdp(&store, &["show", "a1"]));
    assert_eq!(shown["body"]["n"], 1, "the refused put still wrote: {shown}");
}

/// A guard the store does not advertise is refused as `invalid-parameter`, and `caps` agrees.
///
/// Two readings of one fact, which is the point: the fault alone could be a backend that rejects
/// every revision guard, and the advertisement alone could be a scope that lies. `fs` says
/// `ifMatch: false` for `put` and must then refuse `--if-revision` rather than ignore it —
/// ignoring an unsupported guard is the failure mode that silently loses a concurrency check.
#[test]
fn a_guard_the_store_does_not_advertise_is_refused_and_advertised_as_absent() {
    let store = store_dir("ifrev");
    put(&store, "a1", r#"{"n":1}"#);
    let o = bdp(
        &store,
        &["put", "a1", "--type", "issue", "--body", r#"{"n":2}"#, "--if-revision", "r1"],
    );
    // 400 `invalid-parameter`, not 422: an advertised-false write guard is not a bound a smaller
    // request clears (ea2495c6 + ae703386).
    fails_with(&o, 400, "invalid-parameter");

    // `ifRevision`, NOT `ifMatch` — rc2's cap keys are the SEMANTIC names (`PutCaps.ifRevision`,
    // `ifAbsent`); `If-Match`/`If-None-Match` are the HTTP headers those guards map onto. This
    // asserted the header's name, which is the same divergence as the descriptor carrying the
    // Link header's shape: right data, wrong vocabulary, and it reads as correct because the
    // header name is genuinely what travels on the wire — just not in the caps record.
    //
    // Also reads the RECORD rather than scanning a string: `core.put.ifRevision` is addressable
    // now that `core` is keyed by primitive, which is the point of the reshape.
    let caps = ok_json(&bdp(&store, &["scope"]));
    assert_eq!(
        caps["core"]["put"]["ifRevision"],
        serde_json::Value::Bool(false),
        "fs advertises ifRevision false, addressable by key: {caps:#}"
    );
}

/// `caps` prints BOTH levels — the primitive list and the scope-wide traits.
///
/// The scope traits are what every other answer has to be read against (whether to expect pinned
/// refs, whether a retired id answers 410 or 404), so printing only the primitive list would hide
/// the half that changes how the rest is interpreted. The command's own comment says this is
/// deliberate; nothing held it to that.
#[test]
fn caps_reports_both_the_primitive_list_and_the_scope_traits() {
    let store = store_dir("scope");
    let caps = ok_json(&bdp(&store, &["scope"]));
    assert!(caps.get("core").is_some(), "caps must carry the primitive list: {caps:#}");
    let scope = caps.get("scope").expect("caps must carry the scope traits");
    assert_eq!(scope["revisionModel"], "unversioned", "fs is unversioned: {scope:#}");
    assert_eq!(scope["idModel"], "reusable", "fs reuses a retired id: {scope:#}");
    assert_eq!(scope["storageClasses"][0], "durable");
}

/// `--where` takes a ROOT-ADDRESSED field path, in the protocol's own filter JSON.
///
/// Pinned because it is the syntax a person is most likely to get wrong, and because the first
/// segment selecting `body` rather than being body-relative is the 0.2.3 change: `["status"]` and
/// `["body","status"]` are different paths now, and only one of them is addressed.
#[test]
fn list_where_takes_a_root_addressed_field_path() {
    let store = store_dir("where");
    put(&store, "a1", r#"{"status":"open"}"#);
    put(&store, "a2", r#"{"status":"done"}"#);

    // A `Page {items, cursor, head}`, NOT A BARE ARRAY, and the items are representations.
    //
    // Both halves changed with bdp#487: `list`'s 200 is `ResourcePage`, whose items are
    // `Resource`. This command printed a bare array of refs, so `id` was a plain string here and
    // there was no envelope at all. Reading `items` and `id.id` is what that costs a caller.
    let all = ok_json(&bdp(&store, &["list"]));
    assert_eq!(
        all["items"].as_array().map(Vec::len),
        Some(2),
        "both resources should list: {all:#}"
    );
    assert!(all["head"].as_bool().unwrap_or(false), "an unlimited list is at the head: {all:#}");
    // ABSENT, not null. bdp#492 made `cursor?` optional with `required = ["items"]` and the
    // description "ABSENT once `head` is reached"; `Cursor` is still `type: "string"` with no null
    // member, so a present-but-null cursor does not validate. This asserted `is_null()` while the
    // wire emitted one, and both changed together — the assertion is the reason to check that a
    // ruling landed on OUR side rather than the schema's.
    assert!(
        all.get("cursor").is_none(),
        "nothing was held back, so the cursor key is omitted entirely: {all:#}"
    );
    // The item is a representation: a ref carries neither of these.
    assert_eq!(all["items"][0]["type"], "issue", "items are representations: {all:#}");
    assert!(all["items"][0]["body"].is_object(), "items carry their body: {all:#}");

    let filtered = ok_json(&bdp(
        &store,
        &["list", "--where", r#"[{"kind":"compare","field":["body","status"],"op":"eq","value":"open"}]"#],
    ));
    let ids: Vec<&str> = filtered["items"]
        .as_array()
        .expect("list prints a page with items")
        .iter()
        .map(|r| r["id"]["id"].as_str().unwrap_or("?"))
        .collect();
    assert_eq!(ids, ["a1"], "the filter should select only the open one: {filtered:#}");
}

/// `--limit` and `--cursor` page a list, end to end, through the CLI.
///
/// NEITHER END OF THIS WORKED BEFORE. The stores computed a cursor, but `bd list` printed a bare
/// array that dropped it and had no `--cursor` flag to spend one, so a `--limit`ed walk could read
/// page one and had no way to ask for page two — `docs/cli-design/bdp-cli.md` §5 says "`--limit
/// <n>` caps the window, `--cursor <c>` resumes after it". Walking to exhaustion is the assertion
/// because it is the thing a script does, and it fails if either end is broken OR if `head` lies.
#[test]
fn list_pages_with_limit_and_cursor() {
    let store = store_dir("paging");
    put(&store, "p1", r#"{"n":1}"#);
    put(&store, "p2", r#"{"n":2}"#);
    put(&store, "p3", r#"{"n":3}"#);

    let mut seen: Vec<String> = Vec::new();
    let mut cursor: Option<String> = None;
    for step in 0..3 {
        let mut args: Vec<String> =
            ["list", "--limit", "1"].iter().map(|s| s.to_string()).collect();
        if let Some(c) = &cursor {
            args.push("--cursor".into());
            args.push(c.clone());
        }
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        let page = ok_json(&bdp(&store, &argv));
        let items = page["items"].as_array().expect("a page has items");
        assert_eq!(items.len(), 1, "step {step}: limit=1 yields one item: {page:#}");
        seen.push(items[0]["id"]["id"].as_str().expect("an id").to_string());

        let last = step == 2;
        assert_eq!(
            page["head"].as_bool(),
            Some(last),
            "step {step}: `head` marks only the final page: {page:#}"
        );
        cursor = page["cursor"].as_str().map(str::to_string);
        if !last {
            assert!(cursor.is_some(), "step {step}: a non-final page must hand back a cursor");
        }
    }
    assert_eq!(seen, ["p1", "p2", "p3"], "the walk visited every resource exactly once, in order");
}

/// A delete is visible to the next process, and the id then reads as absent.
///
/// `fs` is `reusable`, so it keeps no retirement record and answers `resource-not-found` rather
/// than `resource-erased`. That is the scope's declared model, not a defect, and the assertion is
/// written against the model this store declares rather than against the one I would prefer.
#[test]
fn delete_then_show_is_not_found() {
    let store = store_dir("delete");
    put(&store, "a1", r#"{"n":1}"#);
    let o = bdp(&store, &["delete", "a1", "--force"]);
    assert!(o.status.success(), "delete failed: {}", err_of(&o));
    fails_with(&bdp(&store, &["show", "a1"]), 404, "resource-not-found");
}

// ---- argument handling, which fails before the store is touched ------------------

/// A malformed `--body` is rejected by the CLI, naming the flag, and never reaches the store.
#[test]
fn malformed_body_json_is_rejected_before_the_store() {
    let store = store_dir("badbody");
    let o = bdp(&store, &["put", "a1", "--type", "issue", "--body", "not json"]);
    assert!(!o.status.success(), "a non-JSON body should fail");
    assert!(err_of(&o).contains("--body"), "the error should name the flag: {}", err_of(&o));
    // And nothing was written, so the check really is ahead of the store.
    fails_with(&bdp(&store, &["show", "a1"]), 404, "resource-not-found");
}

/// An unknown `--store` names the forms it accepts, rather than failing with a parse error.
#[test]
fn an_unknown_store_names_the_forms_it_accepts() {
    let o = bdp("bogus:whatever", &["scope"]);
    assert!(!o.status.success());
    let text = err_of(&o);
    for form in ["rust:inmem:", "rust:fs:", "rust:pg", "http"] {
        assert!(text.contains(form), "the error should mention `{form}`: {text}");
    }
}

/// `--scope rust:<backend>` drives a LOCAL store in-process — the one flag, the `rust:` scheme.
///
/// This is the surface the deprecated `--store` is giving way to: the same resolver, the same
/// store underneath. Driven over `fs:` so the row persists across the two processes (the module
/// header explains why `fs:` is the backbone for anything that spans commands).
#[test]
fn scope_rust_scheme_drives_a_local_store() {
    let home = bdp_home();
    // `store_dir` yields `fs:<dir>`; the `rust:` scheme wraps it into the in-process spelling.
    let scope = format!("rust:{}", store_dir("scope-rust-fs"));
    let created = ok_json(&bdp_bare(
        &home,
        &["--scope", &scope, "create", "--type", "issue/task", "--body", r#"{"title":"via rust scheme"}"#],
    ));
    let id = created["id"].as_str().expect("create returns an id").to_owned();
    let listed = ok_json(&bdp_bare(&home, &["--scope", &scope, "list"]));
    let ids: Vec<&str> = listed["items"]
        .as_array()
        .expect("list returns items")
        .iter()
        .filter_map(|r| r["id"]["id"].as_str())
        .collect();
    assert!(
        ids.contains(&id.as_str()),
        "the row created via `--scope rust:fs:` should list via the same scope: {listed}"
    );
}

/// `walk` exits 3 — and it does so on EVERY store in this workspace.
///
/// Not a gap in `fs` alone: `walk` is routed through `evaluate`, and no backend here implements
/// `evaluate` at all, so the command cannot succeed anywhere today. `bdp-inmem` even has a working
/// inherent `walk`, which the CLI cannot reach because it goes via `evaluate`. Pinned at exit 3
/// rather than deleted, because 3 is the honest answer ("this store does not offer it") and the
/// code is the thing a script would branch on.
#[test]
fn walk_exits_3_because_no_backend_implements_evaluate() {
    let store = store_dir("walk");
    put(&store, "a1", r#"{"n":1}"#);
    let o = bdp(&store, &["walk", "a1"]);
    assert_eq!(
        o.status.code(),
        Some(EXIT_UNIMPLEMENTED),
        "walk should exit {EXIT_UNIMPLEMENTED}\nstdout: {}\nstderr: {}",
        out_of(&o),
        err_of(&o)
    );
    assert!(err_of(&o).contains("not implemented"), "{}", err_of(&o));
}

/// `bdp connect` remembers a scope, later commands need no `--store`, and `--clear` undoes it.
///
/// The whole point of the command (passing `--store` on every call is untenable),
/// so the walk is end to end rather than a unit check of the file format.
#[test]
fn connect_remembers_a_scope_and_clear_undoes_it() {
    let mut home = std::env::temp_dir();
    home.push(format!("bdp-connect-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let store = store_dir("connect-target");
    put(&store, "c1", r#"{"n":1}"#);

    // Nothing remembered yet.
    let shown = bdp_bare(&home, &["connect", "--show"]);
    assert!(shown.status.success(), "{}", err_of(&shown));
    assert_eq!(out_of(&shown).trim(), "null", "no connection is `null`, not an error");

    // Remember a LOCAL store: `connect` is about not retyping `--store`, and that is as true of a
    // path as of a URL. It also keeps this test off the network.
    // `store_dir` already yields a `--store` spelling (`fs:/path`), which is exactly what
    // `connect` accepts — no second prefix.
    let c = bdp_bare(&home, &["connect", &store]);
    assert!(c.status.success(), "connect failed: {}", err_of(&c));

    // The payoff: no `--store`, and it reads the connected scope.
    let listed = bdp_bare(&home, &["list"]);
    assert!(listed.status.success(), "bare list failed: {}", err_of(&listed));
    let page: serde_json::Value = serde_json::from_str(&out_of(&listed)).expect("a page");
    let ids: Vec<&str> =
        page["items"].as_array().expect("items").iter().map(|r| r["id"]["id"].as_str().unwrap_or("?")).collect();
    assert_eq!(ids, ["c1"], "the remembered scope was read: {page:#}");

    // An explicit `--store` still wins over the remembered one.
    let other = store_dir("connect-override");
    put(&other, "z9", r#"{"n":2}"#);
    let over = Command::new(env!("CARGO_BIN_EXE_bdp"))
        .env("BDP_HOME", &home)
        .args(["--store", &other, "list"])
        .output()
        .expect("running bdp");
    let page: serde_json::Value = serde_json::from_str(&out_of(&over)).expect("a page");
    assert_eq!(page["items"][0]["id"]["id"], "z9", "--store overrides the remembered scope");

    // `--clear` (§1's spelling) returns to the default, which is NOT the remembered scope.
    let f = bdp_bare(&home, &["connect", "--clear"]);
    assert!(f.status.success(), "{}", err_of(&f));
    let shown = bdp_bare(&home, &["connect", "--show"]);
    assert_eq!(out_of(&shown).trim(), "null", "forgotten means forgotten");
}

/// A target that does not answer as a BDP scope is NOT remembered.
///
/// The reason `connect` probes at all: writing down an unreachable target would move the failure
/// from one command to every command, with an error naming the store rather than the typo.
#[test]
fn connect_refuses_to_remember_a_target_that_is_not_a_scope() {
    let mut home = std::env::temp_dir();
    home.push(format!("bdp-connect-bad-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);

    // Port 1 on loopback: nothing listens, and it fails fast without touching the network.
    let bad = bdp_bare(&home, &["connect", "http://127.0.0.1:1"]);
    assert!(!bad.status.success(), "connecting to a dead address must fail: {}", out_of(&bad));

    let shown = bdp_bare(&home, &["connect", "--show"]);
    assert_eq!(
        out_of(&shown).trim(),
        "null",
        "a failed probe must leave NOTHING remembered, or the next command fails with the wrong error"
    );
}

// ---- the §3 surface that did not exist before ------------------------------------

/// `delete` refuses without `--force`, and the resource survives the refusal.
///
/// §3: "needs `--force`; tombstones". The flag did not exist, so the one irreversible verb was the
/// easiest to run by accident. Both halves matter: a refusal that still deleted would be worse than
/// no gate at all.
#[test]
fn delete_refuses_without_force_and_changes_nothing() {
    let store = store_dir("force");
    put(&store, "a1", r#"{"n":1}"#);

    let refused = bdp(&store, &["delete", "a1"]);
    assert!(!refused.status.success(), "a bare delete must refuse: {}", out_of(&refused));
    assert!(
        err_of(&refused).contains("--force"),
        "the refusal must name the flag that unblocks it: {}",
        err_of(&refused)
    );

    // Still there — the refusal was a refusal, not a warning.
    let shown = ok_json(&bdp(&store, &["show", "a1"]));
    assert_eq!(shown["id"]["id"], "a1", "the resource survived the refused delete: {shown:#}");

    // And with the flag it goes.
    let forced = bdp(&store, &["delete", "a1", "--force"]);
    assert!(forced.status.success(), "delete --force failed: {}", err_of(&forced));
    fails_with(&bdp(&store, &["show", "a1"]), 404, "resource-not-found");
}

/// `revisions` reads a history as a page — a §3 verb this CLI did not have.
///
/// Driven against `pg`, because `fs` does not advertise the primitive: a versioned store is the
/// only place a history exists to read. The capability split is asserted too, since "it worked on
/// one store" is not the claim.
#[test]
fn revisions_reads_a_page_on_a_versioned_store_and_is_unoffered_on_fs() {
    // fs is `unversioned` and advertises no `revisions` — §3's capability gating, exit 3.
    let fs = store_dir("revisions-fs");
    put(&fs, "a1", r#"{"n":1}"#);
    let unoffered = bdp(&fs, &["revisions", "a1"]);
    assert_eq!(
        unoffered.status.code(),
        Some(3),
        "an unadvertised primitive exits 3 (§10): {}",
        err_of(&unoffered)
    );

    // Skipped rather than faked when there is no database to ask — the same guard the timestamp
    // test uses, for the same reason: a test that silently passes without its subject is worse
    // than one that is visibly not running.
    let Ok(conn) = std::env::var("BDP_PG") else { return };
    let pg = format!("pg:{conn}");
    // A uuid, not the PID: `put` over an existing id is an UPDATE, so a reused PID would leave an
    // older run's revisions in the page and the count assertion would pass on them.
    let id = format!("rev-probe-{}", uuid::Uuid::new_v4());
    put(&pg, &id, r#"{"n":1}"#);
    put(&pg, &id, r#"{"n":2}"#);

    let page = ok_json(&bdp(&pg, &["revisions", &id]));
    let items = page["items"].as_array().expect("revisions returns a page with items");
    assert!(items.len() >= 2, "two writes leave at least two revisions: {page:#}");
    assert!(
        items.iter().all(|r| r["id"]["id"] == id.as_str()),
        "every item is a revision OF THAT resource: {page:#}"
    );
    assert!(
        items.iter().all(|r| r["id"]["rev"].is_string()),
        "a versioned store pins every revision it lists: {page:#}"
    );
}

/// §1's resolution order: `--scope` is honoured, and `$BDP_SCOPE` is the next rung.
///
/// Asserted by pointing both at an address nothing serves and reading the failure: the point is
/// WHICH target was chosen, and a connection refused to the named host proves the choice without
/// needing a live service.
#[test]
fn scope_resolution_prefers_the_flag_then_the_environment() {
    let mut home = std::env::temp_dir();
    home.push(format!("bdp-resolve-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);

    // `--scope` wins over the (absent) remembered scope. Port 1 refuses fast.
    let flagged = Command::new(env!("CARGO_BIN_EXE_bdp"))
        .env("BDP_HOME", &home)
        .args(["--scope", "http://127.0.0.1:1", "list"])
        .output()
        .expect("running bdp");
    assert!(!flagged.status.success());
    assert!(
        err_of(&flagged).contains("127.0.0.1:1"),
        "the error must name the scope that was chosen: {}",
        err_of(&flagged)
    );

    // With no flag, `$BDP_SCOPE` is next. A DIFFERENT port, so the message distinguishes them.
    let envd = Command::new(env!("CARGO_BIN_EXE_bdp"))
        .env("BDP_HOME", &home)
        .env("BDP_SCOPE", "http://127.0.0.1:2")
        .args(["list"])
        .output()
        .expect("running bdp");
    assert!(!envd.status.success());
    assert!(
        err_of(&envd).contains("127.0.0.1:2"),
        "with no --scope, $BDP_SCOPE is the target: {}",
        err_of(&envd)
    );
}

// ---- §5 read-shaping -------------------------------------------------------------

/// §5's field order, on BOTH shapes — and the order is asserted on the TEXT, not the parse.
///
/// A `Value` comparison cannot see ordering at all (serde_json sorts), which is exactly why this
/// reads the raw stdout: the requirement is about what a person sees.
#[test]
fn reads_are_ordered_id_type_body_then_envelope() {
    let store = store_dir("order");
    put(&store, "a1", r#"{"status":"open","title":"t"}"#);

    let rep = out_of(&bdp(&store, &["show", "a1", "--output-mode", "raw"]));
    let want_prefix = r#"{"id":{"id":"a1"},"type":"issue","body":{"#;
    assert!(
        rep.starts_with(want_prefix),
        "a rep leads with id, type, body (§5): {rep}"
    );

    // A page is ordered as a page, and its items as reps — the ordering has to reach one level in.
    let page = out_of(&bdp(&store, &["list", "--output-mode", "raw"]));
    assert!(page.starts_with(r#"{"items":[{"id":"#), "a page leads with items (§5): {page}");
    assert!(
        page.contains(r#"{"id":{"id":"a1"},"type":"issue","body":{"#),
        "and each item is ordered as a rep: {page}"
    );
}

/// §5 client-side projection: `--include`/`--omit`, and `id`/`type` are never dropped.
#[test]
fn include_and_omit_project_client_side_and_id_type_survive() {
    let store = store_dir("project");
    put(&store, "a1", r#"{"status":"open","title":"t","secret":"hide"}"#);

    let omitted = ok_json(&bdp(&store, &["show", "a1", "--omit", "/body/secret"]));
    assert!(omitted["body"].get("secret").is_none(), "omit drops it: {omitted:#}");
    assert_eq!(omitted["body"]["status"], "open", "and leaves the rest: {omitted:#}");

    // include keeps ONLY what was asked — plus id and type, which §5 says are never dropped.
    let included = ok_json(&bdp(&store, &["show", "a1", "--include", "/body/status"]));
    assert_eq!(included["body"]["status"], "open");
    assert!(included["body"].get("title").is_none(), "include is exclusive: {included:#}");
    assert_eq!(included["id"]["id"], "a1", "id survives an include-list that omits it");
    assert_eq!(included["type"], "issue", "so does type");
    assert!(included.get("provenance").is_none(), "the envelope is not in the include list");

    // §5: "`id` and `type` are never dropped" — so an explicit omit of them does NOT win. A rep
    // with no identity is not a smaller view of a resource, it is an unusable one.
    let tried = ok_json(&bdp(&store, &["show", "a1", "--omit", "/id", "--omit", "/type"]));
    assert_eq!(tried["id"]["id"], "a1", "omitting id is refused by the rule: {tried:#}");
    assert_eq!(tried["type"], "issue", "and so is omitting type: {tried:#}");

    // A page projects per ITEM, and the page's own envelope is untouched — `--omit` must not be
    // able to strip the cursor a caller needs to resume.
    let page = ok_json(&bdp(&store, &["list", "--omit", "/body/secret"]));
    assert!(page["items"][0]["body"].get("secret").is_none(), "per-item: {page:#}");
    assert!(page.get("head").is_some(), "the page envelope survives: {page:#}");
}

/// §5: `--select` is "shorthand that lowers to the above", so it must agree with the long flags.
#[test]
fn select_lowers_to_include_and_omit() {
    let store = store_dir("select");
    put(&store, "a1", r#"{"status":"open","title":"t"}"#);

    let long = out_of(&bdp(&store, &["show", "a1", "--include", "/body/title", "--output-mode", "raw"]));
    let short = out_of(&bdp(
        &store,
        &["show", "a1", "--select", r#"{"include":["/body/title"]}"#, "--output-mode", "raw"],
    ));
    assert_eq!(long, short, "`--select` must lower to exactly the long form");

    // A leading `/` is optional on a pointer — the selector's normative line says so.
    let bare = out_of(&bdp(&store, &["show", "a1", "--include", "body/title", "--output-mode", "raw"]));
    assert_eq!(long, bare, "a leading `/` on a pointer is optional");
}

/// §5: `--expand` needs the service, so it is REFUSED where no selector is advertised — not
/// silently dropped, which is the defect class this repo has fixed twice.
#[test]
fn expand_is_refused_rather_than_silently_ignored() {
    let store = store_dir("expand");
    put(&store, "a1", r#"{"n":1}"#);

    let refused = bdp(&store, &["show", "a1", "--expand", "author"]);
    assert!(!refused.status.success(), "must refuse: {}", out_of(&refused));
    let err = err_of(&refused);
    assert!(err.contains("--expand"), "the refusal names the flag: {err}");
    assert!(
        err.contains("scope") || err.contains("selector"),
        "and says why — the scope advertises none: {err}"
    );
}

/// §5.1 renders by the SHAPE of the response: a page is a table, a single resource a property view.
#[test]
fn text_mode_renders_a_table_for_pages_and_a_property_view_for_one() {
    let store = store_dir("text");
    put(&store, "a1", r#"{"title":"Fix the login","status":"open","priority":2}"#);
    put(&store, "a2", r#"{"title":"Ship it","status":"done","priority":1}"#);

    let table = out_of(&bdp(&store, &["list", "--output-mode", "text"]));
    let mut lines = table.lines();
    let header = lines.next().unwrap_or_default();
    for col in ["ID", "TITLE", "STATUS", "PRIORITY"] {
        assert!(header.contains(col), "§5.1's default columns: {header:?}");
    }
    let body: Vec<&str> = lines.filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(body.len(), 2, "one row per item: {table:?}");
    assert!(body.iter().any(|l| l.contains("Fix the login")), "{table:?}");

    let view = out_of(&bdp(&store, &["show", "a1", "--output-mode", "text"]));
    assert!(view.starts_with("id:"), "§5.1: id and type first: {view:?}");
    assert!(view.contains("type:  issue"), "{view:?}");
    assert!(view.contains("title:"), "then the body properties: {view:?}");
    assert!(!view.contains('{'), "a property view is not JSON: {view:?}");
}

/// `raw` is the compact form of the same bytes `json` pretty-prints.
#[test]
fn raw_output_mode_is_one_line_and_parses_the_same() {
    let store = store_dir("raw");
    put(&store, "a1", r#"{"n":1}"#);

    let raw = out_of(&bdp(&store, &["show", "a1", "--output-mode", "raw"]));
    assert_eq!(raw.trim().lines().count(), 1, "raw is one line: {raw:?}");

    let pretty = out_of(&bdp(&store, &["show", "a1"]));
    assert!(pretty.lines().count() > 1, "json is pretty by default");
    let a: serde_json::Value = serde_json::from_str(&raw).expect("raw parses");
    let b: serde_json::Value = serde_json::from_str(&pretty).expect("pretty parses");
    assert_eq!(a, b, "the two modes differ only in whitespace");
}

// ---- §6 write modifiers ----------------------------------------------------------

/// §6's lowering, where the distinction that matters is merge vs replace.
#[test]
fn merge_keeps_unmentioned_keys_and_replace_drops_them() {
    let store = store_dir("mods");
    let c = bdp(
        &store,
        &["create", "--type", "issue/task", "--id", "t1", "--properties",
          r#"{"title":"Fix login","status":"open"}"#, "--set-property", "priority=2",
          "--set-metadata", "origin=cli"],
    );
    assert!(c.status.success(), "create with initializers failed: {}", err_of(&c));

    let made = ok_json(&bdp(&store, &["show", "t1"]));
    assert_eq!(made["body"]["title"], "Fix login", "--properties seeded the body: {made:#}");
    // `--set-property priority=2` is the NUMBER 2 — the value is read as JSON when it parses.
    assert_eq!(made["body"]["priority"], 2, "K=V parses JSON: {made:#}");
    assert_eq!(made["metadata"]["origin"], "cli", "the /metadata mirror works: {made:#}");

    // MERGE: one `add` per key, so a key the object does not mention survives.
    assert!(bdp(&store, &["update", "t1", "--properties", r#"{"status":"closed"}"#]).status.success());
    let merged = ok_json(&bdp(&store, &["show", "t1"]));
    assert_eq!(merged["body"]["status"], "closed", "the named key changed");
    assert_eq!(merged["body"]["title"], "Fix login", "and an unnamed key SURVIVED: {merged:#}");

    // REPLACE: `replace /body`, so everything unmentioned goes.
    assert!(bdp(&store, &["update", "t1", "--replace-properties", r#"{"only":"this"}"#])
        .status
        .success());
    let replaced = ok_json(&bdp(&store, &["show", "t1"]));
    assert_eq!(replaced["body"]["only"], "this");
    assert!(replaced["body"].get("title").is_none(), "replace drops the rest: {replaced:#}");

    // UNSET removes exactly one key.
    assert!(bdp(&store, &["update", "t1", "--set-property", "a=1"]).status.success());
    assert!(bdp(&store, &["update", "t1", "--unset-property", "a"]).status.success());
    let unset = ok_json(&bdp(&store, &["show", "t1"]));
    assert!(unset["body"].get("a").is_none(), "unset removed it: {unset:#}");
    assert_eq!(unset["body"]["only"], "this", "and left the rest: {unset:#}");
}

/// §6's exclusivity, all four rules — each refused for its OWN reason.
#[test]
fn exclusivity_refuses_each_conflicting_combination() {
    let store = store_dir("exclusive");
    put(&store, "t1", r#"{"status":"open"}"#);

    let cases: Vec<(&str, Vec<&str>, &str)> = vec![
        (
            "whole-tree with a key op on the same sub-tree",
            vec!["update", "t1", "--replace-properties", r#"{"a":1}"#, "--set-property", "b=2"],
            "exclusive",
        ),
        (
            "two whole-tree ops on one sub-tree",
            vec!["update", "t1", "--replace-properties", r#"{"a":1}"#, "--patch-properties", "[]"],
            "whole",
        ),
        (
            "one key named by two composing ops",
            vec!["update", "t1", "--properties", r#"{"x":1}"#, "--unset-property", "x"],
            "twice",
        ),
        (
            "the raw escape hatch beside a structured modifier",
            vec!["update", "t1", "--patch", "[]", "--set-property", "a=1"],
            "escape hatch",
        ),
    ];
    for (name, args, needle) in cases {
        let o = bdp(&store, &args);
        assert!(!o.status.success(), "{name} must be refused: {}", out_of(&o));
        assert!(
            err_of(&o).contains(needle),
            "{name}: the refusal must say WHY (expected {needle:?}): {}",
            err_of(&o)
        );
    }

    // And the two sub-trees are INDEPENDENT — §6: "mix freely across them". A whole-tree op on
    // /body says nothing about /metadata, and refusing this would be over-enforcement.
    let ok = bdp(
        &store,
        &["update", "t1", "--replace-properties", r#"{"a":1}"#, "--set-metadata", "m=1"],
    );
    assert!(ok.status.success(), "/body and /metadata are independent: {}", err_of(&ok));
}

/// §6: on `create` only the INITIALIZERS apply; the mutators presume existing state.
#[test]
fn create_refuses_the_update_only_mutators() {
    let store = store_dir("initializers");
    for args in [
        vec!["create", "--type", "issue/task", "--id", "x", "--unset-property", "a"],
        vec!["create", "--type", "issue/task", "--id", "x", "--replace-properties", "{}"],
        vec!["create", "--type", "issue/task", "--id", "x", "--patch-properties", "[]"],
        vec!["create", "--type", "issue/task", "--id", "x", "--patch", "[]"],
    ] {
        let o = bdp(&store, &args);
        assert!(!o.status.success(), "{args:?} must be refused on create: {}", out_of(&o));
        assert!(
            err_of(&o).contains("update"),
            "the refusal must say it is update-only: {}",
            err_of(&o)
        );
    }
}

/// §6's CAS guards: PREPENDED, so a mismatch refuses the WHOLE write.
///
/// The second half is the one worth asserting — that the other modifier in the same invocation did
/// not take effect. A guard that refused the write but let a sibling `--set-property` through would
/// be worse than no guard, and it is exactly what a non-prepended `test` op would do.
#[test]
fn expect_guards_gate_the_whole_write() {
    let store = store_dir("cas");
    put(&store, "t1", r#"{"status":"open","n":1}"#);

    // Matching: the write proceeds.
    let ok = bdp(&store, &["update", "t1", "--set-property", "status=closed",
                           "--expect-property", "status=open"]);
    assert!(ok.status.success(), "a matching expectation permits the write: {}", err_of(&ok));
    assert_eq!(ok_json(&bdp(&store, &["show", "t1"]))["body"]["status"], "closed");

    // Mismatching: refused, AND the sibling modifier did not apply.
    let refused = bdp(&store, &["update", "t1", "--set-property", "n=99",
                                "--expect-property", "status=open"]);
    assert!(!refused.status.success(), "status is `closed` now, so this must refuse");
    let after = ok_json(&bdp(&store, &["show", "t1"]));
    assert_eq!(after["body"]["n"], 1, "the whole write was refused, not just the test: {after:#}");
}

/// §6: `--patch-properties` has every path REBASED under `/body`.
#[test]
fn patch_properties_rebases_its_paths() {
    let store = store_dir("rebase");
    put(&store, "t1", r#"{"status":"open"}"#);

    // `/status`, not `/body/status` — the flag names the sub-tree, so the patch is written against it.
    let o = bdp(&store, &["update", "t1", "--patch-properties",
                          r#"[{"op":"replace","path":"/status","value":"reopened"}]"#]);
    assert!(o.status.success(), "rebased patch failed: {}", err_of(&o));
    let after = ok_json(&bdp(&store, &["show", "t1"]));
    assert_eq!(after["body"]["status"], "reopened", "rebased to /body/status: {after:#}");
}

/// `--authority` takes a REF, and a JSON object is refused rather than stored as the id.
///
/// Found by copying a peer's example into this client: they had written the rep MEMBER
/// (`{"id":"pkg/x"}`), which is the obvious thing to write, and this flag wants the ref inside it.
/// It used to accept that verbatim and return 201, so the resource ended up with
/// `authority = {"id": "{\"id\":\"pkg/x\"}"}` — a wrong TYPE NAMESPACE, silently, which is exactly
/// what a reader resolves a type against.
#[test]
fn authority_takes_a_ref_and_refuses_json() {
    let store = store_dir("authority");

    let ok = bdp(&store, &["create", "--type", "issue/task", "--id", "a1",
                           "--authority", "pkg/x", "--properties", r#"{"n":1}"#]);
    assert!(ok.status.success(), "the ref form works: {}", err_of(&ok));
    let shown = ok_json(&bdp(&store, &["show", "a1"]));
    assert_eq!(shown["authority"]["id"], "pkg/x", "and round-trips: {shown:#}");

    let refused = bdp(&store, &["create", "--type", "issue/task", "--id", "a2",
                                "--authority", r#"{"id":"pkg/x"}"#, "--properties", "{}"]);
    assert!(!refused.status.success(), "the JSON form must refuse: {}", out_of(&refused));
    assert!(
        err_of(&refused).contains("REF, not JSON"),
        "and must say which form it wants: {}",
        err_of(&refused)
    );

    // Nothing was written by the refused call.
    fails_with(&bdp(&store, &["show", "a2"]), 404, "resource-not-found");
}

// ---- §3's last five route-table rows ---------------------------------------------

/// `export | import` round-trips into a DIFFERENT store, and the destination is checked by
/// reading it — not by believing the ack.
///
/// An `ImportAck` saying `imported: 3` is the importer's own claim about its own work. The thing
/// that matters is whether three resources are in the destination afterwards with the right
/// bodies, which only a read can say.
#[test]
fn export_then_import_lands_the_rows_in_a_second_store() {
    let src = store_dir("import-src");
    let dst = store_dir("import-dst");
    for (id, title) in [("r1", "one"), ("r2", "two"), ("r3", "three")] {
        ok_json(&put(&src, id, &format!(r#"{{"title":"{title}"}}"#)));
    }

    let stream = {
        let o = bdp(&src, &["export", "--scope-url", "http://127.0.0.1:8787"]);
        assert!(o.status.success(), "export failed: {}", err_of(&o));
        out_of(&o)
    };
    let path = {
        let mut p = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
        p.push("bdp-import-stream.jsonl");
        std::fs::write(&p, &stream).expect("writing the stream");
        p.display().to_string()
    };

    let ack = ok_json(&bdp(&dst, &["import", "--file", &path]));
    assert_eq!(ack["complete"], true, "the ack must be complete: {ack}");
    assert_eq!(ack["tallies"]["imported"], 3, "{ack}");

    // The part the ack cannot vouch for.
    let page = ok_json(&bdp(&dst, &["list"]));
    let items = page["items"].as_array().expect("items");
    let mut got: Vec<(String, String)> = items
        .iter()
        .map(|i| {
            (
                i["id"]["id"].as_str().unwrap_or_default().to_string(),
                i["body"]["title"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    got.sort();
    assert_eq!(
        got,
        vec![
            ("r1".to_string(), "one".to_string()),
            ("r2".to_string(), "two".to_string()),
            ("r3".to_string(), "three".to_string()),
        ],
        "the destination must hold what the stream carried, bodies included: {page}"
    );

    // Re-offering the same stream is a no-op under `--dedup`, not three more resources.
    let again = ok_json(&bdp(&dst, &["import", "--file", &path, "--dedup"]));
    assert_eq!(again["tallies"]["imported"], 0, "{again}");
    assert_eq!(again["tallies"]["skipped"], 3, "{again}");
    let after = ok_json(&bdp(&dst, &["list"]));
    assert_eq!(after["items"].as_array().map(Vec::len), Some(3), "{after}");
}

/// A stream missing its `ExportEnd` is refused, and nothing is written.
///
/// This is the reader's obligation stated in core.lumen: a reader MUST refuse a stream that does
/// not end with the terminator and MUST NOT treat it as whole. Without the check an operator
/// restores a truncated backup and finds out at the far end.
///
/// WHAT THIS DOES NOT ISOLATE, measured by deleting the client-side guard and re-running: the fs
/// store refuses the same stream on its own with a 400 `malformed-request`, so this test still
/// goes red — but on the WORDING, because the two layers phrase it differently. The behaviour
/// asserted below therefore holds against these stores with no client guard at all. Both layers
/// are kept deliberately: the client's is a fast fail that needs no round trip and is the only one
/// present when the peer is a scope that does not check. Two independent checks of one obligation
/// is the property worth having, not duplication to merge away — but a reader should not take this
/// test as evidence about the client half specifically.
#[test]
fn an_unterminated_import_stream_is_refused_and_writes_nothing() {
    let src = store_dir("trunc-src");
    let dst = store_dir("trunc-dst");
    ok_json(&put(&src, "t1", r#"{"title":"one"}"#));

    let whole = out_of(&bdp(&src, &["export", "--scope-url", "http://127.0.0.1:8787"]));
    // Drop the terminator line, keeping a stream that is otherwise perfectly well-formed.
    let truncated: String = whole
        .lines()
        .filter(|l| !l.contains("export-end"))
        .map(|l| format!("{l}\n"))
        .collect();
    assert!(!truncated.is_empty() && !truncated.contains("export-end"), "{truncated}");

    let path = {
        let mut p = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
        p.push("bdp-truncated.jsonl");
        std::fs::write(&p, &truncated).expect("writing the stream");
        p.display().to_string()
    };

    let o = bdp(&dst, &["import", "--file", &path]);
    assert!(!o.status.success(), "a truncated stream must not import: {}", out_of(&o));
    // Either layer's wording is accepted: the point is that the operator is TOLD the file is the
    // problem, not which of the two noticed.
    let why = err_of(&o);
    assert!(
        why.contains("not whole") || why.contains("does not end with ExportEnd"),
        "the refusal should say WHY, so an operator knows the file is the problem: {why}"
    );

    let page = ok_json(&bdp(&dst, &["list"]));
    assert_eq!(
        page["items"].as_array().map(Vec::len),
        Some(0),
        "a refused import must leave the destination untouched: {page}"
    );
}

/// The rows an fs store does not offer refuse with §10.3's `3`, not a crash and not a silent 0.
///
/// `capability-not-supported` is how an operator discovers the shape of a scope, so the exit
/// status is part of the contract. A command that printed an error and exited 0 would be invisible
/// to a script.
#[test]
fn unoffered_primitives_exit_three_rather_than_pretending() {
    let store = store_dir("unoffered");
    for args in [
        vec!["pull"],
        vec!["call", "op/x", "--arg", "a=1"],
        vec!["cancel", "ar/1"],
    ] {
        let o = bdp(&store, &args);
        assert_eq!(
            o.status.code(),
            Some(EXIT_UNIMPLEMENTED),
            "`{}` should exit {EXIT_UNIMPLEMENTED}: stdout={} stderr={}",
            args.join(" "),
            out_of(&o),
            err_of(&o)
        );
    }
}

/// `--mode` takes only the two the wire names, and says so rather than silently going synchronous.
#[test]
fn call_mode_refuses_a_value_that_is_not_sync_or_async() {
    let store = store_dir("callmode");
    let o = bdp(&store, &["call", "op/x", "--mode", "eventually"]);
    assert!(!o.status.success(), "a bad --mode must fail: {}", out_of(&o));
    assert!(
        err_of(&o).contains("sync") && err_of(&o).contains("async"),
        "the error should name the two legal values: {}",
        err_of(&o)
    );
}

/// Every `alias` subcommand refuses on a scope that advertises no `aliases` capability.
///
/// The gate is the whole value of the subcommand. Without it the nearest thing an operator reaches
/// for is a bare `put sys/aliases/<name>`, and that SUCCEEDS against these stores — measured
/// against `bdp serve` on an fs store: `PUT /sys/aliases/x` answered 200 and stored a resource
/// with `type: "alias"` and a `target`, while `GET /x` answered 404. A binding that looks perfect
/// and resolves nothing is worse than a refusal, so the refusal is what this asserts.
#[test]
fn alias_refuses_on_a_scope_that_does_not_advertise_aliases() {
    let store = store_dir("alias-gate");
    for args in [
        vec!["alias", "set", "n", "t"],
        vec!["alias", "unset", "n"],
        vec!["alias", "show", "n"],
        vec!["alias", "list"],
    ] {
        let o = bdp(&store, &args);
        assert_eq!(
            o.status.code(),
            Some(EXIT_UNIMPLEMENTED),
            "`{}` must refuse {EXIT_UNIMPLEMENTED}: stdout={} stderr={}",
            args.join(" "),
            out_of(&o),
            err_of(&o)
        );
        assert!(
            err_of(&o).contains("aliases"),
            "the refusal should name the missing capability: {}",
            err_of(&o)
        );
    }
}

/// `--principal` is accepted on `call` and nowhere else.
///
/// Not an oversight: core.lumen lists `provenance` among the SERVICE-SET envelope members, ignored
/// on `put` and refused `400 invalid-parameter` on `create` because "a writer MUST NOT forge such
/// a value at birth". Measured against `bdp serve`: a create carrying
/// `provenance.principals` answers 400 `invalid-parameter` while the identical create without it
/// answers 201. So `call` — whose `Request.provenance` is declared "the caller's part of
/// provenance only" — is the one carrier, and a `--principal` on `create` would be a flag the
/// wire refuses.
#[test]
fn principal_is_a_call_flag_because_writes_have_no_carrier_for_it() {
    let store = store_dir("principal");
    let on_call = bdp(&store, &["call", "op/x", "--principal", "https://example.com/u/s"]);
    assert_eq!(
        on_call.status.code(),
        Some(EXIT_UNIMPLEMENTED),
        "`call --principal` must parse and reach the capability check: {}",
        err_of(&on_call)
    );

    for verb in ["create", "put"] {
        let o = bdp(&store, &[verb, "x", "--type", "issue", "--principal", "p"]);
        assert_eq!(
            o.status.code(),
            Some(2),
            "`{verb} --principal` must be a usage error, not silently dropped: {} {}",
            out_of(&o),
            err_of(&o)
        );
    }
}
