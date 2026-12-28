pub(crate) fn arguments(text: &[String], json: &[String]) -> Result<String, String> {
    let mut fields = Vec::new();
    for (inputs, typed) in [(text, false), (json, true)] {
        for input in inputs {
            let (name, value) = input.split_once('=').ok_or("expected name=value")?;
            let raw = if typed {
                serde_json::from_str::<&serde_json::value::RawValue>(value)
                    .map_err(|_| "--arg-json value is not JSON")?
                    .get()
                    .to_owned()
            } else {
                serde_json::Value::from(value).to_string()
            };
            fields.push(format!("{}:{raw}", serde_json::Value::from(name)));
        }
    }
    // Plan checks duplicate keys recursively before any JSON conversion.
    Ok(format!("{{{}}}", fields.join(",")))
}
