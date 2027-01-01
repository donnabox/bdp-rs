//! Comparison for a fixed, operator-installed, anonymous catalog. Only the
//! verified local declaration supplies the template. No upload can supply it.
use super::*;
use std::sync::OnceLock;

/// A projected member never becomes a durable record by using its type name.
pub fn protected(row: &Value) -> bool {
    matches!(row["type"].as_str(), Some("PackageDefinition" | "Package"))
        && row.get("storageClass").is_none()
}

#[derive(Clone, Copy, PartialEq)]
pub enum Context {
    /// Whole point or retained local revision. Require the exact local pin.
    Point,
    /// After transfer::resources validated the envelope and source scope.
    Current,
}

/// Local anonymous installations have exactly one creation commit. Validate
/// the evidence as a unit before comparing state. Never erase a nested pin,
/// metadata, a principal or an unrecognized field. Protocol §§2.4 and 6.3.
pub fn matches_record(template: &Value, actual: &Value, context: Context) -> bool {
    if !protected(template) || template["id"]["rev"].as_str().is_none_or(str::is_empty) {
        return false;
    }
    matches_installation(template, actual, context)
}

// Compare a complete anonymous installation record after the caller has
// independently established the template and local reference.
pub(in crate::rc811) fn matches_installation(
    template: &Value,
    actual: &Value,
    context: Context,
) -> bool {
    static TIME: OnceLock<jsonschema::Validator> = OnceLock::new();
    let time = &actual["createdAt"];
    if !TIME
        .get_or_init(|| {
            jsonschema::options()
                .should_validate_formats(true)
                .build(&json!({"type":"string","format":"date-time"}))
                .unwrap()
        })
        .is_valid(time)
    {
        return false;
    }
    let mut expected = template.clone();
    expected["createdAt"] = time.clone();
    expected["provenance"] = json!({
        "inception":"create","principals":[],"committedAt":time,
        "creation":{"principals":[],"committedAt":time}
    });
    if actual["storageClass"] == "durable" {
        expected["storageClass"] = json!("durable");
    }
    if context == Context::Current {
        // Only source context varies. Neither copy this pin into storage
        // nor interpret it as the pin of the destination installation.
        let Some(reference) = expected["id"].as_object_mut() else {
            return false;
        };
        reference.remove("rev");
        if let Some(v) = actual["id"].get("rev") {
            if v.as_str().is_none_or(str::is_empty) {
                return false;
            }
            reference.insert("rev".into(), v.clone());
        }
        if let Some(scope) = actual["id"].get("scope") {
            reference.insert("scope".into(), scope.clone());
        }
        if actual["current"] == true {
            expected["current"] = json!(true);
        }
        if actual["transaction"].is_string() {
            expected["transaction"] = actual["transaction"].clone();
        }
    }
    &expected == actual
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn installation_evidence() {
        let template = json!({"id":{"id":"sys/packages/demo","rev":"local"},"type":"Package",
            "authority":"urn:model","body":{"definition":{"id":"sys/doc","rev":"doc"},
            "imports":{"model":{"id":"sys/packages/model","rev":"model"}}}});
        let time = "2026-12-01T00:00:00Z";
        let mut row = template.clone();
        row["createdAt"] = json!(time);
        row["provenance"] = json!({"inception":"create","committedAt":time,"principals":[],
            "creation":{"principals":[],"committedAt":time}});
        assert!(matches_record(&template, &row, Context::Point));
        row["id"]["rev"] = json!("source");
        assert!(!matches_record(&template, &row, Context::Point));
        assert!(matches_record(&template, &row, Context::Current));
        row["id"].as_object_mut().unwrap().remove("rev");
        row["current"] = json!(true);
        row["transaction"] = json!("source-cut");
        assert!(matches_record(&template, &row, Context::Current));
        for path in [
            "/body/imports/model/rev",
            "/body/definition/rev",
            "/id/id",
            "/authority",
            "/type",
            "/createdAt",
            "/provenance/committedAt",
            "/provenance/creation/committedAt",
        ] {
            let mut bad = row.clone();
            *bad.pointer_mut(path).unwrap() = json!("different");
            assert!(!matches_record(&template, &bad, Context::Current), "{path}");
        }
        for key in ["metadata", "extra", "retired", "storageClass"] {
            let mut bad = row.clone();
            bad[key] = json!({});
            assert!(!matches_record(&template, &bad, Context::Current), "{key}");
        }
        row["provenance"]["creation"]["principals"] =
            json!([{"id":"urn:actor","basis":"authenticated"}]);
        assert!(!matches_record(&template, &row, Context::Current));
    }
}
