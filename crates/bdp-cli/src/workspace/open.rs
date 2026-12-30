//! Admission for a dedicated, uncompacted, single-type workspace.
use super::*;
use anyhow::{Result, ensure};
use bdp_protocol::rc811::catalog::protected::{Context, matches_record, protected};
use std::{io::Read, path::Path};

/// Local operator inputs only. No document lookup through the service.
/// Read once and bind the exact bytes before connecting to storage.
pub fn documents(directory: &Path, digest: &str) -> Result<Installation> {
    checked_documents(directory, digest, None)
}

pub fn checked_documents(
    directory: &Path,
    digest: &str,
    graph: Option<&str>,
) -> Result<Installation> {
    let read = |name: &str| -> Result<String> {
        let path = directory.join(name);
        ensure!(
            path.symlink_metadata()?.is_file(),
            "expected a regular file"
        );
        let mut bytes = String::new();
        std::fs::File::open(path)?
            .take(1_048_577)
            .read_to_string(&mut bytes)?;
        ensure!(bytes.len() <= 1_048_576, "oversize document");
        Ok(bytes)
    };
    if let Some(pin) = graph {
        let bound = bdp_protocol::rc811::catalog::graph::Graph::bind(
            &read("model.md")?,
            &read("core.md")?,
            &read("extension.md")?,
            digest,
            pin,
        )
        .map_err(anyhow::Error::msg)?;
        return Ok(Installation::graph_preview(bound));
    }
    Installation::bind(
        &read("model.md")?,
        &read("core.md")?,
        &read("extension.md")?,
        digest,
    )
    .map_err(anyhow::Error::msg)
}

/// Consume the connection so a failed opening always drops the writer.
/// The caller must still serialize mutation plans inside the service.
pub async fn admit(mut store: PgScope, c: &Installation, initialize: bool) -> Result<PgScope> {
    let storage = |e: BdpError| anyhow::anyhow!("{e:?}");
    store.claim_workspace().await.map_err(storage)?;
    let records: Vec<_> = c.points().values().filter(|r| protected(r)).collect();
    ensure!(records.len() == 6, "incomplete installation");
    store
        .bind_catalog(c.fingerprint(), initialize, &records)
        .await
        .map_err(storage)?;
    let cut = store.journal().await.map_err(storage)?;
    ensure!(cut.trace.pending().is_none(), "unsettled invocation");
    for r in &cut.revisions {
        let v: Value = serde_json::from_str(&r.representation)?;
        if let Some(template) = c.points().get(&r.id) {
            ensure!(
                protected(template)
                    && r.operation == "create"
                    && matches_record(template, &v, Context::Point),
                "incompatible protected revision"
            );
            continue;
        }
        if c.graph_only() {
            ensure!(
                r.id != "sys" && !r.id.starts_with("sys/"),
                "unexpected system record"
            );
            continue;
        }
        ensure!(
            compatible(c, &v, r.operation == "delete"),
            "incompatible workspace revision"
        );
    }
    if c.graph_only() {
        super::graph::present(c, cut, super::graph::At::Commit)
            .map_err(|_| anyhow::anyhow!("incompatible graph journal"))?;
    }
    Ok(store)
}

fn compatible(c: &Installation, v: &Value, retired: bool) -> bool {
    v["id"]["id"]
        .as_str()
        .is_some_and(|s| !s.is_empty() && s != "sys" && !s.starts_with("sys/"))
        && v["type"] == c.member()
        && v["authority"] == c.authority()
        && v.get("metadata").is_none_or(Value::is_object)
        && if retired {
            v["retired"] == true && v.get("body").is_some_and(Value::is_null)
        } else {
            v.get("retired").is_none() && c.accepts(&v["body"])
        }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    #[ignore = "requires BDP_DOCUMENTS and disposable BDP_PG"]
    async fn operator_binding() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        let docs = std::path::PathBuf::from(std::env::var("BDP_DOCUMENTS").unwrap());
        for name in ["model.md", "core.md"] {
            std::fs::copy(docs.join(name), dir.join(name)).unwrap();
        }
        let digest = "a7cad3d8065c32ddc10455d7e5164d34755896cd6750e5b832e212073f716451";
        assert!(documents(&dir, digest).is_err());
        std::fs::write(dir.join("extension.md"), crate::workspace::tests::DOC).unwrap();
        let c = documents(&dir, digest).unwrap();
        std::fs::write(
            dir.join("extension.md"),
            format!("{}\n", crate::workspace::tests::DOC),
        )
        .unwrap();
        assert!(documents(&dir, digest).is_err());
        std::fs::remove_dir_all(dir).unwrap();

        let conn = std::env::var("BDP_PG").unwrap();
        let name = uuid::Uuid::new_v4().to_string();
        let connect = || PgScope::connect(&conn, name.clone());
        assert!(admit(connect().await.unwrap(), &c, false).await.is_err());
        let store = admit(connect().await.unwrap(), &c, true).await.unwrap();
        assert!(admit(connect().await.unwrap(), &c, false).await.is_err());
        let v = json!({"id":{"id":"a"},"authority":c.authority(),"type":"Bin","body":{"rack":"A"}});
        assert!(compatible(&c, &v, false));
        for (key, value) in [
            ("id", json!({"id":"sys/a"})),
            ("type", json!("Other")),
            ("authority", Value::Null),
            ("body", json!({})),
        ] {
            let mut bad = v.clone();
            bad[key] = value;
            assert!(!compatible(&c, &bad, false));
        }
        drop(store);
    }
}

#[cfg(test)]
#[test]
#[ignore = "requires separately pinned operator graph documents and startup catalog"]
fn isolated_graph_profile() {
    let dir = std::path::PathBuf::from(std::env::var_os("BDP_DOCUMENTS").unwrap());
    let document = std::env::var("BDP_DOCUMENT_SHA256").unwrap();
    let catalog = std::env::var("BDP_CATALOG_SHA256").unwrap();
    assert!(documents(&dir, &document).is_err());
    assert!(checked_documents(&dir, &document, Some(&document)).is_err());
    let c = checked_documents(&dir, &document, Some(&catalog)).unwrap();
    assert!(c.graph_only());
    assert_eq!(c.fingerprint(), catalog);
    assert!(!c.accepts(&serde_json::json!({})));
    assert_eq!(c.points().values().filter(|r| protected(r)).count(), 6);
}
