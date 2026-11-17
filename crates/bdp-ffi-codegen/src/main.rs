//! bdp-ffi-codegen — the Rust Service-FFI projection: core.lumen → `BdpScope` trait + dispatch.
//!
//! Acceptance test (ffi.md): regenerate the hand-written `BdpScope` trait *idiomatically*,
//! equal modulo whitespace, on the stable Core subset. The regen-and-diff IS the
//! projection-rule reconciliation (see RECONCILIATION.md).
//!
//! Pipeline: front-end → project (rules + type map) → emit. Two interchangeable front-ends
//! behind the IR seam:
//!   bdp-ffi-codegen <core.lumen>        interim source-text parser (zero-dep cross-check)
//!   bdp-ffi-codegen --ast <ast.json>    Rachel's canonical `lumendoc --to ast` JSON
//! `--list` prints the parsed op surface instead of emitting the trait.

#![allow(dead_code)]

mod ast;
mod emit;
mod ir;
mod parse;
mod project;
mod typemap;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let list_only = args.iter().any(|a| a == "--list");

    let ops = if let Some(pos) = args.iter().position(|a| a == "--ast") {
        let path = args.get(pos + 1).unwrap_or_else(|| {
            eprintln!("--ast needs an <ast.json> path");
            std::process::exit(2);
        });
        match ast::from_ast(&read(path)) {
            Ok(o) => o,
            Err(e) => {
                eprintln!("bdp-ffi-codegen: AST parse error: {e}");
                std::process::exit(1);
            }
        }
    } else {
        let path = args.iter().find(|a| !a.starts_with("--")).unwrap_or_else(|| {
            eprintln!("usage: bdp-ffi-codegen <core.lumen> | --ast <ast.json> [--list]");
            std::process::exit(2);
        });
        parse::parse(&read(path))
    };

    eprintln!("bdp-ffi-codegen: {} callable primitive decls", ops.len());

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
    print!("{}", emit::emit_dispatch(&model));
    eprintln!(
        "bdp-ffi-codegen: emitted trait {} with {} Core-subset ops (+ capabilities)",
        model.trait_name,
        model.ops.len()
    );
}

fn read(path: &str) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| {
        eprintln!("bdp-ffi-codegen: cannot read {path}: {e}");
        std::process::exit(1);
    })
}
