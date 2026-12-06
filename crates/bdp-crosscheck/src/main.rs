//! Validate a SERVED BDP scope's read responses against the spec's own generated JSON Schema.
//!
//! Run against a scope this repo serves, or against anyone else's. It fetches the read surface,
//! validates each response against the definition the spec pins for that operation, and reports
//! the result stamped with the coordinate it was measured at.
//!
//! WHY THIS IS A SEPARATE PROGRAM with no dependency on this workspace's wire types: see the
//! comment in `Cargo.toml`. In short, the instrument must be able to disagree with us.
//!
//! WHAT IT CANNOT TELL YOU: that the responses are CORRECT. It checks shape against a schema, so a
//! page carrying the wrong resources, a stale body or a mis-ordered walk all pass. It is a
//! conformance floor for the ENVELOPE, not a replacement for the conformance grid.

use std::collections::BTreeMap;
use std::process::ExitCode;

use serde_json::Value;

/// Which operations pin a success schema, DERIVED from the OpenAPI rather than hand-listed.
///
/// This was a `const` naming the nine unpinned ops, and it went stale within a day: bdp#492's
/// landing added success pins for `put`, `cancel`, `delete`, `push` and `import`, so a hardcoded
/// census silently under-reported what this instrument could reach — while still printing a
/// confident "9 of the 13". A count of a population that moves has to be computed from the
/// artefact, not transcribed from it once.
///
/// Returns (pinned, unpinned) operationIds. An op counts as pinned when any 2xx response carries a
/// `content.*.schema`.
fn pinned_split(openapi: &Value) -> (Vec<String>, Vec<String>) {
    let mut pinned = Vec::new();
    let mut unpinned = Vec::new();
    let paths = openapi.get("paths").and_then(Value::as_object);
    for (_path, ops) in paths.into_iter().flatten() {
        for (_m, o) in ops.as_object().into_iter().flatten() {
            let Some(oid) = o.get("operationId").and_then(Value::as_str) else { continue };
            let has = o
                .get("responses")
                .and_then(Value::as_object)
                .map(|rs| {
                    rs.iter().filter(|(c, _)| c.starts_with('2')).any(|(_, r)| {
                        r.get("content")
                            .and_then(Value::as_object)
                            .map(|c| c.values().any(|cv| cv.get("schema").is_some()))
                            .unwrap_or(false)
                    })
                })
                .unwrap_or(false);
            if has { pinned.push(oid.to_string()) } else { unpinned.push(oid.to_string()) }
        }
    }
    pinned.sort();
    unpinned.sort();
    (pinned, unpinned)
}

/// A known, OPEN divergence that must not redden the run — each with the reason it is exempt and
/// the question it is waiting on.
///
/// EXEMPTIONS ARE LOUD ON PURPOSE. An exemption list that prints quietly becomes the permanent
/// shape of the instrument: the red goes away, nobody re-reads the reason, and the "temporary"
/// tolerance outlives the question. Each one is printed on every run, whether or not it fires, and
/// an exemption that has STOPPED firing is reported too — that is the signal the question got
/// answered and the entry should be deleted.
struct Exemption {
    /// Substring of the validation message this forgives.
    needle: &'static str,
    why: &'static str,
}

/// EMPTY, and that is the point of having had one.
///
/// The single entry here forgave `ResourcePage.cursor`, because under the pinned schema NO final
/// page could conform: `cursor` was required and `Cursor` is `type: "string"` with no null member,
/// so `null` failed the type and omission failed requiredness. The entry said "DELETE THIS ENTRY
/// when it is ruled; do not widen it."
///
/// bdp#492 ruled (spec `main` `a3540816`): `cursor?` is optional, `required = ["items"]`, ABSENT
/// once `head`. So the entry is deleted — but NOT by itself. The ruling went to absence while this
/// repo was emitting present-but-`null`, so the exemption's removal had to be paired with a wire
/// fix in `WirePage` (`skip_serializing_if`). Deleting the exemption alone would have turned a
/// loud, documented divergence into a silent red, or — worse, had I relaxed the check instead —
/// into a green over a real non-conformance.
const EXEMPTIONS: &[Exemption] = &[];

/// ROUTE WITNESS — the gap gastownhall/bdp#637 tracks. The body-shape checks above never assert
/// that an operation is SERVED AT THE PATH THE OPENAPI DECLARES. A client and a server that share
/// wire code agree on a bare `/{channel}` while the spec moved the channel primitives onto the
/// action fence — `pull` to `GET /{channel}/-/pull`, `push` to `POST /{channel}/-/push`
/// (gastownhall/bdp#649) — and no body check can see the difference. This witnesses the DECLARED
/// path against the live server for those two fenced primitives.
///
/// It reads the path FROM THE PINNED OPENAPI, so it tells the truth about the pin and nothing more:
/// at a pin that still declares the bare path it finds the bare path SERVED (no divergence); at a
/// pin advanced past #649 it finds the server answering 404 at the fenced path — a real divergence
/// — until the bdp-rs `/-/` fence implementation lands. Green today, honest-red exactly when the
/// pin advances, green again once the server serves the fence.
struct RouteGap {
    op: &'static str,
    why: &'static str,
}

/// KNOWN, OPEN route divergences — same discipline as [`EXEMPTIONS`]: printed loudly every run,
/// reported even when they do NOT fire, and a gap that has stopped firing is the signal to DELETE
/// it and promote the witness to `--strict-routes`.
///
/// EMPTY, and that is the point of having had one. The two entries here forgave `pull` and `push`
/// while the bdp-rs `/-/` fence implementation was still missing: the subject served the pre-fence
/// bare `/{channel}` and would have 404'd the fenced path the moment the spec-pin advanced past
/// #649. The fence impl has now LANDED (bdp-rs: `route::parse` routes `GET /{channel}/-/pull` and
/// `POST /{channel}/-/push`, verified by `tests/action_fence.rs`), so the subject serves BOTH the
/// bare path the pinned OpenAPI still declares AND the fenced path `main` declares — the witness
/// reports SERVED either way. With the gaps gone, CI passes `--strict-routes`, so any FUTURE route
/// divergence (a primitive the OpenAPI declares but the subject 404s) is fatal, not forgiven.
///
/// NOTE ON THE PIN: at the current pin (`scripts/spec-pin`, pre-#649) the witness probes the BARE
/// path, so strict asserts the bare path is served; once the pin advances to a rev declaring the
/// fence, the same strict run asserts the FENCED path. Both are green against this subject because
/// the fence impl serves both. Do NOT re-add an entry to silence a real future divergence — fix the
/// route, exactly as the EXEMPTIONS tombstone above warns.
const ROUTE_GAPS: &[RouteGap] = &[];

/// The well-known changefeed channel. It is guaranteed to exist, so a 404 at its declared pull/push
/// path is a ROUTE divergence, not an absent channel.
const WITNESS_CHANNEL: &str = "sys/changes";

/// The operations the route witness probes. This is the SUBJECT SET of the witness, and it is the
/// load-bearing list now that [`ROUTE_GAPS`] is empty: emptying the gaps does NOT make strict
/// vacuous precisely because coverage is driven from HERE, not from the (now empty) gap list. A
/// regression that dropped an op from this list would silently stop witnessing it under strict and
/// nothing else would notice — so [`the_witness_still_covers_pull_and_push`] pins it.
const WITNESSED_ROUTES: &[&str] = &["pull", "push"];

#[derive(Debug, PartialEq, Eq)]
enum RouteObserved {
    /// The declared path answered with a non-404 status — the route exists. The operation may still
    /// reject the request for its own reasons (`405`, `400`, …); that is not a route gap.
    Served(u16),
    /// The declared path answered `404` — the subject does not serve the operation there.
    Diverged(u16),
    Unreachable(String),
    NoPathInOpenApi,
    NotAdvertised,
}

struct RouteFinding {
    op: &'static str,
    declared: String,
    observed: RouteObserved,
}

/// The `(method, path-template)` the OpenAPI declares for `operation_id`, if any.
fn op_path(openapi: &Value, operation_id: &str) -> Option<(String, String)> {
    let paths = openapi.get("paths")?.as_object()?;
    for (path, ops) in paths {
        for (method, o) in ops.as_object().into_iter().flatten() {
            if o.get("operationId").and_then(Value::as_str) == Some(operation_id) {
                return Some((method.to_uppercase(), path.clone()));
            }
        }
    }
    None
}

/// Instantiate a channel path template: `/{channel}/-/pull` → `/sys/changes/-/pull`.
fn instantiate_channel(template: &str, channel: &str) -> String {
    template.replace("{channel}", channel)
}

/// A `404` at the declared path is the route diverging; any other status means the route is SERVED.
fn classify_status(status: u16) -> RouteObserved {
    if status == 404 {
        RouteObserved::Diverged(status)
    } else {
        RouteObserved::Served(status)
    }
}

struct Check {
    op: &'static str,
    target: String,
    definition: &'static str,
}

#[derive(Default)]
struct Report {
    passed: Vec<String>,
    /// Clean except for an error an [`Exemption`] forgave — reported apart from `passed` so the
    /// pass count never absorbs a known divergence.
    passed_with_exemptions: Vec<String>,
    failed: Vec<(String, Vec<String>)>,
    exempted: Vec<(String, String)>,
    skipped: Vec<(String, String)>,
    fired: BTreeMap<&'static str, usize>,
    /// Route-witness results (gastownhall/bdp#637), reported apart from body validation and, unless
    /// `--strict-routes`, non-fatal.
    route_findings: Vec<RouteFinding>,
}

fn arg(name: &str) -> Option<String> {
    let args: Vec<String> = std::env::args().collect();
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

#[tokio::main]
async fn main() -> ExitCode {
    let base = match arg("--base") {
        Some(b) => b.trim_end_matches('/').to_string(),
        None => {
            eprintln!(
                "usage: bdp-crosscheck --base <url> --schema <core.schema.json> \\\n         \
                 [--label <name>] [--spec-rev <sha>] [--my-rev <sha>]"
            );
            return ExitCode::from(2);
        }
    };
    let schema_path = arg("--schema").unwrap_or_default();
    let label = arg("--label").unwrap_or_else(|| base.clone());
    let spec_rev = arg("--spec-rev").unwrap_or_else(|| "UNSTAMPED".into());
    let my_rev = arg("--my-rev").unwrap_or_else(|| "UNSTAMPED".into());
    // Route divergence is an OPEN, tracked gap (gastownhall/bdp#637), non-fatal by default so it
    // does not blanket-block unrelated work; `--strict-routes` promotes it to fatal once the bdp-rs
    // `/-/` fence impl lands and the ROUTE_GAPS entries are deleted.
    let strict_routes = std::env::args().any(|a| a == "--strict-routes");

    let schema_text = match std::fs::read_to_string(&schema_path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("cannot read schema {schema_path}: {e}");
            return ExitCode::from(2);
        }
    };
    let schema: Value = match serde_json::from_str(&schema_text) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("schema {schema_path} does not parse: {e}");
            return ExitCode::from(2);
        }
    };

    let http = match reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("cannot build an HTTP client: {e}");
            return ExitCode::from(2);
        }
    };

    let openapi: Option<Value> = arg("--openapi")
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str(&t).ok());

    println!("=== bdp-crosscheck ===");
    println!("subject   : {label}");
    println!("base      : {base}");
    println!("my rev    : {my_rev}");
    println!("spec rev  : {spec_rev}");
    println!("schema    : {schema_path}");
    println!();

    let mut report = Report::default();

    // 1. Discovery first — it is the mandatory floor, and it tells us what else to probe. Read as
    //    raw JSON: the advertised set is `body.core`'s KEYS, per core.lumen#Capabilities ("a
    //    primitive is supported iff its capability is present").
    let caps_url = format!("{base}/sys/capabilities");
    let caps = match fetch(&http, &caps_url).await {
        Ok((200, v)) => {
            validate(&schema, "Resource", &v, "get /sys/capabilities", &mut report);
            v
        }
        Ok((status, _)) => {
            println!("FATAL: /sys/capabilities answered {status}; it is the mandatory floor");
            return ExitCode::from(1);
        }
        Err(e) => {
            println!("FATAL: /sys/capabilities unreachable: {e}");
            return ExitCode::from(1);
        }
    };

    let advertised: Vec<String> = caps
        .pointer("/body/core")
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    if advertised.is_empty() {
        println!(
            "FATAL: no `body.core` in the capabilities document, so nothing can be probed from \
             the advertisement. On the wire this resource is a `get`, so `core` lives under \
             `body` — a document with `core` at the ROOT is the pre-2026-12-01 bare shape."
        );
        return ExitCode::from(1);
    }
    println!("advertised: {}", advertised.join(" "));
    println!();

    // 2. `list`, both a windowed page and the final one — the two differ in exactly the member
    //    this instrument is most likely to find a problem in.
    let mut first_id: Option<String> = None;
    if advertised.iter().any(|a| a == "list") {
        for (op, target) in [
            ("list (windowed)", format!("{base}/-/list?limit=1")),
            ("list (final page)", format!("{base}/-/list")),
        ] {
            match fetch(&http, &target).await {
                Ok((200, v)) => {
                    if first_id.is_none() {
                        first_id = v
                            .pointer("/items/0/id/id")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                    }
                    validate(&schema, "ResourcePage", &v, op, &mut report);
                }
                Ok((s, _)) => report.skipped.push((op.into(), format!("answered {s}"))),
                Err(e) => report.failed.push((op.into(), vec![format!("unreachable: {e}")])),
            }
        }
    } else {
        report.skipped.push(("list".into(), "not advertised".into()));
    }

    // 3. `get` and `revisions` need a real id, and the only honest source of one is `list`.
    match &first_id {
        Some(id) => {
            let mut checks = vec![Check {
                op: "get",
                target: format!("{base}/{id}"),
                definition: "Resource",
            }];
            if advertised.iter().any(|a| a == "revisions") {
                checks.push(Check {
                    op: "revisions",
                    target: format!("{base}/{id}/-/revisions"),
                    definition: "ResourcePage",
                });
            } else {
                report.skipped.push(("revisions".into(), "not advertised".into()));
            }
            for c in checks {
                match fetch(&http, &c.target).await {
                    Ok((200, v)) => validate(&schema, c.definition, &v, c.op, &mut report),
                    Ok((s, _)) => report.skipped.push((c.op.into(), format!("answered {s}"))),
                    Err(e) => {
                        report.failed.push((c.op.into(), vec![format!("unreachable: {e}")]))
                    }
                }
            }
        }
        None => {
            // NOT a pass. An empty scope cannot exercise `get`, and a run that silently reports
            // "all green" over zero resources is the kind of green this whole exercise exists to
            // stop. Seed the scope before trusting a green run.
            report.skipped.push((
                "get / revisions".into(),
                "no resource found by `list`, so there was no id to read — SEED THE SCOPE: a green \
                 run over an empty scope has checked almost nothing"
                    .into(),
            ));
        }
    }

    // 4. ROUTE WITNESS (gastownhall/bdp#637) — witness that pull/push are SERVED at the path the
    //    PINNED OpenAPI declares. Needs `--openapi`; gated on advertisement so a subject that does
    //    not offer a primitive is skipped, not scored as a divergence.
    if let Some(oa) = openapi.as_ref() {
        for &op in WITNESSED_ROUTES {
            let path_in_oa = op_path(oa, op);
            let declared = path_in_oa
                .as_ref()
                .map(|(_, t)| instantiate_channel(t, WITNESS_CHANNEL))
                .unwrap_or_else(|| "(no path in openapi)".into());
            let observed = if !advertised.iter().any(|a| a == op) {
                RouteObserved::NotAdvertised
            } else {
                match &path_in_oa {
                    None => RouteObserved::NoPathInOpenApi,
                    Some((method, _)) => {
                        match probe_status(&http, method, &format!("{base}{declared}")).await {
                            Ok(status) => classify_status(status),
                            Err(e) => RouteObserved::Unreachable(e),
                        }
                    }
                }
            };
            report.route_findings.push(RouteFinding { op, declared, observed });
        }
    }

    print_report(&report, &advertised, openapi.as_ref());

    let route_diverged = report
        .route_findings
        .iter()
        .any(|f| matches!(f.observed, RouteObserved::Diverged(_)));
    if run_is_fatal(!report.failed.is_empty(), strict_routes, route_diverged) {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

/// The exit decision, as a pure function so the strict-promotion wiring (gastownhall/bdp#637) is
/// pinned against a silent refactor-break rather than resting on a one-time manual run.
///
/// A body regression ALWAYS reds — that is the floor this instrument has always been. A route
/// divergence reds ONLY under `--strict-routes`; without the flag it is reported loudly and left
/// non-fatal, so an open route gap and a body regression never share an exit code. Verified
/// end-to-end once (divergent OpenAPI vs a live subject: strict→exit 1, non-strict→exit 0); this
/// function is what keeps that true under later edits.
fn run_is_fatal(body_failed: bool, strict_routes: bool, route_diverged: bool) -> bool {
    body_failed || (strict_routes && route_diverged)
}

/// `/items/37/storageClass` → `/items/*/storageClass`, so one defect across many items collapses.
fn normalize_indices(msg: &str) -> String {
    let mut out = String::with_capacity(msg.len());
    let bytes: Vec<char> = msg.chars().collect();
    let mut i = 0;
    while i < bytes.len() {
        // A `/` followed by digits followed by `/` or end — a JSON Pointer array index.
        if bytes[i] == '/' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit() {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j == bytes.len() || bytes[j] == '/' {
                out.push_str("/*");
                i = j;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

fn with_count(msg: &str, n: usize) -> String {
    if n == 1 {
        msg.to_string()
    } else {
        format!("{msg}  (×{n})")
    }
}

async fn fetch(http: &reqwest::Client, url: &str) -> Result<(u16, Value), String> {
    let resp = http.get(url).send().await.map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
    if status != 200 {
        return Ok((status, Value::Null));
    }
    let v: Value = serde_json::from_slice(&bytes)
        .map_err(|e| format!("200 but the body is not JSON: {e}"))?;
    Ok((status, v))
}

/// Status-only probe for the route witness — it needs the status code, not the body. For `push` the
/// body is deliberately EMPTY: an empty jsonl batch is a no-op append, so this witnesses the ROUTE
/// without mutating the subject's scope.
async fn probe_status(http: &reqwest::Client, method: &str, url: &str) -> Result<u16, String> {
    let req = match method {
        "GET" => http.get(url),
        "POST" => http.post(url).body(""),
        other => return Err(format!("route witness does not probe method {other}")),
    };
    let resp = req.send().await.map_err(|e| e.to_string())?;
    Ok(resp.status().as_u16())
}

/// Validate one instance against one `$defs` entry of the schema document.
fn validate(schema: &Value, definition: &str, instance: &Value, op: &str, report: &mut Report) {
    // A wrapper document, so `$defs` resolution is the schema's own: `{"$ref": "#/$defs/X"}` plus
    // the whole original. Pointing the validator at the bare sub-schema would strip the sibling
    // definitions every `$ref` inside it needs.
    let mut wrapper = schema.clone();
    let has_def = schema.pointer(&format!("/$defs/{definition}")).is_some();
    if !has_def {
        report
            .failed
            .push((op.to_string(), vec![format!("the schema defines no `{definition}`")]));
        return;
    }
    if let Some(obj) = wrapper.as_object_mut() {
        obj.insert("$ref".into(), Value::String(format!("#/$defs/{definition}")));
        // Remove any competing top-level assertions from the document root.
        for k in ["type", "properties", "required", "additionalProperties", "items"] {
            obj.remove(k);
        }
    }
    // FORMAT ASSERTION ON. In JSON Schema 2020-12 `format` is annotation-only unless a validator
    // opts in, and `jsonschema` follows the spec — so with it off, `AbsoluteUri`
    // (`{type: string, format: "uri"}`) accepts ANY string. That is not academic: it is why this
    // instrument passed a `list` whose items carried `"scope": "bdp"`, an internal store name,
    // where `core.lumen#Scope` admits only absent/null, a BdpScope URL, or the literal `"uri"`.
    // The schema expressed the rule correctly (`oneOf[null, AbsoluteUri, "uri"]`); the default
    // validator configuration simply declined to check the half that carried it. Found by reading
    // the spec, not by this tool — which is the gap this line closes.
    let validator = match jsonschema::options().should_validate_formats(true).build(&wrapper) {
        Ok(v) => v,
        Err(e) => {
            report.failed.push((op.to_string(), vec![format!("schema will not compile: {e}")]));
            return;
        }
    };
    // COLLAPSED BY SHAPE. One wrong member on every item of a 100-item page is ONE defect, and
    // printing it a hundred times buries every other finding in the run — the report stops being
    // readable exactly when it has the most to say. Array indices are normalised out and the
    // occurrences counted, so the count is still reported rather than silently dropped.
    let mut hard: BTreeMap<String, usize> = BTreeMap::new();
    let mut exempt_here: BTreeMap<String, usize> = BTreeMap::new();
    for err in validator.iter_errors(instance) {
        let raw = format!("{} at {}", err, err.instance_path());
        let shape = normalize_indices(&raw);
        match EXEMPTIONS.iter().find(|x| shape.contains(x.needle)) {
            Some(x) => {
                *report.fired.entry(x.needle).or_insert(0) += 1;
                *exempt_here.entry(shape).or_insert(0) += 1;
            }
            None => *hard.entry(shape).or_insert(0) += 1,
        }
    }
    for (msg, n) in exempt_here {
        report.exempted.push((format!("{op} → {definition}"), with_count(&msg, n)));
    }
    let hard: Vec<String> = hard.into_iter().map(|(m, n)| with_count(&m, n)).collect();
    // An exempted check is NOT a plain pass, and counting it as one overstates the pass column by
    // exactly the thing we are choosing to ignore. It gets its own label so the totals stay honest.
    let exempted_here = report.exempted.iter().any(|(k, _)| k == &format!("{op} → {definition}"));
    if !hard.is_empty() {
        report.failed.push((format!("{op} → {definition}"), hard));
    } else if exempted_here {
        report.passed_with_exemptions.push(format!("{op} → {definition}"));
    } else {
        report.passed.push(format!("{op} → {definition}"));
    }
}

fn print_report(r: &Report, advertised: &[String], openapi: Option<&Value>) {
    for p in &r.passed {
        println!("  PASS   {p}");
    }
    for p in &r.passed_with_exemptions {
        println!("  PASS*  {p}  (clean apart from an exempted divergence, below)");
    }
    for (op, why) in &r.skipped {
        println!("  SKIP   {op} — {why}");
    }
    for (op, msg) in &r.exempted {
        println!("  EXEMPT {op} — {msg}");
    }
    for (op, msgs) in &r.failed {
        for m in msgs {
            println!("  FAIL   {op} — {m}");
        }
    }
    println!();
    println!("--- exemptions, printed every run so they cannot go quiet ---");
    for x in EXEMPTIONS {
        let n = r.fired.get(x.needle).copied().unwrap_or(0);
        if n == 0 {
            // Not fired is a WEAK signal on its own: this subject may simply never reach the case
            // (a scope whose page is full never produces a final page). It is worth reporting
            // anyway, because across a whole run a consistently-silent exemption means either the
            // question got answered or the probe that reached it stopped running — and the second
            // reads as progress, which is the dangerous one.
            println!(
                "  [{}] did not fire for THIS subject — weak signal alone (the case may be \
                 unreachable here); if it stays silent across every subject, either the question \
                 was settled (delete this entry) or the probe stopped running",
                x.needle
            );
        } else {
            println!("  [{}] fired {n}×", x.needle);
        }
        println!("      {}", x.why);
    }
    println!();
    println!("--- blind spots, by construction ---");
    match openapi {
        Some(oa) => {
            let (pinned, unpinned) = pinned_split(oa);
            println!(
                "  {} of {} operations pin a success schema: {}",
                pinned.len(),
                pinned.len() + unpinned.len(),
                pinned.join(" ")
            );
            println!(
                "  {} pin NONE, so this instrument cannot check their success shapes at all: {}",
                unpinned.len(),
                unpinned.join(" ")
            );
            let unprobed: Vec<&String> =
                advertised.iter().filter(|a| unpinned.contains(a)).collect();
            if !unprobed.is_empty() {
                println!(
                    "  this subject advertises {} of those, and they went unchecked here",
                    unprobed.len()
                );
            }
            // THE INSTRUMENT'S OWN GAP, separate from the spec's. An operation can be pinned and
            // still unchecked, because this probe only drives the READ surface — a write needs a
            // body, a cleanup, and a decision about mutating someone else's scope. When the
            // pinned set jumped from 4 to 10 (bdp#492 et al.), "10 of 13 pin a schema" started
            // reading like "10 checked", which it is not. So the two numbers are reported apart.
            let probed = ["get", "list", "revisions"];
            let pinned_unprobed: Vec<&String> = pinned
                .iter()
                .filter(|o| !probed.contains(&o.as_str()))
                .filter(|o| advertised.contains(o))
                .collect();
            if !pinned_unprobed.is_empty() {
                println!(
                    "  AND {} operation(s) this subject advertises DO pin a schema but are not \
                     probed here — a gap in this instrument, not in the spec: {}",
                    pinned_unprobed.len(),
                    pinned_unprobed
                        .iter()
                        .map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join(" ")
                );
            }
        }
        None => println!(
            "  NOT COMPUTED — pass `--openapi <core.openapi.json>` and this run will report which \
             operations pin a success schema instead of leaving its own reach unstated"
        ),
    }
    println!();
    println!("--- route witness (gastownhall/bdp#637) ---");
    if r.route_findings.is_empty() {
        println!("  not run — pass `--openapi` and the subject must advertise pull/push");
    }
    for f in &r.route_findings {
        match &f.observed {
            RouteObserved::Served(s) => println!(
                "  SERVED      {} at {} (status {s}) — the declared path is served; no divergence",
                f.op, f.declared
            ),
            RouteObserved::Diverged(s) => {
                // Stable, greppable marker: CI turns this into a non-blocking ::warning:: tied to
                // the tracking issue. Keep the `op=` / `declared=` / `ref=` shape stable.
                println!(
                    "  ROUTE-DIVERGENCE op={} declared={} observed={s} ref=gastownhall/bdp#637",
                    f.op, f.declared
                );
                println!(
                    "              the subject answers {s} at the declared path for `{}` — it does \
                     NOT serve the fenced route (the pre-fence bare path is still what it serves)",
                    f.op
                );
            }
            RouteObserved::Unreachable(e) => {
                println!("  UNREACHABLE {} at {} — {e}", f.op, f.declared)
            }
            RouteObserved::NoPathInOpenApi => {
                println!("  NO-PATH     {} — the pinned OpenAPI declares no path for it", f.op)
            }
            RouteObserved::NotAdvertised => {
                println!("  SKIP        {} — not advertised by this subject", f.op)
            }
        }
    }
    // The gaps, printed every run so they cannot go quiet — mirrors the EXEMPTIONS discipline.
    for g in ROUTE_GAPS {
        let fired =
            r.route_findings.iter().any(|f| f.op == g.op && matches!(f.observed, RouteObserved::Diverged(_)));
        let served =
            r.route_findings.iter().any(|f| f.op == g.op && matches!(f.observed, RouteObserved::Served(_)));
        if fired {
            println!("  [route:{}] fired — an OPEN divergence (see above)", g.op);
        } else if served {
            println!(
                "  [route:{}] did NOT fire — the declared path is SERVED. If the pin now declares \
                 the `/-/` fence and this still says SERVED, the fence impl has LANDED: delete this \
                 entry and promote the witness with `--strict-routes`",
                g.op
            );
        } else {
            println!(
                "  [route:{}] did not run for this subject (not advertised / no path / unreachable)",
                g.op
            );
        }
        println!("      {}", g.why);
    }

    println!();
    println!(
        "TOTAL: {} pass · {} pass-with-exemption · {} fail · {} exempt · {} skip",
        r.passed.len(),
        r.passed_with_exemptions.len(),
        r.failed.len(),
        r.exempted.len(),
        r.skipped.len()
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn oa(path: &str, op: &str, method: &str) -> Value {
        json!({ "paths": { path: { method: { "operationId": op } } } })
    }

    #[test]
    fn op_path_reads_the_declared_path_and_method_from_the_openapi() {
        let fenced = oa("/{channel}/-/pull", "pull", "get");
        assert_eq!(op_path(&fenced, "pull"), Some(("GET".into(), "/{channel}/-/pull".into())));
        let bare = oa("/{channel}", "pull", "get");
        assert_eq!(op_path(&bare, "pull"), Some(("GET".into(), "/{channel}".into())));
        // An op the OpenAPI does not declare has no path.
        assert_eq!(op_path(&bare, "push"), None);
    }

    #[test]
    fn instantiate_channel_fills_the_template_at_either_fence_position() {
        assert_eq!(instantiate_channel("/{channel}/-/pull", "sys/changes"), "/sys/changes/-/pull");
        assert_eq!(instantiate_channel("/{channel}/-/push", "sys/changes"), "/sys/changes/-/push");
        assert_eq!(instantiate_channel("/{channel}", "sys/changes"), "/sys/changes");
    }

    #[test]
    fn a_404_at_the_declared_path_is_a_divergence_and_every_other_status_is_served() {
        // The crux: a subject that 404s the declared (fenced) path has DIVERGED; a 405/400/200
        // means the route EXISTS — the operation may reject the request for its own reasons, which
        // is not a route gap. This is what makes the witness green at the bare-path pin (200) and
        // honest-red once the pin declares the fence the subject does not serve (404).
        assert_eq!(classify_status(404), RouteObserved::Diverged(404));
        assert_eq!(classify_status(200), RouteObserved::Served(200));
        assert_eq!(classify_status(405), RouteObserved::Served(405));
        assert_eq!(classify_status(400), RouteObserved::Served(400));
    }

    #[test]
    fn every_route_gap_names_its_tracking_issue_so_it_cannot_go_quiet() {
        // ROUTE_GAPS is empty post-promotion (the fence landed), so this guards the live invariant:
        // IF a gap is ever re-added, it must still carry its #637 anchor and never go quiet.
        for g in ROUTE_GAPS {
            assert!(
                g.why.contains("gastownhall/bdp#637"),
                "route gap `{}` lost its #637 anchor",
                g.op
            );
        }
    }

    #[test]
    fn strict_routes_is_what_makes_a_route_divergence_fatal() {
        // THE PROMOTION'S LOAD-BEARING WIRING (gastownhall/bdp#637), pinned so a refactor cannot
        // quietly turn the red back off. The one-time live run proved the end-to-end path; this is
        // the standing guard on the decision itself.

        // A body regression ALWAYS reds — the flag does not touch it.
        assert!(run_is_fatal(true, false, false), "a body regression reds with or without strict");
        assert!(run_is_fatal(true, true, true));

        // The crux: a route divergence reds ONLY under --strict-routes.
        assert!(run_is_fatal(false, true, true), "strict + divergence MUST red (the promotion)");
        assert!(
            !run_is_fatal(false, false, true),
            "a divergence WITHOUT strict is a loud-but-non-fatal gap, not a red"
        );

        // No divergence: strict is a no-op, and a clean run passes.
        assert!(!run_is_fatal(false, true, false), "strict with nothing diverged must not red");
        assert!(!run_is_fatal(false, false, false), "a clean run passes");
    }

    #[test]
    fn the_witness_still_covers_pull_and_push() {
        // THE REAL POST-PROMOTION INVARIANT. With ROUTE_GAPS empty, strict is non-vacuous only
        // because the probe drives its subject set from `WITNESSED_ROUTES`. If a refactor dropped an
        // op from that list, strict would silently stop witnessing it and nothing else would catch
        // it — so pin the subject set here. pull/push are the two channel primitives #649 put on the
        // fence; that is exactly what #637 promoted to strict.
        assert!(
            WITNESSED_ROUTES.contains(&"pull"),
            "the route witness must still probe `pull` under strict (gastownhall/bdp#637)"
        );
        assert!(
            WITNESSED_ROUTES.contains(&"push"),
            "the route witness must still probe `push` under strict (gastownhall/bdp#637)"
        );
    }
}
