use super::*;

struct Source(Vec<Value>);

fn local(key: &str) -> ResourceId {
    ResourceId::head(Scope::This, Id(key.into()))
}

fn resource(row: &Value) -> Resource {
    Rep {
        id: local(row["id"].as_str().unwrap()),
        r#type: Kind("issue".into()),
        body: raw(row),
        authority: None,
        storage_class: Some(StorageClass::Durable),
        provenance: None,
        metadata: None,
        created_at: None,
        retired: None,
    }
}

impl BdpScope for Source {
    fn capabilities(&self) -> Vec<PrimitiveCapabilities> {
        vec![
            PrimitiveCapabilities::Get(GetCaps { selector: false }),
            PrimitiveCapabilities::List(ListCaps {
                conditions: vec![],
                selector: false,
                sort: false,
                max_limit: Some(1),
            }),
        ]
    }
    fn scope_capabilities(&self) -> ScopeCapabilities {
        bdp_inmem::InMemScope::new("test").scope_capabilities()
    }
    async fn get(&self, id: &ResourceId, _: Option<&Selector>) -> Result<BdpResult<Resource>, BdpError> {
        let row = self
            .0
            .iter()
            .find(|row| row["id"] == id.id.0.as_ref() || row["identifier"] == id.id.0.as_ref())
            .ok_or_else(|| BdpError::NotFound(id.clone()))?;
        Ok(BdpResult::ok(resource(row)))
    }
    async fn list(
        &self,
        _: &Filter,
        _: Option<&Selector>,
        page: Page,
    ) -> Result<BdpResult<Vec<Resource>>, BdpError> {
        let n = page.after.map(|c| c.0[0] as usize).unwrap_or(0);
        let cursor = (n + 1 < self.0.len()).then(|| Cursor(vec![(n + 1) as u8].into()));
        Ok(BdpResult::ok(vec![resource(&self.0[n])]).with_protocol(ProtocolMeta { cursor, ..Default::default() }))
    }
}

impl Details for Source {
    async fn details(&self, id: String, kind: Detail) -> Result<Vec<Value>, BdpError> {
        match kind {
            Detail::Comments => Ok(vec![json!({"body":"test"})]),
            Detail::Children => Ok(vec![self.0[1].clone()]),
            _ => {
                let n = self.0.iter().position(|r| r["id"] == id).unwrap();
                let step = if kind == Detail::Blockers { 1 } else { self.0.len() - 1 };
                Ok(vec![self.0[(n + step) % self.0.len()].clone()])
            }
        }
    }
}

impl Tracker<Source> {
    async fn run(&self, name: &str, args: Value) -> Value {

        self.invoke(
            &local(&format!("sys/packages/{}/{name}", self.package)),
            Request(raw(&json!({"arguments":args}))),
        )
        .await
        .unwrap()
    }
}

#[tokio::test]
async fn github_skips_pull_requests_and_follows_pages() {
    let t = Tracker::github(Source(vec![
        json!({"id":"1","number":1,"title":"Ignored","pull_request":{}}),
        json!({"id":"2","number":2,"title":"Search Index","labels":[{"name":"bug"}],"state":"open","updated_at":"2020-01-01T00:00:00Z","issue_dependencies_summary":{"blocked_by":1}}),
        json!({"id":"3","number":3,"title":"search  INDEX","labels":["bug","docs"],"assignees":[{"login":"Alice"}],"state":"open","updated_at":"2099-01-01T00:00:00Z","issue_dependencies_summary":{"blocked_by":0}}),
    ]));
    assert_eq!(t.run("status", json!({})).await, json!({"byStatus":{"open":2},"total":2,"ready":1,"blocked":1}));
    assert_eq!(t.run("ready", json!({"assignee":"alice"})).await["items"][0]["id"]["id"], "issue/3");
    assert_eq!(t.run("blocked", json!({})).await["items"][0]["id"]["id"], "issue/2");
    assert_eq!(t.run("stale", json!({"days":90})).await["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        t.run("labelListAll", json!({})).await,
        json!([{"label":"bug","count":2},{"label":"docs","count":1}])
    );
    assert_eq!(t.run("findDuplicates", json!({})).await[0]["ids"], json!(["issue/2", "issue/3"]));
    assert_eq!(t.run("search", json!({"text":"index","limit":1})).await["items"].as_array().unwrap().len(), 1);
    assert_eq!(t.run("search", json!({"text":"INDEX","limit":0})).await["items"].as_array().unwrap().len(), 2);
    assert!(!t.operations().iter().any(|o| o.member_name.ends_with("comments")));
}

#[tokio::test]
async fn linear_distinguishes_backlog_started_snoozed_and_done() {
    let rows = ["unstarted", "started", "unstarted", "completed", "backlog"]
        .into_iter()
        .enumerate()
        .map(|(i, ty)| {
            json!({"id":i.to_string(),"identifier":format!("TEAM-{i}"),"state":{"type":ty,"name":ty},"priority":1,
               "snoozedUntilAt":(i==2).then_some("2099-01-01T00:00:00Z"),"hasActiveBlocker":i==1||i==3,
               "labels":[{"name":"test"}]})
        })
        .collect();
    let t = Tracker::linear(Source(rows)).with_details();
    assert_eq!(t.run("readyCount", json!({"label":"Test"})).await, 1);
    assert_eq!(t.run("status", json!({})).await["blocked"], 1);
    assert_eq!(t.run("state", json!({"id":"TEAM-1","dimension":"priority"})).await, 1);
    assert_eq!(t.run("labelList", json!({"id":"TEAM-2"})).await, json!(["test"]));
    assert_eq!(t.run("comments", json!({"id":"TEAM-1"})).await[0]["body"], "test");
    assert_eq!(t.run("children", json!({"parent":"TEAM-0"})).await[0]["id"], "1");
    assert_eq!(t.run("depCount", json!({"id":"TEAM-0","direction":"both"})).await, 2);
    assert_eq!(t.run("depList", json!({"id":"TEAM-0","direction":"up"})).await[0]["from"], "4");
    assert_eq!(t.run("depTree", json!({"id":"TEAM-0","depth":10})).await.as_array().unwrap().len(), 5);
    assert_eq!(t.run("depTree", json!({"id":"TEAM-0","depth":1})).await.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn malformed_calls_are_refused_before_source_access() {
    let tracker = Tracker::github(Source(vec![]));
    for args in [
        json!({}),
        json!({"unknown":1}),
        json!({"text":true}),
        json!({"text":null}),
        json!({"text":"x","limit":-2}),
    ] {
        let result =
            tracker.invoke(&local("sys/packages/github/search"), Request(raw(&json!({"arguments":args})))).await;
        assert!(matches!(result, Err(BdpError::InvalidParameter { .. })));
    }
}

#[tokio::test]
async fn installed_core_reads_all_pages_but_never_exposes_tracker_writes() {
    use bdp_protocol::http::HttpRequest;
    for (name, id) in [("github", "956"), ("linear", "BDP-1")] {
        let rows = Source(vec![json!({"id":id,"title":"tracker-probe"}), json!({"id":"957"})]);
        let id = if name == "github" { "issue/956" } else { id };
        let tracker = if name == "github" {
            Tracker::github(rows)
        } else {
            Tracker::linear(rows)
        };
        let server = bdp_protocol::Server::new(tracker).with_rc6(true);
        let send = |path: String, args: Option<Value>| {
            server.handle(HttpRequest {
                method: if args.is_some() { "POST" } else { "GET" }.into(),
                raw_path: path.clone(),
                path,
                query: Default::default(),
                headers: vec![("Content-Type".into(), "application/json".into())],
                body: args
                    .map(|a| {
                        json!({"arguments":a,"idempotencyKey":"tracker"})
                            .to_string()
                            .into_bytes()
                    })
                    .unwrap_or_default(),
            })
        };
        let read = |path: &str| send(path.to_owned(), None);
        let call = |op: &str| send(format!("/sys/packages/core/{op}/-/call"), Some(json!({})));
        let ops: Value = serde_json::from_slice(&read("/-/operations").await.body).unwrap();
        let types: Vec<Value> = serde_json::from_slice(&read("/-/types").await.body).unwrap();
        for descriptor in types.iter().chain(ops.as_array().unwrap()) {
            let path = descriptor["id"]["id"].as_str().unwrap();
            let point: Value = serde_json::from_slice(&read(&format!("/{path}")).await.body).unwrap();
            assert_eq!(descriptor, &point);
            assert_eq!(point["authority"]["rev"], "3cba332cfb16603cc965bd49fcd5eb4846c8948c");
        }
        let installed = ops
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|op| op["id"]["id"].as_str()?.strip_prefix("sys/packages/core/"))
            .collect::<Vec<_>>();
        assert_eq!(installed, ["list", "show"]);
        for op in ["count", "graph", "query", "search"] {
            let address = format!("sys/packages/stdlib/{op}");
            let descriptor = ops.as_array().unwrap().iter().find(|v|v["id"]["id"]==address).unwrap();
            let point: Value = serde_json::from_slice(&read(&format!("/{address}")).await.body).unwrap();
            assert_eq!(descriptor, &point);
        }
        let count = send("/sys/packages/stdlib/count/-/call".into(),Some(json!({}))).await;
        let count: Value = serde_json::from_slice(&count.body).unwrap();
        let visible: Value = serde_json::from_slice(&read("/-/list").await.body).unwrap();
        let rows = visible.as_array().unwrap();
        assert_eq!(rows.iter().filter(|r| r["storageClass"] != "intrinsic").count(), 2);
        assert_eq!(count["outcome"]["value"], rows.len());
        assert_eq!(read(&format!("/{id}")).await.status, 200);
        let out = call("list").await;
        assert_eq!(out.status, 200, "{}", String::from_utf8_lossy(&out.body));
        let result: Value = serde_json::from_slice(&out.body).unwrap();
        assert_eq!(result["outcome"]["value"], visible);
        for (op, args, expected) in [
            ("query", json!({"where":{"kind":"all","of":[]}}), visible.clone()),
            ("search", json!({"text":"tracker-probe"}), Value::Null),
            ("graph", json!({"roots":[{"id":id}]}), json!({"nodes":[{"resource":{"id":id},"depth":0}],"edges":[]})),
        ] {
            let reply = send(format!("/sys/packages/stdlib/{op}/-/call"), Some(args)).await;
            let data: Value = serde_json::from_slice(&reply.body).unwrap();
            assert_eq!(reply.status, 200, "{data}");
            let value = &data["outcome"]["value"];
            if op == "search" {
                assert_eq!(value.as_array().unwrap().len(), 1);
                assert_eq!(value[0]["resource"]["id"], id);
            } else {
                assert_eq!(value, &expected);
            }
        }
        for op in ["create", "update", "delete"] {
            assert_eq!(call(op).await.status, 404);
            assert_eq!(read(&format!("/sys/packages/core/{op}")).await.status, 404);
        }
    }
}
