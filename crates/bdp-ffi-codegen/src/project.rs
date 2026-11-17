//! RawOp (front-end) → IR TraitModel: apply the projection rules.
//!
//! Rules (the canonical, flat, zero-hint projection — see ffi-projection-rules-draft.md):
//! - R1  a `Scope`-typed param is the implicit `&self` scope → dropped.
//! - R2  reads (`fn`) borrow `&T`; writes (`command`) own `T`; `name?` ⇒ `Option<…>`.
//! - R3  FLAT — every non-scope param is its own arg (no `{Op}Body` bundling; bundling is a
//!       hand-design choice, surfaced by the regen diff, not a canonical rule).
//! - R-name  params snake_cased; Rust keywords escaped (`type` → `type_`).

use crate::ir::{Op, Param, RustType, TraitModel};
use crate::parse::RawOp;
use crate::typemap::map_type;

/// Ops in the stable Core first-test subset, in emission order (reads before writes),
/// matching the hand-written trait's grouping so the diff isolates semantic deltas.
const ORDER: &[&str] = &["get", "list", "export", "create", "put", "patch", "delete"];

pub fn project(raw: &[RawOp]) -> TraitModel {
    let mut ops = Vec::new();
    for want in ORDER {
        if let Some(r) = raw.iter().find(|o| &o.name == want) {
            ops.push(project_op(r));
        }
    }
    TraitModel {
        trait_name: "BdpScope".to_string(),
        supertraits: vec!["Send".to_string(), "Sync".to_string()],
        ops,
    }
}

fn project_op(r: &RawOp) -> Op {
    let read = r.kind == "fn";
    let mut params = Vec::new();
    for p in &r.params {
        if p.lumen_ty.trim() == "Scope" {
            continue; // R1: scope → &self
        }
        let base = map_type(&p.lumen_ty, read); // R2
        let ty = if p.optional {
            format!("Option<{base}>")
        } else {
            base
        };
        params.push(Param {
            name: ident(&p.name),
            ty: RustType::new(ty),
        });
    }
    Op {
        name: r.name.clone(),
        primitive: r.primitive.clone(),
        mandatory: r.name == "get",
        params,
        ret: RustType::new(map_type(&r.ret, false)),
        rust_name: None,
    }
}

/// camelCase → snake_case, then escape Rust keywords.
fn ident(name: &str) -> String {
    let mut s = String::new();
    for (i, c) in name.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i != 0 {
                s.push('_');
            }
            s.push(c.to_ascii_lowercase());
        } else {
            s.push(c);
        }
    }
    const KW: &[&str] = &[
        "type", "ref", "match", "move", "self", "fn", "impl", "use", "as", "in", "let", "loop",
        "if", "else", "for", "while", "mut", "box", "dyn", "async", "await", "where", "struct",
        "enum", "trait", "return", "crate", "super", "mod", "pub", "const", "static",
    ];
    if KW.contains(&s.as_str()) {
        s.push('_');
    }
    s
}
