use super::{COORDINATOR, pinned};
use crate::{NAME, storage};
use anyhow::{Context, Result, ensure};
use nix::unistd::Uid;
use std::{
    collections::BTreeMap,
    fs::{self, File, Permissions},
    io,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};
pub const LIMIT: u64 = 256 << 20;
pub const TEMP: u64 = 64 << 20;
fn open_directory(path: &Path) -> std::io::Result<File> {
    File::options()
        .read(true)
        .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW)
        .open(path)
}

pub(crate) type Identity = (u64, u64);
// Directory identity, main bytes, and scratch bytes reserved before a write.
pub(crate) type Index = BTreeMap<PathBuf, (Identity, u64, u64)>;

fn archive_path(path: &Path) -> bool {
    path.is_absolute()
        && path.ends_with(Path::new(NAME).join("activity"))
        && !path
            .components()
            .any(|c| c == std::path::Component::ParentDir)
}

pub(crate) fn read_index(path: &Path) -> Result<Index> {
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

pub(crate) fn identity(file: &File) -> Result<Identity> {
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

pub(crate) fn mark_coordinator(lock: &File) -> Result<()> {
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

pub(crate) fn open_private_directory(
    path: &Path,
    quota: Option<(&Index, Identity, &Path)>,
) -> Result<(PathBuf, File)> {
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
