use super::*;
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
pub(super) enum OperationBody {
    #[serde(rename = "operation")]
    Operation { op: LocalRef },
    #[serde(rename = "block")]
    Block { body: Block },
}
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
pub(super) enum LambdaBody {
    #[serde(rename = "expression")]
    Expression { expr: Expression },
    #[serde(rename = "block")]
    Block { body: Block },
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Block {
    pub(super) steps: Vec<Step>,
    #[serde(default, deserialize_with = "present")]
    pub(super) result: Option<Expression>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Step {
    #[serde(default, deserialize_with = "present")]
    pub(super) label: Option<String>,
    pub(super) call: CallExpression,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CallExpression {
    pub(super) op: LocalRef,
    pub(super) arguments: BTreeMap<String, Expression>,
}
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
pub(super) enum Expression {
    #[serde(rename = "literal")]
    Literal { value: Value },
    #[serde(rename = "bindingRef")]
    BindingRef {
        name: String,
        #[serde(default, deserialize_with = "present")]
        path: Option<Vec<String>>,
    },
    #[serde(rename = "record")]
    Record {
        fields: BTreeMap<String, Expression>,
    },
    #[serde(rename = "list")]
    List { items: Vec<Expression> },
    #[serde(rename = "lessThan")]
    LessThan {
        left: Box<Expression>,
        right: Box<Expression>,
    },
    #[serde(rename = "call")]
    Call {
        op: LocalRef,
        arguments: BTreeMap<String, Expression>,
    },
}
