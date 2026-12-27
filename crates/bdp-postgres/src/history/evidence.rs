//! Attribution on one already validated local Request (Protocol §5.3).
//! This type has no channel identity, commit time or creation authority.
use serde_json::{json, Value};

pub struct WriterEvidence(Value);

impl WriterEvidence {
    /// The caller checks the closed Request schema, duplicate names and
    /// numeric fidelity first. Reject strings or keys containing U+0000
    /// before dispatch because PostgreSQL jsonb cannot represent them.
    pub fn from_caller(mut value: Value) -> Option<Self> {
        fn storable(v: &Value) -> bool {
            match v {
                Value::String(s) => !s.contains('\0'),
                Value::Array(a) => a.iter().all(storable),
                Value::Object(o) => o.iter().all(|(k, v)| !k.contains('\0') && storable(v)),
                _ => true,
            }
        }
        if !storable(&value) {
            return None;
        }
        let fields = value.as_object_mut()?;
        if fields
            .keys()
            .any(|k| !matches!(k.as_str(), "principals" | "message" | "metadata"))
        {
            return None;
        }
        for p in fields
            .entry("principals")
            .or_insert_with(|| json!([]))
            .as_array_mut()?
        {
            let principal = p.as_object_mut()?;
            if principal
                .keys()
                .any(|k| !matches!(k.as_str(), "id" | "displayName" | "roles"))
            {
                return None;
            }
            principal.insert("basis".into(), json!("writer-supplied"));
        }
        Some(Self(value))
    }

    pub(crate) fn encode(&self, op: &str, prev: Option<&str>) -> String {
        let mut facts = self.0.clone();
        facts["inception"] = json!(op);
        facts["previousRevision"] = json!(prev);
        facts.to_string()
    }
}

#[test]
fn claims_cannot_assign_service_facts() {
    for value in [
        json!({"creation":{}}),
        json!({"principals":[{"id":"urn:a","basis":"channel-authenticated"}]}),
        json!({"principals":[{"id":"urn:a","authority":"urn:svc"}]}),
        json!({"metadata":{"a":[{"b":"\0"}]}}),
        json!({"metadata":{"\0":false}}),
    ] {
        assert!(WriterEvidence::from_caller(value).is_none());
    }
    let p = json!({"id":"urn:a","roles":["author"],"displayName":"A"});
    let mut claim = json!({"principals":[p,p],"message":"note","metadata":{"k":null}});
    let evidence = WriterEvidence::from_caller(claim.clone()).unwrap();
    for principal in claim["principals"].as_array_mut().unwrap() {
        principal["basis"] = json!("writer-supplied");
    }
    claim["inception"] = json!("update");
    claim["previousRevision"] = json!("prior");
    assert_eq!(
        serde_json::from_str::<Value>(&evidence.encode("update", Some("prior"))).unwrap(),
        claim
    );
}
