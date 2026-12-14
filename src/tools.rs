use crate::Value;
use std::sync::LazyLock;
pub static TOOLS: LazyLock<Vec<Value>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("tools.json")).expect("Bundled tool schemas are valid JSON")
});

pub fn valid_arguments(name: &str, args: &Value) -> bool {
    TOOLS
        .iter()
        .any(|t| t["name"] == name && valid(args, &t["inputSchema"]))
}

pub fn valid(value: &Value, schema: &Value) -> bool {
    let min = |k: &str| schema[k].as_u64().unwrap_or(0) as usize;
    match schema["type"].as_str() {
        Some("object") => value.as_object().is_some_and(|map| {
            map.len() >= min("minProperties")
                && schema["required"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .all(|k| k.as_str().is_some_and(|k| map.contains_key(k)))
                && map.iter().all(|(k, v)| {
                    !k.is_empty()
                        && valid(
                            v,
                            schema["properties"]
                                .get(k)
                                .unwrap_or(&schema["additionalProperties"]),
                        )
                })
        }),
        Some("array") => value.as_array().is_some_and(|items| {
            items.len() >= min("minItems")
                && schema["maxItems"]
                    .as_u64()
                    .is_none_or(|max| items.len() as u64 <= max)
                && items.iter().all(|v| valid(v, &schema["items"]))
        }),
        Some("number") => value.as_f64().is_some_and(|n| n > 0. && n.is_finite()),
        Some("boolean") => value.is_boolean(),
        Some("string") => value.as_str().is_some_and(|s| {
            !s.contains('\0')
                && s.trim().len() >= min("minLength")
                && schema["enum"].as_array().is_none_or(|a| a.contains(value))
        }),
        _ => false,
    }
}
