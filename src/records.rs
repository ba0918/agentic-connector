use crate::{NAME, Value, json, storage};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const RETENTION: f64 = 90. * 86400.;
pub fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

// The original digest uses json.dumps(sort_keys=True), including its spaces,
// ASCII escapes, and signed exponents padded to at least two digits.
fn canonical(v: &Value, legacy: bool) -> String {
    match v {
        Value::String(_) => v
            .to_string()
            .encode_utf16()
            .map(|c| {
                if c >= 127 {
                    format!("\\u{c:04x}")
                } else {
                    String::from(c as u8 as char)
                }
            })
            .collect(),
        Value::Array(a) => format!(
            "[{}]",
            a.iter()
                .map(|v| canonical(v, legacy))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(k, v)| format!("{}: {}", canonical(&json!(k), legacy), canonical(v, legacy)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Number(n) if n.is_f64() => {
            // serde_json rounds shortest decimal ties like Python. Its fixed
            // notation extends one decade further, through exponent -5.
            let decimal = if legacy {
                format!("{:?}", n.as_f64().unwrap_or_default())
            } else {
                n.to_string()
            };
            if let Some((base, power)) = decimal.split_once('e')
                && let Ok(exp) = power.parse::<i32>()
            {
                format!("{base}e{exp:+03}")
            } else if let Some(digits) = decimal.trim_start_matches('-').strip_prefix("0.0000")
                && digits.starts_with(|c: char| matches!(c, '1'..='9'))
            {
                let sign = if decimal.starts_with('-') { "-" } else { "" };
                let (first, rest) = digits.split_at(1);
                let dot = if rest.is_empty() { "" } else { "." };
                format!("{sign}{first}{dot}{rest}e-05")
            } else {
                decimal
            }
        }
        _ => v.to_string(),
    }
}
pub fn fingerprint(profile: &Value, entry: &Value) -> String {
    digest(profile, entry, false)
}

pub fn legacy_fingerprint(profile: &Value, entry: &Value) -> String {
    digest(profile, entry, true)
}

fn digest(profile: &Value, entry: &Value, legacy: bool) -> String {
    let mut launch = profile.clone();
    if let Some(obj) = launch.as_object_mut() {
        obj.remove("quota");
    }
    let settings = json!([launch, entry["allow_unverified"] == true]);
    Sha256::digest(canonical(&settings, legacy))
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn latest(row: &Value) -> &Value {
    row.get("attempt").unwrap_or(row)
}
fn uncertain(work: &Value) -> bool {
    work["status"] == "unknown" || (work["status"] == "incomplete" && work["reason"] == "unknown")
}
pub fn unresolved(row: &Value) -> Option<&Value> {
    [latest(row), row].into_iter().find(|r| uncertain(r))
}
fn expired(row: &Value, now: f64) -> bool {
    unresolved(row).is_none()
        && latest(row)["time"]
            .as_f64()
            .is_some_and(|t| t <= now - RETENTION)
}
fn root() -> io::Result<PathBuf> {
    Ok(storage::xdg("XDG_DATA_HOME", ".local/share")?.join(NAME))
}
fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
pub fn path(id: &str) -> io::Result<PathBuf> {
    if !valid_id(id) {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok(root()?.join(format!("{id}.json")))
}
pub fn delete(id: &str) -> io::Result<&'static str> {
    let result = path(id).and_then(|p| {
        let _lock = storage::claim(&p, false)?;
        fs::remove_file(&p)
    });
    match result {
        Ok(()) => Ok("deleted"),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok("busy"),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok("not_found"),
        Err(e) => Err(e),
    }
}
pub fn read(path: &Path) -> io::Result<Value> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}
pub fn save(path: &Path, row: &Value) -> io::Result<()> {
    storage::replace(path, &row.to_string())
}
pub fn recover(path: &Path, row: &mut Value) -> io::Result<()> {
    fn interrupted(work: &mut Value) -> bool {
        if matches!(work["status"].as_str(), Some("starting" | "running")) {
            work["status"] = json!("unknown");
            true
        } else {
            false
        }
    }
    let changed = interrupted(row);
    if row.get_mut("attempt").is_some_and(interrupted) || changed {
        save(path, row)?
    }
    Ok(())
}
fn inspect(path: &Path, cwd: &Path) -> io::Result<Option<Value>> {
    let claim = match storage::claim(path, false) {
        Ok(lock) => Some(lock),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => None,
        Err(_) => return Ok(None),
    };
    let Ok(mut row) = read(path) else {
        return Ok(None);
    };
    if row["cwd"].as_str().map(Path::new) != Some(cwd)
        || row["id"].as_str() != path.file_stem().and_then(|s| s.to_str())
        || !row["status"].is_string()
        || !latest(&row)["status"].is_string()
        || !latest(&row)["time"].is_number()
    {
        return Ok(None);
    }
    if claim.is_some() {
        recover(path, &mut row)?;
        if expired(&row, now()) {
            fs::remove_file(path)?;
            return Ok(None);
        }
    }
    // Present legacy unconfirmed stops consistently without migrating stored bytes.
    if uncertain(&row) {
        row["status"] = json!("unknown");
    }
    if let Some(attempt) = row.get_mut("attempt")
        && uncertain(attempt)
    {
        attempt["status"] = json!("unknown");
    }
    Ok(Some(row))
}
fn visit_current(cwd: &Path, mut visit: impl FnMut(Value)) -> io::Result<()> {
    let base = root()?;
    if base.try_exists()? {
        for file in fs::read_dir(base)? {
            let p = file?.path();
            if !p.extension().is_some_and(|s| s == "json")
                || !p.file_stem().and_then(|s| s.to_str()).is_some_and(valid_id)
            {
                continue;
            }
            match inspect(&p, cwd) {
                Ok(Some(row)) => visit(row),
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => (),
            }
        }
    }
    Ok(())
}

pub fn recover_and_prune(cwd: &Path) -> io::Result<()> {
    visit_current(cwd, drop)
}

pub fn list(cwd: &Path) -> io::Result<Value> {
    let mut rows = vec![];
    visit_current(cwd, |row| rows.push(row))?;
    let time = |r: &Value| latest(r)["time"].as_f64().unwrap_or_default();
    rows.sort_by(|a, b| time(b).total_cmp(&time(a)));
    Ok(Value::Array(rows))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn python_profile_hash_rounds_decimal_ties_to_even() {
        let profile = json!({"idle":64.000030517578125,"total":1e16});
        assert_eq!(
            legacy_fingerprint(&profile, &json!({})),
            "ced5b0a140223f01b374d2d29f9d18468ba3e4e30018d862842ea2af57f86620"
        );
        assert_eq!(
            fingerprint(&profile, &json!({})),
            "cf4830430b799601dbd4eecb8da4e5ff46f8165ab4832130f327a87ec79eaf94"
        );
    }
    #[test]
    fn python_profile_hash_survives_unicode_and_float_formatting() {
        let profile = json!({"args":["日本語😃"],"command":"cmd","idle":1e-5,"total":1e6,"history":"id","permission":"deny"});
        assert_eq!(
            fingerprint(&profile, &json!({})),
            "d8f1af644a2f9067476a50c90d84f29a589c0c48b36cb71919b1809ad793569f"
        );
    }
    #[test]
    fn retention_counts_from_last_attempt_and_protects_unknown() {
        let mut row =
            json!({"status":"answered","time":1,"attempt":{"time":100,"status":"load_failed"}});
        assert!(!expired(&row, 99. + RETENTION));
        assert!(expired(&row, 100. + RETENTION));
        row["attempt"]["status"] = json!("unknown");
        assert!(!expired(&row, 200. + RETENTION));
    }
}
