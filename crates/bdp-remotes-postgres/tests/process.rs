#![cfg(unix)]
// The consumer depends only on the wire contract, never the provider module.
use bdp_primitives::*;
use bdp_protocol::RemoteScope;
use serde_json::{json, Value as Json};
use tokio::process::Command;

fn provider() -> Command {
    let mut child = Command::new(env!("CARGO_BIN_EXE_bdp-remotes-postgres"));
    child
        .env_clear()
        .arg(std::env::var("BDP_REGISTRY_SOCKET").unwrap())
        .args(["postgres", "registry_child", "5432"]);
    child
}

async fn invoke(scope: &RemoteScope, name: &str, args: Json) -> Json {
    let op = ResourceId::head(
        Scope::This,
        Id(format!("sys/packages/remotes/{name}").into()),
    );
    let req = Request(RawJson(json!({"arguments":args}).to_string().into()));
    let result = scope.call(&op, req).await.unwrap().value.unwrap();
    let Outcome::Ok(CallValue::Reply(Reply(raw))) = result.outcome else {
        panic!("unexpected outcome: {:?}", result.outcome)
    };
    serde_json::from_slice(&raw.0).unwrap()
}

#[tokio::test]
#[ignore = "requires disposable database, see scripts/check-remotes-postgres.py"]
async fn private_process_registry() {
    let usp = RemoteScope::connect_usp(provider()).await.unwrap();
    let before = invoke(&usp, "snapshot", json!({})).await;
    assert_eq!(before["registry"]["remotes"], json!([]));
    let after = invoke(
        &usp,
        "apply",
        json!({"revision":before["revision"],"edit":{
            "kind":"add","remote":{"name":"west","destination":{"endpoint":{
                "uri":"https://example.org/tasks","protocol":"bdp","allowPlaintext":false
            }}},"makeDefault":{"kind":"user"}
        }}),
    )
    .await;
    assert_eq!(after["registry"]["userDefault"], "west");
    usp.close().await.unwrap();
    let stdio = RemoteScope::connect_stdio(provider()).await.unwrap();
    assert_eq!(invoke(&stdio, "snapshot", json!({})).await, after);
    stdio.close().await.unwrap();
}
