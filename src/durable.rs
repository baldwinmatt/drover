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

/// The restore after a failed directory sync could not be completed, so the new
/// record stayed on disk. It is the context layer over the sync error that
/// started the restore. Its text is the context alone; the restore failure is
/// its `source`, so a reporter that walks the chain prints it once and does not
/// find it again inside this layer's own text.
#[derive(Debug)]
pub(crate) struct RestoreFailed {
    context: &'static str,
    restore: anyhow::Error,
}

impl std::fmt::Display for RestoreFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.context)
    }
}

impl std::error::Error for RestoreFailed {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.restore.as_ref())
    }
}

/// `replace`, but a failed directory sync puts `previous` back (or removes the
/// file when there was none) and returns the sync error, so disk and memory
/// agree. A failure to restore is reported as a `RestoreFailed` carrying
/// `restore_context` and the restore error as its source, over the original sync
/// error, which stays the root cause.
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
    let restored = match previous {
        Some(previous) => {
            replace(path, previous, Temp::Exclusive(temp)).and_then(|r| r.require_synced())
        }
        None => std::fs::remove_file(path)
            .map_err(anyhow::Error::from)
            .and_then(|()| crate::sync_parent(path)),
    };
    if let Err(failed) = restored {
        // The new record landed and could not be undone: say so, and keep the
        // sync error that started the restore as the cause.
        return Err(error.context(RestoreFailed {
            context: restore_context,
            restore: failed,
        }));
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn private_create_makes_a_new_file_private() {
        let dir = tempfile::tempdir().unwrap();
        for truncate in [true, false] {
            let path = dir.path().join(format!("new-{truncate}"));
            private_create(&path, truncate).unwrap();
            assert_eq!(mode(&path), 0o600);
        }
    }

    #[test]
    fn private_create_tightens_an_existing_wider_file() {
        let dir = tempfile::tempdir().unwrap();
        for truncate in [true, false] {
            let path = dir.path().join(format!("old-{truncate}"));
            std::fs::write(&path, b"x").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            private_create(&path, truncate).unwrap();
            assert_eq!(mode(&path), 0o600, "truncate={truncate}");
        }
    }

    #[test]
    fn private_create_truncates_or_appends() {
        let dir = tempfile::tempdir().unwrap();
        let truncated = dir.path().join("truncate");
        std::fs::write(&truncated, b"old").unwrap();
        private_create(&truncated, true)
            .unwrap()
            .write_all(b"new")
            .unwrap();
        assert_eq!(std::fs::read(&truncated).unwrap(), b"new");
        let appended = dir.path().join("append");
        std::fs::write(&appended, b"old").unwrap();
        private_create(&appended, false)
            .unwrap()
            .write_all(b"new")
            .unwrap();
        assert_eq!(std::fs::read(&appended).unwrap(), b"oldnew");
    }

    #[test]
    fn replace_restoring_puts_back_the_previous_bytes_and_returns_the_sync_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("record");
        let temp = dir.path().join("record.tmp");
        std::fs::write(&path, b"old").unwrap();
        let error = {
            let _fault = crate::DirectorySyncFault::inject_first(libc::EIO);
            replace_restoring(&path, b"new", Some(b"old"), &temp, "restore").unwrap_err()
        };
        let message = format!("{error:#}");
        assert!(message.contains("Input/output error"), "{message}");
        assert!(!message.contains("restore"), "{message}");
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        assert_eq!(mode(&path), 0o600);
        assert!(!temp.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn replace_restoring_removes_a_file_that_had_no_previous_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("record");
        let temp = dir.path().join("record.tmp");
        let error = {
            let _fault = crate::DirectorySyncFault::inject_first(libc::EIO);
            replace_restoring(&path, b"new", None, &temp, "restore").unwrap_err()
        };
        let message = format!("{error:#}");
        assert!(message.contains("Input/output error"), "{message}");
        assert!(!message.contains("restore"), "{message}");
        assert!(!path.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_failed_restore_keeps_the_original_error_and_adds_the_restore_context() {
        for previous in [Some(&b"old"[..]), None] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("record");
            let temp = dir.path().join("record.tmp");
            if previous.is_some() {
                std::fs::write(&path, b"old").unwrap();
            }
            // The one-shot fault fails the first sync; the standing fault then fails the restore's.
            let error = {
                let _once = crate::DirectorySyncFault::inject_first(libc::EIO);
                let _always = crate::DirectorySyncFault::inject(libc::ENOSPC);
                replace_restoring(&path, b"new", previous, &temp, "restore").unwrap_err()
            };
            let message = format!("{error:#}");
            assert_eq!(message, "restore: Input/output error (os error 5)");
            assert!(!message.contains("No space left"), "{message}");
            assert_eq!(
                error.root_cause().to_string(),
                "Input/output error (os error 5)"
            );
            // The restore failure is a typed source, not only text: both io
            // errors are found by walking the chain.
            let wrapper = error.downcast_ref::<RestoreFailed>().expect("typed");
            let io_codes = |start: &(dyn std::error::Error + 'static)| {
                let mut codes = Vec::new();
                let mut next = Some(start);
                while let Some(current) = next {
                    if let Some(io) = current.downcast_ref::<std::io::Error>() {
                        codes.extend(io.raw_os_error());
                    }
                    next = current.source();
                }
                codes
            };
            assert_eq!(
                wrapper.to_string(),
                "restore",
                "Display is the context only"
            );
            let restore_codes = io_codes(std::error::Error::source(wrapper).unwrap());
            assert_eq!(restore_codes, [libc::ENOSPC], "restore error is the source");
            let chain: Vec<i32> = error
                .chain()
                .filter_map(|e| e.downcast_ref::<std::io::Error>())
                .filter_map(std::io::Error::raw_os_error)
                .collect();
            assert_eq!(chain, [libc::EIO], "the original is the root of the chain");
        }
    }
}
