use crate::{
    Value, json,
    records::{self, fingerprint, unresolved},
    registry::Agents,
};
pub(super) struct Launch<'a> {
    pub(super) entry: &'a Value,
    pub(super) profile: &'a Value,
    profile_name: &'a str,
    fingerprint: String,
}

impl<'a> Launch<'a> {
    pub(super) fn resolve(
        agents: &'a Agents,
        row: &Value,
        job: &'a Value,
        old: Option<&'a Value>,
    ) -> Option<Self> {
        let entry = agents.get(row["name"].as_str()?)?;
        let name = job
            .get("profile")
            .or_else(|| old?.get("profile"))?
            .as_str()?;
        let profile = entry["profiles"].get(name)?;
        Some(Self {
            entry,
            profile,
            profile_name: name,
            fingerprint: fingerprint(profile, entry),
        })
    }

    pub(super) fn resume_blocker(
        &self,
        old: &Value,
        job: &Value,
        history: bool,
    ) -> Option<&'static str> {
        if !old["session"].as_str().is_some_and(|s| !s.is_empty()) {
            return Some("session_missing");
        }
        if old["agent"] != self.entry["agent"] {
            return Some("agent_changed");
        }
        if old["history"] != self.profile["history"] {
            return Some("history_changed");
        }
        if job.get("profile").is_none()
            && old["fingerprint"] != self.fingerprint
            && old["fingerprint"] != records::legacy_fingerprint(self.profile, self.entry)
        {
            return Some("profile_changed");
        }
        if !history && job.get("model").unwrap_or(&old["model"]) != &self.entry["model"] {
            return Some("model_changed");
        }
        if !history && unresolved(old).is_some() && job["continue_unknown"] != true {
            return Some("unknown");
        }
        None
    }

    pub(super) fn record(self, row: &mut Value) {
        row["agent"] = self.entry["agent"].clone();
        row["history"] = self.profile["history"].clone();
        row["model"] = self.entry["model"].clone();
        row["fingerprint"] = Value::String(self.fingerprint);
        row["profile"] = json!(self.profile_name);
    }
}
