//! IR TraitModel → Rust `BdpScope` trait text, in the hand-written trait's own format
//! (doubled return, `capabilities()` first, `get` abstract / rest defaulted, `&self` scope),
//! so a diff against the hand-written trait isolates only the semantic deltas.

use crate::ir::TraitModel;

pub fn emit(m: &TraitModel) -> String {
    let mut s = String::new();
    s.push_str(&format!(
        "pub trait {}: {} {{\n",
        m.trait_name,
        m.supertraits.join(" + ")
    ));

    // capabilities() — discovery, not a bdp.primitive (no core.lumen op). Emitted specially;
    // its shape is HELD for Lydia's GAP 4 + Shelly's §8 Capabilities draft.
    s.push_str("    fn capabilities(&self) -> Vec<PrimitiveCapabilities>;\n\n");

    for op in &m.ops {
        let underscore = !op.mandatory; // defaulted bodies underscore their unused params
        let params: Vec<String> = op
            .params
            .iter()
            .map(|p| {
                let n = if underscore {
                    format!("_{}", p.name)
                } else {
                    p.name.clone()
                };
                format!("{}: {}", n, p.ty.as_str())
            })
            .collect();

        s.push_str("    async fn ");
        s.push_str(&op.name);
        s.push_str("(&self");
        if !params.is_empty() {
            s.push_str(", ");
            s.push_str(&params.join(", "));
        }
        s.push_str(")\n        -> Result<BdpResult<");
        s.push_str(op.ret.as_str());
        s.push_str(">, BdpError>");

        if op.mandatory {
            s.push_str(";\n\n");
        } else {
            s.push_str(" {\n        Ok(BdpResult::not_implemented())\n    }\n\n");
        }
    }

    s.push_str("}\n");
    s
}
