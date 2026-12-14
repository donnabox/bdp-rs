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
        let parameters: Vec<Value> =
            args.as_object().unwrap().iter().map(|(k, v)| json!({"name":k,"value":v})).collect();
        self.invoke(
            &local(&format!("sys/packages/{}/{name}", self.package)),
            Request(raw(&json!({"arguments":parameters}))),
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
    assert_eq!(t.run("ready", json!({"assignee":"alice"})).await["items"][0]["id"]["id"], "3");
    assert_eq!(t.run("blocked", json!({})).await["items"][0]["id"]["id"], "2");
    assert_eq!(t.run("stale", json!({"days":90})).await["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        t.run("labelListAll", json!({})).await,
        json!([{"label":"bug","count":2},{"label":"docs","count":1}])
    );
    assert_eq!(t.run("findDuplicates", json!({})).await[0]["ids"], json!(["2", "3"]));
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
        json!([]),
        json!([{"name":"unknown","value":1}]),
        json!([{"name":"text","value":true}]),
        json!([{"name":"text","value":"x"},{"name":"text","value":"y"}]),
        json!([{"name":"text","value":"x"},{"name":"limit","value":-2}]),
    ] {
        let result =
            tracker.invoke(&local("sys/packages/github/search"), Request(raw(&json!({"arguments":args})))).await;
        assert!(matches!(result, Err(BdpError::InvalidParameter { .. })));
    }
}
