use crate::Value;

#[derive(Default)]
enum Report {
    #[default]
    Missing,
    Single(Value),
    SplitNeonHigh,
    Conflicting,
}

#[derive(Default)]
pub(super) struct Selection {
    pub(super) option: Option<String>,
    report: Report,
}
impl Selection {
    pub(super) fn clear_report(&mut self) {
        self.report = Report::Missing;
    }
    pub(super) fn apply(&mut self, info: &Value) {
        let options = info["configOptions"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut reports = vec![];
        for o in options {
            if o["category"] == "model" || o["id"] == "model" {
                self.option = o["id"].as_str().map(str::to_owned);
                if !o["currentValue"].is_null() && o["currentValue"] != "" {
                    reports.push(&o["currentValue"])
                }
            }
        }
        let current = &info["models"]["currentModelId"];
        // Antigravity reports the same choice as a model plus level and as a single ID.
        let mut levels = options
            .iter()
            .filter(|o| o["id"] == "thought_level")
            .map(|o| &o["currentValue"]);
        if current == "gemini-4-neon-high"
            && levels.next().is_some_and(|v| v == "high")
            && levels.next().is_none()
            && options
                .iter()
                .any(|o| o["id"] == "model" && o["currentValue"] == "gemini-4-neon")
            && reports.iter().all(|&m| m == "gemini-4-neon")
        {
            self.report = Report::SplitNeonHigh;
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
            Report::SplitNeonHigh => model == "gemini-4-neon" || model == "gemini-4-neon-high",
            Report::Conflicting => false,
        };
        if matched { "matched" } else { "mismatch" }
    }
}
