use crate::{Value, json};
use jiff::{Timestamp, ToSpan, civil::DateTime};
use regex_lite::Regex;
use std::sync::LazyLock;

static RESET_TIME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:([A-Z][a-z]{2}) (\d{1,2}), )?(\d{1,2})(?::(\d{2}))?(am|pm) \(([\w/+-]+)\)$")
        .expect("Valid Claude reset time pattern")
});
static USAGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^: (\d{1,3}(?:\.\d+)?)% used(?: · day \d+ of \d+)?$")
        .expect("Valid Claude usage pattern")
});

fn claude_reset(text: &str, now: Timestamp) -> Option<Timestamp> {
    let parts = RESET_TIME.captures(text)?;
    let zone = &parts[6];
    let local = now.in_tz(zone).ok()?.datetime();
    let hour: i8 = parts[3].parse().ok()?;
    if !(1..=12).contains(&hour) {
        return None;
    }
    let hour = hour % 12 + if &parts[5] == "pm" { 12 } else { 0 };
    let minute = parts.get(4).map_or("0", |m| m.as_str()).parse().ok()?;
    let (year, month, day) = if let Some(name) = parts.get(1) {
        let month = "Jan Feb Mar Apr May Jun Jul Aug Sep Oct Nov Dec"
            .split_whitespace()
            .position(|s| s == name.as_str())? as i8
            + 1;
        (
            local.year() + i16::from(month < local.month()),
            month,
            parts[2].parse().ok()?,
        )
    } else {
        (local.year(), local.month(), local.day())
    };
    let mut reset = DateTime::new(year, month, day, hour, minute, 0, 0).ok()?;
    if parts.get(1).is_none() && reset < local {
        reset = reset.checked_add(1.day()).ok()?
    }
    if reset < local || reset > local.checked_add(7.days()).ok()? {
        return None;
    }
    Some(reset.in_tz(zone).ok()?.timestamp())
}

#[derive(Clone, Copy)]
enum EpochUnit {
    Seconds,
    Milliseconds,
}

fn optional_reset(value: &Value, unit: EpochUnit) -> Option<Option<Timestamp>> {
    // Missing dates are allowed, malformed dates invalidate the source.
    match value {
        Value::Null => Some(None),
        Value::String(text) => text.parse().ok().map(Some),
        _ => {
            let scale = match unit {
                EpochUnit::Seconds => 1e6,
                EpochUnit::Milliseconds => 1e3,
            };
            let micros = (value.as_f64()? * scale).round() as i64;
            Timestamp::from_microsecond(micros).ok().map(Some)
        }
    }
}

// Python's Decimal(str(value)) uses the even shortest spelling on a tie.
// serde_json makes the same choice, while Rust's Display can round up instead.
fn decimal_parts(value: f64) -> Option<(u128, i32)> {
    let decimal = serde_json::to_string(&value.abs()).ok()?;
    let (mantissa, exponent) = match decimal.split_once('e') {
        Some((m, e)) => (m, e.parse::<i32>().ok()?),
        None => (decimal.as_str(), 0),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = format!("{whole}{fraction}").parse().ok()?;
    Some((digits, exponent - fraction.len() as i32))
}

fn remaining(used: f64) -> Option<f64> {
    if !(0.0..=100.).contains(&used) {
        return None;
    }
    let (digits, exponent) = decimal_parts(used)?;
    if exponent >= 0 {
        return Some(100. - used);
    }
    let Some(hundred) = 10_u128.checked_pow(exponent.unsigned_abs() + 2) else {
        // Only tiny fractions of a percent need this many decimal places.
        return Some(100.);
    };
    format!("{}e{exponent}", hundred - digits).parse().ok()
}

fn fraction_percent(fraction: f64) -> Option<f64> {
    if !(0.0..=1.).contains(&fraction) {
        return None;
    }
    let (digits, exponent) = decimal_parts(fraction)?;
    format!("{digits}e{}", exponent + 2).parse().ok()
}
#[derive(Default)]
struct Limits {
    windows: serde_json::Map<String, Value>,
    limited: bool,
}
impl Limits {
    fn add(&mut self, key: &str, left: f64, reset: Option<Timestamp>) -> Option<()> {
        if !(0.0..=100.).contains(&left) || self.windows.contains_key(key) {
            return None;
        }
        let mut window = json!({"remaining_percent":left});
        if let Some(ts) = reset {
            window["resets_at"] = json!(if ts.subsec_microsecond() == 0 {
                ts.to_string()
            } else {
                format!("{ts:.6}")
            });
        }
        self.windows.insert(key.to_owned(), window);
        Some(())
    }
    fn claude(&mut self, d: &Value, now: Timestamp) -> Option<()> {
        if d["local_command"] != "usage"
            || d["is_error"] != false
            || d["subtype"] != "success"
            || d["num_turns"] != 0
        {
            return None;
        }
        for line in d["result"].as_str()?.lines() {
            for (label, key) in [
                ("Current session", "5h"),
                ("Current week (all models)", "weekly"),
            ] {
                if let Some(value) = line.trim().strip_prefix(label) {
                    let (used, reset) = value.split_once(" · resets ").unwrap_or((value, ""));
                    let used = USAGE.captures(used)?[1].parse::<f64>().ok()?;
                    self.add(key, remaining(used)?, claude_reset(reset, now))?
                }
            }
        }
        self.windows.contains_key("weekly").then_some(())
    }
    fn agy(&mut self, d: &Value) -> Option<()> {
        for group in d["command"]["data"]["groups"].as_array()? {
            for bucket in group["buckets"].as_array()? {
                let key = match bucket["id"].as_str()? {
                    "gemini-5h" => "5h",
                    "gemini-weekly" => "weekly",
                    _ => continue,
                };
                self.add(
                    key,
                    fraction_percent(bucket["remaining_fraction"].as_f64()?)?,
                    optional_reset(&bucket["reset_time"], EpochUnit::Seconds)?,
                )?;
            }
        }
        (self.windows.len() == 2).then_some(())
    }
    fn go(&mut self, d: &Value) -> Option<()> {
        for key in ["rolling", "weekly", "monthly"] {
            let item = &d["data"]["go"][key];
            self.limited |= item["limited"].as_bool()?;
            self.add(
                key,
                remaining(item["percent"].as_f64()?)?,
                optional_reset(&item["resetsAt"], EpochUnit::Milliseconds)?,
            )?;
        }
        Some(())
    }
    fn codex(&mut self, d: &Value) -> Option<()> {
        let usage = &d["rateLimitsByLimitId"]["codex"];
        if let Some(allowed) = d
            .get("ordinaryUsageAllowed")
            .or_else(|| usage.get("ordinaryUsageAllowed"))
        {
            self.limited = !allowed.as_bool()?
        }
        for (key, label) in [("primary", "5h"), ("secondary", "weekly")] {
            let item = usage.get(key)?;
            if key == "secondary" && item.is_null() {
                continue;
            }
            let label = if item["windowDurationMins"].is_null() {
                label.to_owned()
            } else {
                match item["windowDurationMins"].as_u64()? {
                    0 => return None,
                    300 => "5h".into(),
                    10080 => "weekly".into(),
                    n => format!("{n}m"),
                }
            };
            self.add(
                &label,
                remaining(item["usedPercent"].as_f64()?)?,
                optional_reset(&item["resetsAt"], EpochUnit::Seconds)?,
            )?;
        }
        Some(())
    }
}

pub(super) fn parse(source: &str, d: &Value, now: Timestamp) -> Option<Value> {
    let mut limits = Limits::default();
    match source {
        "claude" => limits.claude(d, now)?,
        "agy" => limits.agy(d)?,
        "go" => limits.go(d)?,
        "codex" => limits.codex(d)?,
        _ => return None,
    }
    let left = limits
        .windows
        .values()
        .filter_map(|w| w["remaining_percent"].as_f64())
        .reduce(f64::min)?;
    let status = if limits.limited || left == 0. {
        "exhausted"
    } else if left <= 10. {
        "low"
    } else {
        "available"
    };
    Some(json!({"status":status,"windows":limits.windows}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn weekly_reset_crosses_year_and_session_reset_crosses_midnight() {
        for (now, text, expected) in [
            (
                "2026-12-27T08:00:00Z",
                "Jan 2, 5pm (Asia/Tokyo)",
                "2027-01-02T08:00:00Z",
            ),
            (
                "2026-12-13T14:00:00Z",
                "12:30am (Asia/Tokyo)",
                "2026-12-13T15:30:00Z",
            ),
        ] {
            assert_eq!(
                claude_reset(text, now.parse().unwrap())
                    .unwrap()
                    .to_string(),
                expected
            );
        }
    }
}
