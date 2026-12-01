//! Read-only view of a Herdr session through the public CLI:
//! `herdr --session <name> api snapshot`.
//!
//! Herdr's docs do not publish the snapshot's field-by-field schema, so the
//! parser reads only fields documented on pane records (`pane_id`,
//! `terminal_id`, `workspace_id`, `tab_id`, `focused`, `agent_status`) and
//! tolerates their absence. Nothing here writes to Herdr.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;
use tokio::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Pane {
    pub pane_id: String,
    pub workspace_id: Option<String>,
    pub tab_id: Option<String>,
    pub terminal_id: Option<String>,
    pub focused: bool,
    pub agent_status: Option<String>,
    pub agent: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HerdrError {
    /// `not_installed`, `unavailable`, `timeout` or `bad_output`.
    pub kind: String,
    pub message: String,
}

impl HerdrError {
    fn new(kind: &str, message: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct HerdrClient {
    pub bin: String,
    pub session: String,
    pub timeout: Duration,
}

impl HerdrClient {
    pub fn new(bin: impl Into<String>, session: impl Into<String>) -> Self {
        Self {
            bin: bin.into(),
            session: session.into(),
            timeout: Duration::from_secs(5),
        }
    }

    pub async fn panes(&self) -> Result<Vec<Pane>, HerdrError> {
        let mut cmd = Command::new(&self.bin);
        cmd.args(["--session", &self.session, "api", "snapshot"])
            .env_remove("HERDR_SESSION")
            .env_remove("HERDR_SOCKET_PATH")
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
        let out = match tokio::time::timeout(self.timeout, cmd.output()).await {
            Err(_) => {
                return Err(HerdrError::new(
                    "timeout",
                    format!(
                        "`herdr api snapshot` for session '{}' timed out after {:?}",
                        self.session, self.timeout
                    ),
                ))
            }
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(HerdrError::new(
                    "not_installed",
                    format!(
                        "could not run '{}': not found. Install Herdr or pass --herdr-bin",
                        self.bin
                    ),
                ))
            }
            Ok(Err(e)) => {
                return Err(HerdrError::new(
                    "unavailable",
                    format!("could not run '{}': {e}", self.bin),
                ))
            }
            Ok(Ok(out)) => out,
        };
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let detail = &error_message(stderr.trim());
            return Err(HerdrError::new(
                "unavailable",
                format!(
                    "Herdr session '{}' is unavailable (exit {}){}{}",
                    self.session,
                    out.status
                        .code()
                        .map_or("signal".to_string(), |c| c.to_string()),
                    if detail.is_empty() { "" } else { ": " },
                    truncate(detail, 500)
                ),
            ));
        }
        parse_snapshot(&out.stdout)
    }
}

/// Herdr reports CLI errors as JSON on stderr; prefer its `error.message`.
fn error_message(stderr: &str) -> String {
    serde_json::from_str::<Value>(stderr)
        .ok()
        .and_then(|v| v.pointer("/error/message")?.as_str().map(str::to_string))
        .unwrap_or_else(|| stderr.to_string())
}

fn truncate(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

fn s(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

/// Name of an agent from a string or an object with `name`/`kind`/`agent`.
fn agent_name(v: &Value) -> Option<String> {
    match v {
        Value::String(x) => Some(x.clone()),
        Value::Object(_) => ["name", "kind", "agent"].iter().find_map(|k| s(v, k)),
        _ => None,
    }
}

pub fn parse_snapshot(bytes: &[u8]) -> Result<Vec<Pane>, HerdrError> {
    let bad = |m: &str| HerdrError::new("bad_output", m.to_string());
    let v: Value =
        serde_json::from_slice(bytes).map_err(|e| bad(&format!("snapshot is not JSON: {e}")))?;
    if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
        return Err(HerdrError::new(
            "unavailable",
            format!("Herdr returned an error: {err}"),
        ));
    }
    // Accept either the bare result or the `{"id":..,"result":{..}}` envelope,
    // and a nested `snapshot` object.
    let mut root = v.get("result").unwrap_or(&v);
    if let Some(inner) = root.get("snapshot") {
        root = inner;
    }
    let panes = root
        .get("panes")
        .and_then(Value::as_array)
        .ok_or_else(|| bad("snapshot has no `panes` array"))?;
    let agents = root.get("agents").and_then(Value::as_array);

    let mut out = Vec::new();
    for p in panes {
        let Some(pane_id) = s(p, "pane_id") else {
            continue;
        };
        let agent = p.get("agent").and_then(agent_name).or_else(|| {
            agents?
                .iter()
                .find(|a| s(a, "pane_id").as_deref() == Some(&pane_id))
                .and_then(|a| ["name", "kind", "agent"].iter().find_map(|k| s(a, k)))
        });
        out.push(Pane {
            workspace_id: s(p, "workspace_id"),
            tab_id: s(p, "tab_id"),
            terminal_id: s(p, "terminal_id"),
            focused: p.get("focused").and_then(Value::as_bool).unwrap_or(false),
            agent_status: s(p, "agent_status"),
            agent,
            pane_id,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_enveloped_snapshot() {
        let raw = br#"{"id":"req_1","result":{"type":"session_snapshot",
          "panes":[{"pane_id":"w1:p1","terminal_id":"term_a","workspace_id":"w1","tab_id":"w1:t1","focused":true,"agent_status":"working"},
                   {"pane_id":"w1:p2","focused":false}],
          "agents":[{"pane_id":"w1:p1","name":"claude"}]}}"#;
        let panes = parse_snapshot(raw).unwrap();
        assert_eq!(panes.len(), 2);
        assert_eq!(panes[0].agent.as_deref(), Some("claude"));
        assert_eq!(panes[0].agent_status.as_deref(), Some("working"));
        assert!(panes[0].focused && !panes[1].focused);
    }

    #[test]
    fn extracts_herdr_error_message() {
        let raw = r#"{"id":"cli:api:snapshot","error":{"code":"server_not_running","message":"no herdr server is running"}}"#;
        assert_eq!(error_message(raw), "no herdr server is running");
        assert_eq!(error_message("plain text"), "plain text");
    }

    #[test]
    fn rejects_garbage() {
        assert_eq!(parse_snapshot(b"nope").unwrap_err().kind, "bad_output");
        assert_eq!(parse_snapshot(b"{\"x\":1}").unwrap_err().kind, "bad_output");
        assert_eq!(
            parse_snapshot(br#"{"error":{"code":"x"}}"#)
                .unwrap_err()
                .kind,
            "unavailable"
        );
    }
}
