//! Compare the supplied installation against inventory and point reads.
//! Discovery can veto an operator binding but cannot supply one.
use super::*;
use crate::rc811::{
    Answer,
    catalog::{
        digest,
        protected::{Context, matches_record},
    },
    proof_get,
};
use reqwest::Client;
use url::Url;

pub(super) fn permits_selection(limits: &Value) -> bool {
    limits.is_object() && limits.get("selector").is_none_or(|v| v == true)
}

// The client supports comparisons and negated comparisons. A field cost
// hint is not an allowlist. The service decides whether to accept the cost.
pub(super) fn check_order_and_filter(limits: &Value, args: &Value) -> Result<(), String> {
    if args.get("sort").is_some()
        && (!limits.is_object() || limits.get("sort").is_some_and(|v| v != true))
    {
        return Err("List sorting unavailable".into());
    }
    for test in args["where"].as_array().into_iter().flatten() {
        let enabled = |kind: &str| {
            limits.is_object()
                && limits.get("conditions").is_none_or(|kinds| {
                    kinds
                        .as_array()
                        .is_some_and(|a| a.iter().any(|v| v == kind))
                })
        };
        if test["kind"] == "is-type" && enabled("is-type") {
            continue;
        }
        let mut inner = test;
        while inner["kind"] == "not" {
            if !enabled("not") {
                return Err("List negation unavailable".into());
            }
            inner = &inner["condition"];
        }
        if inner["kind"] != "compare" || !enabled("compare") {
            return Err("List comparison unavailable".into());
        }
    }
    Ok(())
}

fn whole(template: &Value, mut actual: Value, when: &mut Option<Value>) -> bool {
    if template["type"] == "PackageDefinition" {
        let Some(body) = actual["body"].as_object_mut() else {
            return false;
        };
        let Some(Value::String(document)) = body.remove("document") else {
            return false;
        };
        if body
            .insert("documentSha256".into(), json!(digest(document.as_bytes())))
            .is_some()
        {
            return false;
        }
    }
    if template["id"].get("rev").is_none()
        || !matches!(
            template["type"].as_str(),
            Some("Package" | "PackageDefinition")
        )
    {
        return *template == actual;
    }
    // Some operator records already attest every installation fact. In
    // that case createdAt must match even in presence versus omission.
    if template.get("provenance").is_some() {
        if *template != actual {
            return false;
        }
        if actual.get("createdAt").is_none() {
            actual["createdAt"] = actual["provenance"]["committedAt"].clone();
        }
    } else if template.get("createdAt").is_some()
        || actual.get("storageClass") != template.get("storageClass")
    {
        return false;
    }
    let mut bare = template.clone();
    let obj = bare.as_object_mut().unwrap();
    for k in ["storageClass", "createdAt", "provenance"] {
        obj.remove(k);
    }
    matches_record(&bare, &actual, Context::Point)
        && when.get_or_insert_with(|| actual["createdAt"].clone()) == &actual["createdAt"]
}

impl Operator {
    pub(crate) fn address(&self, name: &str) -> Result<String, String> {
        reference(&self.points[&self.core]["body"]["members"][name])
    }
    pub(crate) fn ordinary(&self, address: &str) -> Result<Member, String> {
        let row = self.points.get(address).ok_or("unknown operator address")?;
        let name = text(&row["body"]["memberName"])?;
        if self.address(name)? != address {
            return Err("unbound address".into());
        }
        if self.durable_projection() && !matches!(name, "show" | "list") {
            return Err("durable projection supports reads only".into());
        }
        match name {
            "list" => Ok(Member::List),
            "show" => Ok(Member::Show),
            "create" => Ok(Member::Create),
            "update" => Ok(Member::Update),
            "delete" => Ok(Member::Delete),
            _ => Err("not an ordinary Core operation".into()),
        }
    }

    fn type_at(&self, id: &str, row: &Value) -> bool {
        if let Some(types) = &self.inline_types {
            return types.get(id) == Some(row);
        }
        let Some(pin) = self.types.get(id) else {
            return false;
        };
        self.points
            .values()
            .filter(|p| p["type"] == "Package")
            .any(|pkg| {
                let p = &pkg["body"];
                let body = &row["body"];
                let Some(name) = body["memberName"].as_str() else {
                    return false;
                };
                p["members"][name]["id"] == id
                    && body["packageAuthority"] == p["packageAuthority"]
                    && body["definition"] == p["definition"]
                    && row["authority"] == pkg["authority"]
                    && row["type"]
                        == if name == "Relationship" {
                            "RelationshipType"
                        } else {
                            "BeadType"
                        }
                    && row["id"] == *pin
                    && if pin.get("rev").is_some() {
                        durable(row)
                    } else {
                        row["storageClass"] == "intrinsic"
                    }
            })
    }

    pub(crate) fn check_guards(&self, address: &str, args: &Value) -> Result<(), String> {
        let limits = &self.points[address]["body"]["limits"];
        // Core write-guard-limits. Only membership needs explicit opt-in.
        for name in ["ifRevision", "ifAbsent", "precondition", "ifAffected"] {
            let supplied = if name == "ifAbsent" {
                args[name] == true
            } else {
                args.get(name).is_some()
            };
            let enabled = match limits.get(name) {
                Some(Value::Bool(flag)) => *flag,
                None => name != "ifAffected",
                _ => return Err(format!("invalid {name} limit")),
            };
            if supplied && !enabled {
                return Err(format!("unsupported mapped guard {name}"));
            }
        }
        Ok(())
    }

    pub(crate) fn preview_matches(&self, address: &str, bytes: &[u8]) -> bool {
        let Ok(reply) = serde_json::from_slice::<Value>(bytes) else {
            return false;
        };
        let outcome = &reply["outcome"];
        outcome["kind"] != "success" || self.preview_token(address, &outcome["value"])
    }

    pub(crate) fn preview_token(&self, address: &str, value: &Value) -> bool {
        value.get("affectedToken").is_some()
            == (self.points[address]["body"]["limits"]["ifAffected"] == true)
    }

    pub(crate) fn admit(
        &self,
        base: &Url,
        caps: &Value,
        member: Member,
        address: &str,
        args: &Value,
    ) -> Result<(), String> {
        let limits = &self.points[address]["body"]["limits"];
        if member == Member::List {
            check_order_and_filter(limits, args)?;
            if args.get("select").is_some() && !permits_selection(limits) {
                return Err("List selection unavailable".into());
            }
        }
        if self.scope != base.as_str()
            || caps["intrinsics"]["call"] != json!({})
            || if self.points[&self.core]["id"].get("rev").is_none() {
                !self.durable_projection()
                    || !matches!(member, Member::Show | Member::List)
                    || caps["scope"]["revisionModel"] != "unversioned"
                    || caps["scope"]["provenance"] != false
            } else {
                caps["scope"]["revisionModel"] != "versioned"
                    || caps["scope"]["idModel"] != "permanent"
            }
            || member == Member::List
                && limits.get("maxResultSize").is_some_and(|v| {
                    v.as_u64().is_none_or(|max| {
                        args.get("limit")
                            .is_some_and(|n| n.as_u64().is_none_or(|n| n > max))
                    })
                })
        {
            return Err("unsupported operator scope, offer or limit".into());
        }
        Ok(())
    }

    pub(crate) async fn inventory(
        &self,
        http: &Client,
        base: &Url,
        caps: &Value,
        calling: bool,
    ) -> Result<Option<Answer>, String> {
        if self.scope != base.as_str() {
            return Err("wrong operator scope".into());
        }
        let mut inventory = BTreeMap::new();
        let model = &self.points[&self.core]["authority"];
        let core = &self.points[&self.core]["body"]["packageAuthority"];
        let mut ids = BTreeSet::new();
        for group in ["types", "operations"] {
            let reply = proof_get(http, base.join(&format!("-/{group}")).unwrap(), caps).await?;
            if reply.status != 200 {
                return Ok(Some(reply));
            }
            if !reply
                .links
                .iter()
                .all(|v| crate::rc811::transfer::final_links(v))
                || !unique_names(&reply.bytes)
            {
                return Err("duplicate inventory key".into());
            }
            let value = reply.json()?;
            let rows = value.as_array().ok_or("invalid inventory")?;
            if group == "operations" && self.durable_projection() {
                if let Some(name) = &self.package_path {
                    let mut packages = vec![];
                    let requested = &self.points[&self.address(name)?];
                    let inferred = requested["metadata"].get("bdp.cli.paths").is_none();
                    if inferred
                        || rows.iter().any(|r| {
                            r["body"]["packageAuthority"] != *core
                                && r["metadata"].get("bdp.cli.paths").is_none()
                        })
                    {
                        let url = base
                            .join("-/list?includeSystem=true&type=Package")
                            .map_err(|e| e.to_string())?;
                        let response = proof_get(http, url, caps).await?;
                        if response.status != 200 {
                            return Ok(Some(response));
                        }
                        packages = super::resolve::rows(response)?;
                        if packages
                            .iter()
                            .filter(|p| p["body"]["name"] == "core")
                            .count()
                            != 1
                            || !packages.contains(&self.points[&self.core])
                            || inferred
                                && super::placement::binding(base, caps, &packages, requested)
                                    != Some(&self.points[&self.core])
                        {
                            return Err("changed Core package binding".into());
                        }
                    }
                    super::placement::disjoint(base, caps, &packages, rows, name)?;
                }
            }
            for row in rows {
                let id = reference(&row["id"])?;
                if !ids.insert(id.clone()) {
                    return Err("duplicate descriptor".into());
                }
                if group == "operations" {
                    if let Some(name) = &self.package_path {
                        super::visible::check_path(row, name, self.address(name)? == id)?;
                    }
                }
                let owner = &row["body"]["packageAuthority"];
                if owner != model
                    && owner != core
                    && !self.points.contains_key(&id)
                    && !self.types.contains_key(&id)
                {
                    continue;
                }
                let matches = if group == "types" {
                    self.type_at(&id, row)
                } else {
                    row["type"] == "Operation" && self.points.get(&id) == Some(row)
                };
                if !matches {
                    return Err(format!("incompatible {group} binding at {id}"));
                }
                inventory.insert(id, row.clone());
            }
        }
        let invoke = self.address("invoke").ok().filter(|_| calling);
        if self.points.iter().any(|(id, row)| {
            row["type"] == "Operation" && Some(id) != invoke.as_ref() && !inventory.contains_key(id)
        }) || self.types.keys().any(|id| !inventory.contains_key(id))
        {
            return Err("incomplete inventory".into());
        }
        self.verify_points(http, base, caps, &inventory, invoke.as_ref())
            .await
    }

    pub(super) async fn verify_points(
        &self,
        http: &Client,
        base: &Url,
        caps: &Value,
        inventory: &BTreeMap<String, Value>,
        skip: Option<&String>,
    ) -> Result<Option<Answer>, String> {
        let mut when = None;
        for (id, expected) in self.points.iter().chain(
            inventory
                .iter()
                .filter(|(id, _)| self.types.contains_key(*id)),
        ) {
            if Some(id) == skip {
                continue;
            }
            let mut url = base.join(&id_path(id)?).map_err(|e| e.to_string())?;
            let mut current = None;
            for pinned in [false, true] {
                if pinned {
                    let Some(pin) = expected["id"]["rev"].as_str() else {
                        continue;
                    };
                    url.set_query(Some(&format!("revision={}", crate::http::pct_encode(pin))));
                }
                let reply = proof_get(http, url.clone(), caps).await?;
                if reply.status != 200 {
                    return Ok(Some(reply));
                }
                let row = reply.json()?;
                if !reply
                    .links
                    .iter()
                    .all(|v| crate::rc811::transfer::final_links(v))
                    || !unique_names(&reply.bytes)
                    || current.as_ref().is_some_and(|first| first != &row)
                    || !whole(expected, row.clone(), &mut when)
                {
                    return Err(format!("unverified point at {id}"));
                }
                current = Some(row);
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_selection_limits() {
        for limits in [json!({}), json!({"selector":true})] {
            assert!(permits_selection(&limits));
        }
        for limits in [
            json!(null),
            json!({"selector":false}),
            json!({"selector":null}),
            json!({"selector":1}),
        ] {
            assert!(!permits_selection(&limits));
        }
    }

    #[test]
    fn whole_point_substitutions() {
        let expected = json!({"type":"Operation","id":{"id":"moved/list","rev":"p"},
            "body":{"memberName":"list","limits":{"maxResultSize":1}}});
        assert!(whole(&expected, expected.clone(), &mut None));
        for (field, value) in [
            ("id", json!({"id":"moved/list","rev":"q"})),
            (
                "id",
                json!({"id":"moved/list","rev":"p","scope":"https://example.invalid/"}),
            ),
            (
                "body",
                json!({"memberName":"list","limits":{"maxResultSize":2}}),
            ),
            ("authority", json!("other")),
        ] {
            let mut changed = expected.clone();
            changed[field] = value;
            assert!(!whole(&expected, changed, &mut None));
        }
    }
}

#[test]
fn list_limits_are_per_feature_and_cost_is_not_a_gate() {
    let both = json!({"where":[{"kind":"compare","field":["body","n"],"op":"eq","value":0}],
                      "sort":[{"field":["id","id"]}]});
    let negated = json!({"where":[{"kind":"not","condition":both["where"][0]}]});
    for kinds in [json!([]), json!(["not"]), json!(["compare"])] {
        assert!(check_order_and_filter(&json!({"conditions":kinds}), &negated).is_err());
    }
    assert!(check_order_and_filter(&json!({"conditions":["not","compare"]}), &negated).is_ok());
    let offered = json!({"conditions":["compare"],"sort":true,"filterFields":[],"sortFields":[]});
    assert!(check_order_and_filter(&offered, &both).is_ok());
    assert!(check_order_and_filter(&json!({}), &both).is_ok());
    for limits in [
        json!({"conditions":[]}),
        json!({"sort":false}),
        json!({"sort":null}),
        Value::Null,
    ] {
        assert!(check_order_and_filter(&limits, &both).is_err());
    }
    assert!(
        check_order_and_filter(
            &offered,
            &json!({"where":[{"kind":"has","field":["body"]}]})
        )
        .is_err()
    );
    assert!(check_order_and_filter(&json!({"sort":false}), &json!({"sort":[]})).is_err());
}
