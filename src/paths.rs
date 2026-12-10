//! Where Drover keeps its files: one resolver for every command.
//!
//! Three tiers (see the XDG map): owner data (`config`), machine state
//! (`state`) and durable history (`share`). The default layout is the XDG tiers; `--state-dir` / `DROVER_STATE_DIR`
//! select one override root holding `config/`, `state/` and `share/`. The
//! one-directory legacy layout is only read to detect and migrate it.

use std::path::{Path, PathBuf};

/// Where a pre-tier install keeps everything when no override is given.
pub const LEGACY_DEFAULT_DIR: &str = "./drover-data";
/// Environment override for the root directory.
pub const STATE_DIR_ENV: &str = "DROVER_STATE_DIR";
/// Longest Unix socket path the hub can bind, with margin (about 100 bytes).
pub const SOCKET_PATH_LIMIT: usize = 100;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layout {
    /// Owner data: config, settings and registry files.
    pub config: PathBuf,
    /// Machine state: `state.json`, sockets, locks, tokens, MCP configs.
    pub state: PathBuf,
    /// Durable history: `ledger.jsonl`.
    pub share: PathBuf,
}

impl Layout {
    /// Every tier is the one directory (the legacy layout).
    pub fn legacy(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        Self {
            config: dir.clone(),
            state: dir.clone(),
            share: dir,
        }
    }

    /// An override root holding `config/`, `state/` and `share/`.
    pub fn override_root(root: &Path) -> Self {
        Self {
            config: root.join("config"),
            state: root.join("state"),
            share: root.join("share"),
        }
    }

    /// XDG tiers, falling back to `~/.config`, `~/.local/state` and
    /// `~/.local/share` on every platform (never `~/Library`).
    pub fn tiered(home: &Path, xdg: impl Fn(&str) -> Option<PathBuf>) -> Self {
        let tier = |var: &str, fallback: &str| {
            xdg(var)
                .filter(|path| path.is_absolute())
                .unwrap_or_else(|| home.join(fallback))
                .join("drover")
        };
        Self {
            config: tier("XDG_CONFIG_HOME", ".config"),
            state: tier("XDG_STATE_HOME", ".local/state"),
            share: tier("XDG_DATA_HOME", ".local/share"),
        }
    }

    /// The layout a command uses. `flag` beats `DROVER_STATE_DIR`; either one
    /// is an override root holding `config/`, `state/` and `share/`. With
    /// neither, the XDG tiers under the home directory (never the working
    /// directory, never `~/Library`).
    pub fn resolve(flag: Option<PathBuf>) -> Self {
        Self::resolve_with(flag, std::env::var_os(STATE_DIR_ENV).map(PathBuf::from))
    }

    pub fn resolve_with(flag: Option<PathBuf>, env: Option<PathBuf>) -> Self {
        match flag.or(env) {
            Some(root) => Self::override_root(&root),
            None => Self::tiered(&home_dir(), |name| {
                std::env::var_os(name).map(PathBuf::from)
            }),
        }
    }

    /// The directory a pre-tier install keeps everything in: the override root
    /// when one is given, else `./drover-data`.
    pub fn legacy_dir(flag: Option<PathBuf>) -> PathBuf {
        Self::legacy_dir_with(flag, std::env::var_os(STATE_DIR_ENV).map(PathBuf::from))
    }

    pub fn legacy_dir_with(flag: Option<PathBuf>, env: Option<PathBuf>) -> PathBuf {
        flag.or(env)
            .unwrap_or_else(|| PathBuf::from(LEGACY_DEFAULT_DIR))
    }

    /// Legacy files sitting directly in `dir` while no new-tier file exists:
    /// the layout the hub refuses and `drover doctor --fix --yes` migrates.
    pub fn legacy_files(&self, dir: &Path) -> Vec<&'static str> {
        let new_tier = [
            self.config.join(crate::settings::CONFIG_TOML),
            self.config.join(crate::settings::SETTINGS_TOML),
            self.registry_file(),
            self.state_file(),
            self.ledger_file(),
        ];
        if new_tier.iter().any(|path| path.exists()) {
            return Vec::new();
        }
        ["config.json", "state.json", "ledger.jsonl"]
            .into_iter()
            .filter(|name| dir.join(name).is_file())
            .collect()
    }

    pub fn state_file(&self) -> PathBuf {
        self.state.join("state.json")
    }
    pub fn config_file(&self) -> PathBuf {
        self.config.join("config.json")
    }
    pub fn registry_file(&self) -> PathBuf {
        self.config.join(crate::registry::FILE_NAME)
    }
    pub fn ledger_file(&self) -> PathBuf {
        self.share.join("ledger.jsonl")
    }
    pub fn socket(&self) -> PathBuf {
        crate::state::socket_path(&self.state)
    }
}

/// The home directory: `HOME` when it is absolute, else the passwd entry.
fn home_dir() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        if home.is_absolute() {
            return home;
        }
    }
    // SAFETY: getpwuid returns null or a pointer valid until the next call.
    unsafe {
        let entry = libc::getpwuid(libc::geteuid());
        if !entry.is_null() && !(*entry).pw_dir.is_null() {
            let dir = std::ffi::CStr::from_ptr((*entry).pw_dir).to_owned();
            let bytes = dir.into_bytes();
            return PathBuf::from(
                <std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(bytes),
            );
        }
    }
    PathBuf::from("/")
}

/// The `--state-dir` value that selects `state` as the state tier: none when it
/// is the default tier, the override root when it is `<root>/state`, and the
/// directory itself otherwise (a standalone state directory, as in tests).
pub fn state_dir_flag(state: &Path) -> Option<PathBuf> {
    let same = |a: &Path, b: &Path| {
        a == b
            || matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
            || matches!((a.parent().map(std::fs::canonicalize), b.parent().map(std::fs::canonicalize), a.file_name() == b.file_name()), (Some(Ok(x)), Some(Ok(y)), true) if x == y)
    };
    if same(&Layout::resolve_with(None, None).state, state) {
        return None;
    }
    match (state.file_name(), state.parent()) {
        (Some(name), Some(root)) if name == "state" => Some(root.to_path_buf()),
        _ => Some(state.to_path_buf()),
    }
}

/// ` --state-dir <flag>` for a command line shown to the owner, or nothing.
pub fn state_dir_args(state: &Path) -> String {
    state_dir_flag(state).map_or(String::new(), |flag| {
        format!(
            " --state-dir {}",
            crate::doctor::shell_quote(&flag.to_string_lossy())
        )
    })
}

/// A warning when the hub socket would not fit a Unix socket path.
pub fn socket_length_warning(socket: &Path) -> Option<String> {
    let length = socket.as_os_str().len();
    (length > SOCKET_PATH_LIMIT).then(|| {
        format!(
            "hub socket path is {length} bytes, over the about {SOCKET_PATH_LIMIT}-byte Unix socket limit: {}. Start the hub with --socket pointing at a shorter path",
            socket.display()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_layout_puts_every_tier_in_one_directory() {
        let layout = Layout::legacy("/d");
        assert_eq!(layout.config, layout.state);
        assert_eq!(layout.state, layout.share);
        assert_eq!(layout.state_file(), PathBuf::from("/d/state.json"));
        assert_eq!(layout.ledger_file(), PathBuf::from("/d/ledger.jsonl"));
        assert_eq!(layout.config_file(), PathBuf::from("/d/config.json"));
    }

    #[test]
    fn flag_beats_environment_beats_default() {
        let flag = Layout::resolve_with(Some("/f".into()), Some("/e".into()));
        assert_eq!(flag.state, PathBuf::from("/f/state"));
        let env = Layout::resolve_with(None, Some("/e".into()));
        assert_eq!(env.state, PathBuf::from("/e/state"));
        assert_eq!(flag.config, PathBuf::from("/f/config"));
        assert_eq!(flag.share, PathBuf::from("/f/share"));
        let none = Layout::resolve_with(None, None);
        assert!(
            none.state.is_absolute(),
            "independent of the working directory"
        );
        assert!(none.state.ends_with("drover"));
        assert_eq!(
            Layout::legacy_dir_with(None, None),
            PathBuf::from(LEGACY_DEFAULT_DIR)
        );
        assert_eq!(
            Layout::legacy_dir_with(Some("/f".into()), Some("/e".into())),
            PathBuf::from("/f")
        );
    }

    #[test]
    fn override_root_has_three_subdirectories() {
        let layout = Layout::override_root(Path::new("/r"));
        assert_eq!(layout.config, PathBuf::from("/r/config"));
        assert_eq!(layout.state, PathBuf::from("/r/state"));
        assert_eq!(layout.share, PathBuf::from("/r/share"));
    }

    #[test]
    fn xdg_variables_win_and_home_is_the_fallback_on_every_platform() {
        let home = Path::new("/home/o");
        let fallback = Layout::tiered(home, |_| None);
        assert_eq!(fallback.config, PathBuf::from("/home/o/.config/drover"));
        assert_eq!(fallback.state, PathBuf::from("/home/o/.local/state/drover"));
        assert_eq!(fallback.share, PathBuf::from("/home/o/.local/share/drover"));
        let set = Layout::tiered(home, |name| match name {
            "XDG_STATE_HOME" => Some("/x/state".into()),
            "XDG_DATA_HOME" => Some("relative".into()),
            _ => None,
        });
        assert_eq!(set.state, PathBuf::from("/x/state/drover"));
        // A relative XDG value is invalid per the spec and is ignored.
        assert_eq!(set.share, PathBuf::from("/home/o/.local/share/drover"));
        assert_eq!(set.config, PathBuf::from("/home/o/.config/drover"));
    }

    #[test]
    fn long_socket_paths_warn_and_short_ones_do_not() {
        assert!(socket_length_warning(Path::new("/s/hub.sock")).is_none());
        let long = PathBuf::from(format!("/{}/hub.sock", "a".repeat(120)));
        let warning = socket_length_warning(&long).unwrap();
        assert!(warning.contains("--socket"));
    }
}
