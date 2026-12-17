use super::*;

pub struct Github {
    http: reqwest::Client,
    repo: String,
}

impl Github {
    pub fn new(repo: &str) -> Result<Self, Box<dyn std::error::Error>> {
        if repo.split('/').count() != 2
            || repo.split('/').any(|s| {
                matches!(s, "" | "." | "..")
                    || !s.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
            })
        {
            return Err("Expected owner/repository".into());
        }
        let http = reqwest::Client::builder()
            .user_agent("bdp-trackers")
            .timeout(std::time::Duration::from_secs(25))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self { http, repo: format!("https://api.github.com/repos/{repo}") })
    }

    async fn read(&self, route: &str) -> Result<(Value, bool), BdpError> {
        let response = self
            .http
            .get(format!("{}/issues{}", self.repo, route))
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .send()
            .await
            .map_err(|_| fail("GitHub connection failed"))?;
        if response.status() == 404 && !route.contains('?') {
            return Err(BdpError::NotFound(ResourceId::head(
                Scope::This,
                Id(route.trim_start_matches('/').into()),
            )));
        }
        if !response.status().is_success() {
            return Err(fail(&format!("GitHub HTTP {}", response.status())));
        }
        let more = response
            .headers()
            .get("link")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| s.contains("rel=\"next\""));
        let row = serde_json::from_slice(&response.bytes().await.map_err(|_| fail("incomplete GitHub response"))?)
            .map_err(|_| fail("invalid GitHub JSON"))?;
        Ok((row, more))
    }

    fn resource(&self, row: &Value) -> Result<Resource, BdpError> {
        if row["repository_url"] != self.repo {
            return Err(fail("Unexpected GitHub repository"));
        }
        let number = row["number"].as_u64().ok_or_else(|| fail("Missing issue number"))?;
        Ok(Rep {
            id: ResourceId::head(Scope::This, Id(number.to_string().into())),
            authority: None,
            r#type: Kind(if row["pull_request"].is_null() { "issue" } else { "pull_request" }.into()),
            body: RawJson(row.to_string().into()),
            metadata: None,
            provenance: None,
            created_at: row["created_at"].as_str().map(|s| Timestamp(s.into())),
            storage_class: Some(StorageClass::Durable),
            retired: None,
        })
    }
}

impl BdpScope for Github {
    fn capabilities(&self) -> Vec<PrimitiveCapabilities> {
        caps(100)
    }
    fn scope_capabilities(&self) -> ScopeCapabilities {
        scope_caps()
    }
    async fn get(&self, id: &ResourceId, selector: Option<&Selector>) -> Result<BdpResult<Resource>, BdpError> {
        reject_unsupported_selector(SelectorSite::Get, selector, &self.capabilities())?;
        let n = id.id.0.parse::<u64>().ok().filter(|n| *n > 0).ok_or_else(|| BdpError::NotFound(id.clone()))?;
        let (row, _) = self.read(&format!("/{n}")).await?;
        Ok(BdpResult::ok(self.resource(&row)?))
    }
    async fn list(
        &self,
        f: &Filter,
        s: Option<&Selector>,
        page: Page,
    ) -> Result<BdpResult<Vec<Resource>>, BdpError> {
        check_list(f, s, &page, 100)?;
        let first = page.limit.unwrap_or(30).clamp(1, 100);
        let n = match page.after {
            None => 1,
            Some(c) => std::str::from_utf8(&c.0)
                .ok()
                .and_then(|s| s.parse::<u32>().ok())
                .filter(|n| *n > 0 && *n < u32::MAX)
                .ok_or_else(|| fail("invalid page"))?,
        };
        let (items, more) = self.read(&format!("?per_page={first}&page={n}")).await?;
        let rows = items
            .as_array()
            .ok_or_else(|| fail("missing GitHub issues"))?
            .iter()
            .map(|row| self.resource(row))
            .collect::<Result<Vec<_>, _>>()?;
        let cursor = more.then(|| Cursor((n + 1).to_string().into()));
        Ok(BdpResult::ok(rows).with_protocol(ProtocolMeta { cursor, ..Default::default() }))
    }
}

impl Details for Github {
    async fn details(&self, id: String, detail: Detail) -> Result<Vec<Value>, BdpError> {
        let number = id.parse::<u64>().map_err(|_| fail("invalid issue number"))?;
        let route = match detail {
            Detail::Comments => "comments",
            Detail::Children => "sub_issues",
            Detail::Blockers => "dependencies/blocked_by",
            Detail::Dependents => "dependencies/blocking",
        };
        let mut result = vec![];
        for n in 1..=100 {
            let (items, more) = self.read(&format!("/{number}/{route}?per_page=100&page={n}")).await?;
            for item in items.as_array().ok_or_else(|| fail("missing GitHub rows"))? {
                if detail == Detail::Comments {
                    result.push(json!({"id":item["id"].to_string(),"author":item["user"]["login"],"body":item["body"],"createdAt":item["created_at"],"url":item["html_url"]}));
                } else if item["repository_url"] == self.repo {
                    result.push(item.clone());
                }
            }
            if !more {
                return Ok(result);
            }
        }
        Err(fail("too many GitHub pages"))
    }
}
