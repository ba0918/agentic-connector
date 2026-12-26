use crate::{Value, json};
use anyhow::{Context, Result};
use jsonc_parser::{ParseOptions, ast::Value as Node, parse_to_ast};
pub fn parse(text: &str, comments: bool) -> Result<Node<'_>> {
    let options = ParseOptions {
        allow_comments: comments,
        allow_trailing_commas: comments,
        allow_loose_object_property_names: false,
        allow_missing_commas: false,
        allow_single_quoted_strings: false,
        allow_hexadecimal_numbers: false,
        allow_unary_plus_numbers: false,
        allow_bare_decimal_point_numbers: false,
        allow_non_finite_numbers: false,
        allow_extended_string_escapes: false,
    };
    parse_to_ast(text, &Default::default(), &options)?
        .value
        .context("Empty JSON")
}

pub fn unique(node: &Node<'_>) -> Option<Value> {
    unique_value(node).ok()
}

pub enum ValueError {
    DuplicateKey,
    InvalidNumber,
}

pub fn unique_value(node: &Node<'_>) -> Result<Value, ValueError> {
    Ok(match node {
        Node::Object(obj) => {
            let mut map = serde_json::Map::new();
            for prop in &obj.properties {
                if map
                    .insert(prop.name.as_str().into(), unique_value(&prop.value)?)
                    .is_some()
                {
                    return Err(ValueError::DuplicateKey);
                }
            }
            Value::Object(map)
        }
        Node::Array(a) => Value::Array(
            a.elements
                .iter()
                .map(unique_value)
                .collect::<Result<_, _>>()?,
        ),
        Node::StringLit(s) => json!(s.value),
        Node::NumberLit(n) => {
            serde_json::from_str(n.value).map_err(|_| ValueError::InvalidNumber)?
        }
        Node::BooleanLit(b) => json!(b.value),
        Node::NullKeyword(_) => Value::Null,
    })
}

pub fn strict_json(text: &str) -> Option<Value> {
    serde_json::from_str::<Value>(text).ok()?;
    unique(&parse(text, false).ok()?)
}
