use crate::storage;
use anyhow::{Result, ensure};
use std::{
    fs::{self, File},
    os::unix::fs::{DirBuilderExt, MetadataExt},
};

pub(super) fn directory() -> Result<File> {
    let path = storage::coordinator()?.with_file_name("messaging");
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&path)?;
    let m = path.symlink_metadata()?;
    ensure!(
        m.is_dir() && m.uid() == nix::unistd::Uid::effective().as_raw() && m.mode() & 0o077 == 0,
        "Private messaging directory required"
    );
    Ok(File::open(path)?)
}
