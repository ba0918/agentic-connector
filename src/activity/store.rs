use crate::storage::{
    archive::{
        Identity, Index, LIMIT, TEMP, identity, mark_coordinator, open_private_directory,
        read_index,
    },
    pinned,
};
use crate::{NAME, Value, json, records, storage};
use anyhow::{Context, Result, ensure};
use nix::unistd::Uid;
use std::{
    collections::BTreeMap,
    fs::{self, File, Permissions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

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

pub struct Entry {
    pub dir: PathBuf,
    pub updated: f64,
    pub running: bool,
    size: u64,
}

impl Entry {
    fn running(dir: &Path) -> Result<bool> {
        Ok(match File::open(dir)?.try_lock() {
            Ok(()) => false,
            Err(fs::TryLockError::WouldBlock) => true,
            Err(fs::TryLockError::Error(e)) => return Err(e.into()),
        })
    }

    fn inspect(dir: PathBuf) -> Result<Self> {
        let running = Self::running(&dir)?;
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
    index: Index,
    indexed: BTreeMap<PathBuf, PathBuf>,
    temporary: u64,
    pub root: PathBuf,
    pub entries: Vec<Entry>,
    pub used: u64,
}

// The /proc paths still need their directory descriptors, but readers
// never need the quota lock to read immutable metadata or append-only text.
pub(super) struct View {
    coordinator: File,
    _roots: Vec<File>,
    entries: Vec<Entry>,
}

impl View {
    pub fn snapshot(&self, entry: &Entry) -> Result<(Entry, Value)> {
        // Resume takes this same lock before leasing the directory and
        // replacing metadata. Pin one version, then parse it without the lock.
        let lock = File::open(pinned(&self.coordinator))?;
        acquire(&lock, Duration::from_millis(100))?;
        let mut file = File::open(entry.dir.join("meta"))?;
        let running = Entry::running(&entry.dir)?;
        drop(lock);
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok((
            Entry {
                dir: entry.dir.clone(),
                running,
                ..*entry
            },
            serde_json::from_slice(&bytes)?,
        ))
    }

    pub fn local(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().rev()
    }

    pub fn find(&self, id: &str) -> Option<&Entry> {
        self.local().find(|e| e.id() == id)
    }
}

impl Store {
    pub(super) fn into_view(mut self) -> Result<View> {
        self._lock.unlock()?;
        self.entries.retain(|e| e.dir.parent() == Some(&self.root));
        Ok(View {
            coordinator: self._lock,
            _roots: self._roots,
            entries: self.entries,
        })
    }

    pub fn open() -> Result<Self> {
        Self::scan(false)
    }

    pub fn writing() -> Result<Self> {
        Self::scan(true)
    }

    fn scan(writing: bool) -> Result<Self> {
        // HOME and XDG_DATA_HOME may both vary between clients. Moving even
        // the default archive must not move the lock or its reservations.
        let (location, lock) = open_private_directory(&storage::coordinator()?, None)?;
        acquire(&lock, Duration::from_millis(100))?;
        let hub = pinned(&lock);
        let index = hub.join(".stores");
        let mut paths = read_index(&index)?;
        mark_coordinator(&lock)?;
        let mut coordinator_bytes = 0u64;
        for file in fs::read_dir(&hub)? {
            let file = file?;
            ensure!(file.file_type()?.is_file(), "Invalid coordinator file");
            if file.file_name() == ".tmp" {
                fs::remove_file(file.path())?;
            } else {
                coordinator_bytes = coordinator_bytes
                    .checked_add(file.metadata()?.len())
                    .context("Invalid coordinator size")?;
            }
        }
        let prior = paths.clone();
        let requested = storage::xdg("XDG_DATA_HOME", ".local/share")?
            .join(NAME)
            .join("activity");
        let coordinator_id = identity(&lock)?;
        let (root, current) =
            open_private_directory(&requested, Some((&paths, coordinator_id, &location)))?;
        let actual = identity(&current)?;
        ensure!(pinned(&current).canonicalize()? == root, "Archive moved");
        let reservation = paths.entry(root.clone()).or_insert((actual, 0, 0));
        if reservation.1 == 0 && reservation.2 == 0 {
            reservation.0 = actual;
        }
        ensure!(reservation.0 == actual, "Archive replaced");
        let mut store = Self {
            _lock: lock,
            root: pinned(&current),
            _roots: vec![current],
            index: Index::new(),
            indexed: BTreeMap::new(),
            temporary: 0,
            entries: vec![],
            used: coordinator_bytes,
        };
        for (path, (expected, reserved, scratch)) in paths {
            // Count and delete relative to the same verified inode, even if
            // another user replaces a writable ancestor during this scan.
            let base = if path == root {
                store.root.clone()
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
                            std::io::ErrorKind::NotFound
                                | std::io::ErrorKind::NotADirectory
                                | std::io::ErrorKind::PermissionDenied
                        ) =>
                    {
                        store.offline(path, expected, reserved, scratch)?;
                        continue;
                    }
                    Err(e) => return Err(e.into()),
                };
                let info = file.metadata()?;
                let actual = identity(&file)?;
                let base = pinned(&file);
                if info.uid() != Uid::effective().as_raw()
                    || actual == coordinator_id
                    || expected != actual
                    || base.canonicalize()? != path
                {
                    store.offline(path, expected, reserved, scratch)?;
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
            let before = store.used;
            for item in fs::read_dir(&base)? {
                let item = item?;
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
            let bytes = store.used - before;
            if bytes > 0 || writing && path == root {
                store.indexed.insert(base, path.clone());
                store.index.insert(path, (expected, bytes, 0));
            }
        }
        store
            .entries
            .sort_by(|a, b| a.updated.total_cmp(&b.updated));
        store.expire(records::now())?;
        if store.index != prior {
            let old = if index.try_exists()? {
                index.metadata()?.len()
            } else {
                0
            };
            let size = store.encoded_index()?.len() as u64;
            store.room(size.saturating_sub(old), &hub)?;
            store.checkpoint()?;
            store.used = store.used + size - old;
        }
        Ok(store)
    }

    fn offline(&mut self, path: PathBuf, id: Identity, bytes: u64, tmp: u64) -> Result<()> {
        ensure!(bytes <= LIMIT, "Unavailable archive has no known size");
        if bytes > 0 || tmp > 0 {
            self.used = self
                .used
                .checked_add(bytes)
                .context("Invalid archive size")?;
            self.temporary = self
                .temporary
                .checked_add(tmp)
                .context("Invalid temporary size")?;
            ensure!(self.temporary <= TEMP, "Invalid temporary size");
            self.index.insert(path, (id, bytes, tmp));
        }
        Ok(())
    }

    fn encoded_index(&self) -> Result<Vec<u8>> {
        // Changes to a reservation must never grow the index at the limit.
        let mut data = serde_json::to_vec(&self.index)?;
        let padding = self
            .index
            .values()
            .map(|(_, bytes, tmp)| {
                let width = LIMIT.to_string().len() + TEMP.to_string().len();
                width.saturating_sub(bytes.to_string().len() + tmp.to_string().len())
            })
            .sum::<usize>();
        data.resize(data.len() + padding, b' ');
        ensure!(
            data.len() as u64 <= TEMP - self.temporary,
            "Temporary storage full"
        );
        Ok(data)
    }

    fn checkpoint(&self) -> Result<()> {
        atomic(&pinned(&self._lock).join(".stores"), &self.encoded_index()?)
    }

    fn charge(&mut self, base: &Path, subtract: u64, add: u64, scratch: u64) -> Result<()> {
        if let Some(path) = self.indexed.get(base) {
            let (_, size, tmp) = self.index.get_mut(path).context("Unknown archive")?;
            *size = size.checked_sub(subtract).context("Invalid reservation")? + add;
            *tmp = scratch;
        }
        Ok(())
    }

    fn reserve(&mut self, parent: &Path, growth: u64, scratch: u64) -> Result<()> {
        ensure!(scratch <= TEMP - self.temporary, "Temporary storage full");
        let before = self.used;
        self.room(growth, parent)?;
        let base = parent.parent().context("Invalid archive")?;
        self.charge(base, 0, growth, scratch)?;
        if self.used != before || self.indexed.contains_key(base) {
            self.checkpoint()?;
        }
        self.used += growth;
        Ok(())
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
        fs::remove_dir_all(&entry.dir)?;
        self.charge(
            entry.dir.parent().context("Invalid entry")?,
            entry.size,
            0,
            0,
        )?;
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
        json!({"count":self.local().count(),"used":self.used,"limit":LIMIT,
            "temporary":self.temporary,"temporary_limit":TEMP,"days":DAYS})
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
        if deleted > 0 && self.indexed.contains_key(&self.root) {
            self.checkpoint()?;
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
        self.reserve(parent, size.saturating_sub(old), size)?;
        self.commit_reserved(path, data, old)
    }

    fn commit_reserved(&mut self, path: &Path, data: &[u8], old: u64) -> Result<()> {
        atomic(path, data)?;
        let shrink = old.saturating_sub(data.len() as u64);
        self.used -= shrink;
        // Rename committed the round or conclusion. If releasing space fails,
        // the pre-write reservation remains safe until the next scan.
        if let Some(path) = self.indexed.get(&self.root)
            && let Some((_, bytes, scratch)) = self.index.get_mut(path)
            && let Some(remaining) = bytes.checked_sub(shrink)
        {
            *bytes = remaining;
            *scratch = 0;
            let _ = self.checkpoint();
        }
        Ok(())
    }

    pub fn append(&mut self, path: &Path, text: &str) -> Result<()> {
        let parent = path.parent().context("Invalid archive path")?;
        let size = text.len() as u64;
        self.reserve(parent, size, 0)?;
        let mut file = File::options()
            .create(true)
            .mode(0o600)
            .append(true)
            .open(path)?;
        file.write_all(text.as_bytes())?;
        Ok(())
    }
}

fn atomic(path: &Path, data: &[u8]) -> Result<()> {
    let tmp = path.with_file_name(".tmp");
    let mut file = File::options()
        .create_new(true)
        .mode(0o600)
        .write(true)
        .open(&tmp)?;
    if let Err(e) = file.write_all(data).and_then(|()| fs::rename(&tmp, path)) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests;
