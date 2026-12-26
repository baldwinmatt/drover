//! A minimal structured logger: one JSON object per line in `<state tier>/hub.log`.
//!
//! The API is typed so that no free text can reach the file. An event is a level,
//! a fixed event name (`&'static str`), an optional fixed code (`&'static str`) and
//! optional run, action, host, project and GitHub watch IDs. IDs are cut to `[A-Za-z0-9_.:-]` and 200
//! characters; anything else is replaced by `invalid`. Owner text, prompts,
//! answers, questions, pane contents, paths and tokens have no field to go in.
//!
//! Logging never fails or slows a request. A write error is swallowed and counted
//! (reported once on stderr); the lock is a plain mutex held only for one short
//! append and never across an await. The file rotates to `hub.log.1` at 5 MiB, one
//! generation kept. The logger opens the file without following symlinks, requires
//! a regular file and sets mode 0600.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

pub const FILE: &str = "hub.log";
pub const ROTATED: &str = "hub.log.1";
/// A spoke's log, apart from `hub.log` so one host can run both.
pub const SPOKE_FILE: &str = "spoke.log";
pub const MAX_BYTES: u64 = 5 * 1024 * 1024;
/// Room for the longest request ID a caller may choose.
const MAX_ID: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
}

impl Level {
    fn name(self) -> &'static str {
        match self {
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
        }
    }
}

/// One log line. Built with [`Event::new`] and sent with [`Event::emit`].
#[derive(Clone, Debug)]
pub struct Event<'a> {
    level: Level,
    event: &'static str,
    code: Option<&'static str>,
    run_id: Option<&'a str>,
    action_id: Option<&'a str>,
    host: Option<&'a str>,
    project_id: Option<&'a str>,
    watch_id: Option<&'a str>,
}

impl<'a> Event<'a> {
    pub fn new(level: Level, event: &'static str) -> Self {
        Self {
            level,
            event,
            code: None,
            run_id: None,
            action_id: None,
            host: None,
            project_id: None,
            watch_id: None,
        }
    }
    pub fn code(mut self, code: &'static str) -> Self {
        self.code = Some(code);
        self
    }
    /// One operation sent to a spoke, as both the hub and the spoke log it.
    pub(crate) fn request(
        event: &'static str,
        ok: bool,
        op: &'static str,
        action_id: &'a str,
        run_id: Option<&'a str>,
    ) -> Self {
        let level = if ok { Level::Info } else { Level::Warn };
        let mut line = Self::new(level, event).code(op).action(action_id);
        line.run_id = run_id;
        line
    }
    pub fn run(mut self, id: &'a str) -> Self {
        self.run_id = Some(id);
        self
    }
    pub fn action(mut self, id: &'a str) -> Self {
        self.action_id = Some(id);
        self
    }
    pub fn host(mut self, id: &'a str) -> Self {
        self.host = Some(id);
        self
    }
    pub fn project(mut self, id: &'a str) -> Self {
        self.project_id = Some(id);
        self
    }
    pub fn watch(mut self, id: &'a str) -> Self {
        self.watch_id = Some(id);
        self
    }
    /// Send to the process-wide logger. Nothing happens before [`init`].
    pub fn emit(self) {
        #[cfg(test)]
        if CAPTURE
            .with(|c| {
                c.borrow_mut().as_mut().map(|lines| {
                    lines.push(serde_json::from_str(&self.line(0)).expect("a log line is JSON"));
                })
            })
            .is_some()
        {
            return;
        }
        if let Some(logger) = LOGGER.get() {
            logger.write(&self);
        }
    }

    fn line(&self, ts_ms: u64) -> String {
        let mut object = serde_json::Map::new();
        object.insert("ts".into(), ts_ms.into());
        object.insert("level".into(), self.level.name().into());
        object.insert("event".into(), self.event.into());
        if let Some(code) = self.code {
            object.insert("code".into(), code.into());
        }
        for (key, value) in [
            ("run_id", self.run_id),
            ("action_id", self.action_id),
            ("host", self.host),
            ("project_id", self.project_id),
            ("watch_id", self.watch_id),
        ] {
            if let Some(value) = value {
                object.insert(key.into(), id_text(value).into());
            }
        }
        let mut line = serde_json::Value::Object(object).to_string();
        line.push('\n');
        line
    }
}

/// An ID as it is logged: only `[A-Za-z0-9_.:-]`, at most 200 characters.
fn id_text(value: &str) -> String {
    let ok = !value.is_empty()
        && value.len() <= MAX_ID
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-'));
    if ok { value } else { "invalid" }.to_string()
}

pub struct Logger {
    dir: PathBuf,
    file: &'static str,
    limit: u64,
    inner: Mutex<Inner>,
    errors: AtomicU64,
}

struct Inner {
    file: Option<File>,
    size: u64,
}

static LOGGER: OnceLock<Logger> = OnceLock::new();

#[cfg(test)]
thread_local! {
    static CAPTURE: std::cell::RefCell<Option<Vec<serde_json::Value>>> =
        const { std::cell::RefCell::new(None) };
}

/// Test only: from now on this thread's emitted events are collected, not written.
#[cfg(test)]
pub(crate) fn capture_start() {
    CAPTURE.with(|c| *c.borrow_mut() = Some(Vec::new()));
}

/// Test only: the events this thread emitted since [`capture_start`].
#[cfg(test)]
pub(crate) fn captured() -> Vec<serde_json::Value> {
    CAPTURE.with(|c| c.borrow().clone().unwrap_or_default())
}

/// Start the process-wide logger in `dir` (the state tier). Only the first
/// directory given in a process is logged to; a later call (a second hub in the
/// same test process) is ignored. A directory that cannot be written is not an
/// error: writes are counted and dropped. One hub writes the log per state
/// directory; two writers can interleave lines, though rotation never replaces
/// `hub.log.1` with a smaller file.
pub fn init(dir: &Path) {
    let _ = LOGGER.set(Logger::new(dir, MAX_BYTES));
}

/// As [`init`], writing `spoke.log`.
pub fn init_spoke(dir: &Path) {
    let _ = LOGGER.set(Logger {
        file: SPOKE_FILE,
        ..Logger::new(dir, MAX_BYTES)
    });
}

/// Write errors swallowed so far by the process-wide logger.
pub fn dropped() -> u64 {
    LOGGER.get().map_or(0, Logger::dropped)
}

impl Logger {
    /// `limit` is the size at which `hub.log` rotates (tests use a small one).
    pub fn new(dir: &Path, limit: u64) -> Self {
        Self {
            dir: dir.to_path_buf(),
            file: FILE,
            limit,
            inner: Mutex::new(Inner {
                file: None,
                size: 0,
            }),
            errors: AtomicU64::new(0),
        }
    }

    pub fn dropped(&self) -> u64 {
        self.errors.load(Ordering::Relaxed)
    }

    pub fn write(&self, event: &Event<'_>) {
        let line = event.line(crate::state::now_ms());
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(error) = self.append(&mut inner, line.as_bytes()) {
            // Count every failure, say so once. Never panic on a closed stderr.
            if self.errors.fetch_add(1, Ordering::Relaxed) == 0 {
                let _ = writeln!(
                    std::io::stderr(),
                    "drover: log write failed ({}); logging continues without it",
                    error.kind()
                );
            }
        }
    }

    fn open(&self, inner: &mut Inner) -> std::io::Result<()> {
        let file = open_regular(&self.dir.join(self.file), true, true)?;
        inner.size = file.metadata()?.len();
        inner.file = Some(file);
        Ok(())
    }

    fn append(&self, inner: &mut Inner, bytes: &[u8]) -> std::io::Result<()> {
        use std::os::unix::fs::MetadataExt;
        let path = self.dir.join(self.file);
        // Keep writing only to the file the path still names: if another writer
        // rotated it or it was removed, reopen rather than write through a stale
        // handle (into `hub.log.1`, or into an unlinked file).
        let on_disk = std::fs::symlink_metadata(&path).ok();
        let current = match (&inner.file, &on_disk) {
            (Some(file), Some(disk)) => {
                let handle = file.metadata()?;
                (handle.dev(), handle.ino()) == (disk.dev(), disk.ino())
            }
            _ => false,
        };
        if !current {
            self.open(inner)?;
        } else if inner.size > 0 && inner.size + bytes.len() as u64 > self.limit {
            // Rotate only a file that is itself full; a failed rename keeps
            // appending to the unrotated file.
            let disk_len = on_disk.as_ref().map_or(0, |m| m.len());
            if disk_len + bytes.len() as u64 > self.limit
                && std::fs::rename(&path, self.dir.join(format!("{}.1", self.file))).is_ok()
            {
                self.open(inner)?;
            } else {
                inner.size = disk_len;
            }
        }
        let file = inner.file.as_mut().expect("opened above");
        if let Err(error) = file.write_all(bytes) {
            // No half line stays in the file.
            if file.set_len(inner.size).is_err() {
                inner.file = None;
            }
            return Err(error);
        }
        inner.size += bytes.len() as u64;
        Ok(())
    }
}

/// Open `path` for append without following a symlink, never blocking, and only if
/// it is a regular file. With `fix_mode` an existing file is set to 0600.
fn open_regular(path: &Path, create: bool, fix_mode: bool) -> std::io::Result<File> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut options = OpenOptions::new();
    options
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    if create {
        options.create(true);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    if fix_mode && metadata.permissions().mode() & 0o777 != 0o600 {
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

static PROBES: AtomicU64 = AtomicU64::new(0);

/// Removes the probe file on every path out of [`writable`].
struct Probe(PathBuf);
impl Drop for Probe {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Whether the log directory accepts a create and an append, probed on a scratch
/// file with a unique name that is removed again, plus an append-mode open (no
/// write, no create) of an existing `hub.log`. Log contents are never read.
/// `None` means the directory does not exist (nothing has run there yet), which
/// is not a fault.
pub fn writable(dir: &Path) -> Option<Result<(), String>> {
    use std::os::unix::fs::OpenOptionsExt;
    if !dir.is_dir() {
        return None;
    }
    let outcome = (|| -> std::io::Result<()> {
        let name = format!(
            "hub.log.probe.{}.{}",
            std::process::id(),
            PROBES.fetch_add(1, Ordering::Relaxed)
        );
        let path = dir.join(name);
        let mut file = OpenOptions::new()
            .append(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)?;
        let _cleanup = Probe(path);
        file.write_all(b"\n")?;
        // An existing log must itself be a regular file that accepts appends.
        if std::fs::symlink_metadata(dir.join(FILE)).is_ok() {
            open_regular(&dir.join(FILE), false, false)?;
        }
        Ok(())
    })();
    Some(outcome.map_err(|error| error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(path: &Path) -> Vec<serde_json::Value> {
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[test]
    fn each_event_is_one_json_line_with_the_fixed_fields() {
        let dir = tempfile::tempdir().unwrap();
        let logger = Logger::new(dir.path(), MAX_BYTES);
        logger.write(&Event::new(Level::Info, "hub_start"));
        logger.write(
            &Event::new(Level::Warn, "spoke_lost")
                .code("unreachable")
                .run("run_ab12")
                .action("act-9")
                .host("linux"),
        );
        let lines = lines(&dir.path().join(FILE));
        assert_eq!(lines.len(), 2);
        let keys = |v: &serde_json::Value| -> Vec<String> {
            let mut k: Vec<_> = v.as_object().unwrap().keys().cloned().collect();
            k.sort();
            k
        };
        assert_eq!(keys(&lines[0]), ["event", "level", "ts"]);
        assert_eq!(
            keys(&lines[1]),
            [
                "action_id",
                "code",
                "event",
                "host",
                "level",
                "run_id",
                "ts"
            ]
        );
        assert_eq!(lines[1]["level"], "warn");
        assert_eq!(lines[1]["event"], "spoke_lost");
        assert_eq!(lines[1]["run_id"], "run_ab12");
        assert!(lines[0]["ts"].as_u64().unwrap() > 1_600_000_000_000);
    }

    #[test]
    fn an_id_that_is_not_an_id_never_reaches_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let logger = Logger::new(dir.path(), MAX_BYTES);
        let long = "a".repeat(201);
        for bad in [
            "has space",
            "line\nbreak",
            "/Users/someone/secret",
            "",
            long.as_str(),
        ] {
            logger.write(&Event::new(Level::Info, "x").run(bad).host(bad));
        }
        let text = std::fs::read_to_string(dir.path().join(FILE)).unwrap();
        assert_eq!(text.lines().count(), 5, "one line each: {text}");
        for needle in ["space", "break", "someone", "aaaaaaaa"] {
            assert!(!text.contains(needle), "{needle} leaked: {text}");
        }
        assert_eq!(text.matches("\"invalid\"").count(), 10);
    }

    #[test]
    fn the_file_rotates_to_one_generation_at_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let logger = Logger::new(dir.path(), 300);
        for _ in 0..60 {
            logger.write(&Event::new(Level::Info, "tick").run("run_1"));
        }
        let current = std::fs::metadata(dir.path().join(FILE)).unwrap().len();
        let rotated = std::fs::metadata(dir.path().join(ROTATED)).unwrap().len();
        assert!(current > 0 && current <= 300, "current {current}");
        assert!(rotated > 0 && rotated <= 300, "rotated {rotated}");
        let mut names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, [FILE, ROTATED], "exactly one generation is kept");
        // Every line in both files is still whole JSON.
        lines(&dir.path().join(FILE));
        lines(&dir.path().join(ROTATED));
        assert_eq!(logger.dropped(), 0);
    }

    #[test]
    fn a_log_that_cannot_be_written_is_counted_and_never_fails_the_caller() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("no-such-dir");
        let logger = Logger::new(&missing, MAX_BYTES);
        for _ in 0..3 {
            logger.write(&Event::new(Level::Error, "x"));
        }
        assert_eq!(logger.dropped(), 3);
        // Once the directory exists the logger recovers.
        std::fs::create_dir(&missing).unwrap();
        logger.write(&Event::new(Level::Info, "back"));
        assert_eq!(lines(&missing.join(FILE)).len(), 1);
    }

    #[test]
    fn writable_reports_create_and_append_without_reading_the_log() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(writable(&dir.path().join("absent")), None);
        std::fs::write(dir.path().join(FILE), "secret contents").unwrap();
        assert_eq!(writable(dir.path()), Some(Ok(())));
        assert!(!dir.path().join("hub.log.probe").exists(), "probe removed");
        assert_eq!(
            std::fs::read_to_string(dir.path().join(FILE)).unwrap(),
            "secret contents",
            "the log itself is untouched"
        );
        // A log path that cannot be appended to (here a directory) is reported too.
        let blocked = tempfile::tempdir().unwrap();
        std::fs::create_dir(blocked.path().join(FILE)).unwrap();
        assert!(matches!(writable(blocked.path()), Some(Err(_))));
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
        let denied = writable(dir.path());
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        // Root ignores directory permissions; elsewhere the probe must fail.
        if unsafe { libc::geteuid() } != 0 {
            assert!(matches!(denied, Some(Err(_))), "{denied:?}");
        }
    }

    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn a_symlink_at_the_log_is_not_followed_and_doctor_warns() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::write(&target, "keep\n").unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join(FILE)).unwrap();
        let logger = Logger::new(dir.path(), MAX_BYTES);
        logger.write(&Event::new(Level::Info, "x"));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep\n");
        assert_eq!(logger.dropped(), 1);
        assert!(matches!(writable(dir.path()), Some(Err(_))));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep\n");
    }

    #[test]
    fn an_existing_log_with_a_looser_mode_becomes_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        std::fs::write(&path, "{\"old\":1}\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        Logger::new(dir.path(), MAX_BYTES).write(&Event::new(Level::Info, "x"));
        assert_eq!(mode(&path), 0o600);
        assert_eq!(lines(&path).len(), 2, "the old line is kept");
    }

    #[test]
    fn the_probe_never_touches_another_file_and_concurrent_checks_agree() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("hub.log.probe"), "not ours").unwrap();
        let path = dir.path().to_path_buf();
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let path = path.clone();
                std::thread::spawn(move || (0..25).all(|_| writable(&path) == Some(Ok(()))))
            })
            .collect();
        for thread in threads {
            assert!(
                thread.join().unwrap(),
                "a concurrent check failed spuriously"
            );
        }
        assert_eq!(
            std::fs::read_to_string(dir.path().join("hub.log.probe")).unwrap(),
            "not ours"
        );
        let mut names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["hub.log.probe"], "no probe left behind");
    }

    #[test]
    fn a_failed_probe_leaves_nothing_behind() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
        let outcome = writable(dir.path());
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        if unsafe { libc::geteuid() } != 0 {
            assert!(matches!(outcome, Some(Err(_))));
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_fifo_at_the_log_path_is_reported_without_blocking() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        let c = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let (sender, receiver) = std::sync::mpsc::channel();
        let probe_dir = dir.path().to_path_buf();
        std::thread::spawn(move || {
            let _ = sender.send(writable(&probe_dir));
        });
        let outcome = receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the check blocked on a FIFO");
        assert!(matches!(outcome, Some(Err(_))), "{outcome:?}");
    }

    #[test]
    fn a_second_writer_never_clobbers_the_rotated_generation() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (Logger::new(dir.path(), 300), Logger::new(dir.path(), 300));
        a.write(&Event::new(Level::Info, "a"));
        b.write(&Event::new(Level::Info, "b"));
        // A rotates; B's handle now points at the rotated file.
        while !dir.path().join(ROTATED).exists() {
            a.write(&Event::new(Level::Info, "a"));
        }
        let rotated = std::fs::read(dir.path().join(ROTATED)).unwrap();
        // B still counts its own (old) size, so it believes the file is full; the
        // on-disk hub.log is small, so it must reopen, not rename over hub.log.1.
        for _ in 0..3 {
            b.write(&Event::new(Level::Info, "b"));
        }
        assert_eq!(std::fs::read(dir.path().join(ROTATED)).unwrap(), rotated);
        // A's line that triggered the rotation, plus B's three.
        assert_eq!(lines(&dir.path().join(FILE)).len(), 4);
        assert_eq!((a.dropped(), b.dropped()), (0, 0));
    }

    #[test]
    fn a_failed_rotation_keeps_appending_to_the_unrotated_file() {
        let dir = tempfile::tempdir().unwrap();
        // A non-empty directory at hub.log.1 makes the rename fail.
        std::fs::create_dir(dir.path().join(ROTATED)).unwrap();
        std::fs::write(dir.path().join(ROTATED).join("keep"), "x").unwrap();
        let logger = Logger::new(dir.path(), 200);
        for _ in 0..30 {
            logger.write(&Event::new(Level::Info, "tick"));
        }
        assert_eq!(lines(&dir.path().join(FILE)).len(), 30, "no line was lost");
        assert_eq!(logger.dropped(), 0);
    }
}
