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
    let end = parse(lines.next_back().ok_or_else(malformed)?)?;
    if !BEGIN
        .get_or_init(|| compile("ExportBegin"))
        .is_valid(&begin)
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
    let mut positions = HashMap::new();
    let mut records = Vec::new();
    for line in lines {
        let value = parse(line)?;
        if !value.is_object() || value.get("kind").is_some() {
            return Err(malformed());
        }
        let id = value["id"]["id"].as_str().ok_or_else(malformed)?;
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
    Ok(records)
}

#[cfg(test)]
mod tests {
    use super::*;
    const START:&str="{\"kind\":\"export-begin\",\"scope\":\"https://example.org/\",\"cursor\":\"abc\",\"metadata\":{\"example.org\":[null]}}\n";
    const FIRST:&str="{\"id\":{\"id\":\"a\"},\"type\":\"Document\",\"body\":{\"wide\":9999999999999999999999}}\n";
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
