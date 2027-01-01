use crate::storage::{
    archive::{Index, LIMIT, TEMP},
    pinned,
};
use crate::{Value, json};
use anyhow::{Context, Result, ensure};
mod scan;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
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
    lock: File,
    _roots: Vec<File>,
    index: Index,
    indexed: BTreeMap<PathBuf, PathBuf>,
    temporary: u64,
    pub root: PathBuf,
    entries: Vec<Entry>,
    used: u64,
}

// The /proc paths still need their directory descriptors, but readers
// never need the quota lock to read immutable metadata or append-only text.
pub(super) struct View {
    coordinator: File,
    _roots: Vec<File>,
    entries: Vec<Entry>,
}

pub(super) fn if_present<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e)
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

impl View {
    pub fn snapshot_if_present(&self, entry: &Entry) -> Result<Option<(Entry, Value)>> {
        if_present(self.snapshot(entry))
    }

    pub fn snapshot(&self, entry: &Entry) -> Result<(Entry, Value)> {
        // Resume takes this same lock before leasing the directory and
        // replacing metadata. Pin one version, then parse it without the lock.
        let lock = File::open(pinned(&self.coordinator))?;
        acquire(&lock, Duration::from_millis(100))?;
        let mut file = File::open(entry.dir.join("meta"))?;
        let running = Entry::running(&entry.dir)?;
        let live = super::thread::live(&entry.dir)?;
        drop(lock);
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let mut meta: Value = serde_json::from_slice(&bytes)?;
        if !live && meta["thread"].is_string() {
            meta["state"] = json!("closed");
        }
        if !running
            && meta["thread"].is_string()
            && let Some(last) = meta["jobs"].as_array_mut().and_then(|jobs| jobs.last_mut())
        {
            if last["status"] == "pending" {
                last["status"] = json!("unknown");
                meta["state"] = json!("closed");
            } else if !live && last["status"] == "missing" && last["delivery"].is_null() {
                last["delivery"] = json!("unknown");
            }
        }
        Ok((
            Entry {
                dir: entry.dir.clone(),
                running,
                ..*entry
            },
            meta,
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
        self.lock.unlock()?;
        self.entries.retain(|e| e.dir.parent() == Some(&self.root));
        Ok(View {
            coordinator: self.lock,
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

    fn encoded_index(&self) -> Result<Vec<u8>> {
        // Changes to a reservation must never grow the index at the limit.
        let mut data = serde_json::to_vec(&self.index)?;
        let width = LIMIT.ilog10() + TEMP.ilog10() + 2;
        let digits = |n: u64| n.checked_ilog10().unwrap_or(0) + 1;
        let padding = self
            .index
            .values()
            .map(|(_, bytes, tmp)| width.saturating_sub(digits(*bytes) + digits(*tmp)) as usize)
            .sum::<usize>();
        data.resize(data.len() + padding, b' ');
        ensure!(
            data.len() as u64 <= TEMP - self.temporary,
            "Temporary storage full"
        );
        Ok(data)
    }

    fn checkpoint(&self) -> Result<()> {
        atomic(&pinned(&self.lock).join(".stores"), &self.encoded_index()?)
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
        self.evict_oldest(|e| e.updated <= cutoff, |_| false)
    }

    // Dropping extract_if keeps the unvisited tail in order. Removing each
    // victim from the front separately would shift that tail every time.
    fn evict_oldest(
        &mut self,
        eligible: impl Fn(&Entry) -> bool,
        enough: impl Fn(u64) -> bool,
    ) -> Result<()> {
        let mut entries = std::mem::take(&mut self.entries);
        let mut result = Ok(());
        for entry in entries.extract_if(.., |e| !e.running && eligible(e)) {
            result = self.delete_entry(&entry);
            if result.is_err() || enough(self.used) {
                break;
            }
        }
        self.entries = entries;
        result
    }

    fn delete_entry(&mut self, entry: &Entry) -> Result<()> {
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
        let mut threads = vec![];
        for i in (0..self.entries.len()).rev() {
            let entry = &self.entries[i];
            if entry.dir.parent() != Some(&self.root) || id.is_some_and(|s| entry.id() != s) {
                continue;
            }
            let Some(meta) = if_present(super::load(&entry.dir))? else {
                continue;
            };
            if let Some(path) = cwd
                && meta["cwd"] != path
                && meta["peer_cwd"] != path
            {
                continue;
            }
            if meta["thread"].is_string() {
                threads
                    .push(json!({"id":entry.id(),"cwd":meta["cwd"],"peer_cwd":meta.get("remote_cwd").unwrap_or(&meta["peer_cwd"])}));
            }
            if entry.running {
                running += 1;
            } else {
                matched += 1;
                if apply {
                    let entry = self.entries.remove(i);
                    self.delete_entry(&entry)?;
                    deleted += 1;
                }
            }
        }
        if deleted > 0 && self.indexed.contains_key(&self.root) {
            self.checkpoint()?;
        }
        let mut result = json!({"matched":matched,"running":running,"deleted":deleted});
        if !threads.is_empty() {
            result["threads"] = json!(threads);
        }
        Ok(result)
    }

    fn room(&mut self, needed: u64, protected: &Path) -> Result<()> {
        if self.used + needed > LIMIT {
            self.evict_oldest(|e| e.dir != protected, |used| used + needed <= LIMIT)?;
            ensure!(self.used + needed <= LIMIT, "Archive full");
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
