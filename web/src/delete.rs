{
let mut fields = guard.fields()?;
            fields.push(format!(r#""dryRun":{}"#, dry_run.unwrap_or(true)));
            if let Some(value) = cascade {
                fields.push(format!(r#""cascade":{value}"#));
            }
            if let Some(token) = if_affected {
                if true {
                    return Err(Refusal("--if-affected unavailable on this Delete".into()).into());
                }
                fields.push(format!(
                    r#""ifAffected":{}"#,
                    serde_json::to_string(&token)?
                ));
            }
            let raw = format!("{{{}}}", fields.join(","));
serde_json::from_str::<Value>(&raw)?
}