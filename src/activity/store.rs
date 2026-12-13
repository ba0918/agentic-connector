use crate::{NAME, Value, json, records, storage};
use anyhow::{Context, Result, ensure};
use nix::unistd::{Uid, User};
use std::{
    collections::BTreeMap,
    fs::{self, DirBuilder, File, Permissions},
    io::Write,
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub const LIMIT: u64 = 256 << 20;
pub const TEMP: u64 = 64 << 20;
pub const DAYS: u64 = 30;

fn acquire(file: &File, budget: Duration) -> Result<()> {
    let start = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(fs::TryLockError::Error(e)) => return Err(e.into()),
            Err(fs::TryLockError::WouldBlock) => {
                let left = budget.saturating_sub(start.elapsed());
                ensure!(!left.is_zero(), "Archive busy");
                std::thread::sleep(left.min(Duration::from_millis(2)));
            }
        }
    }
}

fn open_directory(path: &Path) -> std::io::Result<File> {
    File::options()
        .read(true)
        .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW)
        .open(path)
}

fn pinned(file: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

type Identity = (u64, u64);
type Index = BTreeMap<PathBuf, Identity>;

fn archive_path(path: &Path) -> bool {
    path.is_absolute()
        && path.ends_with(Path::new(NAME).join("activity"))
        && !path
            .components()
            .any(|c| c == std::path::Component::ParentDir)
}

fn read_index(path: &Path) -> Result<Index> {
    let file = match File::options()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_PATH)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Index::new()),
        Err(e) => return Err(e.into()),
    };
    let info = file.metadata()?;
    ensure!(
        info.is_file()
            && info.uid() == Uid::effective().as_raw()
            && info.nlink() == 1
            && info.mode() & 0o077 == 0
            && info.len() <= TEMP,
        "Unsafe archive index"
    );
    let index: Index = serde_json::from_slice(&fs::read(pinned(&file))?)?;
    ensure!(
        index.keys().all(|path| archive_path(path)),
        "Invalid archive location"
    );
    Ok(index)
}

pub(super) fn identity(file: &File) -> Result<Identity> {
    let info = file.metadata()?;
    Ok((info.dev(), info.ino()))
}

fn private(path: &Path) -> Result<(PathBuf, File)> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)?;
    let file = open_directory(path)?;
    let info = file.metadata()?;
    let canonical = pinned(&file).canonicalize()?;
    ensure!(
        archive_path(&canonical) && info.is_dir() && info.uid() == Uid::effective().as_raw(),
        "Unsafe archive"
    );
    if info.mode() & 0o077 != 0 {
        file.set_permissions(Permissions::from_mode(0o700))?;
    }
    Ok((canonical, file))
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
    _roots: Vec<File>,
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
        let (hub, lock) = private(&user.dir.join(".local/share").join(NAME).join("activity"))?;
        acquire(&lock, Duration::from_millis(100))?;
        let (root, current) = private(
            &storage::xdg("XDG_DATA_HOME", ".local/share")?
                .join(NAME)
                .join("activity"),
        )?;
        let index = pinned(&lock).join(".stores");
        let mut paths = read_index(&index)?;
        let prior = paths.clone();
        paths.insert(hub.clone(), identity(&lock)?);
        paths.insert(root.clone(), identity(&current)?);
        let mut store = Self {
            _lock: lock,
            root: pinned(&current),
            _roots: vec![current],
            entries: vec![],
            used: 0,
        };
        for (path, expected) in paths.clone() {
            // Count and delete relative to the same verified inode, even if
            // another user replaces a writable ancestor during this scan.
            let base = if path == root {
                store.root.clone()
            } else if path == hub {
                pinned(&store._lock)
            } else {
                // O_PATH pins metadata without requesting read access to a
                // replacement directory owned by another account.
                let file = match File::options()
                    .read(true)
                    .custom_flags(
                        nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW | nix::libc::O_PATH,
                    )
                    .open(&path)
                {
                    Ok(file) => file,
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                        ) =>
                    {
                        paths.remove(&path);
                        continue;
                    }
                    Err(e) => return Err(e.into()),
                };
                let info = file.metadata()?;
                let actual = identity(&file)?;
                let base = pinned(&file);
                if info.uid() != Uid::effective().as_raw()
                    || expected != actual
                    || base.canonicalize()? != path
                {
                    paths.remove(&path);
                    continue;
                }
                // A permission change is not a replacement. Repair this
                // verified inode or abort before writing a smaller index.
                if info.mode() & 0o077 != 0 {
                    fs::set_permissions(&base, Permissions::from_mode(0o700))?;
                }
                store._roots.push(file);
                base
            };
            let mut empty = true;
            for item in fs::read_dir(&base)? {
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
            if empty && path != hub && !(writing && path == root) {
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
        // A partial write also consumes space for the rest of this batch.
        self.used += size;
        file.write_all(text.as_bytes())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_index_cannot_grant_cleanup_authority_for_arbitrary_directories() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("unrelated");
        fs::create_dir(&target).unwrap();
        let id = identity(&File::open(&target).unwrap()).unwrap();
        let index = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
        for data in [json!([target]), json!({target.to_str().unwrap(): id})] {
            fs::write(index.path(), data.to_string()).unwrap();
            assert!(read_index(index.path()).is_err());
        }
    }

    #[test]
    fn linked_or_publicly_writable_index_is_not_trusted() {
        let dir = tempfile::tempdir().unwrap();
        let file = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
        fs::write(file.path(), "{}").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(file.path(), &link).unwrap();
        assert!(read_index(&link).is_err());
        fs::set_permissions(file.path(), Permissions::from_mode(0o666)).unwrap();
        assert!(read_index(file.path()).is_err());
    }

    #[test]
    fn suspended_observer_cannot_hold_up_delegation_past_the_lock_budget() {
        let dir = tempfile::tempdir().unwrap();
        let observer = File::open(dir.path()).unwrap();
        observer.lock().unwrap();
        let writer = File::open(dir.path()).unwrap();
        assert!(acquire(&writer, std::time::Duration::ZERO).is_err());
        drop(observer);
        assert!(acquire(&writer, std::time::Duration::ZERO).is_ok());
    }

    #[test]
    fn expiry_includes_the_boundary_but_skips_live_work() {
        let root = tempfile::tempdir().unwrap();
        let mut store = Store {
            _lock: File::open(root.path()).unwrap(),
            _roots: vec![],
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
