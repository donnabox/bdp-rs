//! S1 — the operation table is GENERATED from the vendored spec, and this test is the generator.
//!
//! It reads `spec/openapi.v0.yaml`, checks the bytes against the pin, renders `src/table.rs`, and
//! fails if the checked-in file differs. `BDP_V0_REGEN=1` writes the rendering instead. Keeping the
//! YAML parser here, in a test, is what keeps it out of the build.

use std::fmt::Write as _;
use std::path::PathBuf;

use serde_yaml::Value;
use sha2::Digest;

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn pinned_sha() -> String {
    let pin = std::fs::read_to_string(crate_dir().join("spec/PIN")).unwrap();
    pin.lines()
        .find_map(|l| l.strip_prefix("sha256 "))
        .expect("spec/PIN has a sha256 line")
        .trim()
        .to_string()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Follow one local `$ref` (`#/a/b/c`), or return the node as is.
fn deref<'a>(root: &'a Value, node: &'a Value) -> &'a Value {
    let Some(r) = node.get("$ref").and_then(Value::as_str) else { return node };
    let mut cur = root;
    for seg in r.strip_prefix("#/").expect("only local $refs").split('/') {
        cur = cur.get(seg).unwrap_or_else(|| panic!("dangling $ref {r}"));
    }
    deref(root, cur)
}

fn shape_of(root: &Value, schema: Option<&Value>) -> &'static str {
    match schema.map(|s| deref(root, s)).and_then(|s| s.get("type")).and_then(Value::as_str) {
        Some("array") => "Shape::Array",
        _ => "Shape::Scalar",
    }
}

fn lit(s: &str) -> String {
    format!("{s:?}")
}

const METHODS: [&str; 5] = ["get", "post", "put", "patch", "delete"];

/// Render the table. Rows come in the spec's own order (path, then method as written), so a
/// re-vendor diffs as the spec did.
fn render(spec: &Value) -> (String, usize) {
    let mut rows = String::new();
    let mut n = 0;
    let paths = spec.get("paths").and_then(Value::as_mapping).expect("paths");
    for (path, item) in paths {
        let path = path.as_str().unwrap();
        let item = item.as_mapping().unwrap();
        let shared: Vec<&Value> = item
            .get("parameters")
            .and_then(Value::as_sequence)
            .map(|s| s.iter().collect())
            .unwrap_or_default();
        for (method, op) in item {
            let method = method.as_str().unwrap();
            if !METHODS.contains(&method) {
                continue;
            }
            let id = op.get("operationId").and_then(Value::as_str).expect("every operation has an id");
            n += 1;

            let mut params = String::new();
            let own: Vec<&Value> = op
                .get("parameters")
                .and_then(Value::as_sequence)
                .map(|s| s.iter().collect())
                .unwrap_or_default();
            for p in shared.iter().chain(own.iter()) {
                let p = deref(spec, p);
                let name = p.get("name").and_then(Value::as_str).unwrap();
                let loc = match p.get("in").and_then(Value::as_str).unwrap() {
                    "path" => "Loc::Path",
                    "query" => "Loc::Query",
                    "header" => "Loc::Header",
                    other => panic!("{id}: parameter location {other} is not mapped"),
                };
                let shape = shape_of(spec, p.get("schema"));
                writeln!(params, "            Param {{ name: {}, loc: {loc}, shape: {shape} }},", lit(name)).unwrap();
            }
            let has_body = match op.get("requestBody") {
                Some(rb) => {
                    let rb = deref(spec, rb);
                    let schema = rb
                        .get("content")
                        .and_then(|c| c.get("application/json"))
                        .and_then(|c| c.get("schema"))
                        .unwrap_or_else(|| panic!("{id}: request body is not application/json"));
                    let schema = deref(spec, schema);
                    assert_eq!(
                        schema.get("type").and_then(Value::as_str),
                        Some("object"),
                        "{id}: a body that is not a plain object has no members to fill by name"
                    );
                    if let Some(props) = schema.get("properties").and_then(Value::as_mapping) {
                        for (name, s) in props {
                            let shape = shape_of(spec, Some(s));
                            writeln!(
                                params,
                                "            Param {{ name: {}, loc: Loc::Body, shape: {shape} }},",
                                lit(name.as_str().unwrap())
                            )
                            .unwrap();
                        }
                    }
                    true
                }
                None => false,
            };

            let mut responses = String::new();
            let mut streaming = false;
            for (status, resp) in op.get("responses").and_then(Value::as_mapping).expect("responses") {
                let status: u16 = status.as_str().unwrap().parse().expect("numeric status");
                let resp = deref(spec, resp);
                if (200..300).contains(&status)
                    && resp.get("content").and_then(|c| c.get("text/event-stream")).is_some()
                {
                    streaming = true;
                }
                let codes: Vec<String> = resp
                    .get("x-bd-codes")
                    .and_then(Value::as_sequence)
                    .map(|s| s.iter().map(|c| lit(c.as_str().unwrap())).collect())
                    .unwrap_or_default();
                writeln!(responses, "            Resp {{ status: {status}, codes: &[{}] }},", codes.join(", ")).unwrap();
            }

            writeln!(rows, "    Op {{").unwrap();
            writeln!(rows, "        operation_id: {},", lit(id)).unwrap();
            writeln!(rows, "        method: {},", lit(&method.to_uppercase())).unwrap();
            writeln!(rows, "        path: {},", lit(path)).unwrap();
            writeln!(rows, "        has_body: {has_body},").unwrap();
            writeln!(rows, "        streaming: {streaming},").unwrap();
            writeln!(rows, "        params: &[\n{params}        ],").unwrap();
            writeln!(rows, "        responses: &[\n{responses}        ],").unwrap();
            writeln!(rows, "    }},").unwrap();
        }
    }
    let out = format!(
        "// @generated by crates/bdp-v0/tests/table.rs from spec/openapi.v0.yaml (see spec/PIN).\n\
         // Do not edit. Regenerate: BDP_V0_REGEN=1 cargo test -p bdp-v0 --test table\n\
         \n\
         use crate::{{Loc, Op, Param, Resp, Shape}};\n\
         \n\
         pub static OPERATIONS: &[Op] = &[\n{rows}];\n"
    );
    (out, n)
}

#[test]
fn table_is_generated_from_the_pinned_spec() {
    let bytes = std::fs::read(crate_dir().join("spec/openapi.v0.yaml")).unwrap();
    assert_eq!(
        hex(&sha2::Sha256::digest(&bytes)),
        pinned_sha(),
        "spec/openapi.v0.yaml does not match spec/PIN: re-vendor both together"
    );
    let spec: Value = serde_yaml::from_slice(&bytes).unwrap();
    let (rendered, n) = render(&spec);
    assert_eq!(n, 46, "bd's v0 surface at the pinned commit has exactly 46 operations");

    let target = crate_dir().join("src/table.rs");
    if std::env::var_os("BDP_V0_REGEN").is_some() {
        std::fs::write(&target, &rendered).unwrap();
        return;
    }
    let checked_in = std::fs::read_to_string(&target).unwrap_or_default();
    assert!(
        checked_in == rendered,
        "src/table.rs is stale against spec/openapi.v0.yaml; run BDP_V0_REGEN=1 cargo test -p bdp-v0 --test table"
    );
}

/// The checked-in table, read through the crate rather than as text: 46 rows, unique ids.
#[test]
fn table_golden_counts() {
    let ops = bdp_v0::OPERATIONS;
    assert_eq!(ops.len(), 46);
    let mut ids: Vec<&str> = ops.iter().map(|o| o.operation_id).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 46, "operationIds are unique");
    let streaming: Vec<&str> = ops.iter().filter(|o| o.streaming).map(|o| o.operation_id).collect();
    assert_eq!(streaming, ["watchEvents"], "watchEvents is the one streaming operation");
    let with_409 = ops.iter().filter(|o| o.responses.iter().any(|r| r.status == 409)).count();
    assert_eq!(with_409, 12, "12 of 46 operations declare a 409 (gastownhall/bdp#672)");
}

/// The speclet's no-tie-break claim, measured on the table: no operation has a parameter name in
/// two locations, so an argument name picks exactly one place.
#[test]
fn no_argument_name_has_two_locations() {
    for op in bdp_v0::OPERATIONS {
        let mut names: Vec<&str> = op.params.iter().map(|p| p.name).collect();
        names.sort();
        let before = names.len();
        names.dedup();
        assert_eq!(names.len(), before, "{}: a name appears in two locations", op.operation_id);
    }
}
