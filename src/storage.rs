use std::{
    env,
    fs::{self, DirBuilder, File},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;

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

fn lock_path(path: &Path) -> io::Result<PathBuf> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path.parent().unwrap_or(Path::new(".")))?;
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    Ok(name.into())
}

fn open_lock(path: &Path) -> io::Result<File> {
    File::options()
        .append(true)
        .create(true)
        .open(lock_path(path)?)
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
    let name = lock_path(record)?;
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
    let parent = path.parent().unwrap_or(Path::new("."));
    let mut temp = NamedTempFile::new_in(parent)?;
    writeln!(temp, "{}", text.strip_suffix('\n').unwrap_or(text))?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    File::open(parent)?.sync_all()
}
