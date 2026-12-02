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

/// An RFC 3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`) for "now".
///
/// THE `time` CRATE DOES THE CALENDAR NOW. This used to carry a hand transcription of Howard
/// Hinnant's `civil_from_days`, and so did `bdp-inmem`, `bdp-terminus`, `bdp-dolt` and (as of this
/// morning) `bdp-cli` — five independent copies of the same leap-year arithmetic, each separately
/// maintainable and separately breakable, for a value the spec requires to be exactly RFC 3339 with
/// an uppercase `T` and `Z` (core.lumen:321). Donna authorised the dependency on 2026-12-01.
pub fn now_rfc3339() -> String {
    rfc3339_from_system(SystemTime::now())
}

/// RFC 3339 UTC for an arbitrary `SystemTime` (e.g. a file's mtime).
pub fn rfc3339_from_system(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    rfc3339_from_unix(secs)
}

fn rfc3339_from_unix(secs: i64) -> String {
    // Whole seconds in, so `Rfc3339` emits no fractional part — the same
    // `YYYY-MM-DDTHH:MM:SSZ` the hand-rolled version produced, which the test below pins.
    time::OffsetDateTime::from_unix_timestamp(secs)
        .ok()
        .and_then(|t| t.format(&time::format_description::well_known::Rfc3339).ok())
        // A timestamp outside the representable range is not worth a panic in a storage path; the
        // epoch is the same fallback the old code reached for on a clock error.
        .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_string())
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
