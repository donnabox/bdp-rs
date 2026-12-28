//! Protocol Markdown (§4), Model [package-yaml]. Decode before constructing
//! maps and produce JSON text so raw consumers never go through binary64.
use regex::Regex;
use saphyr_parser::{Event, ParseOptions, Parser, ScalarStyle};
use std::{borrow::Cow, collections::BTreeSet, sync::LazyLock};

const MAX_BYTES: usize = 4 * 1024 * 1024;
const INVALID: &str = "invalid Markdown front matter";
type Result<T> = std::result::Result<T, &'static str>;

/// Return the exact JSON tokens or their YAML equivalents, and untouched prose.
pub fn markdown_parts(source: &str) -> Result<(Cow<'_, str>, &str)> {
    let (front, prose) = source
        .strip_prefix("---\n")
        .and_then(|s| s.split_once("\n---\n"))
        .ok_or("invalid Markdown framing")?;
    if front.len() > MAX_BYTES {
        return Err("oversized front matter");
    }
    if crate::server::operation::unique_names(front.as_bytes()) {
        return Ok((Cow::Borrowed(front), prose));
    }
    let opts = ParseOptions::default().max_block_depth(64).keep_tags(true);
    // Include the last line break for literal and folded block scalars.
    let mut parser = Parser::new_from_str_with_options(&source[4..5 + front.len()], opts);
    let mut remaining = 131072usize;
    let mut next = || {
        remaining = remaining.checked_sub(1).ok_or(INVALID)?;
        parser
            .next()
            .ok_or(INVALID)?
            .map(|(event, _)| event)
            .map_err(|_| INVALID)
    };
    if !matches!(next()?, Event::StreamStart) || !matches!(next()?, Event::DocumentStart(false)) {
        return Err(INVALID);
    }
    let mut json = String::new();
    node(next()?, &mut next, &mut json, 0)?;
    if next()? != Event::DocumentEnd || next()? != Event::StreamEnd {
        return Err(INVALID);
    }
    Ok((Cow::Owned(json), prose))
}

fn node<'a>(
    event: Event<'a>,
    next: &mut impl FnMut() -> Result<Event<'a>>,
    out: &mut String,
    depth: usize,
) -> Result<()> {
    if depth > 64 {
        return Err(INVALID);
    }
    match event {
        Event::Scalar(text, style, 0, None) => {
            if let Some(token) = scalar(&text, style)? {
                out.push_str(&token);
            } else {
                out.push_str(&serde_json::to_string(&text).unwrap());
            }
        }
        Event::SequenceStart(0, None) => {
            out.push('[');
            let mut item = next()?;
            while item != Event::SequenceEnd {
                node(item, next, out, depth + 1)?;
                item = next()?;
                if item != Event::SequenceEnd {
                    out.push(',');
                }
            }
            out.push(']');
        }
        Event::MappingStart(0, None) => {
            let mut keys = BTreeSet::new();
            out.push('{');
            loop {
                let key = next()?;
                if key == Event::MappingEnd {
                    break;
                }
                let Event::Scalar(text, style, 0, None) = key else {
                    return Err(INVALID);
                };
                if scalar(&text, style)?.is_some() {
                    return Err(INVALID);
                }
                if !keys.is_empty() {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(&text).unwrap());
                if !keys.insert(text) {
                    return Err("duplicate Markdown field");
                }
                out.push(':');
                node(next()?, next, out, depth + 1)?;
            }
            out.push('}');
        }
        _ => return Err(INVALID),
    }
    Ok(())
}

// None denotes a string. Use only the Core productions, never a YAML 1.1
// resolver, and normalize only the spellings JSON cannot carry.
fn scalar(text: &str, style: ScalarStyle) -> Result<Option<String>> {
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[+-]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:[eE][+-]?[0-9]+)?$").unwrap()
    });
    if style != ScalarStyle::Plain {
        return Ok(None);
    }
    match text {
        "" | "null" | "Null" | "NULL" | "~" => return Ok(Some("null".into())),
        "true" | "True" | "TRUE" | "false" | "False" | "FALSE" => {
            return Ok(Some(text.to_ascii_lowercase()));
        }
        ".nan" | ".NaN" | ".NAN" => return Err(INVALID),
        _ => {}
    }
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    if matches!(unsigned, ".inf" | ".Inf" | ".INF") {
        return Err(INVALID);
    }
    for (prefix, radix) in [("0x", 16), ("0o", 8)] {
        if let Some(rest) = text
            .strip_prefix(prefix)
            .filter(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_digit(radix)))
        {
            if rest.len() > 4096 {
                return Err(INVALID);
            }
            return Ok(Some(
                num_bigint::BigUint::parse_bytes(rest.as_bytes(), radix)
                    .ok_or(INVALID)?
                    .to_string(),
            ));
        }
    }
    if !NUMBER.is_match(text) {
        return Ok(None);
    }
    let at = unsigned.find(['e', 'E']).unwrap_or(unsigned.len());
    let (mantissa, exp) = unsigned.split_at(at);
    let (int, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let mut token = String::new();
    if text.starts_with('-') {
        token.push('-');
    }
    let digits = int.trim_start_matches('0');
    token.push_str(if digits.is_empty() { "0" } else { digits });
    if !fraction.is_empty() {
        token.push('.');
        token.push_str(fraction);
    }
    token.push_str(exp);
    Ok(Some(token))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(input: &str) -> Result<String> {
        let source = format!("---\n{input}\n---\nbody\r\n---\n");
        let (json, prose) = markdown_parts(&source)?;
        assert_eq!(prose, "body\r\n---\n");
        Ok(json.into_owned())
    }

    #[test]
    fn core_scalar_spellings() {
        let json = r#"{"n":900719925474099312345678,"s":"007","x":1.23000000000000000001}"#;
        assert_eq!(decode(json).unwrap(), json);
        assert_eq!(
            decode("n: 900719925474099312345678\ns: '007'\nx: 1.23000000000000000001").unwrap(),
            json
        );
        assert_eq!(
            decode(
                "[no, 007, null, 'null', 2026-01-01, +1., -.5, 01e-42, 0xF, 0o10, TRUE, False, ~]"
            )
            .unwrap(),
            r#"["no",7,null,"null","2026-01-01",1,-0.5,1e-42,15,8,true,false,null]"#
        );
        assert_eq!(decode("x: |\n  abc").unwrap(), r#"{"x":"abc\n"}"#);
        assert_eq!(
            decode("empty:\nlist: []\nmap: {}").unwrap(),
            r#"{"empty":null,"list":[],"map":{}}"#
        );
    }

    #[test]
    fn reject_non_json_graphs() {
        for input in [
            r#"{"x":[{"a":1,"\u0061":2}]}"#,
            r#"x: [{a: 1, "\u0061": 2}]"#,
            "x:\n  true: 1",
            "{007: x}",
            "? [x]\n: y",
            "a: ! x",
            "a: !!str 3",
            "a: !custom {}",
            "a: !!seq []",
            "x: &a 1",
            "x: &a {}",
            "x: &a []",
            "x: *missing",
            "x: &a [*a]",
            "x: [.nan]",
            "n: +.Inf",
            "n: -.INF",
            "x: 1\n...\n--- extra",
            "[broken",
        ] {
            assert!(decode(input).is_err(), "{input}: {:?}", decode(input));
        }
    }

    #[test]
    fn bounded_input() {
        assert!(decode(&"a".repeat(MAX_BYTES + 1)).is_err());
        assert!(decode(&format!("{}0{}", "[".repeat(70), "]".repeat(70))).is_ok()); // valid JSON fast path
        assert!(decode(&format!("{}no{}", "[".repeat(70), "]".repeat(70))).is_err());
        assert!(decode(&format!("0x{}", "f".repeat(4097))).is_err());
    }
}
