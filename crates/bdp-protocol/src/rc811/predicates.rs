//! Protocol list-predicates. Parse once, before looking at the population.
use super::{binding::Failure, catalog::leaf::Installation};
use bdp_primitives::decimal;
use serde_json::value::RawValue;
use std::collections::BTreeMap;

#[derive(Debug, PartialEq)]
enum Scalar {
    Null,
    Bool(bool),
    Text(String),
    Number(bool, String, i64),
}
impl Scalar {
    fn read(s: &str) -> Option<Self> {
        Some(match s {
            "null" => Self::Null,
            "true" => Self::Bool(true),
            "false" => Self::Bool(false),
            s if s.starts_with('"') => Self::Text(serde_json::from_str(s).ok()?),
            s if s.starts_with(['[', '{']) => return None,
            s => {
                let (sign, n, p) = decimal(s)?;
                Self::Number(sign, n, p)
            }
        })
    }
    fn query(s: &str) -> Result<Self, Failure> {
        match serde_json::from_str::<&RawValue>(s) {
            Ok(raw) => Self::read(raw.get()).ok_or(Failure::Invalid),
            Err(_)
                if matches!(
                    s.trim_start().as_bytes().first(),
                    Some(b'"' | b'[' | b'{' | b'-' | b'0'..=b'9')
                ) =>
            {
                Err(Failure::Invalid)
            }
            Err(_) => Ok(Self::Text(s.to_owned())),
        }
    }
}

pub struct Predicates<'a> {
    identity: Option<(Option<&'a str>, &'a str)>,
    fields: Vec<(&'a str, Scalar)>,
}
impl<'a> Predicates<'a> {
    pub fn bind(
        q: &'a BTreeMap<String, String>,
        catalog: Option<&'a Installation>,
    ) -> Result<Self, Failure> {
        let identity = match q.get("type") {
            None => None,
            Some(name) if name.is_empty() => return Err(Failure::Invalid),
            Some(name) => Some(
                match catalog
                    .map(|c| c.lookup_type(name))
                    .transpose()
                    .map_err(|_| Failure::Invalid)?
                    .flatten()
                {
                    Some((a, k)) => (Some(a), k),
                    None => (None, name.as_str()),
                },
            ),
        };
        let mut fields = vec![];
        for (key, v) in q {
            if let Some(field) = key.strip_prefix("body.") {
                if field.is_empty() {
                    return Err(Failure::Invalid);
                }
                fields.push((field, Scalar::query(v)?));
            }
        }
        Ok(Self { identity, fields })
    }
    pub fn matches(&self, text: &str) -> serde_json::Result<bool> {
        if self.identity.is_none() && self.fields.is_empty() {
            return Ok(true);
        }
        let row: BTreeMap<String, &RawValue> = serde_json::from_str(text)?;
        if let Some((authority, kind)) = self.identity {
            let string = |key: &str| {
                row.get(key)
                    .and_then(|v| serde_json::from_str::<String>(v.get()).ok())
            };
            if string("authority").as_deref() != authority
                || string("type").as_deref() != Some(kind)
            {
                return Ok(false);
            }
        }
        if self.fields.is_empty() {
            return Ok(true);
        }
        let Some(body) = row.get("body").filter(|v| v.get().starts_with('{')) else {
            return Ok(false);
        };
        let fields: BTreeMap<String, &RawValue> = serde_json::from_str(body.get())?;
        Ok(self
            .fields
            .iter()
            .all(|(k, v)| fields.get(*k).and_then(|r| Scalar::read(r.get())).as_ref() == Some(v)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact() {
        let row = r#"{"type":"X","body":{"x":900719925474099312345,"n":null,"a.b":true,"t":"01"}}"#;
        for (key, value, expected) in [
            ("x", "900719925474099312345.0", true),
            ("x", "900719925474099312344", false),
            ("n", "null", true),
            ("z", "null", false),
            ("a.b", "true", true),
            ("a.b", "1", false),
            ("t", r#""01""#, true),
        ] {
            let q = BTreeMap::from([(format!("body.{key}"), value.into())]);
            assert_eq!(
                Predicates::bind(&q, None).unwrap().matches(row).unwrap(),
                expected
            );
        }
        for bad in ["01", "-", "1x", "[1]", "{}", "\"", "10e9223372036854775807"] {
            assert!(Scalar::query(bad).is_err(), "{bad}");
        }
    }
}
