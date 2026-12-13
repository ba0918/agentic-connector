use crate::storage::{COORDINATOR, pinned};
use crate::{NAME, Value, json, records, storage};
use anyhow::{Context, Result, ensure};
use nix::unistd::Uid;
use std::{
    collections::BTreeMap,
    fs::{self, File, Permissions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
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

type Identity = (u64, u64);
// Directory identity, main bytes, and scratch bytes reserved before a write.
type Index = BTreeMap<PathBuf, (Identity, u64, u64)>;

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
    let data = fs::read(pinned(&file))?;
    let index: Index = match serde_json::from_slice(&data) {
        Ok(index) => index,
        Err(_) => {
            // An identity-only index can be upgraded once every size is known.
            let previous: BTreeMap<PathBuf, Identity> = serde_json::from_slice(&data)?;
            previous
                .into_iter()
                .map(|(path, id)| (path, (id, u64::MAX, 0)))
                .collect()
        }
    };
    let hub = path.parent().context("Invalid index")?.canonicalize()?;
    ensure!(
        index.iter().all(|(path, (_, size, tmp))| archive_path(path)
            && !path.starts_with(&hub)
            && (*size <= LIMIT || *size == u64::MAX)
            && *tmp <= TEMP),
        "Invalid archive location"
    );
    Ok(index)
}

pub(super) fn identity(file: &File) -> Result<Identity> {
    let info = file.metadata()?;
    Ok((info.dev(), info.ino()))
}

// The version and directory identity are in the name. Exclusive creation
// publishes the entire marker at once, even at the byte limit.
fn marker_path(base: &Path, info: &fs::Metadata) -> PathBuf {
    base.join(format!(
        ".agentic-connector-quota-v1-{}-{}",
        info.dev(),
        info.ino()
    ))
}

fn has_marker(path: &Path) -> io::Result<bool> {
    let marker = match path.symlink_metadata() {
        Ok(marker) => marker,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if !marker.is_file()
        || marker.uid() != Uid::effective().as_raw()
        || marker.mode() & 0o077 != 0
        || marker.nlink() != 1
        || marker.len() != 0
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(true)
}

fn mark_coordinator(lock: &File) -> Result<()> {
    let path = marker_path(&pinned(lock), &lock.metadata()?);
    if !has_marker(&path)? {
        File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(nix::libc::O_NOFOLLOW)
            .open(&path)?;
        ensure!(has_marker(&path)?, "Invalid quota marker");
    }
    Ok(())
}

fn is_coordinator(base: &Path, info: &fs::Metadata) -> io::Result<bool> {
    if info.uid() != Uid::effective().as_raw() {
        return Ok(false);
    }
    if has_marker(&marker_path(base, info))? {
        return Ok(true);
    }
    // Before the first successful upgrade, only the validated private
    // index identifies a coordinator at its former on-disk location.
    if !fs::read_link(base)?.ends_with(Path::new(NAME).join(COORDINATOR)) {
        return Ok(false);
    }
    let index = base.join(".stores");
    Ok(index.symlink_metadata().is_ok_and(|m| m.is_file()) && read_index(&index).is_ok())
}

pub(crate) fn check_recovery_directory(directory: &File) -> io::Result<()> {
    let mut current = directory.try_clone()?;
    let mut info = current.metadata()?;
    loop {
        let base = pinned(&current);
        if is_coordinator(&base, &info)? {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let parent = File::options()
            .read(true)
            .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_PATH | nix::libc::O_NOFOLLOW)
            .open(base.join(".."))?;
        let above = parent.metadata()?;
        if (info.dev(), info.ino()) == (above.dev(), above.ino()) {
            return Ok(());
        }
        current = parent;
        info = above;
    }
}

fn check_reservations(
    paths: &Index,
    destination: &Path,
    pinned_id: Identity,
    missing: bool,
) -> Result<()> {
    for (path, (id, bytes, scratch)) in paths {
        if *bytes == 0 && *scratch == 0 {
            continue;
        }
        if path == destination {
            ensure!(!missing && *id == pinned_id, "Unavailable archive");
        } else {
            ensure!(
                *id != pinned_id
                    && !destination.starts_with(path)
                    && !path.starts_with(destination),
                "Overlapping archives"
            );
        }
    }
    Ok(())
}

fn private(path: &Path, quota: Option<(&Index, Identity, &Path)>) -> Result<(PathBuf, File)> {
    let (file, base, tail) = storage::resolve(path, false)?;
    let mut canonical = base.clone();
    canonical.extend(&tail);
    let valid = if let Some((_, _, hub)) = quota {
        archive_path(&canonical) && !canonical.starts_with(hub) && !hub.starts_with(&canonical)
    } else {
        canonical.ends_with(Path::new(NAME).join(COORDINATOR))
            && !canonical.ancestors().any(archive_path)
    };
    ensure!(valid, "Unsafe archive");
    // Compare the resolved destination even when the last components have
    // disappeared. A missing reserved directory must not be recreated.
    if let Some((paths, hub, _)) = quota {
        let ancestor = identity(&file)?;
        ensure!(ancestor != hub, "Archive overlaps coordinator");
        check_reservations(paths, &canonical, ancestor, !tail.as_os_str().is_empty())?;
    }
    let file = storage::create_tail(file, base, &tail, |_| Ok(()))?;
    let info = file.metadata()?;
    let actual = (info.dev(), info.ino());
    ensure!(
        pinned(&file).canonicalize()? == canonical
            && identity(&open_directory(path)?)? == actual
            && info.is_dir()
            && info.uid() == Uid::effective().as_raw()
            && quota.is_none_or(|(_, hub, _)| hub != actual),
        "Unsafe archive"
    );
    if let Some((paths, _, _)) = quota
        && !tail.as_os_str().is_empty()
    {
        check_reservations(paths, &canonical, actual, false)?;
    }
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
        let (location, lock) = private(&storage::coordinator()?, None)?;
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
        let (root, current) = private(&requested, Some((&paths, coordinator_id, &location)))?;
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
mod tests {
    use super::*;

    #[test]
    fn a_committed_conclusion_survives_failure_to_release_its_reservation() {
        let hub = tempfile::tempdir().unwrap();
        let archive = tempfile::tempdir().unwrap();
        let root = archive.path().join(NAME).join("activity");
        let dir = root.join("discussion");
        fs::create_dir_all(&dir).unwrap();
        let id = identity(&File::open(&root).unwrap()).unwrap();
        let mut store = Store {
            _lock: File::open(hub.path()).unwrap(),
            _roots: vec![],
            index: Index::from([(root.clone(), (id, 0, 0))]),
            indexed: BTreeMap::from([(root.clone(), root.clone())]),
            temporary: 0,
            root: root.clone(),
            entries: vec![],
            used: 0,
        };
        let data = br#"{"conclusion":"recorded","text":"done"}"#;
        let size = data.len() as u64;
        store.reserve(&dir, size, size).unwrap();
        fs::set_permissions(hub.path(), Permissions::from_mode(0o500)).unwrap();
        let result = store.commit_reserved(&dir.join("meta"), data, 0);
        fs::set_permissions(hub.path(), Permissions::from_mode(0o700)).unwrap();
        assert_eq!(super::super::load(&dir).unwrap()["text"], "done");
        assert_eq!(
            read_index(&hub.path().join(".stores")).unwrap()[&root],
            (id, size, size)
        );
        result.unwrap();
    }

    #[test]
    fn resume_between_listing_and_reading_does_not_report_a_gap() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("discussion");
        fs::create_dir(&dir).unwrap();
        let metadata = dir.join("meta");
        atomic(&metadata, br#"{"round":1,"jobs":[]}"#).unwrap();
        let entry = Entry::inspect(dir.clone()).unwrap();
        let lock = File::open(root.path()).unwrap();
        lock.lock().unwrap();
        let view = Store {
            _lock: lock,
            _roots: vec![],
            index: Index::new(),
            indexed: BTreeMap::new(),
            temporary: 0,
            root: root.path().to_owned(),
            entries: vec![entry],
            used: 0,
        }
        .into_view()
        .unwrap();
        let lease = File::open(&dir).unwrap();
        lease.lock().unwrap();
        atomic(
            &metadata,
            br#"{"round":2,"jobs":[{"round":2,"status":"starting"}]}"#,
        )
        .unwrap();
        let entry = view.local().next().unwrap();
        let (entry, meta) = view.snapshot(entry).unwrap();
        let items = super::super::messages(&entry, &meta).unwrap();
        assert_eq!(items[0]["status"], "starting");
    }

    #[test]
    fn keeping_a_view_open_does_not_hold_the_writers_lock() {
        let root = tempfile::tempdir().unwrap();
        let lock = File::open(root.path()).unwrap();
        lock.lock().unwrap();
        let current = File::open(root.path()).unwrap();
        let store = Store {
            _lock: lock,
            root: pinned(&current),
            _roots: vec![current],
            index: Index::new(),
            indexed: BTreeMap::new(),
            temporary: 0,
            entries: vec![],
            used: 0,
        };
        let view = store.into_view().unwrap();
        let writer = File::open(root.path()).unwrap();
        assert!(writer.try_lock().is_ok());
        drop(view);
    }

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
            index: Index::new(),
            indexed: BTreeMap::new(),
            temporary: 0,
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
