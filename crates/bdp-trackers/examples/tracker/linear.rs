use super::*;
pub struct Linear {
    client: reqwest::Client,
    team: String,
}

const FIELDS: &str = "id identifier title description url createdAt updatedAt priority state { name type } snoozedUntilAt assignee { name } team { id }
 labels(first:10) { nodes { name } pageInfo { hasNextPage endCursor } }
 inverseRelations(first:5) { nodes { type issue { state { type } } } pageInfo { hasNextPage endCursor } }";
impl Linear {
    pub async fn new(key: &str) -> Result<Self, BdpError> {
        let mut auth =
            reqwest::header::HeaderValue::from_str(key).map_err(|_| fail("Invalid Linear key format"))?;
        auth.set_sensitive(true);
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(reqwest::header::AUTHORIZATION, auth);
        let client = reqwest::Client::builder()
            .default_headers(headers)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(25))
            .build()
            .map_err(|_| fail("Could not initialize HTTPS"))?;
        let mut api = Self { client, team: String::new() };
        let data = api.query("query { teams(first:100) { nodes { id name key } } }", json!({})).await?;
        let teams = data["teams"]["nodes"].as_array().ok_or_else(|| fail("Missing teams"))?;
        let wanted = std::env::var("LINEAR_TEAM").unwrap_or_else(|_| "BDP".into());
        let normalize = |s: &str| s.to_lowercase().replace([' ', '-'], "");
        let matches: Vec<_> = teams
            .iter()
            .filter(|t| {
                ["name", "key", "id"]
                    .iter()
                    .any(|k| t[*k].as_str().is_some_and(|s| normalize(s) == normalize(&wanted)))
            })
            .collect();
        if matches.len() != 1 {
            return Err(fail("Set LINEAR_TEAM to one accessible team key, name or UUID"));
        }
        api.team = matches[0]["id"].as_str().ok_or_else(|| fail("Missing team ID"))?.into();
        Ok(api)
    }

    async fn query(&self, q: &str, variables: Value) -> Result<Value, BdpError> {
        let res = self
            .client
            .post("https://api.linear.app/graphql")
            .header("Content-Type", "application/json")
            .body(json!({"query":q,"variables":variables}).to_string())
            .send()
            .await
            .map_err(|_| fail("Linear connection failed"))?;
        if !res.status().is_success() {
            return Err(fail(&format!("Linear HTTP {}", res.status())));
        }
        let data: Value =
            serde_json::from_slice(&res.bytes().await.map_err(|_| fail("Incomplete Linear response"))?)
                .map_err(|_| fail("Invalid Linear JSON"))?;
        if !data["errors"].is_null() {
            if data["errors"][0]["extensions"]["code"] == "ENTITY_NOT_FOUND" {
                return Ok(json!({"issue":null}));
            }
            return Err(fail("Linear rejected the query. Check team and Read permission."));
        }
        Ok(data["data"].clone())
    }
    fn resource(&self, row: &Value) -> Result<Resource, BdpError> {
        if row["team"]["id"] != self.team {
            return Err(fail("Wrong Linear team"));
        }
        let id = row["id"].as_str().ok_or_else(|| fail("Missing Linear issue id"))?;
        Ok(Rep {
            id: ResourceId::head(Scope::This, Id(id.into())),
            authority: None,
            r#type: Kind("issue".into()),
            body: RawJson(row.to_string().into()),
            metadata: None,
            provenance: None,
            created_at: row["createdAt"].as_str().map(|s| Timestamp(s.into())),
            storage_class: Some(StorageClass::Durable),
            retired: None,
        })
    }
}

impl BdpScope for Linear {
    fn capabilities(&self) -> Vec<PrimitiveCapabilities> {
        caps(50)
    }
    fn scope_capabilities(&self) -> ScopeCapabilities {
        scope_caps()
    }
    async fn get(&self, r: &ResourceId, selector: Option<&Selector>) -> Result<BdpResult<Resource>, BdpError> {
        reject_unsupported_selector(SelectorSite::Get, selector, &self.capabilities())?;
        let q = format!("query($id:String!) {{ issue(id:$id) {{ {FIELDS} }} }}");
        let data = self.query(&q, json!({"id":r.id.0.to_string()})).await?;
        if data["issue"]["team"]["id"] != self.team {
            return Err(BdpError::NotFound(r.clone()));
        }
        Ok(BdpResult::ok(self.enriched(data["issue"].clone()).await?))
    }
    async fn list(
        &self,
        f: &Filter,
        s: Option<&Selector>,
        page: Page,
    ) -> Result<BdpResult<Vec<Resource>>, BdpError> {
        check_list(f, s, &page, 50)?;
        let q=format!("query($team:String!,$first:Int!,$after:String) {{ team(id:$team) {{ issues(first:$first,after:$after) {{ nodes {{ {FIELDS} }} pageInfo {{ hasNextPage endCursor }} }} }} }}");
        let after =
            page.after.map(|c| String::from_utf8(c.0.to_vec())).transpose().map_err(|_| fail("Invalid cursor"))?;
        let data = self
            .query(&q, json!({"team":self.team,"first":page.limit.unwrap_or(25).clamp(1,50),"after":after}))
            .await?;
        let issues = &data["team"]["issues"];
        let mut rows = vec![];
        for row in issues["nodes"].as_array().ok_or_else(|| fail("Missing team issues"))? {
            rows.push(self.enriched(row.clone()).await?);
        }
        let info = &issues["pageInfo"];
        let cursor = if info["hasNextPage"] == true {
            Some(Cursor(info["endCursor"].as_str().ok_or_else(|| fail("Missing cursor"))?.to_string().into()))
        } else {
            None
        };
        Ok(BdpResult::ok(rows).with_protocol(ProtocolMeta { cursor, ..Default::default() }))
    }
}

#[test]
fn restrict_team_and_preserve_id() {
    let api = Linear { team: "a".into(), client: reqwest::Client::new() };
    let mut row = json!({"id":"uuid","identifier":"GC-3","team":{"id":"a"}});
    assert_eq!(api.resource(&row).unwrap().id.id.0.to_string(), "uuid");
    row["team"]["id"] = json!("b");
    assert!(api.resource(&row).is_err());
    assert_eq!(api.capabilities().len(), 2);
}

impl Linear {
    // Read a connection on an issue, verifying the owning team on every page.
    async fn connection(
        &self,
        id: &str,
        field: &str,
        select: &str,
        initial: Option<Value>,
    ) -> Result<Vec<Value>, BdpError> {
        let mut page = initial;
        let mut after = Value::Null;
        let mut rows = vec![];
        let q=format!("query($id:String!,$after:String){{issue(id:$id){{team{{id}} {field}(first:50,after:$after){{nodes{{{select}}} pageInfo{{hasNextPage endCursor}}}}}}}}");
        let mut seen = std::collections::HashSet::new();
        loop {
            let current = match page.take() {
                Some(value) => value,
                None => {
                    let data = self.query(&q, json!({"id":id,"after":after})).await?;
                    if data["issue"]["team"]["id"] != self.team {
                        return Err(BdpError::NotFound(ResourceId::head(Scope::This, Id(id.into()))));
                    }
                    data["issue"][field].clone()
                }
            };
            rows.extend(
                current["nodes"].as_array().ok_or_else(|| fail("Missing Linear connection"))?.iter().cloned(),
            );
            if current["pageInfo"]["hasNextPage"] == false {
                return Ok(rows);
            }
            after = current["pageInfo"]["endCursor"].clone();
            if !after.is_string() || !seen.insert(after.clone()) {
                return Err(fail("Invalid Linear connection cursor"));
            }
        }
    }

    async fn enriched(&self, mut row: Value) -> Result<Resource, BdpError> {
        if row["team"]["id"] != self.team {
            return Err(fail("Wrong Linear team"));
        }
        let id = row["id"].as_str().ok_or_else(|| fail("Missing issue id"))?.to_owned();
        row["labels"] = Value::Array(self.connection(&id, "labels", "name", Some(row["labels"].take())).await?);
        let incoming = self
            .connection(
                &id,
                "inverseRelations",
                "type issue { state { type } }",
                Some(row["inverseRelations"].take()),
            )
            .await?;
        row.as_object_mut().unwrap().remove("inverseRelations");
        row["hasActiveBlocker"] = json!(incoming.iter().any(|edge| edge["type"] == "blocks"
            && !matches!(edge["issue"]["state"]["type"].as_str(), Some("completed" | "canceled" | "duplicate"))));
        self.resource(&row)
    }
}

impl Details for Linear {
    async fn details(&self, id: String, detail: Detail) -> Result<Vec<Value>, BdpError> {
        let (field, select) = match detail {
            Detail::PullRequest => return Err(fail("Linear has no pull requests")),
            Detail::Comments => ("comments", "id body createdAt user { name }"),
            Detail::Children => ("children", FIELDS),
            Detail::Blockers => ("inverseRelations", "type issue { id identifier title team { id } }"),
            Detail::Dependents => ("relations", "type relatedIssue { id identifier title team { id } }"),
        };
        let mut result = vec![];
        for item in self.connection(&id, field, select, None).await? {
            if detail == Detail::Comments {
                result.push(json!({"id":item["id"],"author":item["user"]["name"],"body":item["body"],"createdAt":item["createdAt"]}));
            } else if detail == Detail::Children {
                if item["team"]["id"] == self.team {
                    let resource = self.enriched(item).await?;
                    result
                        .push(serde_json::from_slice(&resource.body.0).map_err(|_| fail("invalid child issue"))?);
                }
            } else if item["type"] == "blocks" {
                let other = &item[if detail == Detail::Blockers { "issue" } else { "relatedIssue" }];
                if other["team"]["id"] == self.team {
                    result.push(other.clone());
                }
            }
        }
        Ok(result)
    }
}

#[tokio::test]
async fn blocker_state_does_not_disclose_the_other_team() {
    let api = Linear { team: "team".into(), client: reqwest::Client::new() };
    let mut issue = json!({
        "id":"local","team":{"id":"team"},"labels":{"nodes":[{"name":"bug"}],"pageInfo":{"hasNextPage":false}},
        "inverseRelations":{"nodes":[{"type":"blocks","issue":{"id":"private","team":{"id":"other"},"state":{"type":"started"}}}],"pageInfo":{"hasNextPage":false}}
    });
    let rep = api.enriched(issue.clone()).await.unwrap();
    let row: Value = serde_json::from_slice(&rep.body.0).unwrap();
    assert_eq!(row["hasActiveBlocker"], true);
    assert!(!row.to_string().contains("private"));
    issue["inverseRelations"]["nodes"][0]["issue"]["state"]["type"] = json!("completed");
    let rep = api.enriched(issue).await.unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&rep.body.0).unwrap()["hasActiveBlocker"], false);
}
