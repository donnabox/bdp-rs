use serde_json::Value;
const CONTRACT: &str = include_str!("contract.json");
pub(super) fn compile(key: &str) -> jsonschema::Validator {
    let mut schema: Value = serde_json::from_str(CONTRACT).expect("embedded RC8.1.3 contract");
    schema["$ref"] = Value::String(format!("#/$defs/core.{key}"));
    // Request includes CallerPrincipal.id. The AbsoluteUri scheme
    // pattern alone does not validate the remainder of the URI.
    jsonschema::options()
        .should_validate_formats(key == "Request")
        .build(&schema)
        .expect("embedded Core declaration")
}
