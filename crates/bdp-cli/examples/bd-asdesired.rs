//! Transitional loopback adapter for bd serve snapshots that implement package
//! calls but reflect only asbuilt. No simulated operations or local issue data.
use bdp_primitives::*;
use bdp_protocol::{testing::MembersScope, RemoteScope, Server};

struct Packages {
    declarations: MembersScope,
    upstream: RemoteScope,
    base: String,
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
    let members = serde_json::from_slice(&std::fs::read(file)?)?;
    let declarations = MembersScope::from_members(&members);
    let upstream = RemoteScope::connect(format!("http://127.0.0.1:{source}/v-bdp")).await
        .map_err(|e| anyhow::anyhow!("upstream discovery: {e:?}"))?;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    eprintln!("{} package operations on {} → bd serve on {source}", declarations.operations().len(), listener.local_addr()?);
    let upstream = upstream.with_call_provenance_header();
    let base = format!("http://{}", listener.local_addr()?);
    Server::new(Packages { declarations, upstream, base }).serve(listener).await?;
    Ok(())
}
