use crate::{Value, json, json_input::strict_json, registry::Agents};
use futures_util::future::join_all;
use jiff::{Timestamp, ToSpan, civil::DateTime};
use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use regex_lite::Regex;
use std::{io, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    time::timeout,
};

const COMMANDS: [(&str, &[&str]); 4] = [
    ("codex", &["codex", "app-server"]),
    ("agy", &["agy", "usage", "--json"]),
    (
        "go",
        &["opencode", "api", "get", "/api/experimental/usage/limits"],
    ),
    (
        "claude",
        &[
            "claude",
            "--strict-mcp-config",
            "--setting-sources",
            "user",
            "--settings",
            r#"{"remoteControlAtStartup":false,"disableAllHooks":true}"#,
            "--print",
            "--no-session-persistence",
            "--output-format",
            "json",
            "/usage",
        ],
    ),
];
const MAX: u64 = 1 << 20;
fn unknown(reason: &str) -> Value {
    json!({"status":"unknown","reason":reason})
}
fn claude_reset(text: &str, now: Timestamp) -> Option<Timestamp> {
    let re = Regex::new(
        r"^(?:([A-Z][a-z]{2}) (\d{1,2}), )?(\d{1,2})(?::(\d{2}))?(am|pm) \(([\w/+-]+)\)$",
    )
    .ok()?;
    let parts = re.captures(text)?;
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
fn reset_at(value: &Value, millis: bool) -> Option<Timestamp> {
    if let Some(text) = value.as_str() {
        return text.parse().ok();
    }
    let us = value.as_f64()? * if millis { 1e3 } else { 1e6 };
    Timestamp::from_microsecond(us.round() as i64).ok()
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
        let re = Regex::new(r"^: (\d{1,3}(?:\.\d+)?)% used(?: · day \d+ of \d+)?$").ok()?;
        for line in d["result"].as_str()?.lines() {
            for (label, key) in [
                ("Current session", "5h"),
                ("Current week (all models)", "weekly"),
            ] {
                if let Some(value) = line.trim().strip_prefix(label) {
                    let (used, reset) = value.split_once(" · resets ").unwrap_or((value, ""));
                    let used = re.captures(used)?[1].parse::<f64>().ok()?;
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
                    reset(&bucket["reset_time"], false)?,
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
                reset(&item["resetsAt"], true)?,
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
                reset(&item["resetsAt"], false)?,
            )?;
        }
        Some(())
    }
}
fn reset(v: &Value, ms: bool) -> Option<Option<Timestamp>> {
    if v.is_null() {
        Some(None)
    } else {
        Some(Some(reset_at(v, ms)?))
    }
}
fn parse(source: &str, d: &Value, now: Timestamp) -> Option<Value> {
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

async fn codex(child: &mut Child) -> Option<Value> {
    let input = child.stdin.as_mut()?;
    let mut out = BufReader::new(child.stdout.take()?).take(MAX + 1);
    for packet in [
        json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":crate::NAME,"version":"1"}}}),
        json!({"method":"initialized"}),
        json!({"id":2,"method":"account/rateLimits/read","params":{}}),
    ] {
        input
            .write_all(format!("{packet}\n").as_bytes())
            .await
            .ok()?;
        let Some(id) = packet.get("id") else { continue };
        loop {
            let mut line = String::new();
            if out.read_line(&mut line).await.ok()? == 0 || out.limit() == 0 {
                return None;
            }
            let mut message = strict_json(&line)?;
            if message["id"] == *id {
                let result = message.get_mut("result")?.take();
                if id == 2 {
                    return Some(result);
                }
                break;
            }
        }
    }
    None
}
async fn read(source: &str, child: &mut Child) -> Option<Value> {
    let data = if source == "codex" {
        codex(child).await?
    } else {
        let mut text = String::new();
        child
            .stdout
            .take()?
            .take(MAX + 1)
            .read_to_string(&mut text)
            .await
            .ok()?;
        if text.len() > MAX as usize {
            return None;
        }
        if !child.wait().await.ok()?.success() {
            return Some(unknown("command_failed"));
        }
        strict_json(&text)?
    };
    parse(source, &data, Timestamp::now())
}
// Wrappers can exit while descendants still hold the output pipe.
struct Group(Pid);
impl Drop for Group {
    fn drop(&mut self) {
        let _ = killpg(self.0, Signal::SIGKILL);
    }
}
async fn query(source: &str, cmd: &[&str], limit: Duration) -> Value {
    let mut child = match Command::new(cmd[0])
        .args(&cmd[1..])
        .process_group(0)
        .stdin(if source == "codex" {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(c) => c,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return unknown("not_installed"),
        Err(_) => return unknown("command_failed"),
    };
    let group = child.id().map(|id| Group(Pid::from_raw(id as i32)));
    let result = timeout(limit, read(source, &mut child)).await;
    drop(group);
    let _ = timeout(Duration::from_millis(500), child.wait()).await;
    match result {
        Ok(Some(value)) => value,
        Ok(None) => unknown("invalid_response"),
        Err(_) => unknown("timeout"),
    }
}
pub async fn report(agents: &Agents) -> Value {
    let mut report = json!({});
    let results = join_all(
        COMMANDS
            .iter()
            .map(|(source, cmd)| query(source, cmd, Duration::from_secs(15))),
    )
    .await;
    for ((source, _), mut result) in COMMANDS.into_iter().zip(results) {
        result["profiles"] = json!([]);
        report[source] = result;
    }
    for (name, entry) in agents {
        for (profile, settings) in entry["profiles"].as_object().into_iter().flatten() {
            let source = settings["quota"].as_str().unwrap_or("unassigned");
            if report[source].is_null() {
                report[source] = unknown("not_configured");
                report[source]["profiles"] = json!([]);
            }
            if let Some(list) = report[source]["profiles"].as_array_mut() {
                list.push(json!({"name":name,"profile":profile}))
            }
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn stalled_source_times_out_without_losing_a_healthy_report() {
        let limit = Duration::from_secs(15);
        let report = r#"{"local_command":"usage","is_error":false,"subtype":"success","num_turns":0,"result":"Current week (all models): 30% used"}"#;
        let healthy = ["/bin/echo", report];
        let (stalled, available) = tokio::join!(
            biased;
            query("agy", &["python3", "-c", "import signal; signal.pause()"], limit),
            async {
                let result = query("claude", &healthy, limit).await;
                tokio::time::pause();
                tokio::time::advance(limit).await;
                result
            }
        );
        assert_eq!(stalled["status"], "unknown");
        assert_eq!(stalled["reason"], "timeout");
        assert!(stalled.get("windows").is_none());
        assert_eq!(available["windows"]["weekly"]["remaining_percent"], 70.);
    }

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
