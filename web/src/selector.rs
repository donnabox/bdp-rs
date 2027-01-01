//! Core Show projection. Traverse the original indices once and keep raw
//! scalar tokens, including numbers outside the local floating-point range.
use super::{binding::Failure, create::compile};
use crate::unique_names;
use serde_json::{Value, value::RawValue};
use std::{collections::BTreeMap, sync::OnceLock};

#[derive(Default)]
pub struct Selector {
    include: bool,
    omit: bool,
    children: BTreeMap<String, Selector>,
}

impl Selector {
    pub fn parse(input: &str) -> Result<Self, Failure> {
        let invalid = Failure::Invalid;
        if !unique_names(input.as_bytes()) {
            return Err(invalid);
        }
        let v: Value = serde_json::from_str(input).map_err(|_| invalid)?;
        static CHECK: OnceLock<jsonschema::Validator> = OnceLock::new();
        if !CHECK.get_or_init(|| compile("selector")).is_valid(&v) {
            return Err(invalid);
        }
        let mut root = Self {
            include: v.get("include").is_none(),
            ..Self::default()
        };
        for name in ["include", "omit"] {
            for path in v[name].as_array().into_iter().flatten() {
                let pointer = path.as_str().ok_or(invalid)?;
                let mut node = &mut root;
                if !pointer.is_empty() {
                    for (i, part) in pointer
                        .strip_prefix('/')
                        .ok_or(invalid)?
                        .split('/')
                        .enumerate()
                    {
                        // Bound recursive drop as well as traversal.
                        if i >= 128 || part.split('~').skip(1).any(|p| !p.starts_with(['0', '1'])) {
                            return Err(invalid);
                        }
                        let key = part.replace("~1", "/").replace("~0", "~");
                        node = node.children.entry(key).or_default();
                    }
                }
                if name == "include" {
                    node.include = true
                } else {
                    node.omit = true
                }
            }
        }
        if v["expand"].as_array().is_some_and(|a| !a.is_empty()) {
            return Err(Failure::Unsupported);
        }
        Ok(root)
    }

    /// Input is a complete authorized local representation. Preserve its
    /// identity even when the root is omitted. Model operation-limits-read
    /// forbids carrying a completeness assertion on a projected descriptor.
    pub fn project(&self, text: &str) -> serde_json::Result<String> {
        self.render(text, false)
    }

    /// Project a point from a verified installation. A user type with
    /// the same local name does not establish Model descriptor identity.
    pub fn installed(
        &self,
        catalog: &crate::Installation,
        id: &str,
    ) -> serde_json::Result<Option<String>> {
        let Some(row) = catalog.points().get(id) else {
            return Ok(None);
        };
        self.render(
            &row.to_string(),
            row["type"] == "Operation"
                && row["authority"]
                    == catalog.points()["sys/packages/model"]["body"]["packageAuthority"],
        )
        .map(Some)
    }

    fn render(&self, text: &str, operation: bool) -> serde_json::Result<String> {
        let input: BTreeMap<String, &RawValue> = serde_json::from_str(text)?;
        let mut out = BTreeMap::new();
        for (key, raw) in input {
            if matches!(key.as_str(), "id" | "type") {
                out.insert(key, raw.to_owned());
            } else if !self.omit {
                if let Some(mut value) = self.child(&key, raw, self.include)? {
                    if operation && key == "body" && value.get().starts_with('{') {
                        let mut body: BTreeMap<String, &RawValue> =
                            serde_json::from_str(value.get())?;
                        body.remove("limitsFor");
                        value = serde_json::value::to_raw_value(&body)?;
                    }
                    out.insert(key, value);
                }
            }
        }
        serde_json::to_string(&out)
    }

    fn child(
        &self,
        key: &str,
        raw: &RawValue,
        all: bool,
    ) -> serde_json::Result<Option<Box<RawValue>>> {
        let Some(node) = self.children.get(key) else {
            return Ok(all.then(|| raw.to_owned()));
        };
        if node.omit {
            return Ok(None);
        }
        let keep = all || node.include;
        if node.children.is_empty() {
            return Ok(keep.then(|| raw.to_owned()));
        }
        match raw.get().as_bytes()[0] {
            b'[' => {
                let mut out = Vec::new();
                for (i, v) in serde_json::from_str::<Vec<&RawValue>>(raw.get())?
                    .into_iter()
                    .enumerate()
                {
                    if let Some(val) = node.child(&i.to_string(), v, keep)? {
                        out.push(val)
                    }
                }
                (keep || !out.is_empty())
                    .then(|| serde_json::value::to_raw_value(&out))
                    .transpose()
            }
            b'{' => {
                let mut out = BTreeMap::new();
                for (k, v) in serde_json::from_str::<BTreeMap<String, &RawValue>>(raw.get())? {
                    if let Some(val) = node.child(&k, v, keep)? {
                        out.insert(k, val);
                    }
                }
                (keep || !out.is_empty())
                    .then(|| serde_json::value::to_raw_value(&out))
                    .transpose()
            }
            _ => Ok(keep.then(|| raw.to_owned())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const ROW: &str = r#"{"id":{"id":"i","rev":"r"},"type":"X","body":{"tags":[[0,1],[2,3]],"a/b":{"~":900719925474099312345}}}"#;
    #[test]
    fn original_indices() {
        let apply = |s: &str| Selector::parse(s).unwrap().project(ROW).unwrap();
        let identity = r#"{"id":{"id":"i","rev":"r"},"type":"X"}"#;
        for s in [
            r#"{"include":[]}"#,
            r#"{"omit":[""]}"#,
            r#"{"include":["/body/tags/1/0"],"omit":["/body/tags/1/0"]}"#,
        ] {
            assert_eq!(apply(s), identity);
        }
        let result = apply(
            r#"{"include":["/body/tags/1","/body/a~1b/~0"],"omit":["/body/tags/0","/body/tags/1/0","/id","/type"]}"#,
        );
        assert!(result.contains("900719925474099312345"));
        assert!(result.contains(r#""tags":[[3]]"#));
        assert!(
            apply(r#"{"include":["/body/tags/0"],"omit":["/body/tags/0/0","/body/tags/0/1"]}"#)
                .contains("[[]]")
        );
    }
    #[test]
    fn validation() {
        for s in [
            r#"{"include":["foo"]}"#,
            r#"{"omit":["/~3"]}"#,
            r#"{"omit":[],"o\u006dit":[]}"#,
            r#"{"include":null}"#,
        ] {
            assert!(matches!(Selector::parse(s), Err(Failure::Invalid)));
        }
        assert!(matches!(
            Selector::parse(r#"{"expand":["name"]}"#),
            Err(Failure::Unsupported)
        ));
        let ordinary = r#"{"type":"Operation","id":{"id":"a"},"body":{"limitsFor":"user"}}"#;
        assert!(
            Selector::parse("{}")
                .unwrap()
                .project(ordinary)
                .unwrap()
                .contains("user")
        );
        let out=Selector::parse(r#"{"expand":[],"omit":["/body/limits"]}"#).unwrap()
          .render(r#"{"type":"Operation","id":{"id":"a"},"body":{"limitsFor":"1.0.0","limits":{"predicate":false}}}"#,true).unwrap();
        assert!(!out.contains("limits"));
    }
}
