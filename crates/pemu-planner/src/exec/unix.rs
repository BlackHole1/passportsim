//! The POSIX half of [`super`] that macOS and Linux share: the runner's private files and their
//! owner-only modes. The port read and its reset pulse differ per host (`exec/macos.rs`,
//! `exec/linux.rs`).

use std::fs;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

pub(super) fn create_private_dir(path: &Path) -> std::io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

/// A directory, no group or other bit, owned by this process's user.
pub(super) fn check_private_dir(path: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("scratch directory: {e}"))?;
    if !meta.is_dir() || meta.permissions().mode() & 0o077 != 0 {
        return Err("the scratch directory is not an owner-only directory".to_owned());
    }
    // The current uid, without libc: the owner of a file this process just created.
    let probe = path.join(".owner-probe");
    let _ = fs::remove_file(&probe);
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&probe)
        .map_err(|e| format!("scratch directory: {e}"))?;
    let uid = fs::metadata(&probe).map(|m| m.uid());
    let _ = fs::remove_file(&probe);
    if uid.map_err(|e| format!("scratch directory: {e}"))? != meta.uid() {
        return Err("the scratch directory belongs to another user".to_owned());
    }
    Ok(())
}

pub(super) fn create_private_file(path: &Path) -> std::io::Result<fs::File> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

/// Narrows a file esptool wrote with its own umask (0644) to 0600.
pub(super) fn narrow_private_file(path: &Path) -> Result<(), String> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("scratch file: {e}"))
}
