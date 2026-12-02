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
        ensure!(child.wait().await?.success(), "dependency command failed");
        Ok::<_, anyhow::Error>(String::from_utf8_lossy(&bytes).into_owned())
    })
    .await
    .context("dependency command timed out")?;
    let _ = child.kill().await;
    result
}
pub async fn diagnose(o: Options) -> Vec<Check> {
    let mut checks = vec![];
    checks.push(match output(&o.herdr_bin, &["--version"]).await {
        Ok(v) => check("herdr version", true, v.trim()),
        Err(_) => check(
            "herdr version",
            false,
            "Install Herdr separately, or select its executable with --herdr-bin",
        ),
    });
    let clients = if o.cli.is_empty() {
        vec!["claude".into(), "codex".into(), "opencode".into()]
    } else {
        o.cli
    };
    let integrations = output(&o.herdr_bin, &["integration", "status"]).await.ok();
    for cli in clients {
        checks.push(match output(&cli, &["--version"]).await {
            Ok(v) => check(
                format!("{cli} version"),
                true,
                v.trim().chars().take(200).collect::<String>(),
            ),
            Err(_) => check(
                format!("{cli} version"),
                false,
                format!("Install {cli} separately and sign in before launching"),
            ),
        });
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
        Err(_) => check("herdr connection", false, "Start the selected Herdr instance; check --herdr-session. No fallback was attempted"),
    });
    for path in o.checkout {
        let valid = path.is_absolute()
            && path.is_dir()
            && std::fs::read_dir(&path).is_ok()
            && std::fs::metadata(path.join(".")).is_ok();
        checks.push(check(
            format!("checkout {}", path.display()),
            valid,
            if valid {
                "Readable and traversable absolute directory"
            } else {
                "Create/fix the checkout on its execution host and configure that absolute path"
            },
        ));
    }
    if let Some(socket) = o.socket {
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            daemon::call(&socket, &daemon::Request::Runs),
        )
        .await;
        let runs = match result {
            Ok(Ok(v)) if v["ok"] == true => Some(v),
            _ => None,
        };
        checks.push(check("MCP hub socket", runs.is_some(), if runs.is_some() {
            "Hub socket responds; use the per-run generated MCP config on this host"
        } else { "Start the hub and use the socket in the generated MCP config. Remote runs use their execution-host spoke socket" }));
        if let Some(id) = o.run {
            let run = runs
                .as_ref()
                .and_then(|v| v["runs"].as_array())
                .and_then(|rs| rs.iter().find(|r| r["id"] == id));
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
    checks.push(check("MCP stdio protocol", mcp_probe().await.is_ok(), "Read-only initialize/tools-list prerequisite probe only; this does not establish any agent client connection"));
    if let Some(target) = o.host {
        let cfg = RemoteConfig {
            id: "doctor".into(),
            target,
            ssh_bin: o.ssh_bin,
            remote_drover: o.remote_drover,
            spoke_socket: o.spoke_socket,
        };
        let valid = cfg.validate().is_ok();
        let link = Link::diagnostic(cfg);
        let ok = valid && link.ping().await;
        checks.push(check("SSH spoke connection", ok, if ok {
            "SSH relay and protocol handshake succeeded; doctor did not save a binding. Hub still enforces its pinned spoke ID"
        } else { "Check BatchMode SSH, host keys, remote Drover executable and running spoke/socket. Doctor does not change SSH trust" }));
    }
    checks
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
        for _ in 0..2 {
            use tokio::io::AsyncReadExt;
            let mut line = String::new();
            (&mut reader).take(65537).read_line(&mut line).await?;
            ensure!(line.len() <= 65536, "MCP probe response too large");
            let v: serde_json::Value = serde_json::from_str(&line)?;
            ensure!(v.get("result").is_some(), "MCP handshake/catalog unavailable");
        }
        Ok::<_, anyhow::Error>(())
    }).await.context("MCP probe timed out")?;
    let _ = child.kill().await;
    result
}
