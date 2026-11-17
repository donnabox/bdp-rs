//! bdp-ffi-codegen — the Rust Service-FFI projection: core.lumen → `BdpScope` trait + dispatch.
//!
//! Acceptance test (ffi.md): regenerate the hand-written `BdpScope` trait *idiomatically*,
//! equal modulo whitespace, on the stable Core subset. The regen-and-diff IS the
//! projection-rule reconciliation.
//!
//! Pipeline: parse (interim source-text front-end) → project (rules + type map) → emit.
//! The IR seam lets the front-end swap to Rachel's `lumendoc --to ast` mechanically.

#![allow(dead_code)]

mod emit;
mod ir;
mod parse;
mod project;
mod typemap;

fn main() {
    let mut args = std::env::args().skip(1);
    let path = match args.next() {
        Some(p) => p,
        None => {
            eprintln!("usage: bdp-ffi-codegen <core.lumen> [--list]");
            std::process::exit(2);
        }
    };
    let list_only = args.any(|a| a == "--list");

    let src = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("bdp-ffi-codegen: cannot read {path}: {e}");
            std::process::exit(1);
        }
    };

    let ops = parse::parse(&src);
    eprintln!(
        "bdp-ffi-codegen: parsed {} callable primitive decls from {path}",
        ops.len()
    );

    if list_only {
        for op in &ops {
            let ps: Vec<String> = op
                .params
                .iter()
                .map(|p| format!("{}{}: {}", p.name, if p.optional { "?" } else { "" }, p.lumen_ty))
                .collect();
            println!("[{:>9}] {:<7} {}({}) -> {}", op.primitive, op.kind, op.name, ps.join(", "), op.ret);
        }
        return;
    }

    let model = project::project(&ops);
    print!("{}", emit::emit(&model));
    eprintln!(
        "bdp-ffi-codegen: emitted trait {} with {} Core-subset ops (+ capabilities)",
        model.trait_name,
        model.ops.len()
    );
}
