//! Resolve and edit the single writable record of a verified installation.
//! Model type-lookup and Core write-type-resolution, write-edit. The caller
//! binds the signature first and still owns authorization and atomic guards.
use crate::{Installation, Value, json};
use std::collections::BTreeSet;

#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    InvalidType,
    Unsupported,
    InvalidState,
}

impl Installation {
    /// Omission during a live edit retains the stored authority for an
    /// unchanged name. A supplied URI always requires the exact member.
    pub fn resolve_write(&self, args: &Value, live: bool) -> Result<(), Refusal> {
        use Refusal::*;
        let name = match args.get("type") {
            Some(Value::Null) if live => return Err(InvalidState),
            Some(Value::String(s)) => s.as_str(),
            None if live => self.member(),
            _ => return Err(InvalidType),
        };
        if let Some(a) = args.get("authority") {
            return if a.is_null() {
                Err(Unsupported)
            } else if a == self.authority() && name == self.member() {
                Ok(())
            } else {
                Err(InvalidType)
            };
        }
        if live && name == self.member() {
            return Ok(());
        }
        match self.lookup_type(name)? {
            None => Err(Unsupported),
            Some(pair) if pair == (self.authority(), self.member()) => Ok(()),
            _ => Err(InvalidType),
        }
    }

    /// Shared with intrinsic List. Resolve before inspecting any live row.
    /// None is a genuine miss outside reserved package bindings.
    pub fn lookup_type(&self, name: &str) -> Result<Option<(&str, &str)>, Refusal> {
        use Refusal::InvalidType;
        fn identity(r: &Value) -> Result<Option<(&str, &str)>, Refusal> {
            if r["type"] != "BeadType" {
                return Err(InvalidType);
            }
            let b = &r["body"];
            Ok(Some((
                b["packageAuthority"].as_str().ok_or(InvalidType)?,
                b["memberName"].as_str().ok_or(InvalidType)?,
            )))
        }
        if let Some(r) = self.points.get(name) {
            return identity(r);
        }
        if let Some((prefix, key)) = name.split_once('/') {
            if let Some(p) = self
                .points
                .values()
                .find(|p| p["type"] == "Package" && p["body"]["name"] == prefix)
            {
                let id = p["body"]["members"][key]["id"]
                    .as_str()
                    .ok_or(InvalidType)?;
                return identity(self.points.get(id).ok_or(InvalidType)?);
            }
        }
        let mut candidates = BTreeSet::new();
        for r in self.points.values().filter(|r| r["type"] == "BeadType") {
            let b = &r["body"];
            let key = b["memberName"].as_str().ok_or(InvalidType)?;
            if key == name || key.strip_suffix(name).is_some_and(|s| s.ends_with('/')) {
                candidates.insert((b["packageAuthority"].as_str().ok_or(InvalidType)?, key));
            }
        }
        if candidates.len() > 1 {
            return Err(InvalidType);
        }
        Ok(candidates.pop_first())
    }

    /// Use scratch copies so a failing second edit cannot leak the first.
    /// Only the two mutable values are available to JSON Patch.
    pub fn edit_values(
        &self,
        live: &Value,
        args: &Value,
    ) -> Result<(Value, Option<Value>), Refusal> {
        use Refusal::*;
        if live["authority"] != self.authority()
            || live["type"] != self.member()
            || live["retired"] == true
        {
            return Err(InvalidType);
        }
        self.resolve_write(args, true)?;
        let body = edit(live.get("body"), args.get("body"))?;
        let meta = match args.get("metadata") {
            None => live.get("metadata").cloned(),
            delta => Some(edit(live.get("metadata"), delta)?),
        };
        if (!self.accepts(&body)) || meta.as_ref().is_some_and(|v| !v.is_object()) {
            return Err(InvalidState);
        }
        Ok((body, meta))
    }
}

fn edit(old: Option<&Value>, delta: Option<&Value>) -> Result<Value, Refusal> {
    let mut result = old.cloned().unwrap_or_else(|| json!({}));
    let Some(d) = delta else {
        return Ok(result);
    };
    let bad = Refusal::InvalidState;
    match d["kind"].as_str() {
        Some("replace") => result = d.get("value").ok_or(bad)?.clone(),
        Some("merge") => {
            let patch = d["value"].as_object().ok_or(Refusal::InvalidState)?;
            result.as_object_mut().ok_or(bad)?.extend(patch.clone());
        }
        Some("jsonpatch") if old.is_some() => bdp_jsonpatch::apply_patch_with_test(
            &mut result,
            &d["operations"],
            crate::transfer::same_state,
        )
        .map_err(|_| bad)?,
        _ => return Err(bad),
    }
    Ok(result)
}
