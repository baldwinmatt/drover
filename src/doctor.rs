//! Read-only, bounded setup checks. No agents, sessions or SSH trust are created.
use crate::{
    daemon,
    herdr::HerdrClient,
    host::{Link, RemoteConfig},
};
use clap::Args;
use serde::Serialize;
use std::{path::PathBuf, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
};

#[derive(Args)]
pub struct Options {
    #[arg(long, default_value = "herdr")]
    pub herdr_bin: String,
    #[arg(long, default_value = "default")]
    pub herdr_session: String,
    /// Required agent executable(s); default checks all three. Repeat as needed.
    #[arg(long, value_parser=["claude", "codex", "opencode"])]
    pub cli: Vec<String>,
    /// Absolute project checkout(s) to check, without reading their contents.
    #[arg(long)]
    pub checkout: Vec<PathBuf>,
    /// Running hub socket used by local run-scoped MCP.
    #[arg(long)]
    pub socket: Option<PathBuf>,
    /// Existing local run to check against the hub; requires --socket.
    #[arg(long, requires = "socket")]
    pub run: Option<String>,
    /// Check a remote SSH relay and spoke handshake, without binding its ID.
    #[arg(long)]
    pub host: Option<String>,
    #[arg(long, default_value = "ssh")]
    pub ssh_bin: String,
    #[arg(long, default_value = "drover")]
    pub remote_drover: String,
    #[arg(long)]
    pub spoke_socket: Option<String>,
}
#[derive(Serialize)]
pub struct Check {
    pub check: String,
    pub ok: bool,
    pub detail: String,
}
fn check(name: impl Into<String>, ok: bool, detail: impl Into<String>) -> Check {
    Check {
        check: name.into(),
        ok,
        detail: detail.into(),
    }
}
fn stored_target_check(name: impl Into<String>, value: Option<&serde_json::Value>) -> Check {
    match value
        .and_then(|value| serde_json::from_value::<crate::herdr::HerdrTarget>(value.clone()).ok())
    {
        Some(target) => {
            let result = target.ensure_supported();
            let detail = format!("Stored target: {}. {}", serde_json::to_string(&target).unwrap(),
                result.as_ref().map(|_| "Supported backend and nonempty session; live endpoint matching is checked separately".to_string())
                    .unwrap_or_else(|error| format!("{error:#}")));
            check(name, result.is_ok(), detail)
        }
        None => check(
            name,
            false,
            "Stored target unavailable or unverified; no standalone probe target was substituted",
        ),
    }
}

/// Bound subprocess output as well as elapsed time; never show raw settings.
async fn output(bin: &str, args: &[&str]) -> anyhow::Result<String> {
    use anyhow::{ensure, Context};
    let mut child = Command::new(bin)
        .args(args)
        .env_remove("HERDR_SESSION")
        .env_remove("HERDR_SOCKET_PATH")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("Install {bin} and put it on PATH"))?;
    let result = tokio::time::timeout(Duration::from_secs(5), async {
        use tokio::io::AsyncReadExt;
        let mut bytes = vec![];
        child
            .stdout
            .take()
            .unwrap()
            .take(65537)
            .read_to_end(&mut bytes)
            .await?;
        ensure!(
            bytes.len() <= 65536,
            "dependency output exceeds diagnostic limit"
        );
        let status = child.wait().await?;
        ensure!(status.success(), "dependency command failed ({status})");
        Ok::<_, anyhow::Error>(String::from_utf8_lossy(&bytes).into_owned())
    })
    .await
    .context("dependency command timed out")?;
    let _ = child.kill().await;
    result
}
pub async fn diagnose(o: Options) -> Vec<Check> {
    let mut checks = vec![check(
        "standalone TUI probe target",
        true,
        format!(
            "Explicit standalone probe selection: tui · session {} · socket selected by session · machine local to execution host. This does not identify or retarget a stored hub/run target",
            o.herdr_session
        ),
    )];
    checks.push(match output(&o.herdr_bin, &["--version"]).await {
        Ok(v) => check("herdr version", true, v.trim()),
        Err(error) => check(
            "herdr version",
            false,
            format!(
                "{error:#}. Install Herdr separately, or select its executable with --herdr-bin"
            ),
        ),
    });
    let clients = if o.cli.is_empty() {
        vec!["claude".into(), "codex".into(), "opencode".into()]
    } else {
        o.cli
    };
    let integrations = match output(&o.herdr_bin, &["integration", "status"]).await {
        Ok(status) => Some(status),
        Err(error) => {
            checks.push(check(
                "Herdr integration status",
                false,
                format!("{error:#}. Check Herdr before diagnosing individual CLI integrations"),
            ));
            None
        }
    };
    for cli in clients {
        checks.push(match output(&cli, &["--version"]).await {
            Ok(v) => check(
                format!("{cli} version"),
                true,
                v.trim().chars().take(200).collect::<String>(),
            ),
            Err(error) => check(
                format!("{cli} version"),
                false,
                format!("{error:#}. Install {cli} separately and sign in before launching"),
            ),
        });
        if integrations.is_none() {
            continue;
        }
        let status = integrations
            .as_ref()
            .and_then(|s| s.lines().find(|l| l.starts_with(&format!("{cli}:"))));
        let installed = status.is_some_and(|s| s.contains(": current ("));
        checks.push(check(format!("{cli} session integration"), installed,
            if installed { "Herdr integration is current; runtime session identity is still checked for each control".into() }
            else { format!("Run `{} integration install {cli}` on this execution host, then launch a fresh agent. Missing/stale integration prevents verified wake", o.herdr_bin) }));
    }
    checks.push(match HerdrClient::new(&o.herdr_bin, &o.herdr_session).panes().await {
        Ok(_) => check("herdr connection", true, "Selected session responds (read-only snapshot)"),
        Err(error) => check("herdr connection", false, format!("{}. Check the selected Herdr instance and --herdr-session. No fallback was attempted",error.message)),
    });
    for path in o.checkout {
        let result = (|| -> anyhow::Result<()> {
            anyhow::ensure!(path.is_absolute(), "checkout must be an absolute path");
            anyhow::ensure!(
                std::fs::metadata(&path)?.is_dir(),
                "checkout is not a directory"
            );
            std::fs::read_dir(&path)?;
            std::fs::metadata(path.join("."))?;
            Ok(())
        })();
        checks.push(check(
            format!("checkout {}", path.display()),
            result.is_ok(),
            match result {
                Ok(()) => "Readable and traversable absolute directory".into(),
                Err(error) => format!("{error:#}. Create/fix the checkout on its execution host"),
            },
        ));
    }
    if let Some(socket) = o.socket {
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            daemon::call(&socket, &daemon::Request::Overview),
        )
        .await;
        let (connected, detail) = match result {
            Ok(Ok(value)) if value["ok"] == true => (
                true,
                "Hub socket responds; use the per-run generated MCP config on this host".into(),
            ),
            Ok(Ok(value)) => (
                false,
                format!(
                    "Hub refused connectivity probe: {}",
                    value["error"].as_str().unwrap_or("invalid reply")
                ),
            ),
            Ok(Err(error)) => (
                false,
                format!("{error:#}. Start the hub and use its generated socket configuration"),
            ),
            Err(error) => (false, format!("Hub connectivity probe timed out: {error}")),
        };
        checks.push(check("MCP hub socket", connected, detail));
        if connected && o.run.is_none() {
            let hosts = tokio::time::timeout(
                Duration::from_secs(5),
                daemon::call(&socket, &daemon::Request::Hosts),
            )
            .await;
            match hosts {
                Ok(Ok(value)) if value["ok"] == true && value["hosts"].is_array() => {
                    for host in value["hosts"].as_array().unwrap() {
                        checks.push(stored_target_check(
                            format!(
                                "hub Herdr target: {}",
                                host["id"].as_str().unwrap_or("unknown host")
                            ),
                            host.get("herdr_target"),
                        ));
                    }
                }
                _ => checks.push(stored_target_check("hub Herdr target", None)),
            }
        }
        if let Some(id) = o.run {
            let summary = match tokio::time::timeout(
                Duration::from_secs(5),
                daemon::call(
                    &socket,
                    &daemon::Request::RunSummaryV1 {
                        run_id: id.to_owned(),
                    },
                ),
            )
            .await
            {
                Ok(Ok(value)) if value["ok"] == true => Some(value),
                _ => None,
            };
            let run = summary.as_ref().and_then(|v| v.get("run"));
            checks.push(stored_target_check(
                "run Herdr target",
                run.and_then(|run| run.get("herdr_target")),
            ));
            checks.push(check("run target verification", run.is_some_and(|run| run["verification"]["state"] == "verified"),
                run.map(|run| format!("Stored run on host {}: {}. {}. The standalone TUI probe uses session {} independently", run["host"].as_str().unwrap_or("unknown"), run["verification"]["state"].as_str().unwrap_or("unknown"), run["verification"]["reason"].as_str().unwrap_or("No live verification available"), o.herdr_session))
                    .unwrap_or_else(|| "Run lookup unavailable; stored target and live verification remain unverified".into())));
            let available = run.is_some_and(|r| {
                r["host"] == "local"
                    && r["adopted"] == false
                    && r["status"] == "running"
                    && r["verification"]["state"] == "verified"
            });
            checks.push(check("MCP run scope", available,
                if available { "Verified running local launched run; scope prerequisite is available" }
                else { "MCP connectivity is unverified. Use a running, verified local launched run and its hub socket; failed/startup runs and adopted panes cannot establish a connected MCP client" }));
            let reported = available
                .then(|| run.unwrap()["reported_ms"].as_u64())
                .flatten();
            checks.push(check("MCP run report evidence", reported.is_some(),
                reported.map(|at| format!("Run reported through its scoped MCP at Unix ms {at}. This is last-known communication; current CLI attachment remains unverified"))
                    .unwrap_or_else(|| "MCP connectivity is unverified: no usable run-scoped report evidence. Check the generated per-run MCP configuration and ask this agent to call drover_report_status; a generic catalog probe does not prove client connectivity".into())));
        }
    }
    // Check the actual installed binary's stdio handshake/catalog without
    // invoking any tool or writing a run. Connection is checked above separately.
    checks.push(match mcp_probe().await {
        Ok(())=>check("MCP stdio protocol",true,"Read-only initialize/tools-list prerequisite probe only; this does not establish any agent client connection"),
        Err(error)=>check("MCP stdio protocol",false,format!("{error:#}. Read-only initialize/tools-list prerequisite probe failed")),
    });
    if let Some(target) = o.host {
        let cfg = RemoteConfig {
            id: "doctor".into(),
            target,
            ssh_bin: o.ssh_bin,
            remote_drover: o.remote_drover,
            spoke_socket: o.spoke_socket,
        };
        match cfg.validate() {
            Err(error)=>checks.push(check("SSH spoke connection",false,format!("{error:#}. Check the SSH target and remote executable; doctor does not change SSH trust"))),
            Ok(())=> {
                let link=Link::diagnostic(cfg);let ok=link.ping().await;
                let target = link.status().herdr_target;
                checks.push(check("remote herdr target", target.is_some(),
                    target.map(|target| serde_json::to_string(&target).unwrap())
                        .unwrap_or_else(|| "Target unavailable; controls cannot be verified".into())));
                checks.push(check("SSH spoke connection",ok,if ok {"SSH relay and protocol handshake succeeded; doctor did not save a binding. Hub still enforces its pinned spoke ID".into()} else {format!("{}. Check BatchMode SSH, host keys, remote Drover executable and running spoke/socket. Doctor does not change SSH trust",link.status().detail)}));
            }
        }
    }
    checks
}
fn validate_probe_responses(responses: &[serde_json::Value]) -> anyhow::Result<()> {
    use anyhow::{ensure, Context};
    ensure!(
        responses.len() == 2
            && responses
                .iter()
                .all(|v| v["jsonrpc"] == "2.0" && v["result"].is_object()),
        "MCP handshake/catalog unavailable"
    );
    let initialize = responses
        .iter()
        .find(|v| v["id"] == 1)
        .context("MCP initialize response ID missing")?;
    let catalog = responses
        .iter()
        .find(|v| v["id"] == 2)
        .context("MCP tools/list response ID missing")?;
    ensure!(
        initialize["result"]["protocolVersion"]
            .as_str()
            .is_some_and(|v| !v.is_empty()),
        "MCP protocol version missing"
    );
    let tools = catalog["result"]["tools"]
        .as_array()
        .context("MCP tools catalog missing")?;
    for name in [
        "drover_report_status",
        "drover_report_artifact",
        "drover_report_push",
        "drover_ask_question",
        "drover_get_answer",
    ] {
        ensure!(
            tools.iter().any(|tool| tool["name"] == name),
            "MCP tools catalog missing {name}"
        );
    }
    Ok(())
}
async fn mcp_probe() -> anyhow::Result<()> {
    use anyhow::{ensure, Context};
    let mut child = Command::new(std::env::current_exe()?)
        .args([
            "mcp",
            "--socket",
            "/nonexistent-doctor-probe",
            "--run",
            "doctor-probe",
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let result = tokio::time::timeout(Duration::from_secs(5), async {
        let mut input = child.stdin.take().unwrap();
        input.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-06-18\",\"capabilities\":{},\"clientInfo\":{\"name\":\"doctor\",\"version\":\"1\"}}}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\",\"params\":{}}\n").await?;
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut responses=Vec::new();
        for _ in 0..2 {
            use tokio::io::AsyncReadExt;
            let mut line = String::new();
            (&mut reader).take(65537).read_line(&mut line).await?;
            ensure!(line.len() <= 65536, "MCP probe response too large");
            let v: serde_json::Value = serde_json::from_str(&line)?;
            responses.push(v);
        }
        validate_probe_responses(&responses)
    }).await.context("MCP probe timed out")?;
    let _ = child.kill().await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mcp_probe_requires_matching_ids_and_the_actual_tool_catalog_in_either_order() {
        use serde_json::json;
        let initialize = json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}});
        let catalog = json!({"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"drover_report_status"},{"name":"drover_report_artifact"},{"name":"drover_report_push"},{"name":"drover_ask_question"},{"name":"drover_get_answer"}]}});
        validate_probe_responses(&[initialize.clone(), catalog.clone()]).unwrap();
        validate_probe_responses(&[catalog.clone(), initialize.clone()]).unwrap();
        for bad in [
            json!({"jsonrpc":"2.0","id":2,"result":{"tools":[]}}),
            json!({"jsonrpc":"2.0","id":99,"result":{"tools":[{"name":"drover_report_status"}]}}),
            json!({"jsonrpc":"2.0","id":1,"result":{}}),
        ] {
            assert!(
                validate_probe_responses(&[initialize.clone(), bad]).is_err(),
                "unusable catalog was accepted"
            );
        }
    }
    #[tokio::test]
    async fn dependency_failures_preserve_causes_without_misdiagnosing_every_cli_integration() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let herdr = dir.path().join("herdr");
        std::fs::write(&herdr,"#!/bin/sh\ncase \"$1\" in --version) exit 7;; integration) exit 9;; *) echo '{\"error\":{\"message\":\"synthetic endpoint outage\"}}' >&2; exit 1;; esac\n").unwrap();
        std::fs::set_permissions(&herdr, std::fs::Permissions::from_mode(0o700)).unwrap();
        let checks = diagnose(Options {
            herdr_bin: herdr.to_str().unwrap().into(),
            herdr_session: "demo".into(),
            cli: vec![dir.path().join("missing-cli").to_str().unwrap().into()],
            checkout: vec![],
            socket: None,
            run: None,
            host: Some("-invalid-target".into()),
            ssh_bin: "unused".into(),
            remote_drover: "drover".into(),
            spoke_socket: None,
        })
        .await;
        let detail = |name: &str| {
            checks
                .iter()
                .find(|c| c.check == name)
                .unwrap()
                .detail
                .as_str()
        };
        assert!(
            detail("herdr version").contains("7"),
            "{}",
            detail("herdr version")
        );
        assert!(
            detail("herdr connection").contains("synthetic endpoint outage"),
            "{}",
            detail("herdr connection")
        );
        assert!(detail("Herdr integration status").contains("9"));
        assert!(
            !checks
                .iter()
                .any(|c| c.check.ends_with("session integration")),
            "failed status command is not proof of a missing CLI integration"
        );
        assert!(detail("SSH spoke connection").contains("invalid"));
    }
}
