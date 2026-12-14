//! Transitional loopback adapter for bd serve snapshots that implement package
//! calls but reflect only asbuilt. An optional live-route manifest enables
//! labeled request previews for additional declarations without handlers.
use std::collections::HashSet;
use bdp_primitives::*;
use bdp_protocol::{testing::MembersScope, RemoteScope, Server};

struct Packages {
    declarations: MembersScope,
    upstream: RemoteScope,
    base: String,
    previews: HashSet<String>,
}

impl BdpScope for Packages {
    fn capabilities(&self) -> Vec<PrimitiveCapabilities> {
        self.upstream.capabilities().into_iter().filter(|c| matches!(
            c, PrimitiveCapabilities::Get(_) | PrimitiveCapabilities::Call(_)
        )).collect()
    }

    fn scope_capabilities(&self) -> ScopeCapabilities {
        self.upstream.scope_capabilities()
    }

    fn operations(&self) -> Vec<OperationDecl> {
        self.declarations.operations()
    }

    fn types(&self) -> Vec<TypeDecl> {
        self.declarations.types()
    }

    async fn get(&self, id: &ResourceId, selector: Option<&Selector>) -> Result<BdpResult<Resource>, BdpError> {
        if id.id.0.trim_start_matches('/').starts_with("sys/") {
            return Err(BdpError::NotFound(id.clone()));
        }
        self.upstream.get(id, selector).await
    }

    async fn call(&self, op: &ResourceId, request: Request) -> Result<BdpResult<CallReply>, BdpError> {
        if !self.operations().iter().any(|d| d.call_address() == op.id.0.as_ref()) {
            return Err(BdpError::NotFound(op.clone()));
        }
        let address: &str = op.id.0.as_ref();
        if self.previews.contains(address) {
            let sent: serde_json::Value = serde_json::from_slice(&request.0 .0)
                .map_err(|e| BdpError::Backend(e.to_string()))?;
            let value = serde_json::json!({
                "previewOnly": true, "executed": false, "operation": address,
                "request": sent,
            });
            let raw = RawJson(serde_json::to_vec(&value).unwrap().into());
            return Ok(BdpResult::ok(CallReply::bare(Outcome::Ok(CallValue::Reply(Reply(raw))))));
        }
        // Keep intrinsic beads local, including mixed reads. Ordinary show
        // requests still exercise the native package handler.
        if op.id.0.as_ref() == "sys/packages/stdlib/show" {
            let args = bdp_protocol::stdlib::arguments(&request.0 .0).map_err(|e| *e.0)?;
            let local = args.get("refs").and_then(|v| v.as_array()).into_iter().flatten().any(|r| {
                let id = r.as_str().or_else(|| r["id"].as_str()).unwrap_or("").trim_start_matches('/');
                id.starts_with("sys/") || self.operations().iter().any(|d| d.member_name == id)
                    || self.types().iter().any(|d| d.member_name == id)
            });
            if local {
                let outcome = bdp_protocol::stdlib::answer(
                    self, &self.base, &|_, _| unreachable!("show never pages"), "stdlib/show", &request.0 .0,
                ).await.map_err(|e| *e.0)?;
                return Ok(BdpResult::ok(CallReply::bare(outcome)));
            }
        }
        self.upstream.call(op, request).await
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let file = args.next().ok_or_else(|| anyhow::anyhow!("expected members.json, upstream port and listen port"))?;
    let source: u16 = args.next().unwrap_or_default().parse()?;
    let port: u16 = args.next().unwrap_or_default().parse()?;
    let mut members: serde_json::Value = serde_json::from_slice(&std::fs::read(file)?)?;
    let mut previews = HashSet::new();
    if let Some(option) = args.next() {
        anyhow::ensure!(option == "--live-routes", "expected --live-routes <routes.json>");
        let manifest = args.next().ok_or_else(|| anyhow::anyhow!("expected a route manifest"))?;
        anyhow::ensure!(args.next().is_none(), "unexpected extra argument");
        let routes = serde_json::from_slice(&std::fs::read(manifest)?)?;
        previews = mark_previews(&mut members, routes)?;
    }
    bdp_cli::project::Catalog::from_members(&members)?;
    let declarations = MembersScope::from_members(&members);
    let upstream = RemoteScope::connect(format!("http://127.0.0.1:{source}/v-bdp")).await
        .map_err(|e| anyhow::anyhow!("upstream discovery: {e:?}"))?;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    eprintln!("{} package operations on {} → bd serve on {source}", declarations.operations().len(), listener.local_addr()?);
    let upstream = upstream.with_call_provenance_header();
    let base = format!("http://{}", listener.local_addr()?);
    Server::new(Packages { declarations, upstream, base, previews }).serve(listener).await?;
    Ok(())
}

/// An explicit allowlist keeps unimplemented operations away from bd. A live
/// handler's error is never retried as a preview.
fn mark_previews(members: &mut serde_json::Value, mut live: HashSet<String>) -> anyhow::Result<HashSet<String>> {
    let mut previews = HashSet::new();
    let list = members.as_array_mut().ok_or_else(|| anyhow::anyhow!("expected member beads"))?;
    for bead in list.iter_mut().filter(|m| m["type"] == "operation") {
        let body = &mut bead["body"];
        let path = body["memberName"].as_str().ok_or_else(|| anyhow::anyhow!("missing memberName"))?;
        if live.remove(path) { continue; }
        let about = body["about"].as_str().unwrap_or_default();
        body["about"] = format!("[Preview only] {about}").into();
        bead["metadata"]["playground"]["previewOnly"] = true.into();
        let address = bead["id"]["id"].as_str().ok_or_else(|| anyhow::anyhow!("missing address"))?;
        previews.insert(address.to_owned());
    }
    anyhow::ensure!(live.is_empty(), "unrecognized live routes: {live:?}");
    Ok(previews)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn only_live_addresses_reach_the_upstream() {
        let mut members = json!([
            {"id":{"id":"sys/packages/p/a"},"type":"operation","body":{"memberName":"p/a","about":"A"}},
            {"id":{"id":"sys/packages/p/b"},"type":"operation","body":{"memberName":"p/b","about":"B"}}
        ]);
        // Neither route exists upstream. The live one must propagate that
        // error, while the preview should return the unexecuted request.
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { Server::new(MembersScope::from_members(&json!([]))).serve(listener).await.unwrap() });
        let upstream = RemoteScope::connect(base.clone()).await.unwrap();
        let previews = mark_previews(&mut members, HashSet::from(["p/a".into()])).unwrap();
        assert_eq!(members[0]["body"]["about"], "A");
        assert_eq!(members[1]["body"]["about"], "[Preview only] B");
        assert_eq!(members[1]["metadata"]["playground"]["previewOnly"], true);
        let scope = Packages { declarations: MembersScope::from_members(&members), upstream, base, previews };
        let id = |path: &str| ResourceId::head(Scope::This, Id(path.into()));
        let request = || Request(RawJson(bytes::Bytes::from_static(br#"{"arguments":[],"idempotencyKey":"test"}"#)));
        let reply = scope.call(&id("sys/packages/p/b"), request()).await.unwrap().value.unwrap();
        let Outcome::Ok(CallValue::Reply(Reply(raw))) = reply.outcome else { panic!("missing preview") };
        let result: serde_json::Value = serde_json::from_slice(&raw.0).unwrap();
        assert_eq!(result["executed"], false);
        assert_eq!(result["request"]["idempotencyKey"], "test");
        let live = scope.call(&id("sys/packages/p/a"), request()).await;
        assert!(matches!(live, Err(_) | Ok(BdpResult { value: Some(CallReply { outcome: Outcome::Fault(_), .. }), .. })));
        assert!(mark_previews(&mut members, HashSet::from(["p/missing".into()])).is_err());
    }
}
