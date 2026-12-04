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

    print_report(&report, &advertised, openapi.as_ref());
    if report.failed.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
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
    println!(
        "TOTAL: {} pass · {} pass-with-exemption · {} fail · {} exempt · {} skip",
        r.passed.len(),
        r.passed_with_exemptions.len(),
        r.failed.len(),
        r.exempted.len(),
        r.skipped.len()
    );
}
