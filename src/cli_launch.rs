//! Owner-facing review of an immutable authentication launch confirmation.
//! Reads reconcile first; only an explicit flag can admit the original request.
use crate::{cli_auth, daemon, workflow};
use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
struct Confirmation {
    authentication: cli_auth::Observation,
    preview: workflow::EffectiveLaunch,
    result: Option<Value>,
    in_flight: bool,
    remaining_seconds: u64,
    operation: String,
}

pub fn socket(state_dir: Option<PathBuf>, explicit: Option<PathBuf>) -> PathBuf {
    explicit.unwrap_or_else(|| {
        crate::state::socket_path(
            &state_dir
                .or_else(|| std::env::var_os("DROVER_STATE_DIR").map(PathBuf::from))
                .unwrap_or_else(|| PathBuf::from("./drover-data")),
        )
    })
}
fn validate_id(id: &str) -> Result<()> {
    ensure!(
        id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "Confirmation ID must be the exact opaque ID returned by this hub"
    );
    Ok(())
}
fn command(socket: &Path, id: &str, confirm: bool) -> String {
    format!(
        "drover launch-confirmation {} --socket {}{}",
        cli_auth::quote(id),
        cli_auth::quote(&socket.to_string_lossy()),
        if confirm { " --launch-anyway" } else { "" }
    )
}
fn label(status: cli_auth::Status) -> &'static str {
    match status {
        cli_auth::Status::SignedIn => "Signed in in the named probe context",
        cli_auth::Status::SignedOut => "Signed out in the named probe context",
        cli_auth::Status::Missing => "No usable CLI executable",
        cli_auth::Status::UnableToDetermine => "Unable to determine",
        cli_auth::Status::Unsupported => "Not supported on this host",
    }
}
fn preview(
    authentication: &cli_auth::Observation,
    launch: &workflow::EffectiveLaunch,
    operation: &str,
) -> String {
    let target = &authentication.target;
    let age = crate::state::now_ms().saturating_sub(authentication.observed_ms) / 1000;
    format!("Action: {}\nWorkstream: {}\nAgent kind: {:?}\nAuthentication: {}\n{}\nHost: {}\nTarget: {:?}; session {}; socket {}; machine {}\nCLI: {}\nModel: {}\nCheckout: {}\nWorkflow: {} (revision {})\nMethod: {}\nProbe context: {}\nObserved: {} seconds ago (Unix ms {})\nLogin command (not run automatically): {}\n\nExact initial task:\n{}\n",
        operation,launch.workstream_id,launch.agent_kind,label(authentication.status),authentication.reason,authentication.host,target.backend,target.session,target.socket.as_deref().unwrap_or("session default"),target.machine.as_deref().unwrap_or("local to execution host"),launch.cli,launch.model.as_deref().unwrap_or("CLI default"),launch.cwd,launch.workflow_name,launch.workflow_revision,authentication.method,authentication.context,age,authentication.observed_ms,authentication.login_command,if operation.starts_with("Resume "){"(no initial task is resent on Resume)"}else if launch.final_prompt.is_empty(){"(idle conversation; no initial task)"}else{&launch.final_prompt})
}

/// Use from ordinary owner launch commands, including Wayfinder composition.
/// Accepted responses are returned before interpreting any fresh auth challenge.
pub fn present_response(socket: &Path, value: &Value) -> Result<()> {
    present_response_to(
        socket,
        value,
        &mut std::io::stdout().lock(),
        &mut std::io::stderr().lock(),
    )
}
fn present_response_to(
    socket: &Path,
    value: &Value,
    output: &mut impl Write,
    human: &mut impl Write,
) -> Result<()> {
    // One JSON document even for refusals/challenges; human guidance stays on stderr.
    writeln!(output, "{}", serde_json::to_string_pretty(value)?)?;
    if value["ok"] == true {
        return Ok(());
    }
    if value.get("authentication").is_some() && value.get("preview").is_some() {
        let authentication: cli_auth::Observation =
            serde_json::from_value(value["authentication"].clone())
                .context("Authentication observation is incomplete")?;
        let launch: workflow::EffectiveLaunch = serde_json::from_value(value["preview"].clone())
            .context("Launch preview is incomplete")?;
        writeln!(
            human,
            "{}",
            preview(
                &authentication,
                &launch,
                value["operation"].as_str().unwrap_or("Launch")
            )
        )?;
        if let Some(id) = value["confirmation_id"].as_str() {
            validate_id(id)?;
            writeln!(human, "Nothing launched. Review this immutable confirmation:\n{}\nAfter reviewing it, explicitly choose Launch anyway:\n{}",command(socket,id,false),command(socket,id,true))?;
            bail!("Launch is awaiting explicit owner confirmation");
        }
        bail!("Launch is blocked; restore a usable executable or matching-context authentication and check again");
    }
    bail!(
        "{}",
        value["error"].as_str().unwrap_or(
            "Launch reply is incomplete; inspect existing accepted records before another attempt"
        )
    );
}

/// This command always reads the existing receipt before any possible write.
/// There is one POST-equivalent call, only for --launch-anyway, with the opaque
/// confirmation ID alone. It cannot alter/reconstruct the original payload.
pub async fn confirmation(socket: &Path, id: &str, launch_anyway: bool) -> Result<Value> {
    validate_id(id)?;
    let status=daemon::call(socket,&daemon::Request::AuthenticationConfirmationStatus{confirmation_id:id.into()}).await.context("Cannot read confirmation; nothing was resent. Inspect existing Runs or the original accepted request")?;
    ensure!(
        status["ok"] == true,
        "{}",
        status["error"]
            .as_str()
            .unwrap_or("Confirmation is unavailable; nothing was resent")
    );
    let view: Confirmation = serde_json::from_value(status)
        .context("Confirmation snapshot is incomplete; nothing was sent")?;
    // Accepted or refused results reconcile even after context/expiry changed.
    if let Some(result) = view.result {
        return Ok(result);
    }
    eprintln!(
        "{}",
        preview(&view.authentication, &view.preview, &view.operation)
    );
    ensure!(!view.in_flight,"Launch outcome is still unknown/in progress. Read again with {}; never repeat the original launch",command(socket,id,false));
    ensure!(view.remaining_seconds>0,"Confirmation expired. Inspect accepted Runs/requests, then prepare a fresh preview explicitly; nothing was sent");
    ensure!(
        !view.authentication.blocks() && view.authentication.executable.is_some(),
        "This preview has no bypassable authentication observation or usable executable"
    );
    if !launch_anyway {
        eprintln!("No launch attempted. This snapshot expires in {} seconds.\nChoose Launch anyway explicitly with:\n{}",view.remaining_seconds,command(socket,id,true));
        return Ok(serde_json::json!({"ok":true,"pending":true,"confirmation_id":id}));
    }
    let response = daemon::call(
        socket,
        &daemon::Request::ConfirmAuthentication {
            confirmation_id: id.into(),
        },
    )
    .await
    .with_context(|| {
        format!(
            "Launch outcome is unknown. Check with {}. No launch was resent",
            command(socket, id, false)
        )
    })?;
    let result = response.get("result").cloned().unwrap_or(response);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    fn status(result: Option<Value>, in_flight: bool) -> Value {
        serde_json::json!({"ok":true,"authentication":{"status":"unable_to_determine","cli":"claude","host":"local","target":{"backend":"tui","session":"owned","socket":null,"machine":null},"context":"owned synthetic context","context_id":"opaque","executable":"/owned/claude","observed_ms":1,"method":"owned synthetic method","reason":"Native context is unverified","login_command":"claude auth login","alternative":false},"preview":{"agent_kind":"none","workstream_id":"w","workflow_id":"","workflow_revision":0,"workflow_name":"Owned fixture","host":"local","cwd":"/owned","cli":"claude","model":null,"instructions":"","prompt":"Owned task","final_prompt":"Owned task"},"result":result,"in_flight":in_flight,"remaining_seconds":200,"operation":"Start a new direct conversation"})
    }
    async fn fixture(
        responses: Vec<Value>,
    ) -> (
        tempfile::TempDir,
        PathBuf,
        tokio::task::JoinHandle<Vec<Value>>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("owner.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let task = tokio::spawn(async move {
            let mut requests = Vec::new();
            for response in responses {
                let (stream, _) = listener.accept().await.unwrap();
                let (mut read, mut write) = stream.into_split();
                let mut line = String::new();
                BufReader::new(&mut read)
                    .read_line(&mut line)
                    .await
                    .unwrap();
                requests.push(serde_json::from_str(&line).unwrap());
                write
                    .write_all(format!("{response}\n").as_bytes())
                    .await
                    .unwrap();
            }
            requests
        });
        (dir, socket, task)
    }
    #[test]
    fn response_presenter_keeps_one_json_reply_and_separates_owner_guidance() {
        let id = "0123456789abcdef0123456789abcdef";
        let mut challenge = status(None, false);
        challenge["ok"] = serde_json::json!(false);
        challenge["confirmation_id"] = serde_json::json!(id);
        let mut blocked = challenge.clone();
        blocked["authentication"]["status"] = serde_json::json!("signed_out");
        blocked.as_object_mut().unwrap().remove("confirmation_id");
        for value in [
            serde_json::json!({"ok":true,"run":{"id":"accepted"}}),
            serde_json::json!({"ok":true,"pending":true,"confirmation_id":id}),
            serde_json::json!({"ok":false,"error":"Source is blocked"}),
            challenge.clone(),
            blocked.clone(),
        ] {
            let mut output = Vec::new();
            let mut human = Vec::new();
            let result = present_response_to(
                Path::new("/owned/hub socket"),
                &value,
                &mut output,
                &mut human,
            );
            assert_eq!(
                serde_json::from_slice::<Value>(&output).unwrap(),
                value,
                "exactly one complete JSON document"
            );
            assert_eq!(result.is_ok(), value["ok"] == true);
            let text = String::from_utf8(human).unwrap();
            if value == challenge {
                assert!(text.contains("Exact initial task:") && text.contains("Owned task"));
                assert!(text.contains(&command(Path::new("/owned/hub socket"), id, false)));
                assert!(text.contains(&command(Path::new("/owned/hub socket"), id, true)));
            }
            if value == blocked {
                assert!(!text.contains("--launch-anyway"));
            }
        }
    }
    #[tokio::test]
    async fn default_owner_command_is_read_only_and_explicit_confirmation_preserves_opaque_id() {
        let id = "0123456789abcdef0123456789abcdef";
        let (_dir, socket, task) = fixture(vec![status(None, false)]).await;
        assert_eq!(
            confirmation(&socket, id, false).await.unwrap()["pending"],
            true
        );
        let requests = task.await.unwrap();
        assert_eq!(
            requests,
            vec![
                serde_json::json!({"op":"authentication_confirmation_status","confirmation_id":id})
            ]
        );
        let accepted = serde_json::json!({"ok":true,"run":{"id":"owned-run"}});
        let (_dir, socket, task) = fixture(vec![
            status(None, false),
            serde_json::json!({"ok":true,"result":accepted}),
        ])
        .await;
        assert_eq!(confirmation(&socket, id, true).await.unwrap(), accepted);
        let requests = task.await.unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests[1],
            serde_json::json!({"op":"confirm_authentication","confirmation_id":id})
        );
    }
    #[tokio::test]
    async fn existing_result_and_unknown_in_flight_state_never_send_another_confirmation() {
        let id = "0123456789abcdef0123456789abcdef";
        let accepted = serde_json::json!({"ok":true,"run":{"id":"already-accepted"}});
        let (_dir, socket, task) = fixture(vec![status(Some(accepted.clone()), true)]).await;
        assert_eq!(confirmation(&socket, id, true).await.unwrap(), accepted);
        assert_eq!(task.await.unwrap().len(), 1);
        let (_dir, socket, task) = fixture(vec![status(None, true)]).await;
        assert!(confirmation(&socket, id, true).await.is_err());
        assert_eq!(task.await.unwrap().len(), 1);
    }
    #[tokio::test]
    async fn expired_or_definitively_blocked_snapshot_cannot_be_overridden() {
        let id = "0123456789abcdef0123456789abcdef";
        for blocked in ["signed_out", "missing", "unsupported"] {
            let mut reply = status(None, false);
            reply["authentication"]["status"] = serde_json::json!(blocked);
            let (_dir, socket, task) = fixture(vec![reply]).await;
            assert!(confirmation(&socket, id, true).await.is_err());
            assert_eq!(task.await.unwrap().len(), 1);
        }
        let mut expired = status(None, false);
        expired["remaining_seconds"] = serde_json::json!(0);
        let (_dir, socket, task) = fixture(vec![expired]).await;
        assert!(confirmation(&socket, id, true).await.is_err());
        assert_eq!(task.await.unwrap().len(), 1);
    }
    #[test]
    fn owner_command_quotes_complete_socket_path_and_rejects_invalid_ids() {
        let id = "0123456789abcdef0123456789abcdef";
        assert!(command(Path::new("/owned/it's socket"), id, true).contains("'\\''"));
        assert!(validate_id("bad\ncommand").is_err());
    }
}
