//! Canonical front-end: adapt Rachel's structured `lumendoc --to ast` JSON → RawOp.
//!
//! Field map (Rachel, 2026-11-17): `signature.params[]` (source order), `param.type` → `lumen_ty`,
//! `param.optional` → `optional`, `signature.return` → `ret`. Primitive name ← the decl name
//! (== `bdp.primitive` for Core). Gate on `signature` presence (omitted on record/type decls).
//!
//! This is the maintained front-end; `parse` (interim source-text) is kept as a zero-dependency
//! cross-check. Both feed the same RawOp, so the IR/emitter/diff are identical either way.

use crate::parse::{RawOp, RawParam};
use serde::Deserialize;

#[derive(Deserialize)]
struct Ast {
    #[serde(default)]
    items: Vec<Item>,
}

#[derive(Deserialize)]
struct Item {
    kind: String,
    #[serde(rename = "declKind", default)]
    decl_kind: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    signature: Option<Sig>,
}

#[derive(Deserialize)]
struct Sig {
    #[serde(default)]
    params: Vec<P>,
    #[serde(rename = "return", default)]
    ret: String,
}

#[derive(Deserialize)]
struct P {
    name: String,
    #[serde(default)]
    optional: bool,
    #[serde(rename = "type", default)]
    ty: String,
}

/// Parse `lumendoc --to ast` JSON into RawOps (callable decls carrying a signature).
pub fn from_ast(json: &str) -> Result<Vec<RawOp>, String> {
    let ast: Ast = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let mut ops = Vec::new();
    for it in ast.items {
        if it.kind != "declaration" {
            continue;
        }
        let Some(sig) = it.signature else { continue };
        // The `idempotent`/effect modifier is carried in declKind text; reads vs writes key on fn/command.
        let kind = if it.decl_kind.starts_with("fn") {
            "fn"
        } else if it.decl_kind.contains("command") {
            "command"
        } else {
            continue; // not a callable decl
        };
        let params = sig
            .params
            .into_iter()
            .map(|p| RawParam {
                name: p.name,
                lumen_ty: p.ty,
                optional: p.optional,
            })
            .collect();
        ops.push(RawOp {
            name: it.name.clone(),
            kind,
            primitive: it.name, // == bdp.primitive for Core; refine from the docBlock if they diverge
            params,
            ret: sig.ret,
        });
    }
    Ok(ops)
}
