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
fn rollback(edits: &[Edit]) -> Result<()> {
    let mut failed = false;
    for (path, previous, written) in edits.iter().rev() {
        if previous.as_ref() == Some(written) {
            continue;
        }
        match snapshot(path) {
            Ok(current) if current.as_ref() == Some(written) => {
                let restored = match previous {
                    Some(text) => storage::replace_exact(path, text),
                    None => fs::remove_file(path),
                };
                failed |= restored.is_err();
            }
            Ok(_) => (),
            Err(_) => failed = true,
        }
    }
    ensure!(!failed, "messaging settings conflict: rollback incomplete");
    Ok(())
}

pub(super) fn apply(edits: &[Edit]) -> Result<()> {
    for (i, (path, old, new)) in edits.iter().enumerate() {
        let unchanged = snapshot(path).is_ok_and(|current| current == *old);
        if unchanged && old.as_ref() == Some(new) {
            continue;
        }
        if !unchanged || storage::replace_exact(path, new).is_err() {
            rollback(&edits[..i + usize::from(unchanged)])?;
            anyhow::bail!("messaging settings conflict");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rollback_continues_after_one_directory_becomes_read_only() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir()?;
        let protected = dir.path().join("protected");
        fs::create_dir(&protected)?;
        let first = dir.path().join("first");
        let second = protected.join("second");
        fs::write(&first, "new")?;
        fs::write(&second, "new")?;
        fs::set_permissions(&protected, fs::Permissions::from_mode(0o500))?;
        let result = rollback(&[
            (first.clone(), Some("original".into()), "new".into()),
            (second, None, "new".into()),
        ]);
        fs::set_permissions(protected, fs::Permissions::from_mode(0o700))?;
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(first)?, "original");
        Ok(())
    }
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
