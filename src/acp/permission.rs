use crate::{Value, json};
pub(super) fn matches_session(params: &Value, session: Option<&str>) -> bool {
    session.is_some_and(|s| !s.is_empty() && params["sessionId"] == s)
}
pub(super) fn permission(params: &Value, session: Option<&str>, allow: bool) -> Value {
    let allow = allow
        && matches_session(params, session)
        && params["toolCall"]["toolCallId"]
            .as_str()
            .is_some_and(|s| !s.is_empty());
    if let Some(options) = params["options"]
        .as_array()
        .filter(|a| a.iter().all(Value::is_object))
    {
        let mut counts = std::collections::HashMap::new();
        for option in options {
            if let Some(id) = option["optionId"].as_str() {
                *counts.entry(id).or_insert(0usize) += 1;
            }
        }
        for kind in ["allow_once", "reject_once"] {
            if kind == "allow_once" && !allow {
                continue;
            }
            for choice in options {
                if choice["kind"] == kind
                    && let Some(id) = choice["optionId"].as_str()
                    && !id.is_empty()
                    && counts.get(id) == Some(&1)
                {
                    return json!({"outcome":"selected","optionId":id});
                }
            }
        }
    }
    json!({"outcome":"cancelled"})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn duplicate_permission_ids_are_ambiguous_even_across_kinds() {
        let params = json!({"sessionId":"s","toolCall":{"toolCallId":"t"},"options":[
            {"kind":"allow_once","optionId":"shared"},
            {"kind":"allow_always","optionId":"shared"},
            {"kind":"reject_once","optionId":"no"}
        ]});
        assert_eq!(
            permission(&params, Some("s"), true),
            json!({"outcome":"selected","optionId":"no"})
        );
    }
    #[test]
    fn malformed_tool_ids_never_authorize() {
        for id in [json!(1), json!(["tool"])] {
            let request = json!({"sessionId":"s","toolCall":{"toolCallId":id},"options":[{"optionId":"yes","kind":"allow_once"}]});
            assert_eq!(
                permission(&request, Some("s"), true),
                json!({"outcome":"cancelled"})
            );
        }
    }
}
