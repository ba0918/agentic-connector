pub(crate) mod archive;
use std::{
    env,
    fs::{self, DirBuilder, File},
    io::{self, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

pub const COORDINATOR: &str = "activity-quota";

pub fn coordinator() -> io::Result<PathBuf> {
    use nix::unistd::{Uid, User};
    let account = User::from_uid(Uid::effective())?
        .ok_or_else(|| io::Error::other("No account directory"))?;
    Ok(account
        .dir
        .join(".local/state")
        .join(crate::NAME)
        .join(COORDINATOR))
}

pub fn overlaps_coordinator(directory: &File, destination: &Path) -> io::Result<bool> {
    // Recovery also works when the account has no usable archive. A failed
    // coordinator lookup must not disable unrelated consultation records.
    let Ok(path) = coordinator() else {
        return Ok(false);
    };
    for prefix in path.ancestors() {
        let Ok((hub, mut location, tail)) = resolve(prefix, true) else {
            continue;
        };
        // Only the overlap check can use a partially accessible path.
        // Never treat an inaccessible directory as permission to create it.
        location.extend(&tail);
        location.extend(path.strip_prefix(prefix).map_err(io::Error::other)?);
        if destination.starts_with(location) {
            return Ok(true);
        }
        if prefix != path || !tail.as_os_str().is_empty() {
            return Ok(false);
        }
        let root = hub.metadata()?;
        let parent = directory.metadata()?;
        return Ok((root.dev(), root.ino()) == (parent.dev(), parent.ino()));
    }
    Ok(destination.starts_with(path))
}

pub fn pinned(file: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

// Only ENOENT permits creation. Keep the existing prefix open so a change
// to an intermediate symlink cannot redirect directory creation.
pub fn resolve(path: &Path, follow_leaf: bool) -> io::Result<(File, PathBuf, PathBuf)> {
    for ancestor in path.ancestors() {
        let flags = if ancestor == path && !follow_leaf {
            nix::libc::O_NOFOLLOW
        } else {
            nix::libc::O_PATH
        };
        match File::options()
            .read(true)
            .custom_flags(nix::libc::O_DIRECTORY | flags)
            .open(ancestor)
        {
            Ok(file) => {
                let base = pinned(&file).canonicalize()?;
                let tail = path.strip_prefix(ancestor).map_err(io::Error::other)?;
                if !tail
                    .components()
                    .all(|part| matches!(part, std::path::Component::Normal(_)))
                {
                    return Err(io::ErrorKind::InvalidInput.into());
                }
                return Ok((file, base, tail.to_owned()));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::NotFound.into())
}

pub fn create_tail(
    mut file: File,
    mut base: PathBuf,
    tail: &Path,
    check: impl Fn(&File) -> io::Result<()>,
) -> io::Result<File> {
    check(&file)?;
    for part in tail {
        if pinned(&file).canonicalize()? != base {
            return Err(io::ErrorKind::NotFound.into());
        }
        let next = pinned(&file).join(part);
        match DirBuilder::new().mode(0o700).create(&next) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
        file = File::options()
            .read(true)
            .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW)
            .open(&next)?;
        check(&file)?;
        base.push(part);
    }
    Ok(file)
}

pub fn home() -> io::Result<PathBuf> {
    env::home_dir().ok_or_else(|| io::Error::other("Home directory unavailable"))
}
pub fn xdg(key: &str, fallback: &str) -> io::Result<PathBuf> {
    match env::var_os(key).map(PathBuf::from) {
        Some(path) if path.is_absolute() => Ok(path),
        _ => Ok(home()?.join(fallback)),
    }
}
pub fn config() -> io::Result<PathBuf> {
    xdg("XDG_CONFIG_HOME", ".config")
}

fn lock_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    name.into()
}

pub fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

// A directory lock survives atomic replacement without leaving a sidecar
// in the user's repository. Lock each directory just once per transaction.
pub fn lock_settings_dir(dir: &Path) -> io::Result<File> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let file = File::open(dir)?;
    file.lock()?;
    Ok(file)
}

fn open_lock(path: &Path) -> io::Result<File> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent(path))?;
    File::options()
        .append(true)
        .create(true)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(lock_path(path))
}

pub fn lock(path: &Path) -> io::Result<File> {
    let file = open_lock(path)?;
    file.lock()?;
    Ok(file)
}

pub async fn lock_async(path: &Path) -> io::Result<File> {
    let file = open_lock(path)?;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(fs::TryLockError::Error(e)) => return Err(e),
            Err(fs::TryLockError::WouldBlock) => {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }
    }
}

pub struct RecordLock<'a> {
    record: &'a Path,
    name: PathBuf,
    file: File,
}

pub fn claim(record: &Path, fresh: bool) -> io::Result<RecordLock<'_>> {
    let name = lock_path(record);
    let create = fresh || record.try_exists()?;
    let file = File::options().append(true).create(create).open(&name)?;
    file.try_lock()?;
    let claim = RecordLock { record, name, file };
    // A concurrent deletion can retire the inode between open and try_lock.
    if !claim.owns_name()? || (!fresh && !record.try_exists()?) {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok(claim)
}

impl RecordLock<'_> {
    fn owns_name(&self) -> io::Result<bool> {
        let held = self.file.metadata()?;
        let named = self.name.symlink_metadata()?;
        Ok(held.dev() == named.dev() && held.ino() == named.ino())
    }
}

impl Drop for RecordLock<'_> {
    fn drop(&mut self) {
        // IDs are never reused. Retire only an orphan after deletion or failed
        // creation, still excluding Python holders until the record is gone.
        if matches!(self.record.try_exists(), Ok(false)) && self.owns_name().unwrap_or(false) {
            let _ = fs::remove_file(&self.name);
        }
    }
}

pub fn replace(path: &Path, text: &str) -> io::Result<()> {
    atomic_replace(
        path,
        &format!("{}\n", text.strip_suffix('\n').unwrap_or(text)),
        None,
    )
}

pub fn replace_settings(path: &Path, text: &str) -> io::Result<()> {
    replace_exact(
        path,
        &format!("{}\n", text.strip_suffix('\n').unwrap_or(text)),
    )
}

pub(crate) fn replace_exact(path: &Path, text: &str) -> io::Result<()> {
    let mode = regular_mode(path)?;
    atomic_replace(path, text, mode)
}

/// Write the exact text readable by the owner only, whatever the previous mode.
pub(crate) fn replace_private(path: &Path, text: &str) -> io::Result<()> {
    regular_mode(path)?;
    atomic_replace(path, text, Some(0o600))
}

/// The mode of the file to replace, if any. Refuse links and special files.
fn regular_mode(path: &Path) -> io::Result<Option<u32>> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => Ok(Some(meta.mode() & 0o777)),
        Ok(_) => Err(io::ErrorKind::InvalidInput.into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn atomic_replace(path: &Path, text: &str, mode: Option<u32>) -> io::Result<()> {
    let parent = parent(path);
    let mut temp = NamedTempFile::new_in(parent)?;
    temp.write_all(text.as_bytes())?;
    if let Some(mode) = mode {
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(mode))?;
    }
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    File::open(parent)?.sync_all()
}
