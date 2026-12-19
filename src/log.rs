//! A minimal structured logger: one JSON object per line in `<state tier>/hub.log`.
//!
//! The API is typed so that no free text can reach the file. An event is a level,
//! a fixed event name (`&'static str`), an optional fixed code (`&'static str`) and
//! optional run, action and host IDs. IDs are cut to `[A-Za-z0-9_.:-]` and 64
//! characters; anything else is replaced by `invalid`. Owner text, prompts,
//! answers, questions, pane contents, paths and tokens have no field to go in.
//!
//! Logging never fails or slows a request. A write error is swallowed and counted
//! (reported once on stderr); the lock is a plain mutex held only for one short
//! append and never across an await. The file rotates to `hub.log.1` at 5 MiB, one
//! generation kept.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

pub const FILE: &str = "hub.log";
pub const ROTATED: &str = "hub.log.1";
pub const MAX_BYTES: u64 = 5 * 1024 * 1024;
const MAX_ID: usize = 64;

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
        }
    }
    pub fn code(mut self, code: &'static str) -> Self {
        self.code = Some(code);
        self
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
    /// Send to the process-wide logger. Nothing happens before [`init`].
    pub fn emit(self) {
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

/// An ID as it is logged: only `[A-Za-z0-9_.:-]`, at most 64 characters.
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
    limit: u64,
    inner: Mutex<Inner>,
    errors: AtomicU64,
}

struct Inner {
    file: Option<File>,
    size: u64,
}

static LOGGER: OnceLock<Logger> = OnceLock::new();

/// Start the process-wide logger in `dir` (the state tier). A second call, or a
/// directory that cannot be written, leaves logging as it was; neither is an error.
pub fn init(dir: &Path) {
    let _ = LOGGER.set(Logger::new(dir, MAX_BYTES));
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
            inner.file = None;
            // Count every failure, say so once.
            if self.errors.fetch_add(1, Ordering::Relaxed) == 0 {
                eprintln!(
                    "drover: log write failed ({}); logging continues without it",
                    error.kind()
                );
            }
        }
    }

    fn append(&self, inner: &mut Inner, bytes: &[u8]) -> std::io::Result<()> {
        if inner.file.is_none() {
            let path = self.dir.join(FILE);
            let file = open_private(&path)?;
            inner.size = file.metadata()?.len();
            inner.file = Some(file);
        }
        if inner.size > 0 && inner.size + bytes.len() as u64 > self.limit {
            inner.file = None;
            std::fs::rename(self.dir.join(FILE), self.dir.join(ROTATED))?;
            let file = open_private(&self.dir.join(FILE))?;
            inner.size = 0;
            inner.file = Some(file);
        }
        let file = inner.file.as_mut().expect("opened above");
        file.write_all(bytes)?;
        inner.size += bytes.len() as u64;
        Ok(())
    }
}

fn open_private(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
}

/// Whether the log directory accepts a create and an append, probed on a scratch
/// file that is removed again. Log contents are never read. `None` means the
/// directory does not exist (nothing has run there yet), which is not a fault.
pub fn writable(dir: &Path) -> Option<Result<(), String>> {
    if !dir.is_dir() {
        return None;
    }
    let probe = dir.join("hub.log.probe");
    let outcome = (|| -> std::io::Result<()> {
        let mut file = open_private(&probe)?;
        file.write_all(b"\n")?;
        std::fs::remove_file(&probe)?;
        // An existing log must itself accept appends (opened, never read or written).
        if dir.join(FILE).exists() {
            open_private(&dir.join(FILE))?;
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
        let long = "a".repeat(65);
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
}
