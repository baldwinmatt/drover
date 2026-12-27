//! The standing MCP entry (ADR 0012): `drover` in Claude Code's user
//! configuration, plus the permission rule that lets its tools run unprompted.

use super::{result, shell_quote, Check, FixRunner, Options, Outcome, RunResult};
use anyhow::{Context, Result};
use serde_json::{value::RawValue, Value};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

const ENTRY_CHECK: &str = "Claude Code standing MCP entry";
const RULE_CHECK: &str = "Claude Code Drover tool permission";
const ADD_TIMEOUT: Duration = Duration::from_secs(60);

pub(super) struct Standing {
    drover: String,
    socket: String,
    /// Claude Code's user configuration. Only read: `claude mcp` writes it.
    config: PathBuf,
    settings: PathBuf,
}

#[derive(Debug, PartialEq, Eq)]
enum Entry {
    Current,
    Missing,
    /// Ours, naming another executable or hub socket.
    Stale,
    /// A `drover` server Drover did not write, which it leaves alone.
    Foreign,
}

impl Standing {
    /// `None` when this run does not cover Claude Code, or has nowhere to look.
    pub(super) fn of(o: &Options) -> Option<Self> {
        if !o.cli.is_empty() && !o.cli.iter().any(|cli| cli == "claude") {
            return None;
        }
        let absolute = |path: PathBuf| std::path::absolute(&path).ok()?.to_str().map(str::to_owned);
        let socket = o.socket.clone().unwrap_or_else(|| {
            crate::paths::Layout::resolve(o.state_dir.clone(), crate::paths::state_dir_env())
                .socket()
        });
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|home| home.is_absolute())?;
        let (config, settings) = match std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from) {
            Some(dir) => (dir.join(".claude.json"), dir.join("settings.json")),
            None => (
                home.join(".claude.json"),
                home.join(".claude/settings.json"),
            ),
        };
        Some(Self {
            drover: absolute(std::env::current_exe().ok()?)?,
            socket: absolute(socket)?,
            config,
            settings,
        })
    }

    fn server_args(&self) -> [&str; 4] {
        ["mcp", "--standing", "--socket", &self.socket]
    }

    fn entry(&self) -> Result<Entry> {
        let Some(config) = read_optional(&self.config)? else {
            return Ok(Entry::Missing);
        };
        let config: Value = serde_json::from_str(&config)
            .with_context(|| format!("parsing {}", self.config.display()))?;
        let server = &config["mcpServers"][crate::mcp::SERVER_NAME];
        Ok(if server.is_null() {
            Entry::Missing
        } else if server["command"] == self.drover.as_str()
            && server["args"] == serde_json::json!(self.server_args())
        {
            Entry::Current
        } else if server["args"][0] == "mcp" && server["args"][1] == "--standing" {
            Entry::Stale
        } else {
            Entry::Foreign
        })
    }

    fn add_args(&self) -> Vec<String> {
        let mut args = vec!["mcp", "add", "--scope", "user", crate::mcp::SERVER_NAME];
        args.extend(["--", &self.drover]);
        args.extend(self.server_args());
        args.into_iter().map(String::from).collect()
    }

    fn remove_args() -> Vec<String> {
        ["mcp", "remove", "--scope", "user", crate::mcp::SERVER_NAME]
            .map(String::from)
            .to_vec()
    }

    fn rule_present(&self) -> Result<bool> {
        let Some(settings) = read_optional(&self.settings)? else {
            return Ok(false);
        };
        let settings: Value = serde_json::from_str(&settings)
            .with_context(|| format!("parsing {}", self.settings.display()))?;
        Ok(settings["permissions"]["allow"]
            .as_array()
            .is_some_and(|rules| {
                rules
                    .iter()
                    .any(|rule| rule == &crate::mcp::tool_permission())
            }))
    }

    pub(super) fn checks(&self) -> Vec<Check> {
        let method = "Read Claude Code user configuration";
        let entry = match self.entry() {
            Ok(Entry::Current) => result(
                ENTRY_CHECK,
                Outcome::Pass,
                "Adopted, cleared and resumed Claude Code sessions started since it was added get Drover's tools",
                method,
                None,
            ),
            Ok(state) => {
                let add = command_line(&self.add_args());
                let (detail, remedy) = match state {
                    Entry::Stale => (
                        "The entry names another Drover executable or hub socket",
                        Some(format!("{} && {add}", command_line(&Self::remove_args()))),
                    ),
                    Entry::Foreign => (
                        "A different MCP server is already named drover; Drover leaves it alone",
                        None,
                    ),
                    _ => (
                        "Adopted and resumed Claude Code sessions get no Drover tools",
                        Some(add),
                    ),
                };
                result(ENTRY_CHECK, Outcome::Warn, detail, method, remedy)
            }
            Err(error) => result(ENTRY_CHECK, Outcome::Warn, format!("{error:#}"), method, None),
        };
        let rule = match self.rule_present() {
            Ok(true) => result(
                RULE_CHECK,
                Outcome::Pass,
                "Drover's tools run without a permission prompt",
                method,
                None,
            ),
            other => {
                let mut check = result(
                    RULE_CHECK,
                    Outcome::Warn,
                    other.err().map_or_else(
                        || "The standing server's tools would prompt for permission".into(),
                        |error| format!("{error:#}"),
                    ),
                    method,
                    None,
                );
                check.guidance = Some(format!(
                    "Run drover doctor --fix, or add {} to permissions.allow in {}",
                    crate::mcp::tool_permission(),
                    self.settings.display()
                ));
                check
            }
        };
        vec![entry, rule]
    }

    /// Add what is missing. The rule follows only an entry that is in place.
    pub(super) async fn fix<R: FixRunner>(
        &self,
        dry_run: bool,
        runner: &R,
        err: &mut dyn std::io::Write,
    ) {
        let commands = match self.entry() {
            Ok(Entry::Current) => Vec::new(),
            Ok(Entry::Missing) => vec![self.add_args()],
            Ok(Entry::Stale) => vec![Self::remove_args(), self.add_args()],
            Ok(Entry::Foreign) => {
                let _ = writeln!(
                    err,
                    "standing MCP entry: skipped, another server is named drover"
                );
                return;
            }
            Err(error) => {
                let _ = writeln!(err, "standing MCP entry: skipped, {error:#}");
                return;
            }
        };
        for args in &commands {
            if dry_run {
                let _ = writeln!(err, "would run: {}", command_line(args));
                continue;
            }
            let _ = writeln!(err, "$ {}", command_line(args));
            match runner.run("claude", args, ADD_TIMEOUT).await {
                RunResult::Exited { code: Some(0), .. } => {}
                RunResult::SpawnFailed(error) => {
                    let _ = writeln!(err, "  skipped, claude could not be run: {error}");
                    return;
                }
                failed => {
                    let _ = writeln!(err, "  FAILED: {failed:?}");
                    return;
                }
            }
        }
        match self.rule_present() {
            Ok(true) => {}
            Ok(false) if dry_run => {
                let _ = writeln!(
                    err,
                    "would add {} to permissions.allow in {}",
                    crate::mcp::tool_permission(),
                    self.settings.display()
                );
            }
            Ok(false) if self.entry().is_ok_and(|entry| entry == Entry::Current) => {
                match allow(&self.settings, &crate::mcp::tool_permission()) {
                    Ok(()) => {
                        let _ = writeln!(
                            err,
                            "added {} to permissions.allow in {}",
                            crate::mcp::tool_permission(),
                            self.settings.display()
                        );
                    }
                    Err(error) => {
                        let _ = writeln!(err, "  FAILED: {error:#}");
                    }
                }
            }
            Ok(false) => {
                let _ = writeln!(
                    err,
                    "permission rule: skipped, the standing entry is not in place"
                );
            }
            Err(error) => {
                let _ = writeln!(err, "permission rule: skipped, {error:#}");
            }
        }
    }
}

fn command_line(args: &[String]) -> String {
    std::iter::once("claude")
        .chain(args.iter().map(String::as_str))
        .map(shell_quote)
        .collect::<Vec<_>>()
        .join(" ")
}

fn read_optional(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

/// A JSON object's members in file order, each value kept as written, so that
/// editing one member leaves the owner's file otherwise as it was.
struct Members(Vec<(String, Box<RawValue>)>);

impl<'de> serde::Deserialize<'de> for Members {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Members;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Members, A::Error> {
                let mut members = Vec::new();
                while let Some(member) = map.next_entry()? {
                    members.push(member);
                }
                Ok(Members(members))
            }
        }
        deserializer.deserialize_map(Visitor)
    }
}

impl Members {
    fn get(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.get())
    }

    fn set(&mut self, key: &str, json: String) -> Result<()> {
        let value = RawValue::from_string(json)?;
        match self.0.iter_mut().find(|(name, _)| name == key) {
            Some(member) => member.1 = value,
            None => self.0.push((key.into(), value)),
        }
        Ok(())
    }

    /// The object as text, its members indented by `depth` levels.
    fn render(&self, depth: usize) -> Result<String> {
        let inner = "  ".repeat(depth + 1);
        let members = self
            .0
            .iter()
            .map(|(name, value)| {
                Ok(format!(
                    "{inner}{}: {}",
                    serde_json::to_string(name)?,
                    value.get()
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(format!(
            "{{\n{}\n{}}}",
            members.join(",\n"),
            "  ".repeat(depth)
        ))
    }
}

/// Append `rule` to `permissions.allow`. A symlinked settings file stays one.
fn allow(settings: &Path, rule: &str) -> Result<()> {
    let existing = read_optional(settings)?;
    let parse = |json: &str| {
        serde_json::from_str::<Members>(json)
            .with_context(|| format!("parsing {}", settings.display()))
    };
    let mut root = parse(existing.as_deref().unwrap_or("{}"))?;
    let mut permissions = parse(root.get("permissions").unwrap_or("{}"))?;
    let mut rules: Vec<Value> = serde_json::from_str(permissions.get("allow").unwrap_or("[]"))
        .context("permissions.allow is not a list")?;
    rules.push(rule.into());
    let rules = serde_json::to_string_pretty(&rules)?.replace('\n', "\n    ");
    permissions.set("allow", rules)?;
    root.set("permissions", permissions.render(1)?)?;
    let target = match existing {
        Some(_) => std::fs::canonicalize(settings)?,
        None => {
            std::fs::create_dir_all(
                settings
                    .parent()
                    .context("settings file has no directory")?,
            )?;
            settings.to_path_buf()
        }
    };
    replace(&target, &format!("{}\n", root.render(0)?))
}

/// Replace `target`, keeping the permission bits the owner gave it.
fn replace(target: &Path, text: &str) -> Result<()> {
    let mode = std::fs::metadata(target).map(|m| m.permissions()).ok();
    crate::durable::replace(
        target,
        text.as_bytes(),
        crate::durable::Temp::Fixed("json.drover"),
    )?
    .require_synced()?;
    if let Some(mode) = mode {
        std::fs::set_permissions(target, mode)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
