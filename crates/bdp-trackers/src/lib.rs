//! Read-only tracker packages over existing get/list adapters.
//! Regenerate the embedded declarations with scripts/tracker-members.py.
use bdp_primitives::*;
use serde_json::{json, Value};

pub struct Tracker<S> {
    inner: S,
    package: &'static str,
    authority: ResourceId,
    catalog: Value,
}

fn raw(v: &Value) -> RawJson {
    RawJson(v.to_string().into())
}

impl<S> Tracker<S> {
    pub fn linear(inner: S) -> Self {
        Self::new(inner, "linear", "https://api.linear.app/graphql", include_str!("linear.json"))
    }

    pub fn github(inner: S) -> Self {
        Self::new(inner, "github", "https://docs.github.com/rest/issues/issues", include_str!("github.json"))
    }

    fn new(inner: S, package: &'static str, uri: &str, catalog: &str) -> Self {
        Self {
            inner, package,
            authority: ResourceId::head(Scope::Web, Id(uri.into())),
            catalog: serde_json::from_str(catalog).expect("generated tracker declarations"),
        }
    }

    fn qualify(&self, resource: &mut Resource) {
        let kind = match (self.package, resource.r#type.0.as_ref()) {
            ("github", "pull_request") => "github/pull-request",
            ("github", _) => "github/issue",
            _ => "linear/issue",
        };
        resource.r#type = Kind(kind.into());
        resource.authority = Some(self.authority.clone());
    }

    fn lookup(&self) -> String {
        format!("{}/{}", self.package, self.catalog["lookup"].as_str().unwrap())
    }

    fn argument(&self, request: &Request) -> Result<String, BdpError> {
        let param = &self.catalog["parameter"];
        let name = param["name"].as_str().unwrap();
        let invalid = || BdpError::InvalidParameter {
            param: name.into(),
            detail: format!("expected one {} argument named {name}", param["type"]["of"]),
        };
        let req: Value = serde_json::from_slice(&request.0.0).map_err(|_| invalid())?;
        let [arg] = req["arguments"].as_array().ok_or_else(invalid)?.as_slice() else {
            return Err(invalid());
        };
        if arg["name"] != name {
            return Err(invalid());
        }
        let value = &arg["value"];
        match param["type"]["of"].as_str() {
            Some("integer") => value.as_u64().filter(|n| *n > 0).map(|n| n.to_string()),
            Some("string") => value.as_str().filter(|s| !s.trim().is_empty()).map(str::to_owned),
            _ => None,
        }.ok_or_else(invalid)
    }
}

impl<S: BdpScope> BdpScope for Tracker<S> {
    fn capabilities(&self) -> Vec<PrimitiveCapabilities> {
        use PrimitiveCapabilities::*;
        let mut caps = self.inner.capabilities();
        caps.retain(|c| matches!(c, Get(_) | List(_)));
        caps.push(Call(CallCaps {}));
        caps
    }

    fn scope_capabilities(&self) -> ScopeCapabilities {
        self.inner.scope_capabilities()
    }

    fn types(&self) -> Vec<TypeDecl> {
        self.catalog["types"].as_object().unwrap().iter().map(|(name, schema)| {
            let member_name = format!("{}/{name}", self.package);
            TypeDecl {
                package_authority: Some(self.authority.clone()),
                address: Some(format!("sys/packages/{member_name}")),
                member_name,
                body_schema: raw(schema),
                about: Some(match (self.package, name.as_str()) {
                    ("github", "PullRequest") => "Pull request returned by the repository issues endpoint.",
                    ("github", _) => "Repository issue identified by number.",
                    _ => "Team issue identified by UUID.",
                }.into()),
                refines: None, is_abstract: None, metadata: None,
            }
        }).collect()
    }

    fn operations(&self) -> Vec<OperationDecl> {
        let member_name = self.lookup();
        let param = &self.catalog["parameter"];
        let github = self.package == "github";
        vec![OperationDecl {
            package_authority: Some(self.authority.clone()),
            address: Some(format!("sys/packages/{member_name}")),
            member_name,
            about: Some(if github {
                "Read an issue or pull request by repository number."
            } else {
                "Read a team issue by UUID or identifier."
            }.into()),
            safe: Some(true),
            idempotent: Some(true),
            parameters: vec![ParameterDecl {
                name: param["name"].as_str().unwrap().into(),
                ty: raw(&param["type"]),
                required: param["required"].as_bool(),
                metadata: Some(raw(&json!({"extern":{"cli":{"positional":0}}}))),
                ..Default::default()
            }],
            ..Default::default()
        }]
    }

    async fn get(&self, id: &ResourceId, selector: Option<&Selector>) -> Result<BdpResult<Resource>, BdpError> {
        // The binding serves intrinsic beads. A miss here (including an id
        // passed to the native lookup operation) must never reach the tracker.
        let path = id.id.0.trim_start_matches('/');
        if path == "sys" || path.starts_with("sys/") {
            return Err(BdpError::NotFound(id.clone()));
        }
        let mut r = self.inner.get(id, selector).await?;
        if let Some(item) = &mut r.value {
            self.qualify(item);
        }
        Ok(r)
    }

    async fn list(&self, f: &Filter, s: Option<&Selector>, page: Page) -> Result<BdpResult<Vec<Resource>>, BdpError> {
        let mut r = self.inner.list(f, s, page).await?;
        for item in r.value.iter_mut().flatten() {
            self.qualify(item);
        }
        Ok(r)
    }

    async fn call(&self, op: &ResourceId, request: Request) -> Result<BdpResult<CallReply>, BdpError> {
        if op.id.0.trim_matches('/') != format!("sys/packages/{}", self.lookup()) {
            return Err(BdpError::NotFound(op.clone()));
        }
        let id = ResourceId::head(Scope::This, Id(self.argument(&request)?.into()));
        let resource = self.get(&id, None).await?.value.ok_or(BdpError::NotFound(id))?;
        let reply = CallValue::Reply(Reply(resource.body));
        Ok(BdpResult::ok(CallReply::bare(Outcome::Ok(reply))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_package_owns_its_types_and_typed_lookup() {
        for (tracker, names, op, arg, good, bad) in [
            (Tracker::linear(()), vec!["linear/Issue"], "linear/issue", "id", json!("ABC-1"), json!(1)),
            (Tracker::github(()), vec!["github/Issue", "github/PullRequest"], "github/getIssue", "issue_number", json!(42), json!(-1)),
        ] {
            let tracker = Tracker {
                inner: bdp_inmem::InMemScope::new("test"),
                package: tracker.package, authority: tracker.authority, catalog: tracker.catalog,
            };
            let types = tracker.types();
            assert_eq!(types.iter().map(|t| t.member_name.as_str()).collect::<Vec<_>>(), names);
            let lookup = &tracker.operations()[0];
            assert_eq!(lookup.member_name, op);
            assert_eq!(lookup.parameters[0].name, arg);
            assert_eq!(lookup.call_address(), format!("sys/packages/{op}"));
            for t in types {
                assert_eq!(t.package_authority, lookup.package_authority);
                let schema: Value = serde_json::from_slice(&t.body_schema.0).unwrap();
                assert!(schema["properties"].as_array().unwrap().iter().any(|f| f["name"] == "title"));
            }
            let req = |v| Request(raw(&json!({"arguments":[{"name":arg,"value":v}]})));
            assert!(tracker.argument(&req(good)).is_ok());
            assert!(tracker.argument(&req(bad)).is_err());
            assert!(tracker.argument(&Request(raw(&json!({"arguments":[]})))).is_err());
        }
    }

    #[tokio::test]
    async fn system_misses_never_reach_the_source() {
        struct Offline;
        impl BdpScope for Offline {
            fn capabilities(&self) -> Vec<PrimitiveCapabilities> { vec![] }
            fn scope_capabilities(&self) -> ScopeCapabilities { unreachable!() }
            async fn get(&self, id: &ResourceId, _: Option<&Selector>) -> Result<BdpResult<Resource>, BdpError> {
                panic!("forwarded system id {id:?}");
            }
        }
        for tracker in [Tracker::linear(Offline), Tracker::github(Offline)] {
            for path in ["sys", "sys/unknown", "/sys/unknown", "/sys/packages/unknown/Type"] {
                let id = ResourceId::head(Scope::This, Id(path.into()));
                assert!(matches!(tracker.get(&id, None).await, Err(BdpError::NotFound(r)) if r == id));
            }
        }
    }

    #[tokio::test]
    async fn native_lookup_uses_the_bound_scope_and_refuses_unrelated_operations() {
        let tracker = Tracker::github(bdp_inmem::InMemScope::new("test"));
        let req = Request(raw(&json!({"arguments":[{"name":"issue_number","value":42}]})));
        let rid = |id: &str| ResourceId::head(Scope::This, Id(id.into()));
        for (op, expected) in [("sys/packages/github/getIssue","42"), ("other","other")] {
            match tracker.call(&rid(op),req.clone()).await {
                Err(BdpError::NotFound(id)) => assert_eq!(id, rid(expected)),
                other => panic!("unexpected lookup result: {other:?}"),
            }
        }
    }
}
