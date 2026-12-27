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
    /// The `--state-dir` value that selects this layout, recorded when it was
    /// resolved: none for the default XDG tiers.
    flag: Option<PathBuf>,
}

impl Layout {
    /// An override root holding `config/`, `state/` and `share/`.
    pub fn override_root(root: &Path) -> Self {
        Self {
            config: root.join("config"),
            state: root.join("state"),
            share: root.join("share"),
            flag: Some(root.to_path_buf()),
        }
    }

    /// A bare state directory with no tiers around it (as in tests). Replaying
    /// its selection names the directory itself, whatever it is called.
    pub fn standalone(state: impl Into<PathBuf>) -> Self {
        let state = state.into();
        Self::for_state(state.clone(), Some(state))
    }

    /// A state directory and the `--state-dir` value that selected it, for code
    /// that holds only those two (every tier is the state directory).
    pub fn for_state(state: PathBuf, flag: Option<PathBuf>) -> Self {
        Self {
            config: state.clone(),
            share: state.clone(),
            state,
            flag,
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
            flag: None,
        }
    }

    /// The layout a command uses. `flag` beats `env` (`DROVER_STATE_DIR`, see
    /// [`state_dir_env`]); either one is an override root holding `config/`,
    /// `state/` and `share/`. With neither, the XDG tiers under the home
    /// directory (never the working directory, never `~/Library`).
    pub fn resolve(flag: Option<PathBuf>, env: Option<PathBuf>) -> Self {
        match flag.or(env) {
            Some(root) => Self::override_root(&root),
            None => Self::tiered(&home_dir(), |name| {
                std::env::var_os(name).map(PathBuf::from)
            }),
        }
    }

    /// The directory a pre-tier install keeps everything in: the override root
    /// when one is given, else `./drover-data`.
    pub fn legacy_dir(flag: Option<PathBuf>, env: Option<PathBuf>) -> PathBuf {
        flag.or(env)
            .unwrap_or_else(|| PathBuf::from(LEGACY_DEFAULT_DIR))
    }

    /// The resolved layout, the legacy directory and the legacy files found
    /// there (see [`Layout::legacy_files`]), as every legacy check needs them.
    pub fn legacy_found(
        flag: Option<PathBuf>,
        env: Option<PathBuf>,
    ) -> (Self, PathBuf, Vec<&'static str>) {
        let legacy = Self::legacy_dir(flag.clone(), env.clone());
        let layout = Self::resolve(flag, env);
        let found = layout.legacy_files(&legacy);
        (layout, legacy, found)
    }

    /// The `--state-dir` value that selects this layout, as it was resolved: none
    /// for the default tiers. An existing directory is canonical, matching the
    /// canonical state directory the service and the hub use.
    pub fn state_dir_flag(&self) -> Option<PathBuf> {
        self.flag
            .as_ref()
            .map(|flag| std::fs::canonicalize(flag).unwrap_or_else(|_| flag.clone()))
    }

    /// ` --state-dir <flag>` for a command line shown to the owner, or nothing.
    pub fn state_dir_args(&self) -> String {
        self.state_dir_flag().map_or(String::new(), |flag| {
            format!(
                " --state-dir {}",
                crate::cli_auth::quote(&flag.to_string_lossy())
            )
        })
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

/// `DROVER_STATE_DIR`, the override root when no `--state-dir` flag is given.
pub fn state_dir_env() -> Option<PathBuf> {
    std::env::var_os(STATE_DIR_ENV).map(PathBuf::from)
}

/// The home directory: `HOME` when it is absolute, else the passwd entry.
pub(crate) fn home_dir() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        if home.is_absolute() {
            return home;
        }
    }
    // SAFETY: getpwuid returns null or a pointer valid until the next call.
    unsafe {
        let entry = libc::getpwuid(libc::geteuid());
        if !entry.is_null() && !(*entry).pw_dir.is_null() {
            let dir = std::ffi::CStr::from_ptr((*entry).pw_dir).to_bytes();
            return PathBuf::from(
                <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(dir),
            );
        }
    }
    PathBuf::from("/")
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
    fn legacy_files_names_the_old_files_only_while_no_new_tier_file_exists() {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::override_root(&dir.path().join("tiers"));
        assert!(layout.legacy_files(dir.path()).is_empty());
        for name in ["config.json", "state.json", "ledger.jsonl", "other"] {
            std::fs::write(dir.path().join(name), "x").unwrap();
        }
        assert_eq!(
            layout.legacy_files(dir.path()),
            ["config.json", "state.json", "ledger.jsonl"]
        );
        std::fs::create_dir_all(&layout.share).unwrap();
        std::fs::write(layout.ledger_file(), "").unwrap();
        assert!(layout.legacy_files(dir.path()).is_empty());
        assert_eq!(layout.state_file(), layout.state.join("state.json"));
    }

    #[test]
    fn flag_beats_environment_beats_default() {
        let flag = Layout::resolve(Some("/f".into()), Some("/e".into()));
        assert_eq!(flag.state, PathBuf::from("/f/state"));
        let env = Layout::resolve(None, Some("/e".into()));
        assert_eq!(env.state, PathBuf::from("/e/state"));
        assert_eq!(flag.config, PathBuf::from("/f/config"));
        assert_eq!(flag.share, PathBuf::from("/f/share"));
        let none = Layout::resolve(None, None);
        assert!(
            none.state.is_absolute(),
            "independent of the working directory"
        );
        assert!(none.state.ends_with("drover"));
        assert_eq!(
            Layout::legacy_dir(None, None),
            PathBuf::from(LEGACY_DEFAULT_DIR)
        );
        assert_eq!(
            Layout::legacy_dir(Some("/f".into()), Some("/e".into())),
            PathBuf::from("/f")
        );
    }

    #[test]
    fn a_layout_replays_the_selection_it_was_resolved_from() {
        assert_eq!(Layout::resolve(None, None).state_dir_flag(), None);
        assert_eq!(Layout::resolve(None, None).state_dir_args(), "");
        let flag = Layout::resolve(Some("/f".into()), Some("/e".into()));
        assert_eq!(flag.state_dir_flag(), Some(PathBuf::from("/f")));
        assert!(flag.state_dir_args().starts_with(" --state-dir "));
        let env = Layout::resolve(None, Some("/e".into()));
        assert_eq!(env.state_dir_flag(), Some(PathBuf::from("/e")));
    }

    #[test]
    fn a_standalone_state_directory_named_state_is_not_taken_for_a_tier() {
        let root = tempfile::tempdir().unwrap();
        let standalone = root.path().join("state");
        std::fs::create_dir_all(&standalone).unwrap();
        let layout = Layout::standalone(&standalone);
        // The old inverse answered the parent (`<root>/state` read as a tier).
        assert_eq!(
            layout.state_dir_flag(),
            Some(std::fs::canonicalize(&standalone).unwrap())
        );
        // A real override root still replays as the root, not its `state` tier.
        let tiers = Layout::resolve(Some(root.path().to_path_buf()), None);
        assert_eq!(tiers.state, standalone);
        assert_eq!(
            tiers.state_dir_flag(),
            Some(std::fs::canonicalize(root.path()).unwrap())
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
