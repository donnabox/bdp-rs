// Fixed, complete playground inventory. Project the selected descriptor,
// never the fields of an instance or a guessed type derived from its ID.
fn write_flags(
    row: &Value,
    reserved: &std::collections::BTreeSet<String>,
) -> std::collections::BTreeMap<String, Option<(String, String, bool)>> {
    let mut flags = std::collections::BTreeMap::new();
    for p in row["body"]["bodySchema"]["properties"]
        .as_array()
        .into_iter()
        .flatten()
    {
        if p.get("access").is_some() || p["type"]["kind"] != "scalar" {
            continue;
        }
        let Some(key) = p["name"].as_str() else {
            continue;
        };
        let Some(kind @ ("string" | "bool")) = p["type"]["of"].as_str() else {
            continue;
        };
        let hint = &p["metadata"]["extern.cli"];
        if hint["hidden"] == true {
            continue;
        }
        let name = hint["flag"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| crate::project::dashed(key));
        for flag in std::iter::once(name).chain(
            hint["aliases"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned),
        ) {
            if reserved.contains(&flag) || flag.is_empty() {
                continue;
            }
            flags.entry(flag).and_modify(|v| *v = None).or_insert(Some((
                key.into(),
                kind.into(),
                p["required"] == true,
            )));
        }
    }
    flags
}
impl Client<'_> {
    fn project_write(
        &mut self,
        words: &[String],
    ) -> Result<(Vec<String>, String, Option<(Reflection, Value)>)> {
        let verb = &words[0];
        let cmd = Command::command();
        let sub = cmd.find_subcommand(verb).unwrap();
        let mut reserved = std::collections::BTreeSet::from_iter(
            [
                "help",
                "select",
                "output-format",
                "actor",
                "actor-id",
                "provenance",
            ]
            .map(String::from),
        );
        for arg in sub.get_arguments() {
            if let Some(name) = arg.get_long() {
                reserved.insert(name.into());
            }
        }
        let help = words.iter().any(|x| x == "--help" || x == "-h");
        let mut base = vec![verb.clone()];
        let mut props = vec![];
        let mut it = words.iter().skip(1);
        while let Some(w) = it.next() {
            if w == "--" {
                base.push(w.clone());
                base.extend(it.cloned());
                break;
            }
            if w == "--help" || w == "-h" {
                continue;
            }
            let Some(opt) = w.strip_prefix("--") else {
                base.push(w.clone());
                continue;
            };
            let (flag, inline) = opt
                .split_once('=')
                .map_or((opt, None), |(k, v)| (k, Some(v)));
            if reserved.contains(flag) {
                base.push(w.clone());
                continue;
            }
            let value = match inline {
                Some(v) => v.to_owned(),
                None => it
                    .next()
                    .filter(|s| !s.starts_with("--"))
                    .ok_or_else(|| anyhow::anyhow!("--{flag} requires a value"))?
                    .clone(),
            };
            props.push((flag, value));
        }
        if props.is_empty() && (!help || base.len() == 1) {
            return Ok((words.to_vec(), String::new(), None));
        }
        let mut matches = sub.clone().try_get_matches_from(base.iter())?;
        let reflection = self.catalog()?;
        let mut word = matches.remove_one::<String>("name");
        let mut authority = matches.remove_one::<String>("authority").map(Value::String);
        if word.is_none() && verb == "update" {
            let id = matches
                .remove_one::<String>("id")
                .or_else(|| matches.remove_one::<String>("target"))
                .ok_or_else(|| anyhow::anyhow!("Missing update target"))?;
            let (id, pin) = reference(id)?;
            ensure!(pin.is_none(), "Use an unpinned target and --if-revision");
            let current = self.get(&format!("/{}", id_path(&id).map_err(Refusal)?))?;
            word = current["type"].as_str().map(String::from);
            ensure!(
                authority
                    .as_ref()
                    .is_none_or(|v| v == &current["authority"]),
                "Target authority mismatch"
            );
            authority = current.get("authority").cloned();
        }
        let word = word.ok_or_else(|| {
            anyhow::anyhow!("Use --type to select a declared type for property flags")
        })?;
        let inventory = self.get("/-/types")?;
        let rows = inventory
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("Incomplete types"))?;
        let selected = type_word(&word, authority.as_ref(), &reflection.packages, rows)?;
        let row = rows
            .iter()
            .find(|r| {
                r["type"] == "BeadType"
                    && (r["id"]["id"] == selected || r["body"]["memberName"] == selected)
                    && authority
                        .as_ref()
                        .is_none_or(|a| a == &r["body"]["packageAuthority"])
            })
            .ok_or_else(|| anyhow::anyhow!("Unknown type"))?;
        let flags = write_flags(row, &reserved);
        if help {
            let mut extra = format!(
                "\nProperty flags for {}\n",
                row["body"]["memberName"].as_str().unwrap()
            );
            for (flag, entry) in flags {
                if let Some((_, kind, required)) = entry {
                    let label = if kind == "bool" { "true|false" } else { "text" };
                    let suffix = if verb == "create" && required {
                        " (required)"
                    } else {
                        ""
                    };
                    extra.push_str(&format!("      --{flag} <{label}>{suffix}\n"));
                }
            }
            extra.push_str("Use --set-property for keys that collide with built-in options.\n");
            return Ok((vec![verb.clone(), "--help".into()], extra, None));
        }
        for (flag, raw) in props {
            let (key, kind, _) = flags.get(flag).and_then(Option::as_ref).ok_or_else(|| {
                anyhow::anyhow!("No unambiguous writable --{flag} on {word}. Try --help.")
            })?;
            let val = if kind == "bool" {
                ensure!(
                    matches!(raw.as_str(), "true" | "false"),
                    "--{flag} expects true or false"
                );
                raw
            } else {
                serde_json::to_string(&raw)?
            };
            base.push(format!("--set-property={key}={val}"));
        }
        Ok((base, String::new(), Some((reflection, inventory))))
    }
}
