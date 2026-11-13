//! Small self-contained helpers: scope <-> on-disk key, a filesystem-safe reversible encoding for
//! resource ids (so a resource maps 1:1 to a path), and an RFC 3339 timestamp from `SystemTime`.
//! No external deps, no revisioning (git owns history).

use std::time::{SystemTime, UNIX_EPOCH};

use bdp_primitives::{Scope, ScopeName};

/// The canonical on-disk key for a scope. `This` is the empty string (every resource in a
/// `FsScope` belongs to that one opened scope); `Web` is `"WEB"`; a named scope is its name.
pub fn scope_key(scope: &Scope) -> String {
    match scope {
        Scope::This => String::new(),
        Scope::Web => "WEB".to_string(),
        Scope::Named(ScopeName(n)) => n.to_string(),
    }
}

/// Inverse of [`scope_key`] for reconstructing a stored ref's scope.
pub fn scope_from_key(key: &str) -> Scope {
    match key {
        "" => Scope::This,
        "WEB" => Scope::Web,
        other => Scope::Named(ScopeName(other.into())),
    }
}

/// Encode an id into a filesystem-safe, reversible file stem. `[A-Za-z0-9._-]` pass through;
/// everything else (including `/`) becomes `%XX`. So id <-> path is 1:1.
pub fn encode_id(id: &str) -> String {
    let mut out = String::with_capacity(id.len());
    for b in id.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push_str(&format!("{b:02X}"));
        }
    }
    out
}

/// Inverse of [`encode_id`] — recovers a resource's id from its file stem (markdown projection:
/// the file path IS the id).
pub fn decode_id(stem: &str) -> String {
    let bytes = stem.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(b) = u8::from_str_radix(&stem[i + 1..i + 3], 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// An RFC 3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`) for "now". Hand-rolled so the crate needs
/// no date dependency; opaque to the protocol (`Timestamp` is just a string).
pub fn now_rfc3339() -> String {
    rfc3339_from_system(SystemTime::now())
}

/// RFC 3339 UTC for an arbitrary `SystemTime` (e.g. a file's mtime).
pub fn rfc3339_from_system(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    rfc3339_from_unix(secs)
}

fn rfc3339_from_unix(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (h, mi, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

/// Howard Hinnant's days-from-civil inverse: a day number (days since 1970-01-01) -> (year, month,
/// day) in the proleptic Gregorian calendar.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339_epoch() {
        assert_eq!(rfc3339_from_unix(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339_from_unix(20770 * 86_400), "2026-11-13T00:00:00Z");
    }

    #[test]
    fn id_encoding_roundtrip() {
        for id in ["b1", "issue-42", "a/b:c", "WEB", "with space", "x.y_z"] {
            assert_eq!(decode_id(&encode_id(id)), id, "roundtrip {id}");
        }
        // encoded stem is filesystem-safe
        assert!(!encode_id("a/b").contains('/'));
    }
}
