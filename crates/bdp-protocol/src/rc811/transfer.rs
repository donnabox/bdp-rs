//! One-shot current backup preflight (Protocol §6). Only pass a complete
//! HTTP body. No store access, policy evaluation or output before success.
use super::create::compile;
use crate::{http::HttpResponse, server::operation::unique_names, wire::WireProblem};
use serde_json::Value;
use std::{collections::HashMap, sync::OnceLock};

fn refusal(status: u16, code: &str, title: &str, detail: Option<String>) -> HttpResponse {
    let mut r = HttpResponse::new(status)
        .header("Content-Type", "application/problem+json")
        .header("Cache-Control", "no-store");
    r.body = serde_json::to_vec(&WireProblem::of(status, code, title, detail)).unwrap();
    r
}

fn malformed() -> HttpResponse {
    refusal(400, "malformed-request", "Invalid backup framing", None)
}

/// Return the original resource lines, excluding LF and both frames.
/// This does not authorize or validate the proposed resource states.
/// Source revisions do not distinguish duplicate IDs in a current file.
pub fn current_lines(body: &[u8]) -> Result<Vec<&[u8]>, HttpResponse> {
    Ok(frame(body, false)?.records)
}

struct Frame<'a> {
    begin: Value,
    records: Vec<&'a [u8]>,
}

fn frame(body: &[u8], allow_data: bool) -> Result<Frame<'_>, HttpResponse> {
    static DATA: OnceLock<jsonschema::Validator> = OnceLock::new();
    static BEGIN: OnceLock<jsonschema::Validator> = OnceLock::new();
    static END: OnceLock<jsonschema::Validator> = OnceLock::new();
    let mut lines = body
        .strip_suffix(b"\n")
        .ok_or_else(malformed)?
        .split(|b| *b == b'\n');
    let parse = |line: &[u8]| -> Result<Value, HttpResponse> {
        if !unique_names(line) {
            return Err(malformed());
        }
        serde_json::from_slice(line).map_err(|_| malformed())
    };
    let begin = parse(lines.next().ok_or_else(malformed)?)?;
    let data = begin["kind"] == "data-export-begin";
    if data && !allow_data {
        return Err(refusal(
            501,
            "capability-not-supported",
            "Data-only restore unavailable",
            None,
        ));
    }
    let end = parse(lines.next_back().ok_or_else(malformed)?)?;
    let schema = if data {
        DATA.get_or_init(|| compile("DataExportBegin"))
    } else {
        BEGIN.get_or_init(|| compile("ExportBegin"))
    };
    if !schema.is_valid(&begin)
        || !END.get_or_init(|| compile("ExportEnd")).is_valid(&end)
        || begin.get("changeEpoch").is_some() != begin.get("changeOrdinal").is_some()
    {
        return Err(malformed());
    }
    if begin["history"] == true {
        return Err(refusal(
            501,
            "capability-not-supported",
            "History restore unavailable",
            None,
        ));
    }
    let mut authorities = Vec::new();
    let mut positions = HashMap::new();
    let mut records = Vec::new();
    for line in lines {
        let value = parse(line)?;
        if !value.is_object() || value.get("kind").is_some() {
            return Err(malformed());
        }
        let id = value["id"]["id"].as_str().ok_or_else(malformed)?;
        if data {
            if let Some(authority) = value.get("authority") {
                authorities.push(authority.as_str().ok_or_else(malformed)?.to_owned());
            }
        }
        let n = records.len() + 1;
        if let Some(first) = positions.insert(id.to_owned(), n) {
            return Err(refusal(
                400,
                "invalid-parameter",
                "Repeated resource ID",
                Some(format!(
                    "Duplicate logical ID at resource positions {first} and {n}"
                )),
            ));
        }
        records.push(line);
    }
    if end["count"].as_u64() != Some(records.len() as u64) {
        return Err(malformed());
    }
    if data {
        let mut requirements = HashMap::new();
        for item in begin["requirements"].as_array().ok_or_else(malformed)? {
            let key = item["authority"].as_str().ok_or_else(malformed)?;
            if requirements.insert(key, &item["imports"]).is_some() {
                return Err(malformed());
            }
        }
        // Verify the manifest graph, not trust in the declared installations.
        // Only the two services can verify actual lineage and document digests.
        let mut seen = std::collections::HashSet::new();
        while let Some(authority) = authorities.pop() {
            if seen.insert(authority.clone()) {
                let imports = requirements.get(authority.as_str()).ok_or_else(malformed)?;
                for dependency in imports.as_object().ok_or_else(malformed)?.values() {
                    authorities.push(dependency.as_str().ok_or_else(malformed)?.to_owned());
                }
            }
        }
        if seen.len() != requirements.len() {
            return Err(malformed());
        }
    }
    Ok(Frame { begin, records })
}

pub(super) fn data_fits(offer: &Value, packages: usize, records: usize, bytes: usize) -> bool {
    if offer["dataOnly"] != true {
        return false;
    }
    let Some(limits) = offer.get("dataOnlyLimits") else { return true };
    static LIMITS: OnceLock<jsonschema::Validator> = OnceLock::new();
    LIMITS.get_or_init(|| compile("DataOnlyLimits")).is_valid(limits)
        && [("maxPackages", packages), ("maxRecords", records), ("maxBytes", bytes)]
            .into_iter().all(|(key, size)| limits.get(key).is_none_or(|v| v.as_u64().is_some_and(|max| max >= size as u64)))
}

// A complete single-response file cannot also have a successor. Keep
// unrelated links independent. Never follow a server-supplied URL here.
pub(super) fn final_links(field: &str) -> bool {
    matches!(next_link(field), Ok(None))
}

// A Link field may contain multiple links, with separators inside URI
// references or quoted parameters. Return the untouched successor target.
// Callers enforce uniqueness across fields and validate the destination.
pub(super) fn next_link(field: &str) -> Result<Option<&str>, &'static str> {
    let mut successor = None;
    let mut rest = field.trim();
    loop {
        let Some((reference, params)) = rest.strip_prefix('<').and_then(|s| s.split_once('>'))
        else {
            return Err("invalid Link");
        };
        let mut relation = None;
        let mut anchored = false;
        rest = params.trim_start();
        while let Some(param) = rest.strip_prefix(';') {
            // Delimiters inside a quoted title do not start another parameter
            // or another link. Consume quoted pairs before looking for a close.
            let mut quoted = false;
            let mut chars = param.char_indices();
            let mut end = param.len();
            while let Some((i, c)) = chars.next() {
                match c {
                    '\\' if quoted => {
                        chars.next();
                    }
                    '"' => quoted = !quoted,
                    ',' | ';' if !quoted => {
                        end = i;
                        break;
                    }
                    _ => {}
                }
            }
            if quoted {
                return Err("invalid Link");
            }
            let (attr, tail) = param.split_at(end);
            rest = tail.trim_start();
            let (key, value) = attr.split_once('=').unwrap_or((attr, ""));
            anchored |= key.trim().eq_ignore_ascii_case("anchor");
            if key.trim().eq_ignore_ascii_case("rel") {
                let value = value.trim();
                let value = if let Some(quoted) = value.strip_prefix('"') {
                    let mut chars = quoted
                        .strip_suffix('"')
                        .ok_or("invalid quoted relation")?
                        .chars();
                    let mut decoded = String::new();
                    while let Some(c) = chars.next() {
                        match c {
                            '\\' => decoded.push(chars.next().ok_or("unfinished quoted pair")?),
                            '"' => return Err("invalid quoted relation"),
                            c => decoded.push(c),
                        }
                    }
                    decoded
                } else {
                    if value.contains('\\') {
                        return Err("invalid unquoted relation");
                    }
                    value.to_owned()
                };
                if relation.is_some() || value.trim().is_empty() || value.contains('"') {
                    return Err("ambiguous Link relation");
                }
                relation = Some(
                    value
                        .split_ascii_whitespace()
                        .any(|s| s.eq_ignore_ascii_case("next")),
                );
            }
        }
        if relation.ok_or("missing Link relation")?
            && (anchored || successor.replace(reference).is_some())
        {
            return Err("ambiguous next link");
        }
        if rest.is_empty() {
            return Ok(successor);
        }
        let Some(next) = rest.strip_prefix(',') else {
            return Err("invalid Link");
        };
        rest = next.trim_start();
    }
}

pub(super) async fn export(
    http: &reqwest::Client,
    base: &url::Url,
    explicit: bool,
    data_only: Option<bool>,
    caps: &Value,
    fields: reqwest::header::HeaderMap,
) -> Result<super::Answer, String> {
    let mut url = base.join("-/export").unwrap();
    if explicit {
        url.query_pairs_mut().append_pair("history", "false");
    }
    let offer = &caps["intrinsics"]["export"];
    if let Some(data) = data_only {
        if data && !data_fits(offer, 0, 0, 0) {
            return Err("data-only export unavailable".into());
        }
        url.query_pairs_mut().append_pair("dataOnly", if data { "true" } else { "false" });
    }
    let res = http
        .get(url)
        .headers(fields)
        .header("BDP-Version", super::VERSION)
        .header("Accept", "application/jsonl")
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if res.status() != 200 {
        return super::checked(res, false).await;
    }
    super::finite_headers(&res)?;
    super::metadata::reply(caps, res.headers())?;
    for link in res.headers().get_all("link") {
        if !link.to_str().is_ok_and(final_links) {
            return Err("unexpected export continuation".into());
        }
    }
    let bytes = res.bytes().await.map_err(|e| e.to_string())?.to_vec();
    let Frame { begin, records } = frame(&bytes, true).map_err(|_| "invalid current backup")?;
    let requirements = begin["requirements"].as_array();
    if requirements.is_some() != data_only.unwrap_or(false)
        || requirements.is_some_and(|items| !data_fits(offer, items.len(), records.len(), bytes.len()))
    {
        return Err("wrong export mode or file exceeds advertised limits".into());
    }
    if begin["scope"] != base.as_str()
        || caps["intrinsics"]["changes"].is_object() != begin.get("changeEpoch").is_some()
        || begin
            .get("changeOrdinal")
            .is_some_and(|v| v.as_u64().is_none())
    {
        return Err("wrong backup scope or position".into());
    }
    static RESOURCE: OnceLock<jsonschema::Validator> = OnceLock::new();
    let versioned = caps["scope"]["revisionModel"] == "versioned";
    for record in records {
        let row: Value = serde_json::from_slice(record).map_err(|e| e.to_string())?;
        let id = &row["id"];
        let valid_revision = if versioned {
            id["rev"].as_str().is_some_and(|r| !r.is_empty())
        } else {
            id.get("rev").is_none()
        };
        if !RESOURCE.get_or_init(|| compile("Resource")).is_valid(&row)
            || !super::local_identity(base, id)
            || super::id_path(id["id"].as_str().ok_or("missing backup ID")?).is_err()
            || row.get("storageClass").is_some_and(|v| v != "durable")
            || !valid_revision
            || row["body"].is_null()
            || row["retired"] == true
            || row["current"] == false
        {
            return Err("invalid current resource".into());
        }
    }
    Ok(super::Answer {
        status: 200,
        bytes,
        terminal_fault: None,
        links: vec![],
    })
}

/// Parse a complete, current-only import for the bounded local value
/// profile. Never convert a source-qualified external ID into a local one.
pub fn resources(data: &[u8]) -> Result<Vec<Value>, HttpResponse> {
    Ok(decode(data, false)?.0)
}

pub(super) fn decode(data: &[u8], allow_data: bool) -> Result<(Vec<Value>, Option<usize>), HttpResponse> {
    static RESOURCE: OnceLock<jsonschema::Validator> = OnceLock::new();
    let Frame { begin: opening, records } = frame(data, allow_data)?;
    let packages = opening["requirements"].as_array().map(Vec::len);
    let invalid = || refusal(400, "invalid-parameter", "Invalid current record", None);
    let source = opening["scope"].as_str().ok_or_else(invalid)?;
    let base = url::Url::parse(source).map_err(|_| invalid())?;
    if !matches!(base.scheme(), "http" | "https")
        || base.fragment().is_some()
        || base.query().is_some()
        || !base.username().is_empty()
        || base.password().is_some()
    {
        return Err(invalid());
    }
    let rows = records
        .into_iter()
        .map(|line| {
            super::request::exact_numbers("resource", line).map_err(|_| invalid())?;
            let row: Value = serde_json::from_slice(line).map_err(|_| malformed())?;
            let id = &row["id"];
            if !RESOURCE.get_or_init(|| compile("Resource")).is_valid(&row)
                || (!id["scope"].is_null() && id["scope"] != source)
                || id["rev"] == ""
                || super::id_path(id["id"].as_str().ok_or_else(invalid)?).is_err()
                || row["retired"] == true
                || row["current"] == false
                || row.get("storageClass").is_some_and(|v| v != "durable")
            {
                return Err(invalid());
            }
            Ok(row)
        })
        .collect::<Result<Vec<_>, HttpResponse>>()?;
    Ok((rows, packages))
}

/// Equality for values already admitted by the local numeric profile.
pub fn same_state(a: &Value, b: &Value) -> bool {
    // Compare the decimals a reader would see, not the nearest binary
    // integer. Both admission paths reject lossy input before this point.
    bdp_jsonpatch::json_equal_by(a, b, |x, y| {
        use bdp_primitives::decimal;
        decimal(&x.to_string())
            .zip(decimal(&y.to_string()))
            .is_some_and(|(left, right)| left == right)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    const START: &str = "{\"kind\":\"export-begin\",\"scope\":\"https://example.org/\",\"cursor\":\"abc\",\"metadata\":{\"example.org\":[null]}}\n";
    const FIRST: &str = "{\"id\":{\"id\":\"a\"},\"type\":\"Document\",\"body\":{\"wide\":9999999999999999999999}}\n";
    const SECOND: &str = "{\"id\":{\"id\":\"b\"},\"type\":\"Document\",\"body\":{}}\n";
    const END: &str = "{\"kind\":\"export-end\",\"count\":2}\n";
    fn problem(file: &str, code: &str) -> Value {
        let result = current_lines(file.as_bytes()).unwrap_err();
        assert_eq!(result.status, 400);
        assert_eq!(result.header_value("Cache-Control"), Some("no-store"));
        assert_eq!(
            result.header_value("Content-Type"),
            Some("application/problem+json")
        );
        let p: Value = serde_json::from_slice(&result.body).unwrap();
        assert_eq!(p["code"], code);
        assert_eq!(p["retry"], "never");
        assert!(p.get("callId").is_none());
        p
    }
    #[test]
    fn data_file_requires_exact_manifest_and_preserves_whole_only_store_boundary() {
        use serde_json::json;
        let package = |name: &str, imports: Value| {
            json!({
                "authority":name,"definitionAuthority":"urn:definition","version":"1.0.0",
                "documentSha256":"a".repeat(64),"imports":imports
            })
        };
        let a = package("urn:a", json!({"b":"urn:b"}));
        let b = package("urn:b", json!({}));
        let row =
            json!({"id":{"id":"a","rev":"r"},"authority":"urn:a","type":"Note","body":{"key":null}});
        let file = |requirements: Value| {
            let begin = json!({"kind":"data-export-begin","scope":"https://example.org/",
                "cursor":"abc","requirements":requirements});
            format!("{begin}\n{row}\n{{\"kind\":\"export-end\",\"count\":1}}\n")
        };
        let valid = file(json!([b, a]));
        let (rows, packages) = decode(valid.as_bytes(), true).unwrap();
        assert_eq!(packages, Some(2));
        assert_eq!(rows.as_slice(), std::slice::from_ref(&row));
        assert_eq!(resources(valid.as_bytes()).unwrap_err().status, 501);
        for invalid in [
            file(json!([])),
            file(json!([a])),
            file(json!([b])),
            file(json!([a, b, a])),
            file(json!([a, b, package("urn:c", json!({}))])),
            valid.replace("data-export-begin", "export-begin"),
            valid.replace("data-export-begin", "unknown"),
            valid.replace("\"cursor\":", "\"history\":false,\"cursor\":"),
            valid.replace("\"cursor\":", "\"cursor\":\"first\",\"cursor\":"),
            valid.replace("\"count\":1", "\"count\":0"),
            valid.replace("\"requirements\"", "\"missing\""),
            valid.replace(&"a".repeat(64), "invalid"),
            valid.trim_end().to_owned(),
            format!("{valid}{valid}"),
        ] {
            assert!(decode(invalid.as_bytes(), true).is_err(), "{invalid}");
        }
    }

    #[test]
    fn data_offer_checks_whole_file_limits_and_direction() {
        use serde_json::json;
        let offer =
            json!({"dataOnly":true,"dataOnlyLimits":{"maxPackages":2,"maxRecords":3,"maxBytes":100}});
        assert!(data_fits(&offer, 2, 3, 100));
        assert!(!data_fits(&offer, 3, 3, 100));
        assert!(!data_fits(&offer, 2, 4, 100));
        assert!(!data_fits(&offer, 2, 3, 101));
        for bad in [
            json!({}),
            json!({"dataOnly":false}),
            json!({"dataOnly":1}),
            json!({"dataOnly":true,"dataOnlyLimits":{"maxBytes":0}}),
        ] {
            assert!(!data_fits(&bad, 0, 0, 0));
        }
    }

    #[test]
    fn unsupported_data_file_cannot_become_a_whole_restore() {
        let input = START.replace("export-begin", "data-export-begin");
        let err = current_lines(input.as_bytes()).unwrap_err();
        assert_eq!(err.status, 501);
        assert_eq!(
            serde_json::from_slice::<Value>(&err.body).unwrap()["code"],
            "capability-not-supported"
        );
    }
    #[test]
    fn frame_count_and_termination() {
        let prefix = format!("{START}{FIRST}{SECOND}");
        let file = format!("{prefix}{END}");
        assert_eq!(
            current_lines(file.as_bytes()).unwrap(),
            vec![FIRST.trim_end().as_bytes(), SECOND.trim_end().as_bytes()]
        );
        for broken in [
            prefix.clone(),
            file.trim_end().to_owned(),
            format!("{file}{END}"),
            format!("{file}{FIRST}"),
            format!("{START}{file}"),
            format!("{prefix}\n{END}"),
            file.replace("count\":2", "count\":5"),
            file.replace("count\":2", "count\":1"),
            file.replace("count\":2", r#"count":2,"co\u0075nt":2"#),
        ] {
            problem(&broken, "malformed-request");
        }
    }
    #[test]
    fn raw_framing_is_independent_of_machine_precision() {
        for n in ["1000000000000000.3", "-10000000000000003e-1", "0.1"] {
            let first = FIRST.replace("9999999999999999999999", n);
            let file = format!("{START}{first}{SECOND}{END}");
            assert!(current_lines(file.as_bytes()).is_ok());
            assert_eq!(resources(file.as_bytes()).is_ok(), n == "0.1");
        }
    }

    #[test]
    fn positions_exclude_frames_and_ignore_source_revision() {
        for last in [
            FIRST.to_owned(),
            FIRST.replace("\"a\"", r#""a","rev":"other""#),
        ] {
            let file = format!("{START}{FIRST}{SECOND}{last}{}", END.replace('2', "3"));
            let p = problem(&file, "invalid-parameter");
            assert!(p["detail"].as_str().unwrap().contains("positions 1 and 3"));
        }
    }
}

/// Installed Core backup members use the intrinsic endpoints and never Call.
pub enum Backup {
    Export { explicit: bool, data_only: Option<bool> },
    Import(super::upload::Upload),
}

impl Backup {
    pub(super) async fn send(
        &self,
        catalog: &super::call::Catalog,
        http: &reqwest::Client,
        base: &url::Url,
        caps: &Value,
        fields: reqwest::header::HeaderMap,
    ) -> Result<super::Answer, String> {
        use super::call::Catalog;
        let (name, offered) = match self {
            Self::Export { .. } => {
                let offer = &caps["intrinsics"]["export"];
                (
                    "export",
                    offer["history"].is_boolean()
                        && offer.get("continuation").is_none_or(Value::is_boolean),
                )
            }
            Self::Import(file) => ("import", file.offered(caps)),
        };
        if !offered || caps["scope"]["revisionModel"] != "versioned" {
            return Err(format!("installed {name} unavailable"));
        }
        // The fixed catalog is built from the embedded, pinned Core declarations.
        if let Catalog::Operator(map) = catalog {
            map.check_backup(name)?;
        }
        if let Some(stop) = catalog.inventory(http, base, caps, false).await? {
            return Ok(stop);
        }
        match self {
            Self::Export {
                explicit,
                data_only,
            } => export(http, base, *explicit, *data_only, caps, fields).await,
            Self::Import(file) => file.send(http, base, caps, fields).await,
        }
    }
}

#[test]
fn exact_nested_restore_comparison() {
    let admitted = |n: &str| {
        let doc = format!(r#"{{"arguments":{{"nest":[{{"n":{n}}}]}}}}"#);
        super::request::decode(doc.as_bytes()).unwrap()
    };
    for (a, b) in [
        ("1", "1.0"),
        ("1e0", "1"),
        ("-0.0", "0"),
        ("1000000000000000100.0", "1000000000000000100"),
        ("1.0000000000000001e18", "1000000000000000100"),
    ] {
        assert!(same_state(&admitted(a), &admitted(b)), "{a} vs {b}");
    }
    for (a, b) in [
        ("1", "true"),
        ("9007199254740993", "9007199254740992.0"),
        ("1000000000000000100.0", "1000000000000000128"),
        ("1000000000000000100.0", "1000000000000000101"),
    ] {
        assert!(!same_state(&admitted(a), &admitted(b)), "{a} vs {b}");
    }
}
