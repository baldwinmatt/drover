//! The one private, atomic file replace: temp file, mode 0o600, write, fsync,
//! rename, parent-directory sync. The caller chooses the landing policy, that
//! is, what to do when the rename landed but the directory sync failed.

use anyhow::{Context, Result};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

/// Where the new bytes are staged before the rename.
pub(crate) enum Temp<'a> {
    /// `<path>.<extension>`. Opened with create + truncate, and a leftover
    /// file's mode is tightened to 0o600. A failed write leaves it in place.
    Fixed(&'a str),
    /// Exactly this path, created exclusively. Removed again if the write
    /// fails after it was created.
    Exclusive(&'a Path),
}

/// The rename landed: the new bytes are what a reader of `path` sees now.
#[must_use]
pub(crate) struct Replaced {
    sync_error: Option<anyhow::Error>,
}

impl Replaced {
    /// The failed parent-directory sync, if any: the change landed but may
    /// not survive a power loss.
    pub(crate) fn sync_error(self) -> Option<anyhow::Error> {
        self.sync_error
    }

    /// For callers that report an unconfirmed sync as a failure even though
    /// the change is on disk.
    pub(crate) fn require_synced(self) -> Result<()> {
        self.sync_error.map_or(Ok(()), Err)
    }
}

/// Replace `path` with `bytes`. `Err` means the rename did not happen and the
/// old file is intact. `Ok` means it landed; see [`Replaced`].
pub(crate) fn replace(path: &Path, bytes: &[u8], temp: Temp<'_>) -> Result<Replaced> {
    match temp {
        Temp::Fixed(extension) => {
            let tmp = path.with_extension(extension);
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)?;
            // A leftover temp file keeps its old mode; mode() applies on creation only.
            file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
            file.write_all(bytes)?;
            file.sync_all()?;
            std::fs::rename(&tmp, path)?;
            drop(file);
        }
        Temp::Exclusive(tmp) => {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(tmp)?;
            let staged = (|| -> std::io::Result<()> {
                file.write_all(bytes)?;
                file.sync_all()?;
                std::fs::rename(tmp, path)
            })();
            drop(file);
            if let Err(error) = staged {
                let _ = std::fs::remove_file(tmp);
                return Err(error.into());
            }
        }
    }
    Ok(Replaced {
        sync_error: crate::sync_parent(path).err(),
    })
}

/// `replace`, but a failed directory sync puts `previous` back (or removes the
/// file when there was none) and returns the sync error, so disk and memory
/// agree. A failure to restore is reported with `restore_context`.
pub(crate) fn replace_restoring(
    path: &Path,
    bytes: &[u8],
    previous: Option<&[u8]>,
    temp: &Path,
    restore_context: &'static str,
) -> Result<()> {
    let Some(error) = replace(path, bytes, Temp::Exclusive(temp))?.sync_error() else {
        return Ok(());
    };
    match previous {
        Some(previous) => {
            if let Some(failed) = replace(path, previous, Temp::Exclusive(temp))?.sync_error() {
                return Err(failed.context(restore_context));
            }
        }
        None => {
            std::fs::remove_file(path)?;
            crate::sync_parent(path).context(restore_context)?;
        }
    }
    Err(error)
}

/// Open `path` for writing with mode 0o600 on creation and, because that only
/// applies when the file is new, again on a file that already exists. Truncates
/// when `truncate`, otherwise appends. No temp file, rename or fsync.
pub(crate) fn private_create(path: &Path, truncate: bool) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    if truncate {
        options.write(true).create(true).truncate(true);
    } else {
        options.append(true).create(true);
    }
    let file = options.mode(0o600).open(path)?;
    file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    Ok(file)
}
