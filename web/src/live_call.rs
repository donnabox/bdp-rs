// Browser connections never fall back to POST or dispatch through the sandbox.
impl Client<'_> {
    fn live_call(&mut self, visible: &Reflection, words: &[String]) -> Result<String> {
        use std::sync::OnceLock;
        static CAPS: OnceLock<jsonschema::Validator> = OnceLock::new();
        ensure!(
            CAPS.get_or_init(|| crate::create::compile("Capabilities"))
                .is_valid(&visible.caps)
                && visible.caps["scope"]["revisionModel"] == "versioned"
                && ["show", "list", "operations", "call"]
                    .iter()
                    .all(|k| visible.caps["intrinsics"][*k].is_object()),
            "Live commands require complete versioned reflection and Call support"
        );
        ensure!(
            ["requestMetadata", "replyMetadata"]
                .iter()
                .all(|k| visible.caps[*k].as_array().is_none_or(Vec::is_empty)),
            "Live commands with service metadata declarations are unsupported"
        );
        let call = visible.live_catalog()?.parse(words)?;
        ensure!(
            call.eval.is_none() && !call.long_output,
            "Unsupported live output option"
        );
        let mut candidates = visible.domains().filter(|r| r["id"]["id"] == call.address);
        let row = candidates
            .next()
            .ok_or_else(|| anyhow::anyhow!("No installed domain operation"))?;
        static OPERATION: OnceLock<jsonschema::Validator> = OnceLock::new();
        ensure!(
            candidates.next().is_none()
                && visible.binding(row).is_some()
                && OPERATION
                    .get_or_init(|| crate::create::compile("rep__model.Operation"))
                    .is_valid(row)
                && row["retired"] != true,
            "Unverified installed operation"
        );
        let body = &row["body"];
        ensure!(
            body["safe"] == true,
            "Live mode requires an explicitly safe operation"
        );
        let signature = &body["signature"];
        let mut names = std::collections::HashSet::new();
        for p in signature["parameters"].as_array().into_iter().flatten() {
            let name = p["name"].as_str().unwrap();
            ensure!(names.insert(name), "Ambiguous parameter");
            // Omitted required means required for operation inputs.
            let supplied = call.arguments.contains_key(name);
            ensure!(
                supplied || p["required"] == false || p.get("default").is_some(),
                "Missing required argument"
            );
            if supplied {
                ensure!(
                    p["metadata"].get("sensitive").is_none_or(|s| s == false)
                        && !matches!(
                            p["type"]["kind"].as_str(),
                            Some("sequence" | "seq" | "stream")
                        ),
                    "Argument cannot be sent in a live URL"
                );
            }
        }
        ensure!(
            call.arguments
                .keys()
                .all(|key| names.contains(key.as_str())),
            "Unknown argument"
        );
        let path = format!("/{}", id_path(&call.address).map_err(Refusal)?);
        ensure!(self.get(&path)? == *row, "Installed operation changed");
        let args = pct_encode(&Value::Object(call.arguments).to_string());
        let url = format!("{path}/-/call?bdp-args={args}");
        ensure!(url.len() <= 8192, "Live GET exceeds playground URL limit");
        let reply = self.exchange(&url, "json", None)?;
        self.unsettled = true;
        let raw = reply["body"].as_str().unwrap_or_default();
        let headers = &reply["headers"];
        let media = headers["Content-Type"]
            .as_str()
            .unwrap_or_default()
            .split(';')
            .next()
            .unwrap()
            .trim();
        ensure!(crate::unique_names(raw.as_bytes()), "Invalid JSON response");
        let result: Value = serde_json::from_str(raw)?;
        let status = reply["status"].as_u64().unwrap_or_default();
        if status >= 400 && media.eq_ignore_ascii_case("application/problem+json") {
            static PROBLEM: OnceLock<jsonschema::Validator> = OnceLock::new();
            ensure!(
                PROBLEM
                    .get_or_init(|| crate::create::compile("Problem"))
                    .is_valid(&result)
                    && result["status"] == status,
                "Invalid Call refusal"
            );
            self.unsettled = false;
            bail!("Call refused (HTTP {status})");
        }
        ensure!(
            media.eq_ignore_ascii_case("application/json"),
            "Expected JSON Outcome"
        );
        for key in ["bdp-call-id", "bdp-cause"] {
            let v = headers[key].as_str().unwrap_or_default();
            ensure!(
                v.is_ascii() && serde_json::from_str::<String>(v).is_ok_and(|s| !s.is_empty()),
                "Missing or invalid {key}. Check CORS exposed headers. Settlement unknown."
            );
        }
        static OUTCOME: OnceLock<jsonschema::Validator> = OnceLock::new();
        ensure!(
            OUTCOME
                .get_or_init(|| crate::create::compile("Outcome__any__any"))
                .is_valid(&result)
                && match result["kind"].as_str() {
                    Some("success" | "canceled") => status == 200,
                    Some("failure") => status == 409,
                    Some("fault") => status >= 400 && result["problem"]["status"] == status,
                    _ => false,
                },
            "Invalid GET Call Outcome"
        );
        self.unsettled = false;
        ensure!(status == 200, "Call failed (HTTP {status})");
        Ok(raw.to_owned())
    }
}
