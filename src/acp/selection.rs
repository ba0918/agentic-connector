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
    pub(super) option: Option<String>,
    report: Report,
    offered: Option<String>,
    switching_to: Option<Value>,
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

fn split_model(options: &[Value]) -> Option<(&str, String)> {
    let option = single_model(options)?;
    let base = option["currentValue"].as_str()?;
    let mut levels = options.iter().filter(|o| o["id"] == "thought_level");
    let level = levels.next()?["currentValue"].as_str()?;
    if option["id"] != "model" || base.is_empty() || levels.next().is_some() || level.is_empty() {
        return None;
    }
    Some((base, format!("{base}-{level}")))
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
