//! Interim front-end: parse callable primitive decls straight out of `core.lumen` source.
//!
//! Replaced by Rachel's structured `lumendoc --to ast` once it emits op params + return
//! (today the AST emits op decls bare — name/kind/span only). Produces RAW ops carrying
//! lumen type *strings*; the `project` step maps those to the Rust IR via the type map +
//! projection rules. The IR seam means swapping this for the AST doesn't touch the emitter.
//!
//! Limitation (acceptable for the interim): one param per source line, and a param type
//! must not contain a top-level comma (none of core.lumen's Core decls do). The real AST
//! removes this constraint.

#[derive(Debug, Clone)]
pub struct RawParam {
    pub name: String,
    pub lumen_ty: String,
    pub optional: bool,
}

#[derive(Debug, Clone)]
pub struct RawOp {
    pub name: String,
    /// "fn" (read) or "command" (write). The `idempotent`/effect modifier is dropped — it
    /// does not change the projection (reads vs writes key on this).
    pub kind: &'static str,
    /// The `/// bdp = { primitive = "X" }` marker value ("" if none precedes the decl).
    pub primitive: String,
    pub params: Vec<RawParam>,
    /// Lumen return type (text after `->`), e.g. "pinned<Resource>", "Rev".
    pub ret: String,
}

/// Parse all callable primitive decls (fn / command / idempotent command) from core.lumen.
pub fn parse(src: &str) -> Vec<RawOp> {
    let lines: Vec<&str> = src.lines().collect();
    let mut ops = Vec::new();
    let mut pending_primitive: Option<String> = None;
    let mut i = 0;
    while i < lines.len() {
        let t = lines[i].trim();

        if t.starts_with("/// bdp") {
            if let Some(p) = extract_primitive(t) {
                pending_primitive = Some(p);
            }
            i += 1;
            continue;
        }

        if let Some((kind, name, after_paren)) = detect_decl(t) {
            let primitive = pending_primitive.take().unwrap_or_default();
            let mut params = Vec::new();
            let mut ret = String::new();

            // Params may begin after '(' on the decl line and continue on following lines
            // until a line carrying ')'. The return type follows '->' on that line.
            let mut segment = after_paren;
            let mut j = i;
            loop {
                let seg = segment.trim();
                // Skip `///` / `//` lines ENTIRELY: doc comments contain parens and colons
                // ("(no rev yet)", "(or `?revision=`)") that must not be read as params or
                // as the closing `)`.
                let is_doc = seg.starts_with("///") || seg.starts_with("//");
                if !is_doc {
                    if let Some(close) = seg.find(')') {
                        push_params(&seg[..close], &mut params);
                        if let Some(arrow) = seg[close..].find("->") {
                            ret = seg[close + arrow + 2..].trim().to_string();
                        }
                        break;
                    }
                    push_params(seg, &mut params);
                }
                j += 1;
                if j >= lines.len() {
                    break;
                }
                segment = lines[j].trim().to_string();
            }
            ops.push(RawOp {
                name,
                kind,
                primitive,
                params,
                ret,
            });
            i = j + 1;
            continue;
        }

        i += 1;
    }
    ops
}

/// Append real params from a raw segment (skips `///` / `//` comment fragments and blanks).
fn push_params(segment: &str, out: &mut Vec<RawParam>) {
    for piece in segment.split(',') {
        let p = piece.trim();
        if p.is_empty() || p.starts_with("///") || p.starts_with("//") {
            continue;
        }
        // A param is `name: type` or `name?: type`. Split on the FIRST ':'.
        let Some((lhs, rhs)) = p.split_once(':') else {
            continue;
        };
        let lhs = lhs.trim();
        let optional = lhs.ends_with('?');
        let name = lhs.trim_end_matches('?').trim();
        // Guard: a param's lhs is a bare identifier. Anything else (a stray record interior
        // like `...` , a metadata fragment) is not a param.
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            continue;
        }
        out.push(RawParam {
            name: name.to_string(),
            lumen_ty: rhs.trim().to_string(),
            optional,
        });
    }
}

/// Detect a callable decl at the start of a (trimmed) line.
/// Returns (kind, name, text-after-`(`).
fn detect_decl(t: &str) -> Option<(&'static str, String, String)> {
    let mut s = t;
    for m in ["idempotent ", "safe ", "pure ", "atomic "] {
        if let Some(r) = s.strip_prefix(m) {
            s = r;
        }
    }
    let (kind, rest): (&'static str, &str) = if let Some(r) = s.strip_prefix("fn ") {
        ("fn", r)
    } else if let Some(r) = s.strip_prefix("command ") {
        ("command", r)
    } else {
        return None;
    };
    let paren = rest.find('(')?;
    let name = rest[..paren].trim().to_string();
    let first_ok = name
        .chars()
        .next()
        .map(|c| c.is_ascii_lowercase())
        .unwrap_or(false);
    if !first_ok || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    Some((kind, name, rest[paren + 1..].to_string()))
}

/// Extract the `primitive = "X"` value from a `/// bdp = { … }` marker line.
fn extract_primitive(t: &str) -> Option<String> {
    let key = "primitive = \"";
    let start = t.find(key)? + key.len();
    let end = t[start..].find('"')? + start;
    Some(t[start..end].to_string())
}
