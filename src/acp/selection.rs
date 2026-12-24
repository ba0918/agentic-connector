use crate::Value;

#[derive(Default)]
enum Report {
    #[default]
    Missing,
    Single(Value),
    Split {
        base: String,
        combined: String,
    },
    Conflicting,
}

#[derive(Default)]
pub(super) struct Selection {
    option: Option<String>,
    report: Report,
    offered: Option<String>,
    switching_to: Option<Value>,
    bracketed: bool,
    by_model_id: bool,
}

fn config_options(info: &Value) -> &[Value] {
    info["configOptions"].as_array().map_or(&[], Vec::as_slice)
}

fn model_option(option: &Value) -> bool {
    option["category"] == "model" || option["id"] == "model"
}

fn choices(option: &Value) -> &[Value] {
    option["options"].as_array().map_or(&[], Vec::as_slice)
}

fn offers(option: &Value, model: &str) -> bool {
    choices(option).iter().any(|choice| {
        choice["value"] == model || choices(choice).iter().any(|item| item["value"] == model)
    })
}

fn listed(info: &Value, model: &str) -> bool {
    info["models"]["availableModels"]
        .as_array()
        .is_some_and(|items| items.iter().any(|item| item["modelId"] == model))
}

fn single_model(options: &[Value]) -> Option<&Value> {
    let mut models = options.iter().filter(|o| model_option(o));
    let first = models.next()?;
    models.next().is_none().then_some(first)
}

fn model_and_level<'a>(options: &'a [Value], level_key: &str) -> Option<(&'a str, &'a str)> {
    let option = single_model(options)?;
    let base = option["currentValue"].as_str()?;
    let mut levels = options.iter().filter(|o| o[level_key] == "thought_level");
    let level = levels.next()?["currentValue"].as_str()?;
    if option["id"] != "model" || base.is_empty() || levels.next().is_some() || level.is_empty() {
        return None;
    }
    Some((base, level))
}

fn split_model(options: &[Value]) -> Option<(&str, String)> {
    let (base, level) = model_and_level(options, "id")?;
    Some((base, format!("{base}-{level}")))
}

fn bracketed_model(options: &[Value]) -> Option<(&str, String)> {
    // An option with this ID belongs to the hyphenated form, matched or not.
    if options.iter().any(|o| o["id"] == "thought_level") {
        return None;
    }
    let (base, level) = model_and_level(options, "category")?;
    Some((base, format!("{base}[{level}]")))
}

fn has_bracketed_level(model: &str) -> bool {
    model
        .strip_suffix(']')
        .and_then(|id| id.rsplit_once('['))
        .is_some_and(|(base, level)| !base.is_empty() && !level.is_empty())
}

impl Selection {
    pub(super) fn opened(&mut self, info: &Value, target: &Value) {
        // Config replies can omit the catalog. Retain only the requested ID.
        let options = config_options(info);
        self.offered = target
            .as_str()
            .filter(|id| {
                if options.iter().any(model_option) {
                    let Some(option) = single_model(options) else {
                        return false;
                    };
                    if option["id"].as_str().is_none_or(str::is_empty) {
                        return false;
                    }
                    if offers(option, id) {
                        return true;
                    }
                }
                listed(info, id)
            })
            .map(str::to_owned);
        self.apply(info);
        self.by_model_id = self.bracketed
            && target.as_str().is_some_and(|id| {
                has_bracketed_level(id) && !options.iter().any(|o| model_option(o) && offers(o, id))
            });
    }

    /// The option that selects the registered model, or `None` when only
    /// `session/set_model` accepts its ID.
    pub(super) fn switch_option(&self) -> Option<&str> {
        self.option.as_deref().filter(|_| !self.by_model_id)
    }

    pub(super) fn can_select(&self) -> bool {
        self.offered.is_some() && matches!(self.report, Report::Single(_) | Report::Split { .. })
    }

    pub(super) fn begin_switch(&mut self, model: &Value) {
        self.report = Report::Missing;
        self.switching_to = Some(model.clone());
    }
    pub(super) fn apply(&mut self, info: &Value) {
        // A later acknowledgement must not erase a contradictory switch update.
        if let Some(target) = &self.switching_to
            && self.check(target) == "mismatch"
        {
            return;
        }
        let options = config_options(info);
        let mut reports = vec![];
        for o in options {
            if model_option(o) {
                self.option = o["id"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned);
                if !o["currentValue"].is_null() && o["currentValue"] != "" {
                    reports.push(&o["currentValue"])
                }
            }
        }
        let current = &info["models"]["currentModelId"];
        // Older Neon reports omitted the catalog. Otherwise require explicit
        // evidence for the combined ID, not just a matching suffix.
        if let Some((base, combined)) = split_model(options)
            && (current.is_null() || current == "" || current == &combined)
            && (self.offered.as_deref() == Some(&combined)
                || listed(info, &combined)
                || (base == "gemini-4-neon" && current == "gemini-4-neon-high"))
        {
            self.report = Report::Split {
                base: base.to_owned(),
                combined,
            };
            return;
        }
        // Option updates omit currentModelId, so remember that this session
        // reported the bracketed form instead of inferring it from the options.
        if let Some((base, combined)) = bracketed_model(options)
            && (current == &combined || self.bracketed && (current.is_null() || current == ""))
        {
            self.bracketed = true;
            self.report = Report::Split {
                base: base.to_owned(),
                combined,
            };
            return;
        }
        if !current.is_null() && current != "" {
            reports.push(current)
        }
        if let Some(&first) = reports.first() {
            self.report = if reports.iter().all(|&v| v == first) {
                Report::Single(first.clone())
            } else {
                Report::Conflicting
            };
        }
    }
    pub(super) fn check(&self, model: &Value) -> &'static str {
        let matched = match &self.report {
            Report::Missing => return "unverified",
            Report::Single(id) => id == model,
            Report::Split { base, combined } => model == base || model == combined,
            Report::Conflicting => false,
        };
        if matched { "matched" } else { "mismatch" }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json;

    fn codex_options(model: &str, level: &str) -> Value {
        json!([
            {"id":"mode","category":"mode","type":"select","currentValue":"read-only","options":[{"value":"read-only"}]},
            {"id":"collaboration_mode","type":"select","currentValue":"default","options":[{"value":"default"}]},
            {"id":"model","category":"model","type":"select","currentValue":model,
             "options":[{"value":"gpt-6.3-astra"},{"value":"gpt-6.2-astra"}]},
            {"id":"reasoning_effort","category":"thought_level","type":"select","currentValue":level,
             "options":[{"value":"low"},{"value":"medium"},{"value":"high"}]},
            {"id":"fast-mode","type":"select","currentValue":"off","options":[{"value":"off"}]}
        ])
    }

    fn codex_session(current: &str) -> Value {
        json!({
            "models":{"currentModelId":current,"availableModels":[
                {"modelId":"gpt-6.2-astra[low]"},{"modelId":"gpt-6.2-astra[high]"},
                {"modelId":"gpt-6.3-astra[low]"},{"modelId":"gpt-6.3-astra[high]"}]},
            "modes":{"currentModeId":"read-only"},
            "configOptions":codex_options("gpt-6.2-astra", "low")
        })
    }

    fn opened(info: &Value, target: &str) -> Selection {
        let mut selection = Selection::default();
        selection.opened(info, &json!(target));
        selection
    }

    #[test]
    fn bracketed_model_id_matches_with_or_without_its_level() {
        let info = codex_session("gpt-6.2-astra[low]");
        for (target, expected) in [
            ("gpt-6.2-astra[low]", "matched"),
            ("gpt-6.2-astra", "matched"),
            ("gpt-6.2-astra[high]", "mismatch"),
            ("gpt-6.3-astra", "mismatch"),
            ("gpt-6.2-astra-low", "mismatch"),
        ] {
            assert_eq!(
                opened(&info, target).check(&json!(target)),
                expected,
                "{target}"
            );
        }
    }

    #[test]
    fn bracketed_model_id_must_agree_with_the_separate_options() {
        for current in ["gpt-6.2-astra[high]", "gpt-6.3-astra[low]"] {
            let selection = opened(&codex_session(current), current);
            assert_eq!(selection.check(&json!(current)), "mismatch");
            assert_eq!(selection.check(&json!("gpt-6.2-astra")), "mismatch");
        }
    }

    #[test]
    fn option_update_without_a_model_id_keeps_the_bracketed_form() {
        let target = json!("gpt-6.2-astra[low]");
        let mut selection = opened(&codex_session("gpt-6.2-astra[low]"), "gpt-6.2-astra[low]");
        selection.apply(&json!({"configOptions":codex_options("gpt-6.2-astra", "low")}));
        assert_eq!(selection.check(&target), "matched");
        selection.apply(&json!({"configOptions":codex_options("gpt-6.2-astra", "high")}));
        assert_eq!(selection.check(&target), "mismatch");
    }

    #[test]
    fn model_name_that_ends_in_brackets_is_still_selected_by_its_option() {
        let info = json!({
            "models":{"currentModelId":"sonnet[high]","availableModels":[{"modelId":"sonnet[high]"},{"modelId":"opus[1m]"}]},
            "configOptions":[
                {"id":"model","category":"model","currentValue":"sonnet",
                 "options":[{"value":"sonnet"},{"value":"opus[1m]"}]},
                {"id":"effort","category":"thought_level","currentValue":"high"}]
        });
        let selection = opened(&info, "opus[1m]");
        assert_eq!(selection.check(&json!("opus[1m]")), "mismatch");
        assert!(selection.can_select());
        assert_eq!(selection.switch_option(), Some("model"));
    }

    #[test]
    fn thought_level_option_id_never_uses_the_bracketed_form() {
        let target = "gemini-4-neon[high]";
        for current in [json!(null), json!("gemini-4-neon-high"), json!(target)] {
            let info = json!({
                "models":{"currentModelId":current,"availableModels":[]},
                "configOptions":[
                    {"id":"model","category":"model","currentValue":"gemini-4-neon"},
                    {"id":"thought_level","category":"thought_level","currentValue":"high"}]
            });
            assert_eq!(
                opened(&info, target).check(&json!(target)),
                "mismatch",
                "{current}"
            );
        }
    }
}
