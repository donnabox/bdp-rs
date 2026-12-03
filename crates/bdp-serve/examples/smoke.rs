//! End-to-end smoke: drive a RUNNING `bdp-serve` over HTTP with the real `RemoteScope` client
//! (no hand-crafted wire bytes — the client serializes from the producer's own types). Proves the
//! full path RemoteScope → HTTP → Server → PgScope → postgres on the standalone binary.
//!
//! Usage: start `bdp-serve` (see crate RUN.md), then `cargo run -p bdp-serve --example smoke`.
//!   BDP_SMOKE_ADDR  server address (default 127.0.0.1:18080)

use std::sync::Arc;

use bdp_primitives as p;
use bdp_primitives::BdpScope;
use bdp_protocol::RemoteScope;
use bytes::Bytes;

fn body(kind: &str, props: &str) -> p::CreateBody {
    p::CreateBody {
        kind: p::Kind(Arc::from(kind)),
        r#type: p::ResourceId::head(p::Scope::This, p::Id(Arc::from("BeadType/task"))),
        properties: p::RawJson(Bytes::copy_from_slice(props.as_bytes())),
        metadata: p::RawJson(Bytes::new()),
    }
}
fn rid(id: &str) -> p::ResourceId {
    p::ResourceId::head(p::Scope::This, p::Id(Arc::from(id)))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let addr = std::env::var("BDP_SMOKE_ADDR").unwrap_or_else(|_| "127.0.0.1:18080".to_string());
    let id = format!("polly-smoke-{}", std::process::id());

    let remote = RemoteScope::connect(addr.clone())
        .await
        .map_err(|e| format!("connect {addr}: {e:?}"))?;

    // CREATE
    let c = remote
        .create(Some(p::Id(Arc::from(id.as_str()))), body("task", r#"{"title":"polly smoke"}"#))
        .await
        .map_err(|e| format!("create: {e:?}"))?;
    let cref = c.value.as_ref().ok_or("create returned no ref")?;
    assert_eq!(cref.id.0.as_ref(), id, "create echoes proposed id");
    assert!(cref.rev.is_some(), "create returns a pinned ref (minted rev)");
    println!("CREATE ok: {} @ rev {:?}", cref.id.0, cref.rev);

    // GET
    let got = remote.get(&rid(&id), None).await.map_err(|e| format!("get: {e:?}"))?;
    assert!(got.value.is_some(), "get returns the live handle");
    println!("GET ok: value present");

    // CREATE same id → AlreadyExists (existence conflict, its own code)
    let dup = remote.create(Some(p::Id(Arc::from(id.as_str()))), body("task", "{}")).await;
    assert!(matches!(dup, Err(p::BdpError::AlreadyExists(_))), "re-create → AlreadyExists, got {dup:?}");
    println!("CREATE-dup ok: AlreadyExists");

    // DELETE then GET → Erased tombstone (BDP soft-delete: a deleted resource is an explicit
    // `Erased` state, distinct from a never-existed `NotFound`). This is the pg/spec behavior;
    // an in-mem stub that collapses delete to NotFound is the simplification, not this.
    remote.delete(rid(&id), None).await.map_err(|e| format!("delete: {e:?}"))?;
    let after = remote.get(&rid(&id), None).await;
    assert!(matches!(after, Err(p::BdpError::Erased { .. })), "post-delete get → Erased, got {after:?}");
    println!("DELETE ok: Erased tombstone");

    println!("SMOKE PASS (RemoteScope -> bdp-serve -> postgres)");
    Ok(())
}
