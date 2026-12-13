use crate::{NAME, Value, json, records, storage};
use anyhow::{Context, Result, ensure};
use nix::unistd::{Uid, User};
use std::{
    collections::BTreeSet,
    fs::{self, DirBuilder, File, Permissions},
    io::Write,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

pub const LIMIT: u64 = 256 << 20;
pub const TEMP: u64 = 64 << 20;
pub const DAYS: u64 = 30;

pub(super) fn private(path: &Path) -> Result<PathBuf> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)?;
    let info = path.symlink_metadata()?;
    ensure!(
        info.is_dir() && info.uid() == Uid::effective().as_raw(),
        "Unsafe archive"
    );
    if info.mode() & 0o077 != 0 {
        fs::set_permissions(path, Permissions::from_mode(0o700))?;
    }
    Ok(path.canonicalize()?)
}

pub struct Entry {
    pub dir: PathBuf,
    pub updated: f64,
    pub running: bool,
    size: u64,
}

impl Entry {
    fn inspect(dir: PathBuf) -> Result<Self> {
        let running = match File::open(&dir)?.try_lock() {
            Ok(()) => false,
            Err(fs::TryLockError::WouldBlock) => true,
            Err(fs::TryLockError::Error(e)) => return Err(e.into()),
        };
        let mut size = 0;
        let mut updated = 0f64;
        for file in fs::read_dir(&dir)? {
            let file = file?;
            ensure!(file.file_type()?.is_file(), "Invalid archive entry");
            if file.file_name() == ".tmp" {
                fs::remove_file(file.path())?;
                continue;
            }
            let info = file.metadata()?;
            size += info.len();
            updated = updated.max(
                info.modified()?
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_secs_f64(),
            );
        }
        Ok(Self {
            dir,
            updated,
            running,
            size,
        })
    }

    pub fn id(&self) -> &str {
        self.dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
    }
}

// All namespace changes and byte reservations happen under one lock. The
// directory lease above outlives this transaction, including between chunks.
pub struct Store {
    _lock: File,
    pub root: PathBuf,
    pub entries: Vec<Entry>,
    pub used: u64,
}

impl Store {
    pub fn open() -> Result<Self> {
        Self::scan(false)
    }

    pub fn writing() -> Result<Self> {
        Self::scan(true)
    }

    fn scan(writing: bool) -> Result<Self> {
        // HOME and XDG_DATA_HOME may both vary between clients.
        let user = User::from_uid(Uid::effective())?.context("No account directory")?;
        let hub = private(&user.dir.join(".local/share").join(NAME).join("activity"))?;
        let lock = File::open(&hub)?;
        lock.lock()?;
        let root = private(
            &storage::xdg("XDG_DATA_HOME", ".local/share")?
                .join(NAME)
                .join("activity"),
        )?;
        let index = hub.join(".stores");
        let mut paths: BTreeSet<PathBuf> = if index.try_exists()? {
            serde_json::from_slice(&fs::read(&index)?)?
        } else {
            BTreeSet::new()
        };
        let mut store = Self {
            _lock: lock,
            root,
            entries: vec![],
            used: 0,
        };
        let prior = paths.clone();
        paths.insert(hub.clone());
        paths.insert(store.root.clone());
        for path in paths.clone() {
            if !path.try_exists()? {
                paths.remove(&path);
                continue;
            }
            ensure!(path.canonicalize()? == path, "Archive location changed");
            let mut empty = true;
            for item in fs::read_dir(&path)? {
                let item = item?;
                empty = false;
                let kind = item.file_type()?;
                if kind.is_dir() && crate::records::valid_id(&item.file_name().to_string_lossy()) {
                    let entry = Entry::inspect(item.path())?;
                    store.used += entry.size;
                    store.entries.push(entry);
                } else if item.file_name() == ".tmp" {
                    fs::remove_file(item.path())?;
                } else {
                    ensure!(kind.is_file(), "Invalid archive file");
                    store.used += item.metadata()?.len();
                }
            }
            if empty && path != hub && !(writing && path == store.root) {
                paths.remove(&path);
            }
        }
        store
            .entries
            .sort_by(|a, b| a.updated.total_cmp(&b.updated));
        store.expire(records::now())?;
        if writing && paths != prior {
            store.replace(&index, &serde_json::to_vec(&paths)?)?;
        }
        Ok(store)
    }

    fn expire(&mut self, now: f64) -> Result<()> {
        let cutoff = now - (DAYS * 86400) as f64;
        while let Some(i) = self
            .entries
            .iter()
            .position(|e| !e.running && e.updated <= cutoff)
        {
            self.remove(i)?;
        }
        Ok(())
    }

    fn remove(&mut self, i: usize) -> Result<()> {
        let entry = self.entries.remove(i);
        fs::remove_dir_all(entry.dir)?;
        self.used -= entry.size;
        Ok(())
    }

    pub fn local(&self) -> impl DoubleEndedIterator<Item = &Entry> {
        self.entries
            .iter()
            .rev()
            .filter(|e| e.dir.parent() == Some(&self.root))
    }

    pub fn find(&self, id: &str) -> Option<&Entry> {
        self.local().find(|e| e.id() == id)
    }

    pub fn usage(&self) -> Value {
        // Scan removes abandoned temporary files while excluding all writers.
        json!({"count":self.local().count(),"used":self.used,"limit":LIMIT,
            "temporary":0,"temporary_limit":TEMP,"days":DAYS})
    }

    pub fn prune(&mut self, id: Option<&str>, cwd: Option<&str>, apply: bool) -> Result<Value> {
        ensure!(
            cwd.is_none_or(|p| Path::new(p).is_absolute()),
            "Expected an absolute cwd"
        );
        let (mut matched, mut running, mut deleted) = (0, 0, 0);
        for i in (0..self.entries.len()).rev() {
            let entry = &self.entries[i];
            if entry.dir.parent() != Some(&self.root) || id.is_some_and(|s| entry.id() != s) {
                continue;
            }
            if let Some(path) = cwd
                && super::load(&entry.dir)?["cwd"] != path
            {
                continue;
            }
            if entry.running {
                running += 1;
            } else {
                matched += 1;
                if apply {
                    self.remove(i)?;
                    deleted += 1;
                }
            }
        }
        Ok(json!({"matched":matched,"running":running,"deleted":deleted}))
    }

    fn room(&mut self, needed: u64, protected: &Path) -> Result<()> {
        while self.used + needed > LIMIT {
            let i = self
                .entries
                .iter()
                .position(|e| !e.running && e.dir != protected)
                .context("Archive full")?;
            self.remove(i)?;
        }
        Ok(())
    }

    pub fn replace(&mut self, path: &Path, data: &[u8]) -> Result<()> {
        let parent = path.parent().context("Invalid archive path")?;
        let old = if path.try_exists()? {
            path.metadata()?.len()
        } else {
            0
        };
        let size = data.len() as u64;
        ensure!(size <= TEMP, "Archive update too large");
        self.room(size.saturating_sub(old), parent)?;
        let tmp = parent.join(".tmp");
        let mut file = File::options()
            .create_new(true)
            .mode(0o600)
            .write(true)
            .open(&tmp)?;
        file.write_all(data)?;
        fs::rename(tmp, path)?;
        self.used = self.used + size - old;
        Ok(())
    }

    pub fn append(&mut self, path: &Path, text: &str) -> Result<()> {
        let parent = path.parent().context("Invalid archive path")?;
        let size = text.len() as u64;
        self.room(size, parent)?;
        let mut file = File::options()
            .create(true)
            .mode(0o600)
            .append(true)
            .open(path)?;
        file.write_all(text.as_bytes())?;
        self.used += size;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiry_includes_the_boundary_but_skips_live_work() {
        let root = tempfile::tempdir().unwrap();
        let mut store = Store {
            _lock: File::open(root.path()).unwrap(),
            root: root.path().to_owned(),
            entries: vec![],
            used: 0,
        };
        for (name, updated) in [("running", 1.), ("pending", 2.), ("newer", 3.)] {
            let dir = root.path().join(name);
            fs::create_dir(&dir).unwrap();
            store.entries.push(Entry {
                dir,
                updated,
                running: name == "running",
                size: 0,
            });
        }
        store.expire((DAYS * 86400) as f64 + 2.).unwrap();
        assert!(root.path().join("running").exists());
        assert!(!root.path().join("pending").exists());
        assert!(root.path().join("newer").exists());
    }
}
