//! RC8 HTTP request targets (Protocol §3.1). Pass the original path after
//! removing the exact service mount, before any URL normalization.

use std::collections::BTreeMap;

#[derive(Debug, PartialEq, Eq)]
pub enum Target<'a> {
    Root,
    Scope(&'a str),
    Show(String),
    Revisions(String),
    Call(String),
    Page(&'a str),
    ImportSegment(&'a str),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    InvalidParameter,
    UnknownAction,
}

use Refusal::*;

fn decode(raw: &str, form: bool) -> Result<String, Refusal> {
    let mut bytes = raw.bytes();
    let mut value = Vec::with_capacity(raw.len());
    let hex = |byte: Option<u8>| {
        byte.and_then(|b| (b as char).to_digit(16))
            .map(|n| n as u8)
            .ok_or(InvalidParameter)
    };
    while let Some(byte) = bytes.next() {
        value.push(match byte {
            b'%' => hex(bytes.next())? * 16 + hex(bytes.next())?,
            b'+' if form => b' ',
            b => b,
        });
    }
    String::from_utf8(value).map_err(|_| InvalidParameter)
}

/// Model NameSegment on decoded data. A literal percent sign stays data.
pub fn name_segment(value: &str) -> bool {
    !matches!(value, "" | "." | ".." | "-") && !value.contains(['/', '@'])
}

/// Resolve the first raw fence. Whether a Call permits GET depends on
/// the installed operation and must be checked by the dispatcher.
pub fn target(path: &str) -> Result<Target<'_>, Refusal> {
    let path = path.strip_prefix('/').ok_or(InvalidParameter)?;
    if path.is_empty() {
        return Ok(Target::Root);
    }
    let mut id = String::new();
    let mut parts = path.split('/');
    while let Some(segment) = parts.next() {
        if segment == "-" {
            let action = parts.next().ok_or(UnknownAction)?;
            return match (id.is_empty(), action, parts.next()) {
                (
                    true,
                    "capabilities" | "types" | "operations" | "list" | "changes" | "export"
                    | "import",
                    None,
                ) => Ok(Target::Scope(action)),
                (true, "pages", Some(token)) if !token.is_empty() && parts.next().is_none() => {
                    Ok(Target::Page(token))
                }
                (true, "imports", Some(token)) if !token.is_empty() && parts.next().is_none() => {
                    Ok(Target::ImportSegment(token))
                }
                (false, "revisions", None) => Ok(Target::Revisions(id)),
                (false, "call", None) => Ok(Target::Call(id)),
                _ => Err(UnknownAction),
            };
        }
        let decoded = decode(segment, false)?;
        if !name_segment(&decoded) {
            return Err(InvalidParameter);
        }
        if !id.is_empty() {
            id.push('/');
        }
        id.push_str(&decoded);
    }
    Ok(Target::Show(id))
}

/// Decode initial read arguments. The caller supplies its scalar vocabulary.
/// Continuation links have private parameters and are never reinterpreted here.
pub fn scalar_query(
    raw: &str,
    allowed: &[&str],
    target: &Target<'_>,
) -> Result<BTreeMap<String, String>, Refusal> {
    if matches!(target, Target::Page(_) | Target::ImportSegment(_)) {
        return Err(InvalidParameter);
    }
    decode_scalars(
        raw,
        allowed,
        matches!(target, Target::Call(_)),
        matches!(target, Target::Scope("list")),
    )
}

/// The local Page profile has only one public format override. The private
/// position is the raw path segment and is never passed to the query decoder.
pub fn page_format(raw: &str) -> Result<Option<String>, Refusal> {
    let mut q = decode_scalars(raw, &["bdp-format"], false, false)?;
    Ok(q.remove("bdp-format"))
}

fn decode_scalars(
    raw: &str,
    allowed: &[&str],
    form: bool,
    list: bool,
) -> Result<BTreeMap<String, String>, Refusal> {
    let mut values = BTreeMap::new();
    if !raw.is_empty() {
        for pair in raw.split('&') {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            let name = decode(name, form)?;
            let field = list
                && name
                    .strip_prefix("body.")
                    .is_some_and(|key| !key.is_empty());
            if !(field || allowed.contains(&name.as_str()))
                || values.insert(name, decode(value, form)?).is_some()
            {
                return Err(InvalidParameter);
            }
        }
    }
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_segments_are_decoded_exactly_once() {
        assert_eq!(target("/"), Ok(Target::Root));
        for action in [
            "capabilities",
            "types",
            "operations",
            "list",
            "changes",
            "export",
            "import",
        ] {
            assert_eq!(target(&format!("/-/{action}")), Ok(Target::Scope(action)));
        }
        assert_eq!(
            target("/sys/capabilities"),
            Ok(Target::Show("sys/capabilities".into()))
        );
        assert_eq!(
            target("/-/pages/abc").and_then(|page| scalar_query(
                "revision=r",
                &["revision"],
                &page
            )),
            Err(InvalidParameter)
        );
        assert_eq!(target("/bdp/notes"), Ok(Target::Show("bdp/notes".into())));
        assert_eq!(
            target("/bdp/--/-/revisions"),
            Ok(Target::Revisions("bdp/--".into()))
        );
        assert_eq!(
            target("/op/%252D/-/call"),
            Ok(Target::Call("op/%2D".into()))
        );
        assert_eq!(
            target("/-/imports/a%2Bb"),
            Ok(Target::ImportSegment("a%2Bb"))
        );
        assert_eq!(target("/-/pages/abc"), Ok(Target::Page("abc")));
        for raw in [
            "/a//b",
            "//-/list",
            "/%2D/list",
            "/a/%2d/-/call",
            "/a/%2F",
            "/a/%40",
            "/a/@",
            "/a/..",
            "/%2e",
            "/a/%",
            "/%FF",
            "/%é",
        ] {
            assert_eq!(target(raw), Err(InvalidParameter), "{raw}");
        }
        for raw in [
            "/-/unknown",
            "/-/pages/a/b",
            "/-/imports/a/b",
            "/-/imports/",
            "/a/-/x/-/call",
            "/a/-/list",
            "/-/call",
        ] {
            assert_eq!(target(raw), Err(UnknownAction), "{raw}");
        }
    }

    #[test]
    fn query_uses_form_rules_only_for_get_call() {
        let show = target("/item").unwrap();
        let call = target("/op/-/call").unwrap();
        let parse = |q, t| scalar_query(q, &["revision"], t);
        let raw = "revision=r+1%2B%26x=y%2520";
        assert_eq!(parse(raw, &show).unwrap()["revision"], "r+1+&x=y%20");
        assert_eq!(parse(raw, &call).unwrap()["revision"], "r 1+&x=y%20");
        for q in [
            "revision=r&%72evision=r",
            "debug=1",
            "revision=%",
            "revision=%ff",
            "revision=%0z",
            "revision=r&",
        ] {
            assert_eq!(parse(q, &show), Err(InvalidParameter), "{q}");
        }
    }
}
