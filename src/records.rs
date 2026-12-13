use crate::{NAME, Value, json, storage};
mod fingerprint;
pub use fingerprint::{fingerprint, legacy_fingerprint};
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
fn root(create: bool) -> io::Result<Option<(fs::File, PathBuf)>> {
    let requested = storage::xdg("XDG_DATA_HOME", ".local/share")?.join(NAME);
    let (file, base, tail) = storage::resolve(&requested, true)?;
    let mut root = base.clone();
    root.extend(&tail);
    if storage::overlaps_coordinator(&file, &root)? {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    if !create && !tail.as_os_str().is_empty() {
        storage::archive::check_recovery_directory(&file)?;
        return Ok(None);
    }
    let file = storage::create_tail(
        file,
        base,
        &tail,
        storage::archive::check_recovery_directory,
    )?;
    if storage::pinned(&file).canonicalize()? != root {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok(Some((file, root)))
}

pub struct RecordPath {
    directory: fs::File,
    location: PathBuf,
    path: PathBuf,
}

impl RecordPath {
    pub fn checked(&self) -> io::Result<&Path> {
        // A moved store is still a storage outage. Never redirect progress
        // or the final result to whatever replaced it.
        if storage::pinned(&self.directory).canonicalize()? != self.location {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(&self.path)
    }

    #[cfg(test)]
    pub fn fixture(path: &Path) -> Self {
        let location = path.parent().unwrap().canonicalize().unwrap();
        let directory = fs::File::open(&location).unwrap();
        let path = storage::pinned(&directory).join(path.file_name().unwrap());
        Self {
            directory,
            location,
            path,
        }
    }
}

impl std::ops::Deref for RecordPath {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.path
    }
}
pub fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
pub fn path(id: &str, create: bool) -> io::Result<RecordPath> {
    if !valid_id(id) {
        return Err(io::ErrorKind::NotFound.into());
    }
    let (directory, location) = root(create)?.ok_or(io::ErrorKind::NotFound)?;
    let path = storage::pinned(&directory).join(format!("{id}.json"));
    Ok(RecordPath {
        directory,
        location,
        path,
    })
}
pub fn delete(id: &str) -> io::Result<&'static str> {
    let result = path(id, false).and_then(|p| {
        let _lock = storage::claim(&p, false)?;
        fs::remove_file(p.checked()?)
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
    if let Some((base, _)) = root(false)? {
        for file in fs::read_dir(storage::pinned(&base))? {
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
    fn retention_counts_from_last_attempt_and_protects_unknown() {
        let mut row =
            json!({"status":"answered","time":1,"attempt":{"time":100,"status":"load_failed"}});
        assert!(!expired(&row, 99. + RETENTION));
        assert!(expired(&row, 100. + RETENTION));
        row["attempt"]["status"] = json!("unknown");
        assert!(!expired(&row, 200. + RETENTION));
    }
}
