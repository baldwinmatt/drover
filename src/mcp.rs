//! Run-scoped MCP server for one agent run, spoken over stdio.
//!
//! The agent CLI starts `drover mcp --socket <hub.sock> --run <run-id>` from
//! the MCP config Drover wrote for that run. Every tool call is forwarded to
//! the hub daemon, scoped to that one run. The bridge holds no state.

use crate::daemon::{call, Request};
use crate::state::{Question, QuestionStatus};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::task::AbortHandle;

const PROTOCOL: &str = "2025-06-18";
const DEFAULT_WAIT_SECS: u64 = 300;
const MAX_WAIT_SECS: u64 = 3600;

/// The MCP server name; tools surface in Claude Code as `mcp__drover__*`.
pub const SERVER_NAME: &str = "drover";

/// Guidance appended to the agent's system prompt at launch.
pub const AGENT_GUIDANCE: &str = "This session is tracked by Drover. Use the drover_report_status tool to report what you are doing; set completed=true when your task is finished. Report documents, PRs and links with drover_report_artifact, using a unique report_id for each new report and reusing it only for an exact retry. Set handoff only for an explicit PR handoff. Report a push you explicitly performed using drover_report_push; a matching commit alone does not identify its pusher. When you need a decision from the owner, call drover_ask_question instead of guessing. If it returns without an answer, call drover_get_answer with the question_id later.";

struct Bridge {
    socket: PathBuf,
    run: String,
    token: Option<String>,
}

fn tools() -> Value {
    let reference = json!({
        "type":"object","properties":{
            "kind":{"enum":["url","file"]},
            "url":{"type":"string","description":"Required when kind=url."},
            "host":{"type":"string","default":"local","description":"Execution host for kind=file. Omit for the agent's own host."},
            "path":{"type":"string","description":"Required when kind=file: an absolute path."}
        },
        "required":["kind"]
    });
    json!([
        {
            "name":"drover_report_push",
            "description":"Record your explicit report of an already performed push. This tool never executes git. Use a stable report_id for exact retries, a GitHub owner/repository, full refs/heads/... or refs/tags/... ref and a full commit SHA when known. Omit sha if unavailable. A later provider match is evidence, not independent proof of who pushed.",
            "inputSchema":{"type":"object","properties":{"report_id":{"type":"string"},"repository":{"type":"string"},"reference":{"type":"string"},"sha":{"type":"string"}},"required":["report_id","repository","reference"]}
        },
        {
            "name": "drover_report_artifact",
            "description": "Report a document, PR or link. A new report reattaches a detached artifact. Reuse report_id only to retry the exact same report. Set handoff only when explicitly asking the owner to take over a PR.",
            "inputSchema": {"type":"object","properties":{
                "report_id":{"type":"string"},
                "reference":reference,
                "type":{"enum":["doc","map"]},"group":{"enum":["doc","link"]},"title":{"type":"string"},"handoff":{"type":"boolean"}
            },"required":["report_id","reference"]}
        },
        {
            "name": "drover_report_status",
            "description": "Report your current status to the owner in Drover.",
            "inputSchema": {"type": "object", "properties": {
                "message": {"type": "string", "description": "One or two sentences on what you are doing or have finished."},
                "completed": {"type":"boolean","description":"Set true only when this run has finished its task. Further progress reports clear completion."},
                "artifacts": {"type":"array","items":{"type":"object","properties":{"report_id":{"type":"string"},"reference":reference,"type":{"enum":["doc","map"]},"group":{"enum":["doc","link"]},"title":{"type":"string"},"handoff":{"type":"boolean"}},"required":["report_id","reference"]}}
            }, "required": ["message"]}
        },
        {
            "name": "drover_ask_question",
            "description": "Ask the owner a question in Drover and wait for the answer. If the wait ends first, the question stays open: call drover_get_answer with the returned question_id.",
            "inputSchema": {"type": "object", "properties": {
                "question": {"type": "string"},
                "choices": {"type": "array", "items": {"type": "string"}, "description": "Optional. When given, the owner picks one of these."},
                "wait_seconds": {"type": "integer", "description": format!("How long to wait for the answer. Default {DEFAULT_WAIT_SECS}, at most {MAX_WAIT_SECS}.")}
            }, "required": ["question"]}
        },
        {
            "name": "drover_get_answer",
            "description": "Retrieve the owner's answer to an earlier question by its question_id.",
            "inputSchema": {"type": "object", "properties": {
                "question_id": {"type": "string"},
                "wait_seconds": {"type": "integer", "description": "Optional. How long to wait if there is no answer yet. Default 0."}
            }, "required": ["question_id"]}
        }
    ])
}

fn optional_argument<T: serde::de::DeserializeOwned>(
    args: &Value,
    name: &str,
) -> Result<Option<T>> {
    args.get(name)
        .filter(|value| !value.is_null())
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .with_context(|| format!("invalid {name}"))
}

impl Bridge {
    async fn daemon(&self, req: Request) -> Result<Value> {
        let v = if let Some(token) = &self.token {
            call(
                &self.socket,
                &crate::spoke::SpokeRequest::Agent {
                    token: token.clone(),
                    request: serde_json::to_value(req)?,
                },
            )
            .await?
        } else {
            call(&self.socket, &req).await?
        };
        if v.get("ok") == Some(&Value::Bool(true)) {
            Ok(v)
        } else {
            anyhow::bail!(
                "{}",
                v.get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("the Drover hub refused the request")
            )
        }
    }

    fn artifact_request(&self, args: &Value) -> Result<Request> {
        let mut raw = args.get("reference").cloned().unwrap_or(Value::Null);
        if raw["kind"] == "file" && raw["host"].is_null() {
            raw["host"] = json!("local");
        }
        let reference = serde_json::from_value(raw)?;
        let group = args
            .get("group")
            .filter(|value| !value.is_null())
            .cloned()
            .map(serde_json::from_value)
            .transpose()?;
        let handoff = match args.get("handoff") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(value)) => *value,
            _ => anyhow::bail!("handoff must be a boolean"),
        };
        anyhow::ensure!(
            !matches!(
                &reference,
                crate::artifacts::ArtifactReference::ExecutionFile { .. }
            ),
            "execution-host observations cannot be supplied by the agent"
        );
        let (report_id, title, _, _) = crate::artifacts::validate_report(
            args["report_id"].as_str().unwrap_or(""),
            &reference,
            group,
            args["title"].as_str().unwrap_or(""),
            handoff,
        )?;
        Ok(Request::ReportArtifact {
            declared_type: args
                .get("type")
                .filter(|value| !value.is_null())
                .cloned()
                .map(serde_json::from_value)
                .transpose()?,
            type_detection: None,
            run_id: self.run.clone(),
            report_id,
            reference,
            group,
            title,
            handoff,
        })
    }
    async fn artifact(&self, args: &Value) -> Result<Value> {
        self.daemon(self.artifact_request(args)?).await
    }

    async fn question(&self, req: Request) -> Result<Question> {
        let v = self.daemon(req).await?;
        Ok(serde_json::from_value(
            v.get("question").cloned().unwrap_or(Value::Null),
        )?)
    }

    /// Run a tool. The returned question, when present, carries an answer that
    /// must be acknowledged after the result reaches the agent.
    async fn tool(&self, name: &str, args: &Value) -> Result<(String, Option<Question>)> {
        let str_arg = |k: &str| {
            args.get(k)
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let wait = |default| -> Result<u64> {
            Ok(optional_argument::<u64>(args, "wait_seconds")?
                .unwrap_or(default)
                .min(MAX_WAIT_SECS))
        };
        match name {
            "drover_report_push" => {
                let result = self
                    .daemon(Request::ReportPush {
                        run_id: self.run.clone(),
                        report_id: str_arg("report_id"),
                        repository: str_arg("repository"),
                        reference: str_arg("reference"),
                        sha: args.get("sha").and_then(Value::as_str).map(str::to_string),
                    })
                    .await?;
                Ok((
                    if result["queued"] == true {
                        "Push report queued durably on this execution host; hub acknowledgment is pending.".into()
                    } else {
                        format!(
                            "Push report recorded: {}",
                            result["push_report"]["id"].as_str().unwrap_or("")
                        )
                    },
                    None,
                ))
            }
            "drover_report_artifact" => {
                let result = self.artifact(args).await?;
                Ok((
                    if result["queued"] == true {
                        "Artifact report queued durably on this execution host; hub attachment is pending.".into()
                    } else {
                        format!(
                            "Artifact reported: {}",
                            result["artifact"]["id"].as_str().unwrap_or("")
                        )
                    },
                    None,
                ))
            }
            "drover_report_status" => {
                let artifacts = args
                    .get("artifacts")
                    .filter(|value| !value.is_null())
                    .map(|artifacts| {
                        artifacts
                            .as_array()
                            .context("artifacts must be an array")?
                            .iter()
                            .enumerate()
                            .map(|(index, artifact)| {
                                let report_id = artifact["report_id"].as_str().unwrap_or("");
                                self.artifact_request(artifact).with_context(|| format!(
                                    "invalid artifacts[{index}] (report_id {report_id:?}); nothing was recorded, resend the whole call"
                                ))
                            })
                            .collect::<Result<Vec<_>>>()
                    })
                    .transpose()?
                    .unwrap_or_default();
                let result = self
                    .daemon(Request::ReportStatus {
                        run_id: self.run.clone(),
                        message: str_arg("message"),
                        completed: args
                            .get("completed")
                            .filter(|value| !value.is_null())
                            .map(|v| v.as_bool().context("completed must be a boolean"))
                            .transpose()?
                            .unwrap_or(false),
                    })
                    .await?;
                let mut queued = result["queued"] == true;
                let mut outcomes = Vec::new();
                let mut failed = false;
                for artifact in artifacts {
                    let id = match &artifact {
                        Request::ReportArtifact { report_id, .. } => report_id.clone(),
                        _ => unreachable!(),
                    };
                    match self.daemon(artifact).await {
                        Ok(result) => {
                            queued |= result["queued"] == true;
                            outcomes.push(format!(
                                "{id}: {}",
                                if result["queued"] == true {
                                    "queued durably"
                                } else {
                                    "reported"
                                }
                            ));
                        }
                        Err(error) => {
                            failed = true;
                            outcomes.push(format!("{id}: refused ({error:#})"));
                        }
                    }
                }
                if failed {
                    anyhow::bail!(
                        "Status already {}; do not resend it. Only the refused artifacts need resending (the others are recorded; an exact retry with the same report_id is safe). Artifact results: {}",
                        if result["queued"] == true {
                            "queued durably"
                        } else {
                            "reported"
                        },
                        outcomes.join("; ")
                    );
                }
                Ok((
                    if queued {
                        "Status/artifact reports queued durably on the execution host; hub acknowledgment is pending.".into()
                    } else {
                        "Status and artifacts reported to the owner.".into()
                    },
                    None,
                ))
            }
            "drover_ask_question" => {
                let choices: Vec<String> = optional_argument(args, "choices")?.unwrap_or_default();
                let seconds = wait(DEFAULT_WAIT_SECS)?;
                let q = self
                    .question(Request::AskQuestion {
                        run_id: self.run.clone(),
                        text: str_arg("question"),
                        choices,
                    })
                    .await?;
                self.wait_for(&q.id, seconds).await
            }
            "drover_get_answer" => self.wait_for(&str_arg("question_id"), wait(0)?).await,
            other => anyhow::bail!("unknown tool {other}"),
        }
    }

    async fn wait_for(&self, question_id: &str, secs: u64) -> Result<(String, Option<Question>)> {
        let q = self
            .question(Request::WaitAnswer {
                run_id: self.run.clone(),
                question_id: question_id.to_string(),
                wait_ms: secs * 1000,
            })
            .await?;
        Ok(match (&q.status, &q.answer) {
            (QuestionStatus::Dismissed, _) => (
                format!("The owner dismissed question {}.", q.id),
                None,
            ),
            (QuestionStatus::Waiting, _) | (_, None) => (
                format!(
                    "No answer yet. The question is still waiting for the owner. Call drover_get_answer with question_id \"{}\" later.",
                    q.id
                ) + if self.token.is_some(){" The execution host retains the question and forwards it after reconnect; it may still be queued locally."}else{""},
                None,
            ),
            (_, Some(a)) => (
                format!("The owner answered question {}: {a}", q.id),
                Some(q.clone()),
            ),
        })
    }
}

type Out = Arc<tokio::sync::Mutex<tokio::io::Stdout>>;
type InFlight = Arc<Mutex<HashMap<String, (AbortHandle, Arc<AtomicBool>)>>>;

async fn send(out: &Out, msg: &Value, sending: Option<&AtomicBool>) -> Result<()> {
    let mut line = serde_json::to_vec(msg)?;
    line.push(b'\n');
    let mut o = out.lock().await;
    if let Some(sending) = sending {
        anyhow::ensure!(!sending.swap(true, Ordering::AcqRel), "request cancelled");
    }
    o.write_all(&line).await?;
    o.flush().await?;
    Ok(())
}

fn rpc_error(id: &Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

async fn handle(bridge: Arc<Bridge>, out: Out, msg: Value, sending: &AtomicBool) {
    let id = msg.get("id").cloned().unwrap_or(Value::Null);
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    let result = match method {
        "initialize" => json!({
            "protocolVersion": params.get("protocolVersion").and_then(Value::as_str).unwrap_or(PROTOCOL),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": SERVER_NAME, "version": env!("CARGO_PKG_VERSION")},
            "instructions": AGENT_GUIDANCE
        }),
        "ping" => json!({}),
        "tools/list" => json!({"tools": tools()}),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            let (text, is_error, delivered) = match bridge.tool(name, &args).await {
                Ok((t, q)) => (t, false, q),
                Err(e) => (format!("{e:#}"), true, None),
            };
            let reply = json!({"jsonrpc": "2.0", "id": id, "result": {
                "content": [{"type": "text", "text": text}], "isError": is_error}});
            // Confirm delivery only once the result is on its way to the agent.
            if send(&out, &reply, Some(sending)).await.is_ok() {
                if let Some(q) = delivered {
                    let _ = bridge
                        .daemon(Request::AckDelivery {
                            run_id: bridge.run.clone(),
                            question_id: q.id,
                        })
                        .await;
                }
            }
            return;
        }
        _ => {
            if !id.is_null() {
                let _ = send(
                    &out,
                    &rpc_error(&id, -32601, "method not found"),
                    Some(sending),
                )
                .await;
            }
            return;
        }
    };
    let _ = send(
        &out,
        &json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Some(sending),
    )
    .await;
}

/// Serve one run's MCP session on stdin and stdout until stdin closes.
pub async fn serve(socket: &Path, run: &str) -> Result<()> {
    serve_scoped(socket, run, None).await
}

pub async fn serve_scoped(socket: &Path, run: &str, token: Option<String>) -> Result<()> {
    let bridge = Arc::new(Bridge {
        socket: socket.to_path_buf(),
        run: run.to_string(),
        token,
    });
    let out: Out = Arc::new(tokio::sync::Mutex::new(tokio::io::stdout()));
    let inflight: InFlight = Arc::default();
    let mut input = BufReader::new(tokio::io::stdin());
    let mut tasks = tokio::task::JoinSet::new();
    let mut line = Vec::new();
    while input.read_until(b'\n', &mut line).await? != 0 {
        let message = serde_json::from_slice::<Value>(&line);
        line.clear();
        while tasks.try_join_next().is_some() {}
        let Ok(msg) = message else {
            let _ = send(&out, &rpc_error(&Value::Null, -32700, "parse error"), None).await;
            continue;
        };
        if msg.get("method").and_then(Value::as_str) == Some("notifications/cancelled") {
            // A cancelled call must not consume an answer the agent will not see.
            if let Some(rid) = msg.pointer("/params/requestId") {
                if let Some((task, sending)) = inflight.lock().unwrap().remove(&rid.to_string()) {
                    // Once a reply has begun, finish writing it and acknowledging delivery.
                    if !sending.swap(true, Ordering::AcqRel) {
                        task.abort();
                    }
                }
            }
            continue;
        }
        let key = msg.get("id").map(|i| i.to_string());
        let (b, o, map) = (bridge.clone(), out.clone(), inflight.clone());
        let k2 = key.clone();
        let sending = Arc::new(AtomicBool::new(false));
        let reply = sending.clone();
        // Hold the lock across the spawn so a fast task cannot remove its
        // entry before it is inserted.
        let mut running = inflight.lock().unwrap();
        let task = tasks.spawn(async move {
            handle(b, o, msg, &reply).await;
            if let Some(k) = k2 {
                let mut running = map.lock().unwrap();
                if running
                    .get(&k)
                    .is_some_and(|(_, flag)| Arc::ptr_eq(flag, &reply))
                {
                    running.remove(&k);
                }
            }
        });
        if let Some(k) = key {
            running.insert(k, (task, sending));
        }
    }
    drain_after_eof(&inflight, &mut tasks, EOF_GRACE).await;
    Ok(())
}

/// How long the bridge keeps finishing calls after stdin closes.
const EOF_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// Stdin closed, so the agent is gone. Let calls finish for `grace`, then abort
/// those that have not begun writing a reply (an unanswered question must not
/// consume an answer nobody will see), and give replies already being written
/// one more `grace` before giving up.
async fn drain_after_eof(
    inflight: &InFlight,
    tasks: &mut tokio::task::JoinSet<()>,
    grace: std::time::Duration,
) {
    let finish = async { while tasks.join_next().await.is_some() {} };
    if tokio::time::timeout(grace, finish).await.is_ok() {
        return;
    }
    for (task, sending) in inflight.lock().unwrap().drain().map(|(_, v)| v) {
        if !sending.swap(true, Ordering::AcqRel) {
            task.abort();
        }
    }
    let finish = async { while tasks.join_next().await.is_some() {} };
    if tokio::time::timeout(grace, finish).await.is_err() {
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
    }
}

/// Write the MCP config file for `run_id` and return the extra arguments that
/// make `claude` load it and pre-approve only Drover's own tools.
pub fn launch_args(dir: &Path, exe: &Path, socket: &Path, run_id: &str) -> Result<Vec<String>> {
    launch_args_scoped(dir, exe, socket, run_id, None)
}

fn mcp_paths<'a>(exe: &'a Path, socket: &'a Path) -> Result<(&'a str, &'a str)> {
    Ok((
        exe.to_str()
            .context("Drover executable path is not UTF-8")?,
        socket.to_str().context("MCP socket path is not UTF-8")?,
    ))
}

pub(crate) fn launch_args_scoped(
    dir: &Path,
    exe: &Path,
    socket: &Path,
    run_id: &str,
    token: Option<&str>,
) -> Result<Vec<String>> {
    let (exe, socket) = mcp_paths(exe, socket)?;
    let path = dir.join(format!("{run_id}.json"));
    let config_path = path.to_str().context("MCP config path is not UTF-8")?;
    std::fs::create_dir_all(dir)?;
    let mut args = vec![
        json!("mcp"),
        json!("--socket"),
        json!(socket),
        json!("--run"),
        json!(run_id),
    ];
    if let Some(token) = token {
        args.extend([json!("--spoke-token"), json!(token)]);
    }
    let cfg = json!({"mcpServers": {SERVER_NAME: {
        "command": exe,
        "args": args,
    }}});
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&path)?;
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    file.write_all(&serde_json::to_vec_pretty(&cfg)?)?;
    Ok(vec![
        "--mcp-config".into(),
        config_path.to_owned(),
        "--append-system-prompt".into(),
        AGENT_GUIDANCE.into(),
        "--allowedTools".into(),
        format!("mcp__{SERVER_NAME}"),
    ])
}

/// Per-invocation configuration. No shared CLI or checkout configuration is edited.
pub fn launch_setup(
    dir: &Path,
    exe: &Path,
    socket: &Path,
    run_id: &str,
    cli: &str,
) -> Result<(Vec<String>, Vec<String>)> {
    if cli == "claude" {
        return Ok((launch_args(dir, exe, socket, run_id)?, vec![]));
    }
    let (exe, socket) = mcp_paths(exe, socket)?;
    let command_args = json!(["mcp", "--socket", socket, "--run", run_id]);
    match cli {
        "codex" => {
            // TOML needs DEL escaped in addition to JSON's usual escapes.
            let quote_for_toml = |value: Value| value.to_string().replace('\x7f', "\\u007f");
            let settings = [
                format!("mcp_servers.drover.command={}", quote_for_toml(json!(exe))),
                format!("mcp_servers.drover.args={}", quote_for_toml(command_args)),
                "mcp_servers.drover.tool_timeout_sec=3700".into(),
                "mcp_servers.drover.default_tools_approval_mode=\"auto\"".into(),
            ];
            Ok((
                settings
                    .into_iter()
                    .flat_map(|s| ["-c".into(), s])
                    .collect(),
                vec![],
            ))
        }
        "opencode" => {
            let mut command = vec![json!(exe)];
            command.extend(command_args.as_array().unwrap().clone());
            let config = json!({"mcp":{"servers":{"drover":{
                "type":"local", "command":command, "protocol":"legacy", "codemode":false,
                "timeout":{"execution":3700000}
            }}}, "permissions":[{"action":"drover_*", "resource":"*", "effect":"allow"}]});
            Ok((
                vec!["--standalone".into()],
                vec![format!("OPENCODE_CONFIG_CONTENT={config}")],
            ))
        }
        _ => anyhow::bail!("unsupported agent CLI {cli}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn stdin_eof_aborts_unanswered_calls_but_lets_a_started_reply_finish() {
        let inflight: InFlight = Arc::default();
        let mut tasks = tokio::task::JoinSet::new();
        let hour = std::time::Duration::from_secs(3600);
        let waiting = Arc::new(AtomicBool::new(false));
        let h = tasks.spawn(async move { tokio::time::sleep(hour).await });
        inflight.lock().unwrap().insert("1".into(), (h, waiting));
        let sending = Arc::new(AtomicBool::new(true));
        let wrote = Arc::new(AtomicBool::new(false));
        let w = wrote.clone();
        let h = tasks.spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            w.store(true, Ordering::Release);
        });
        inflight.lock().unwrap().insert("2".into(), (h, sending));
        // Untracked work is time-boxed too.
        tasks.spawn(async move { tokio::time::sleep(hour).await });
        let started = std::time::Instant::now();
        drain_after_eof(&inflight, &mut tasks, std::time::Duration::from_millis(500)).await;
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
        assert!(wrote.load(Ordering::Acquire), "started reply must finish");
        assert!(tasks.is_empty());
    }
    #[tokio::test]
    async fn invalid_status_artifact_identifies_the_item_and_unapplied_status() {
        let bridge = Bridge {
            socket: "/nonexistent-mcp-test.sock".into(),
            run: "r".into(),
            token: None,
        };
        let error = bridge.tool("drover_report_status", &json!({
            "message":"Done", "completed":true, "artifacts":[
                {"report_id":"good","reference":{"kind":"url","url":"https://example.test"}},
                {"report_id":"missing-path","reference":{"kind":"file","host":"local"}}
            ]
        })).await.unwrap_err();
        let detail = format!("{error:#}");
        assert!(
            detail.contains("artifacts[1]")
                && detail.contains("missing-path")
                && detail.contains("nothing was recorded"),
            "{detail}"
        );
    }

    #[test]
    fn tool_schemas_use_only_flat_keywords_and_validate_the_reference_at_runtime() {
        // F4 #12: restricted schema validators reject if/then/allOf.
        fn walk(value: &Value, found: &mut Vec<String>) {
            match value {
                Value::Object(map) => {
                    for (key, child) in map {
                        if ["allOf", "anyOf", "oneOf", "if", "then", "else", "not"]
                            .contains(&key.as_str())
                        {
                            found.push(key.clone());
                        }
                        walk(child, found);
                    }
                }
                Value::Array(items) => items.iter().for_each(|i| walk(i, found)),
                _ => {}
            }
        }
        let mut found = vec![];
        walk(&tools(), &mut found);
        assert!(found.is_empty(), "{found:?}");
        let bridge = Bridge {
            socket: "/nonexistent-mcp-test.sock".into(),
            run: "r".into(),
            token: None,
        };
        for reference in [json!({"kind":"file"}), json!({"kind":"url"})] {
            assert!(bridge
                .artifact_request(&json!({"report_id":"r","reference":reference}))
                .is_err());
        }
    }

    #[test]
    fn file_artifact_host_defaults_to_local() {
        let bridge = Bridge {
            socket: "/nonexistent-mcp-test.sock".into(),
            run: "r".into(),
            token: None,
        };
        let request = bridge
            .artifact_request(&json!({
                "report_id":"notes", "reference":{"kind":"file","path":"/tmp/notes.md"}
            }))
            .unwrap();
        assert!(matches!(request, Request::ReportArtifact {
            reference: crate::artifacts::ArtifactReference::File { host, .. }, ..
        } if host == "local"));
    }

    #[test]
    fn launch_setup_returns_an_error_for_non_utf8_paths() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let broken = Path::new(std::ffi::OsStr::from_bytes(b"/test/\xff"));
        let valid = Path::new("/test/drover");
        for cli in ["claude", "codex", "opencode"] {
            for (exe, socket) in [(broken, valid), (valid, broken)] {
                let error = launch_setup(dir.path(), exe, socket, "r", cli)
                    .unwrap_err()
                    .to_string();
                assert!(error.contains("UTF-8"), "{cli}: {error}");
            }
        }
    }

    #[test]
    fn codex_launch_settings_escape_del_in_paths() {
        let dir = tempfile::tempdir().unwrap();
        let exe = "/test/drover\x7fodd";
        let socket = "/test/socket\x7fodd";
        let (settings, _) =
            launch_setup(dir.path(), Path::new(exe), Path::new(socket), "r", "codex").unwrap();
        let command = settings[1].split_once('=').unwrap().1;
        let args = settings[3].split_once('=').unwrap().1;
        assert!(!command.contains('\x7f') && !args.contains('\x7f'));
        assert_eq!(serde_json::from_str::<Value>(command).unwrap(), json!(exe));
        assert_eq!(
            serde_json::from_str::<Value>(args).unwrap(),
            json!(["mcp", "--socket", socket, "--run", "r"])
        );
    }

    #[tokio::test]
    async fn malformed_question_options_fail_before_sending_the_request() {
        let bridge = Bridge {
            socket: "/nonexistent-mcp-test.sock".into(),
            run: "run".into(),
            token: None,
        };
        for (tool, field, value) in [
            ("drover_ask_question", "wait_seconds", json!("30")),
            ("drover_get_answer", "wait_seconds", json!(1.5)),
            ("drover_ask_question", "choices", json!(["yes", 2])),
            ("drover_ask_question", "choices", json!("yes")),
        ] {
            let mut args = json!({"question":"Choose", "question_id":"question"});
            args[field] = value;
            let error = bridge.tool(tool, &args).await.unwrap_err().to_string();
            assert!(error.contains(field), "{tool}: {error}");
        }
    }

    #[tokio::test]
    async fn artifact_handoff_is_strict_and_null_options_are_optional() {
        let bridge = Bridge {
            socket: "/nonexistent-mcp-test.sock".into(),
            run: "run".into(),
            token: None,
        };
        for handoff in [json!("true"), json!(1), json!([]), json!({})] {
            let error=bridge.artifact(&json!({"report_id":"r","reference":{"kind":"url","url":"https://github.com/o/r/pull/1"},"handoff":handoff})).await.unwrap_err();
            assert!(
                error.to_string().contains("handoff must be a boolean"),
                "{error:#}"
            );
        }
        let error=bridge.artifact(&json!({"report_id":"r","reference":{"kind":"url","url":"https://example.test/doc"},"group":null,"handoff":null,"type":null})).await.unwrap_err();
        assert!(
            error.to_string().contains("hub daemon unreachable"),
            "null option failed parsing before transport: {error:#}"
        );
        for args in [
            json!({"message":"Done","completed":null}),
            json!({"message":"Done","completed":true,"artifacts":null}),
            json!({"message":"Done","completed":true,"artifacts":[{
                "report_id":"r","reference":{"kind":"url","url":"https://example.test/doc"},"type":null
            }]}),
        ] {
            let error = bridge
                .tool("drover_report_status", &args)
                .await
                .unwrap_err();
            assert!(
                error.to_string().contains("hub daemon unreachable"),
                "null option failed parsing before transport: {error:#}"
            );
        }
    }

    #[test]
    fn launch_setup_scopes_each_cli_to_the_exact_command_socket_and_run() {
        let dir = tempfile::tempdir().unwrap();
        let exe = Path::new("/test/drover with spaces");
        let socket = dir.path().join("socket with spaces and \"quotes\"");
        let expected = json!(["mcp", "--socket", socket, "--run", "run-fixture"]);
        for cli in ["claude", "codex", "opencode"] {
            let (args, env) = launch_setup(dir.path(), exe, &socket, "run-fixture", cli).unwrap();
            let (command, actual) = match cli {
                "claude" => {
                    let path = &args[args.iter().position(|s| s == "--mcp-config").unwrap() + 1];
                    let config: Value =
                        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
                    let server = &config["mcpServers"]["drover"];
                    (server["command"].clone(), server["args"].clone())
                }
                "codex" => {
                    let settings: HashMap<_, _> = args
                        .chunks_exact(2)
                        .map(|pair| {
                            assert_eq!(pair[0], "-c");
                            let (key, value) = pair[1].split_once('=').unwrap();
                            (key, value)
                        })
                        .collect();
                    (
                        serde_json::from_str(settings["mcp_servers.drover.command"]).unwrap(),
                        serde_json::from_str(settings["mcp_servers.drover.args"]).unwrap(),
                    )
                }
                _ => {
                    let config: Value = serde_json::from_str(
                        env[0].strip_prefix("OPENCODE_CONFIG_CONTENT=").unwrap(),
                    )
                    .unwrap();
                    let command = config["mcp"]["servers"]["drover"]["command"]
                        .as_array()
                        .unwrap();
                    (command[0].clone(), Value::Array(command[1..].to_vec()))
                }
            };
            assert_eq!(command, json!(exe), "{cli}");
            assert_eq!(actual, expected, "{cli}");
        }
    }

    #[tokio::test]
    async fn queued_artifact_push_and_status_tools_do_not_claim_hub_application() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("bridge.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..4 {
                let (stream, _) = listener.accept().await.unwrap();
                let (read, mut write) = stream.into_split();
                let mut line = String::new();
                BufReader::new(read).read_line(&mut line).await.unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request["run_id"], "run_fixture");
                write
                    .write_all(b"{\"ok\":true,\"queued\":true}\n")
                    .await
                    .unwrap();
            }
        });
        let bridge = Bridge {
            token: None,
            socket,
            run: "run_fixture".into(),
        };
        let artifact = json!({"report_id":"artifact","reference":{"kind":"url","url":"https://example.test/doc"}});
        for (name, args) in [
            ("drover_report_artifact", artifact.clone()),
            (
                "drover_report_push",
                json!({"report_id":"push","repository":"example/repo","reference":"refs/heads/feature"}),
            ),
            (
                "drover_report_status",
                json!({"message":"Queued status","artifacts":[artifact]}),
            ),
        ] {
            let (message, question) = bridge.tool(name, &args).await.unwrap();
            assert!(message.contains("queued durably"));
            assert!(question.is_none());
        }
        tokio::time::timeout(std::time::Duration::from_secs(2), server)
            .await
            .unwrap()
            .unwrap();
    }
}
