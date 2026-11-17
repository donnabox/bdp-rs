//! Lumen structural type text → Rust type: the canonical marshalling half of the projection.
//!
//! Interim coverage of the Core subset; gaps are marked TODO. The same lumen type strings
//! arrive from Rachel's `lumendoc --to ast` (`param.type` / `signature.return`), so this map
//! is unaffected by the front-end swap.

/// Map a lumen type to its Rust spelling. `borrow` adds `&` for reference-like params (reads).
pub fn map_type(lumen: &str, borrow: bool) -> String {
    let t = lumen.trim();

    // A stream `source<T>` → `Vec<T>` (a page/stream lowers to a Vec in the trait floor).
    if let Some(inner) = generic(t, "source") {
        return format!("Vec<{}>", map_type(&inner, false));
    }
    // Any reference `ref<_>` / `unpinned<_>` / `pinned<_>` → the resource identity.
    if is_ref_like(t) {
        return borrowed("ResourceId", borrow);
    }
    // A representation `rep<_>` → `Representation`.
    if generic(t, "rep").is_some() {
        return borrowed("Representation", borrow);
    }
    // Open record `{ ...: any }` — the firewalled domain payload.
    if t.starts_with('{') {
        return borrowed("Body", borrow); // TODO: confirm the serde-free open-record Rust type.
    }
    // Union `A | B` → a named 2-arm SUM type (Lydia ruling 2026-11-17): project BOTH arms,
    // never flatten (flattening `IdRoot | Id` to `Id` would drop the IdRoot prefix-mint arm).
    // Core's only case: `IdRoot | Id` → `RequestedId`.
    if t.contains('|') {
        // TODO: generalize union naming + emit `enum RequestedId { IdRoot(..), Id(..) }`.
        return borrowed("RequestedId", borrow);
    }
    borrowed(map_scalar(t), borrow)
}

/// Same-named Rust types in bdp-primitives, with the few renames.
fn map_scalar(t: &str) -> &str {
    match t {
        "selector" => "Selector",
        // Rev / JsonPatch / Metadata / PathString / PackageRef / Id / IdRoot / ReadRequest /
        // ListFilter / Page / ImportStrategy / ImportReport / ExportRecord / … pass through.
        _ => t,
    }
}

fn borrowed(name: &str, borrow: bool) -> String {
    if borrow && name != "bool" {
        format!("&{name}")
    } else {
        name.to_string()
    }
}

/// If `t` is `name<INNER>`, return INNER.
fn generic(t: &str, name: &str) -> Option<String> {
    let prefix = format!("{name}<");
    if t.starts_with(&prefix) && t.ends_with('>') {
        Some(t[prefix.len()..t.len() - 1].to_string())
    } else {
        None
    }
}

fn is_ref_like(t: &str) -> bool {
    t.starts_with("ref<") || t.starts_with("unpinned<") || t.starts_with("pinned<")
}
