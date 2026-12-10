//! Where Drover keeps its files: one resolver for every command.
//!
//! Three tiers (see the XDG map): owner data (`config`), machine state
//! (`state`) and durable history (`share`). Until the doctor migration ships,
//! the default layout is still the legacy one-directory layout, where all
//! three tiers are the same directory. [`Layout::tiered`] resolves the XDG
//! tiers and is switched on by the migration slice.

use std::path::{Path, PathBuf};

/// Directory used when no override is given (legacy one-directory layout).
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

    /// The layout a command uses. `flag` beats `DROVER_STATE_DIR`. Until the
    /// migration slice, the default and the override both stay legacy.
    pub fn resolve(flag: Option<PathBuf>) -> Self {
        Self::resolve_with(flag, std::env::var_os(STATE_DIR_ENV).map(PathBuf::from))
    }

    pub fn resolve_with(flag: Option<PathBuf>, env: Option<PathBuf>) -> Self {
        Self::legacy(
            flag.or(env)
                .unwrap_or_else(|| PathBuf::from(LEGACY_DEFAULT_DIR)),
        )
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
        assert_eq!(flag.state, PathBuf::from("/f"));
        let env = Layout::resolve_with(None, Some("/e".into()));
        assert_eq!(env.state, PathBuf::from("/e"));
        let none = Layout::resolve_with(None, None);
        assert_eq!(none.state, PathBuf::from(LEGACY_DEFAULT_DIR));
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
