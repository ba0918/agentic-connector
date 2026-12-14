use crate::storage;
use anyhow::{Result, ensure};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub(super) type Edit = (PathBuf, Option<String>, String);

pub(super) fn snapshot(path: &Path) -> Result<Option<String>> {
    ensure!(!path.is_symlink(), "conflict");
    match fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
pub(super) fn apply(edits: &[Edit]) -> Result<()> {
    for (i, (path, old, new)) in edits.iter().enumerate() {
        let unchanged = snapshot(path).is_ok_and(|current| current == *old);
        if unchanged && old.as_ref() == Some(new) {
            continue;
        }
        if !unchanged || storage::replace_exact(path, new).is_err() {
            for (p, previous, written) in edits[..i + usize::from(unchanged)].iter().rev() {
                if previous.as_ref() != Some(written)
                    && snapshot(p).is_ok_and(|s| s.as_ref() == Some(written))
                {
                    if let Some(text) = previous {
                        storage::replace_exact(p, text)?;
                    } else {
                        fs::remove_file(p)?;
                    }
                }
            }
            anyhow::bail!("messaging settings conflict");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn concurrent_settings_change_restores_original_files() -> Result<()> {
        for original in [Some("{ }\n\n"), None] {
            let dir = tempfile::tempdir()?;
            let first = dir.path().join(".claude.json");
            let second = dir.path().join("settings.json");
            if let Some(text) = original {
                fs::write(&first, text)?;
            }
            fs::write(&second, "{\"changed\":true}")?;
            let edits = [
                (first.clone(), original.map(String::from), "{}".into()),
                (second.clone(), Some("{}".into()), "{ }".into()),
            ];
            assert!(apply(&edits).is_err());
            assert_eq!(fs::read_to_string(first).ok().as_deref(), original);
            assert_eq!(fs::read_to_string(second)?, "{\"changed\":true}");
        }
        Ok(())
    }
}
