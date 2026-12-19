//! Read-only Studio tracker endpoint. Choose one team or one repository per process.
mod github;
mod linear;
use bdp_primitives::*;
use bdp_trackers::{Detail, Details, Tracker};
use serde_json::{json, Value};

fn fail(msg: &str) -> BdpError {
    BdpError::Backend(msg.into())
}

fn caps(max: u32) -> Vec<PrimitiveCapabilities> {
    vec![
        PrimitiveCapabilities::Get(GetCaps { selector: false }),
        PrimitiveCapabilities::List(ListCaps {
            conditions: vec![],
            selector: false,
            sort: false,
            max_limit: Some(max),
        }),
    ]
}
fn scope_caps() -> ScopeCapabilities {
    ScopeCapabilities {
        storage_classes: vec![StorageClass::Durable],
        revision_model: RevisionModel::Unversioned,
        id_model: IdModel::Permanent,
        aliases: None,
        body_form_spill: false,
    }
}

fn check_list(f: &Filter, s: Option<&Selector>, page: &Page, max: u32) -> Result<(), BdpError> {
    reject_unsupported_selector(SelectorSite::List, s, &caps(max))?;
    page.reject_from("list")?;
    if !f.0.is_empty() {
        return Err(BdpError::InvalidParameter { param: "where".into(), detail: "Filters unavailable".into() });
    }
    Ok(())
}

async fn serve(scope: impl BdpScope + 'static, port: u16, rc6: bool, rc7: bool) -> Result<(), Box<dyn std::error::Error>> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    let url = format!("http://{}", listener.local_addr()?);
    println!("Read-only tracker at {url}");
    bdp_protocol::Server::new(scope)
        .with_operations(std::env::var("BDP_OPERATIONS").as_deref() == Ok("1"))
        .with_standard_packages()
        .with_rc51(std::env::var("BDP_RC51").as_deref() == Ok("1"))
        .with_rc6(rc6)
        .with_rc7(rc7)
        .with_public_base(url)
        .serve(listener)
        .await?;
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let provider = args.next().unwrap_or_default();
    let rc6 = std::env::var("BDP_RC6").as_deref() == Ok("1");
    let mut args = args.peekable();
    let repository = if provider == "github" && args.peek().is_some_and(|s| s.contains('/')) {
        args.next()
    } else {
        None
    };
    let port = args.next().map(|s| s.parse::<u16>()).transpose()?;
    match provider.as_str() {
        "github" if args.next().is_none() => {
            let repo = repository.or_else(|| std::env::var("BDP_GITHUB_REPOSITORY").ok())
                .unwrap_or_else(|| "gastownhall/bdp".into());
            serve(Tracker::github(github::Github::new(&repo)?).with_details(), port.unwrap_or(47352), true, true).await
        }
        "linear" => {
            let key = std::env::var("LINEAR_API_KEY")
                .ok()
                .or_else(|| {
                    let path = std::env::var_os("LINEAR_KEY_FILE")?;
                    std::fs::read_to_string(path).ok()?.lines().find_map(|line| {
                        line.strip_prefix("LINEAR_API_KEY=").map(|s| s.trim().trim_matches(['\'', '"']).to_owned())
                    })
                })
                .ok_or("Set LINEAR_API_KEY or LINEAR_KEY_FILE")?;
            let source = linear::Linear::new(&key).await.map_err(|e| format!("{e:?}"))?;
            serve(Tracker::linear(source).with_details(), port.unwrap_or(47351), rc6, false).await
        }
        _ => Err("usage: tracker github [OWNER/REPO] [port] or tracker linear [port]".into()),
    }
}
