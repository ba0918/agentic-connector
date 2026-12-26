use super::EditError;
use crate::storage;
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// What an edit leaves at its path.
pub(super) enum Content {
    Text(String),
    Removed,
}
impl<T: Into<String>> From<T> for Content {
    fn from(text: T) -> Self {
        Self::Text(text.into())
    }
}
impl Content {
    fn matches(&self, current: Option<&String>) -> bool {
        match self {
            Self::Text(text) => current == Some(text),
            Self::Removed => current.is_none(),
        }
    }
}

pub(super) type Edit = (PathBuf, Option<String>, Content);

pub(super) fn check_link(path: &Path) -> Result<()> {
    ensure!(
        !path.is_symlink(),
        EditError::conflict(format_args!("{} is a symbolic link", path.display()))
    );
    Ok(())
}

pub(super) fn snapshot(path: &Path) -> Result<Option<String>> {
    check_link(path)?;
    match fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(EditError::at(path, e.into()).into()),
    }
}
fn rollback(edits: &[Edit]) -> Result<()> {
    let mut failure = None;
    for (path, previous, written) in edits.iter().rev() {
        if written.matches(previous.as_ref()) {
            continue;
        }
        let restored = match snapshot(path) {
            Ok(current) if written.matches(current.as_ref()) => match previous {
                Some(text) => storage::replace_exact(path, text),
                None => fs::remove_file(path),
            }
            .with_context(|| format!("cannot restore {}", path.display())),
            Ok(_) => continue,
            Err(error) => Err(error),
        };
        if let Err(error) = restored {
            failure.get_or_insert(error);
        }
    }
    if let Some(error) = failure {
        return Err(error.context("messaging settings conflict: rollback incomplete"));
    }
    Ok(())
}

pub(super) fn apply(edits: &[Edit]) -> Result<()> {
    for (i, (path, old, new)) in edits.iter().enumerate() {
        match snapshot(path) {
            Ok(current) if current == *old => (),
            result => {
                rollback(&edits[..i])?;
                result.context("messaging settings conflict")?;
                anyhow::bail!(
                    "messaging settings conflict: {} changed during update",
                    path.display()
                );
            }
        }
        if new.matches(old.as_ref()) {
            continue;
        }
        let write = match new {
            Content::Text(text) => storage::replace_exact(path, text),
            Content::Removed => fs::remove_file(path),
        };
        if let Err(error) = write {
            rollback(&edits[..=i])?;
            return Err(error).with_context(|| {
                format!(
                    "messaging settings conflict: cannot update {}",
                    path.display()
                )
            });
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
            (second.clone(), None, "new".into()),
        ]);
        fs::set_permissions(protected, fs::Permissions::from_mode(0o700))?;
        let error = format!("{:#}", result.unwrap_err());
        assert!(error.contains("rollback incomplete"));
        assert!(error.contains(second.to_str().unwrap()));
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
            let error = apply(&edits).unwrap_err().to_string();
            assert!(error.contains("changed during update"));
            assert!(error.contains(second.to_str().unwrap()));
            assert_eq!(fs::read_to_string(first).ok().as_deref(), original);
            assert_eq!(fs::read_to_string(second)?, "{\"changed\":true}");
        }
        Ok(())
    }
}
