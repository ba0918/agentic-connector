use std::{
    env,
    fs::{DirBuilder, File},
    io::{self, Write},
    os::unix::fs::DirBuilderExt,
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

pub fn lock(path: &Path, wait: bool) -> io::Result<File> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path.parent().unwrap_or(Path::new(".")))?;
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    let file = File::options().append(true).create(true).open(name)?;
    if wait {
        file.lock()?
    } else {
        file.try_lock()?
    }
    Ok(file)
}

pub fn replace(path: &Path, text: &str) -> io::Result<()> {
    let parent = path.parent().unwrap_or(Path::new("."));
    let mut temp = NamedTempFile::new_in(parent)?;
    writeln!(temp, "{}", text.strip_suffix('\n').unwrap_or(text))?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    File::open(parent)?.sync_all()
}
