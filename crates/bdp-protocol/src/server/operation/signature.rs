use super::*;

// The experiment rejects unsupported constraints instead of silently weakening them.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Signature {
    #[serde(default)]
    parameters: Vec<Param>,
    #[serde(default, deserialize_with = "present")]
    success: Option<Schema>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Param {
    name: String,
    r#type: Schema,
    #[serde(default)]
    required: bool,
}
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
enum Schema {
    Any,
    Scalar { of: Scalar },
    Literal { value: Value },
    Array { element: Box<Schema> },
    Union { options: Vec<Schema> },
    Record { properties: Vec<Param>, open: bool },
}
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Scalar {
    String,
    Integer,
    Number,
    Bool,
}
impl Schema {
    fn accepts(&self, v: &Value) -> bool {
        match self {
            Self::Any => true,
            Self::Scalar { of } => match of {
                Scalar::String => v.is_string(),
                Scalar::Integer => v.is_u64() || v.is_i64(),
                Scalar::Number => v.is_number(),
                Scalar::Bool => v.is_boolean(),
            },
            Self::Literal { value } => value == v,
            Self::Array { element } => v
                .as_array()
                .is_some_and(|a| a.iter().all(|v| element.accepts(v))),
            Self::Union { options } => options.iter().any(|s| s.accepts(v)),
            Self::Record { properties, open } => v
                .as_object()
                .is_some_and(|a| matches_fields(properties, a, *open)),
        }
    }
}
fn matches_fields(ps: &[Param], env: &Env, open: bool) -> bool {
    (open || env.keys().all(|k| ps.iter().any(|p| p.name == *k)))
        && ps.iter().all(|p| match env.get(&p.name) {
            None => !p.required,
            Some(v) => p.r#type.accepts(v),
        })
}
impl Signature {
    pub(super) fn check_names(&self, args: &BTreeMap<String, Expression>) -> Result<()> {
        super::check_names(
            args.keys(),
            self.parameters
                .iter()
                .map(|p| (p.name.as_str(), p.required)),
        )
    }
    pub(super) fn names(&self) -> Result<BTreeSet<String>> {
        let mut names = BTreeSet::new();
        for p in &self.parameters {
            if !local_name(&p.name) || !names.insert(p.name.clone()) {
                return Err(invalid("invalid or duplicate parameter"));
            }
        }
        Ok(names)
    }
    pub(super) fn bind(&self, env: &mut Env, project: bool) -> Result<()> {
        if project {
            env.retain(|name, _| self.parameters.iter().any(|p| p.name == *name))
        }
        if matches_fields(&self.parameters, env, false) {
            Ok(())
        } else {
            Err(invalid("arguments do not match lambda signature"))
        }
    }
    pub(super) fn result(&self, v: &Value) -> Result<()> {
        if self.success.as_ref().is_some_and(|s| !s.accepts(v)) {
            return Err(Error::Unprocessable(
                "lambda result does not match signature".into(),
            ));
        }
        Ok(())
    }
}
