//! Finite List only. A late fault has a Problem status, not a second HTTP
//! response. Never release bytes until the entire transport has completed.
use super::{Expected, Value, unique_names};
use crate::rc811::create::compile;
use std::sync::OnceLock;

#[derive(Default)]
struct Items {
    rows: Vec<Value>,
    ended: bool,
    fault: Option<u16>,
}
impl Items {
    fn push(&mut self, caps: &Value, raw: &str, failure: Option<bool>) -> Option<()> {
        if self.ended || !unique_names(raw.as_bytes()) {
            return None;
        }
        let mut row: Value = serde_json::from_str(raw).ok()?;
        let marked = row["$bdp"] == "urn:bdp:stream:error";
        if failure.is_some_and(|f| f != marked) {
            return None;
        }
        if !marked {
            self.rows.push(row);
            return Some(());
        }
        row.as_object_mut()?.remove("$bdp");
        static REPLY: OnceLock<jsonschema::Validator> = OnceLock::new();
        if !crate::rc811::metadata::reply_body(caps, raw.as_bytes())
            || !REPLY.get_or_init(|| compile("Reply")).is_valid(&row)
            || row["callId"] == ""
            || row["cause"] == ""
        {
            return None;
        }
        let outcome = &row["outcome"];
        match outcome["kind"].as_str()? {
            "canceled" => {}
            "fault" => {
                let problem = &outcome["problem"];
                let status = u16::try_from(problem["status"].as_u64()?).ok()?;
                if !crate::rc811::settlement::problem(status, problem) {
                    return None;
                }
                self.fault = Some(status);
            }
            _ => return None,
        }
        self.ended = true;
        Some(())
    }
    fn sse(&mut self, caps: &Value, text: &str) -> Option<()> {
        let mut data = String::new();
        let mut failure = None;
        let mut open = false;
        for line in text.lines() {
            if self.ended || line.contains('\r') {
                return None;
            }
            open = !line.is_empty();
            if !open {
                if !data.is_empty() {
                    self.push(caps, &data, Some(failure.unwrap_or(false)))?
                } else if failure.is_some() {
                    return None;
                }
                failure = None;
                data.clear();
                continue;
            }
            if line.starts_with(':') {
                continue;
            }
            let (k, v) = line.split_once(':')?;
            let v = v.strip_prefix(' ').unwrap_or(v);
            match k {
                "event" if failure.is_none() => {
                    failure = Some(match v {
                        "failure" => true,
                        "message" | "" => false,
                        _ => return None,
                    })
                }
                "data" => {
                    data.push_str(v);
                    data.push('\n');
                }
                "id" if !v.contains('\0') => {}
                "retry" if !v.is_empty() && v.bytes().all(|c| c.is_ascii_digit()) => {}
                _ => return None,
            }
        }
        (!open).then_some(())
    }
}

pub(super) fn check(
    caps: &Value,
    expected: &Expected<'_>,
    bytes: &[u8],
    sse: bool,
) -> Result<Option<u16>, ()> {
    let text = std::str::from_utf8(bytes).map_err(|_| ())?;
    if !text.is_empty() && !text.ends_with('\n') {
        return Err(());
    }
    let mut items = Items::default();
    if sse {
        items.sse(caps, text).ok_or(())?;
    } else {
        for line in text.split_terminator('\n') {
            items.push(caps, line, None).ok_or(())?
        }
    }
    expected
        .success(&Value::Array(items.rows))
        .then_some(items.fault)
        .ok_or(())
}
