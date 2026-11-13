//! Project a markdown file with front matter as a bead: the front matter maps to `properties`, and
//! the body maps to `properties.body` (Donna, 2026-11-13 — "for now" no reserved keys, every front
//! matter key is a property).
//!
//! Front matter is YAML by convention. No YAML crate is in the cache, so this is a hand-rolled
//! parser for the common front-matter SUBSET: `key: value` mappings, indentation-nested maps,
//! block sequences (`- item`, and `- key: val` maps), flow collections (`[a, b]`, `{a: 1}`),
//! quoted/unquoted scalars, ints, floats, bools, null. NOT supported: anchors/aliases, multi-line
//! `|`/`>` scalars, tags, tabs-as-indent, trailing `#` comments. A real YAML lib can swap in later.

use serde_json::{Map, Value};

/// Split a markdown document into `(front_matter_object, body)`. If there is no `---` front matter
/// block, the front matter is empty and the whole document is the body.
pub fn parse(content: &str) -> (Value, String) {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content); // strip BOM
    if let Some((fm, body)) = split_front_matter(content) {
        let parsed = parse_yaml(&fm);
        let obj = if parsed.is_object() { parsed } else { Value::Object(Map::new()) };
        (obj, body)
    } else {
        (Value::Object(Map::new()), content.to_string())
    }
}

/// Peel a leading `---\n ... \n---` block. Returns `(front_matter_src, body)` or `None`.
fn split_front_matter(content: &str) -> Option<(String, String)> {
    let rest = content.strip_prefix("---")?;
    let rest = rest.strip_prefix('\n').or_else(|| rest.strip_prefix("\r\n"))?;

    let mut fm = Vec::new();
    let mut body = Vec::new();
    let mut closed = false;
    for line in rest.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if !closed && (line == "---" || line == "...") {
            closed = true;
            continue;
        }
        if closed {
            body.push(line);
        } else {
            fm.push(line);
        }
    }
    if !closed {
        return None; // unterminated front matter -> treat as no front matter
    }
    Some((fm.join("\n"), body.join("\n").trim().to_string()))
}

// =============================================================================
// The YAML-subset parser
// =============================================================================

struct Line {
    indent: usize,
    text: String,
}

impl Line {
    fn new(raw: &str) -> Option<Line> {
        let indent = raw.len() - raw.trim_start_matches(' ').len();
        let text = raw.trim().to_string();
        if text.is_empty() || text.starts_with('#') {
            return None;
        }
        Some(Line { indent, text })
    }
}

/// Parse a front-matter block into a JSON value (an object for normal front matter).
pub fn parse_yaml(src: &str) -> Value {
    let lines: Vec<Line> = src.lines().filter_map(Line::new).collect();
    if lines.is_empty() {
        return Value::Object(Map::new());
    }
    let base = lines[0].indent;
    let mut p = Parser { lines, i: 0 };
    p.parse_node(base)
}

struct Parser {
    lines: Vec<Line>,
    i: usize,
}

impl Parser {
    fn at(&self, indent: usize) -> Option<&str> {
        let l = self.lines.get(self.i)?;
        if l.indent == indent {
            Some(l.text.as_str())
        } else {
            None
        }
    }

    fn parse_node(&mut self, indent: usize) -> Value {
        match self.at(indent) {
            Some(text) if is_seq_item(text) => self.parse_seq(indent),
            Some(_) => self.parse_map(indent),
            None => Value::Null,
        }
    }

    fn parse_map(&mut self, indent: usize) -> Value {
        let mut map = Map::new();
        while let Some(text) = self.at(indent) {
            let Some((key, rest)) = split_key(text) else { break };
            self.i += 1;
            if !rest.is_empty() {
                map.insert(key, parse_scalar(&rest));
            } else if self.deeper_than(indent) {
                let child_indent = self.lines[self.i].indent;
                map.insert(key, self.parse_node(child_indent));
            } else {
                map.insert(key, Value::Null);
            }
        }
        Value::Object(map)
    }

    fn parse_seq(&mut self, indent: usize) -> Value {
        let mut arr = Vec::new();
        while let Some(text) = self.at(indent) {
            if !is_seq_item(text) {
                break;
            }
            let item = text[1..].trim().to_string();
            self.i += 1;
            if item.is_empty() {
                if self.deeper_than(indent) {
                    let child_indent = self.lines[self.i].indent;
                    arr.push(self.parse_node(child_indent));
                } else {
                    arr.push(Value::Null);
                }
            } else if let Some((k, rest)) = split_key(&item) {
                // `- key: val` opens a map item; following deeper lines add more entries.
                let mut m = Map::new();
                m.insert(k, if rest.is_empty() { Value::Null } else { parse_scalar(&rest) });
                while self.deeper_than(indent) {
                    let t = self.lines[self.i].text.clone();
                    let Some((k2, r2)) = split_key(&t) else { break };
                    self.i += 1;
                    m.insert(k2, if r2.is_empty() { Value::Null } else { parse_scalar(&r2) });
                }
                arr.push(Value::Object(m));
            } else {
                arr.push(parse_scalar(&item));
            }
        }
        Value::Array(arr)
    }

    fn deeper_than(&self, indent: usize) -> bool {
        self.lines.get(self.i).map(|l| l.indent > indent).unwrap_or(false)
    }
}

fn is_seq_item(text: &str) -> bool {
    text == "-" || text.starts_with("- ")
}

/// Split `key: rest` at the first `:` that is followed by a space or end-of-line and not inside a
/// quote. Returns `None` if there is no such colon (not a mapping line).
fn split_key(text: &str) -> Option<(String, String)> {
    let bytes = text.as_bytes();
    let mut quote: Option<u8> = None;
    for (i, &b) in bytes.iter().enumerate() {
        match quote {
            Some(q) => {
                if b == q {
                    quote = None;
                }
            }
            None => match b {
                b'"' | b'\'' => quote = Some(b),
                b':' if i + 1 == bytes.len() || bytes[i + 1] == b' ' => {
                    let key = unquote(text[..i].trim());
                    let rest = text[i + 1..].trim().to_string();
                    return Some((key, rest));
                }
                _ => {}
            },
        }
    }
    None
}

fn parse_scalar(s: &str) -> Value {
    let s = s.trim();
    if s.is_empty() {
        return Value::Null;
    }
    if let (Some(b'['), Some(b']')) = (s.bytes().next(), s.bytes().last()) {
        return Value::Array(split_commas(&s[1..s.len() - 1]).iter().map(|p| parse_scalar(p)).collect());
    }
    if let (Some(b'{'), Some(b'}')) = (s.bytes().next(), s.bytes().last()) {
        let mut m = Map::new();
        for pair in split_commas(&s[1..s.len() - 1]) {
            if let Some((k, v)) = split_key(&pair) {
                m.insert(k, parse_scalar(&v));
            }
        }
        return Value::Object(m);
    }
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        return Value::String(unescape(&s[1..s.len() - 1]));
    }
    if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
        return Value::String(s[1..s.len() - 1].replace("''", "'"));
    }
    match s {
        "null" | "Null" | "NULL" | "~" => return Value::Null,
        "true" | "True" | "TRUE" => return Value::Bool(true),
        "false" | "False" | "FALSE" => return Value::Bool(false),
        _ => {}
    }
    if let Ok(i) = s.parse::<i64>() {
        return Value::Number(i.into());
    }
    if let Ok(f) = s.parse::<f64>() {
        if f.is_finite() {
            if let Some(n) = serde_json::Number::from_f64(f) {
                return Value::Number(n);
            }
        }
    }
    Value::String(s.to_string())
}

fn unquote(s: &str) -> String {
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        unescape(&s[1..s.len() - 1])
    } else if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
        s[1..s.len() - 1].replace("''", "'")
    } else {
        s.to_string()
    }
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Split a flow collection's interior on top-level commas (respecting nested `[]`/`{}` and quotes).
fn split_commas(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut cur = String::new();
    for c in s.chars() {
        match quote {
            Some(q) => {
                cur.push(c);
                if c == q {
                    quote = None;
                }
            }
            None => match c {
                '"' | '\'' => {
                    quote = Some(c);
                    cur.push(c);
                }
                '[' | '{' => {
                    depth += 1;
                    cur.push(c);
                }
                ']' | '}' => {
                    depth -= 1;
                    cur.push(c);
                }
                ',' if depth == 0 => {
                    out.push(cur.trim().to_string());
                    cur.clear();
                }
                _ => cur.push(c),
            },
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn simple_front_matter_and_body() {
        let doc = "---\nstatus: open\nprio: 3\ntags: [a, b]\n---\n# Heading\n\nSome body text.";
        let (fm, body) = parse(doc);
        assert_eq!(fm, json!({"status": "open", "prio": 3, "tags": ["a", "b"]}));
        assert_eq!(body, "# Heading\n\nSome body text.");
    }

    #[test]
    fn nested_maps_and_block_lists() {
        let src = "title: Note\nmetadata:\n  type: memo\n  pinned: true\nlabels:\n  - urgent\n  - triage\n";
        let v = parse_yaml(src);
        assert_eq!(
            v,
            json!({"title": "Note", "metadata": {"type": "memo", "pinned": true}, "labels": ["urgent", "triage"]})
        );
    }

    #[test]
    fn scalars_and_quotes() {
        let src = "a: \"quoted: colon\"\nb: 'it''s'\nc: 1.5\nd: null\ne: false\nf: bare words\n";
        let v = parse_yaml(src);
        assert_eq!(v, json!({"a": "quoted: colon", "b": "it's", "c": 1.5, "d": null, "e": false, "f": "bare words"}));
    }

    #[test]
    fn no_front_matter_is_all_body() {
        let (fm, body) = parse("just a note, no front matter");
        assert_eq!(fm, json!({}));
        assert_eq!(body, "just a note, no front matter");
    }

    #[test]
    fn block_seq_of_maps() {
        let src = "deps:\n  - id: t2\n    note: blocks\n  - id: t3\n";
        let v = parse_yaml(src);
        assert_eq!(v, json!({"deps": [{"id": "t2", "note": "blocks"}, {"id": "t3"}]}));
    }
}
