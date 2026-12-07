//! The one private, atomic file replace: temp file, mode 0o600, write, fsync,
//! rename, parent-directory sync. The caller chooses the landing policy, that
//! is, what to do when the rename landed but the directory sync failed.

use anyhow::Result;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

/// Where the new bytes are staged before the rename.
pub(crate) enum Temp<'a> {
    /// `<path>.<extension>`. Opened with create + truncate, and a leftover
    /// file's mode is tightened to 0o600. A failed write leaves it in place.
    Fixed(&'a str),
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
    }
    Ok(Replaced {
        sync_error: crate::sync_parent(path).err(),
    })
}
