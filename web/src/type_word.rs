// The playground catalog is complete and unpaged. Keep wire identities exact.
fn type_word(
    word: &str,
    authority: Option<&Value>,
    packages: &[Value],
    rows: &[Value],
) -> Result<String> {
    let bound = word.split_once('/').and_then(|(p, key)| {
        packages
            .iter()
            .find(|r| r["body"]["name"] == p)
            .map(|r| (&r["body"], key))
    });
    let mut found = std::collections::BTreeMap::new();
    for row in rows {
        if row["type"] != "BeadType" {
            continue;
        }
        let b = &row["body"];
        let Some(id) = row["id"]["id"].as_str() else {
            continue;
        };
        let Some(member) = b["memberName"].as_str() else {
            continue;
        };
        let Some(owner) = b["packageAuthority"].as_str() else {
            continue;
        };
        let dashed = crate::project::type_path(member);
        let matches = |key: &str| key == member || key == dashed;
        let (priority, value) = if let Some(a) = authority {
            if a != owner || !matches(word) {
                continue;
            }
            (0, member)
        } else if word == id {
            return Ok(id.into());
        } else if let Some((pkg, key)) = bound {
            if pkg["packageAuthority"] != owner
                || !matches(key)
                || pkg["members"][member]["id"] != id
            {
                continue;
            }
            (1, id)
        } else if crate::project::type_path(id) == word {
            (2, id)
        } else if matches(word)
            || [member, dashed.as_str()]
                .iter()
                .any(|v| v.strip_suffix(word).is_some_and(|p| p.ends_with('/')))
        {
            (3, member)
        } else {
            continue;
        };
        found.insert((priority, owner, member), value);
    }
    let mut it = found.into_iter();
    let Some(((rank, _, _), value)) = it.next() else {
        bail!("Unknown type {word}. Run bdp types to see installed types.")
    };
    ensure!(
        !it.any(|((r, _, _), _)| r == rank),
        "Ambiguous type {word}. Use an installed type ID."
    );
    Ok(value.into())
}
