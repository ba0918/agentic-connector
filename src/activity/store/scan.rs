use super::{Entry, Store, acquire};
use crate::{
    NAME, records,
    storage::{
        self,
        archive::{
            Identity, Index, LIMIT, TEMP, identity, mark_coordinator, open_private_directory,
            read_index,
        },
        pinned,
    },
};
use anyhow::{Context, Result, ensure};
use nix::unistd::Uid;
use std::{
    collections::BTreeMap,
    fs::{self, File, Permissions},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};
fn coordinator_usage(hub: &Path) -> Result<u64> {
    let mut coordinator_bytes = 0u64;
    for file in fs::read_dir(hub)? {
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
    Ok(coordinator_bytes)
}
fn pin_registered(
    path: &Path,
    expected: Identity,
    coordinator_id: Identity,
) -> Result<Option<File>> {
    // O_PATH pins metadata without requesting read access to a
    // replacement directory owned by another account.
    let file = match File::options()
        .read(true)
        .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW | nix::libc::O_PATH)
        .open(path)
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
            return Ok(None);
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
        return Ok(None);
    }
    // A permission change is not a replacement. Repair this
    // verified inode or abort before writing a smaller index.
    if info.mode() & 0o077 != 0 {
        fs::set_permissions(&base, Permissions::from_mode(0o700))?;
    }
    Ok(Some(file))
}
impl Store {
    pub(super) fn scan(writing: bool) -> Result<Self> {
        // HOME and XDG_DATA_HOME may both vary between clients. Moving even
        // the default archive must not move the lock or its reservations.
        let (location, lock) = open_private_directory(&storage::coordinator()?, None)?;
        acquire(&lock, Duration::from_millis(100))?;
        let hub = pinned(&lock);
        let index = hub.join(".stores");
        let mut paths = read_index(&index)?;
        mark_coordinator(&lock)?;
        let coordinator_bytes = coordinator_usage(&hub)?;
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
            lock,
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
                let Some(file) = pin_registered(&path, expected, coordinator_id)? else {
                    store.offline(path, expected, reserved, scratch)?;
                    continue;
                };
                let base = pinned(&file);
                store._roots.push(file);
                base
            };
            let bytes = store.scan_entries(&base)?;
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

    fn scan_entries(&mut self, base: &Path) -> Result<u64> {
        let before = self.used;
        for item in fs::read_dir(base)? {
            let item = item?;
            let kind = item.file_type()?;
            if kind.is_dir() && crate::records::valid_id(&item.file_name().to_string_lossy()) {
                let entry = Entry::inspect(item.path())?;
                self.used += entry.size;
                self.entries.push(entry);
            } else if item.file_name() == ".tmp" {
                fs::remove_file(item.path())?;
            } else {
                ensure!(kind.is_file(), "Invalid archive file");
                self.used += item.metadata()?.len();
            }
        }
        Ok(self.used - before)
    }
}
