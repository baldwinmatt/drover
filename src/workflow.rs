//! Project-scoped launch templates and the settings frozen on a run.
use crate::state::StateData;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkflowFields {
    #[serde(default)]
    pub agent_kind: Option<crate::state::AgentKind>,
    pub name: String,
    pub instructions: String,
    #[serde(default)]
    pub cli: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Workflow {
    pub id: String,
    pub project_id: String,
    pub revision: u64,
    #[serde(flatten)]
    pub fields: WorkflowFields,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LaunchOptions {
    #[serde(default)]
    pub agent_kind: Option<crate::state::AgentKind>,
    pub workflow_id: String,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub cli: Option<String>,
    /// An explicit empty string selects the CLI's default instead of the template model.
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub instructions: Option<String>,
    pub prompt: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EffectiveLaunch {
    #[serde(default)]
    pub agent_kind: crate::state::AgentKind,
    #[serde(default)]
    pub workstream_id: String,
    pub workflow_id: String,
    pub workflow_revision: u64,
    pub workflow_name: String,
    pub host: String,
    pub cwd: String,
    pub cli: String,
    pub model: Option<String>,
    pub instructions: String,
    pub prompt: String,
    pub final_prompt: String,
}

impl LaunchOptions {
    /// Compare an idempotent retry to the frozen request without re-reading an edited template.
    pub fn agrees_with(&self, expected: &EffectiveLaunch) -> bool {
        self.agent_kind.is_none_or(|k| k == expected.agent_kind)
            && self.workflow_id == expected.workflow_id
            && self.prompt.trim() == expected.prompt
            && self.host.as_ref().is_none_or(|h| h == &expected.host)
            && self.cli.as_ref().is_none_or(|c| c == &expected.cli)
            && self.model.as_ref().is_none_or(|m| {
                if m.is_empty() {
                    expected.model.is_none()
                } else {
                    expected.model.as_ref() == Some(m)
                }
            })
            && self
                .instructions
                .as_ref()
                .is_none_or(|i| i.trim() == expected.instructions)
    }
}

pub(crate) const SUPPORTED_CLIS: [&str; 3] = ["claude", "codex", "opencode"];

pub fn is_supported_cli(cli: &str) -> bool {
    SUPPORTED_CLIS.contains(&cli)
}

pub fn supported_cli(cli: &str) -> Result<()> {
    if !is_supported_cli(cli) {
        bail!("unsupported agent CLI {cli}");
    }
    Ok(())
}

pub(crate) fn validate_prompt_text(text: &str, field: &str) -> Result<()> {
    if text.chars().any(|c| {
        (c.is_control() && !matches!(c, '\n' | '\t')) || matches!(c, '\u{2028}' | '\u{2029}')
    }) {
        bail!("{field} contains a control character; use only text, tabs, and newlines");
    }
    Ok(())
}

pub fn validate_fields(fields: &WorkflowFields) -> Result<()> {
    if fields.name.trim().is_empty() || fields.name.chars().count() > 200 {
        bail!("workflow name must contain 1 to 200 characters");
    }
    if fields.instructions.chars().count() > 16000 {
        bail!("workflow instructions must be at most 16000 characters");
    }
    validate_prompt_text(&fields.instructions, "workflow instructions")?;
    if let Some(cli) = &fields.cli {
        supported_cli(cli)?;
    }
    if let Some(model) = fields.model.as_deref().filter(|m| !m.is_empty()) {
        let cli = fields
            .cli
            .as_deref()
            .context("choose a workflow CLI before setting a model")?;
        validate_model(cli, model)?;
    }
    if fields
        .host
        .as_ref()
        .is_some_and(|h| h.trim().is_empty() || h.len() > 200)
    {
        bail!("host must contain 1 to 200 characters");
    }
    Ok(())
}

/// A deliberately bounded model surface; unknown models require the CLI default.
pub(crate) fn validate_model(cli: &str, model: &str) -> Result<()> {
    let compatible = match cli {
        "claude" => matches!(model, "sonnet" | "opus" | "haiku") || model.starts_with("claude-"),
        "codex" => model.starts_with("gpt-") || model.starts_with("o3") || model.starts_with("o4"),
        "opencode" => model
            .split_once('/')
            .is_some_and(|(provider, name)| !provider.is_empty() && !name.is_empty()),
        _ => false,
    };
    if !compatible
        || model.len() > 200
        || model.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        bail!("model {model:?} is incompatible with {cli}; select a compatible model or use the CLI default");
    }
    Ok(())
}

pub fn resolve(
    data: &StateData,
    workstream_id: &str,
    options: &LaunchOptions,
) -> Result<EffectiveLaunch> {
    let settings = resolve_settings(data, workstream_id, options)?;
    if settings.host == "local" && !Path::new(&settings.cwd).is_dir() {
        bail!("project checkout is unavailable on local: {}", settings.cwd);
    }
    Ok(settings)
}

/// Pure settings validation for the hub's locked commit; execution-host
/// directory preflight is performed before entering that commit.
pub(crate) fn resolve_settings(
    data: &StateData,
    workstream_id: &str,
    options: &LaunchOptions,
) -> Result<EffectiveLaunch> {
    data.ensure_active_workstream(workstream_id)?;
    let workstream = data
        .workstreams
        .iter()
        .find(|w| w.id == workstream_id)
        .context("unknown workstream")?;
    let project = data
        .projects
        .iter()
        .find(|p| p.id == workstream.project_id)
        .context("unknown project")?;
    let workflow = data
        .workflows
        .iter()
        .find(|w| w.id == options.workflow_id && w.project_id == project.id)
        .context("workflow does not belong to this project")?;
    let host = options
        .host
        .as_deref()
        .or(workflow.fields.host.as_deref())
        .or(project.default_host.as_deref())
        .unwrap_or(&data.launch_defaults.host);
    if host != "local" && !data.hosts.iter().any(|h| h.id == host) {
        bail!("host {host:?} is unavailable; register its spoke or choose another host");
    }
    let cwd = project
        .checkouts
        .get(host)
        .context("project checkout is missing for this host; configure it on the project")?;
    if !Path::new(cwd).is_absolute() {
        bail!("project checkout is unavailable on {host}: {cwd}");
    }
    let cli = options
        .cli
        .as_deref()
        .or(workflow.fields.cli.as_deref())
        .unwrap_or(&data.launch_defaults.cli);
    supported_cli(cli)?;
    if options.model.is_none()
        && workflow
            .fields
            .model
            .as_deref()
            .is_some_and(|m| !m.is_empty())
        && workflow.fields.cli.as_deref().is_some_and(|c| c != cli)
    {
        bail!("the workflow model belongs to a different CLI; select a compatible model or use the CLI default");
    }
    let model = options
        .model
        .as_ref()
        .or(workflow.fields.model.as_ref())
        .or_else(|| data.launch_defaults.model_for(cli))
        .filter(|m| !m.is_empty())
        .cloned();
    if let Some(model) = &model {
        validate_model(cli, model)?;
    }
    let instructions =
        options
            .instructions
            .as_ref()
            .unwrap_or(if workflow.fields.instructions.is_empty() {
                &data.launch_defaults.instructions
            } else {
                &workflow.fields.instructions
            });
    validate_prompt_text(instructions, "workflow instructions")?;
    validate_prompt_text(&options.prompt, "task prompt")?;
    let instructions = instructions.trim().to_owned();
    let prompt = options.prompt.trim().to_string();
    if prompt.is_empty() || prompt.chars().count() > 16000 || instructions.chars().count() > 16000 {
        bail!("instructions and task prompt must each be at most 16000 characters, with a nonempty task prompt");
    }
    let final_prompt = if instructions.is_empty() {
        prompt.clone()
    } else {
        format!("{instructions}\n\n{prompt}")
    };
    Ok(EffectiveLaunch {
        agent_kind: options
            .agent_kind
            .or(workflow.fields.agent_kind)
            .unwrap_or(data.launch_defaults.agent_kind),
        workstream_id: workstream.id.clone(),
        workflow_id: workflow.id.clone(),
        workflow_revision: workflow.revision,
        workflow_name: workflow.fields.name.clone(),
        host: host.into(),
        cwd: cwd.clone(),
        cli: cli.into(),
        model,
        instructions,
        prompt,
        final_prompt,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn prompt_text_rejects_c1_controls_and_unicode_line_separators() {
        for bad in [
            "a\u{9b}31m",
            "a\u{85}b",
            "a\u{2028}b",
            "a\u{2029}b",
            "a\u{7f}b",
            "a\u{1b}b",
        ] {
            assert!(validate_prompt_text(bad, "x").is_err(), "{bad:?}");
        }
        assert!(validate_prompt_text("ok\n\tline é 日本", "x").is_ok());
    }
    use crate::state::Store;
    #[test]
    fn workflow_text_refuses_terminal_controls_but_keeps_tabs_and_newlines() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("state.json")).unwrap();
        let project = store.create_project("P").unwrap();
        let workstream = store.create_workstream(&project.id, "W").unwrap();
        store
            .configure_project(
                &project.id,
                Some("local".into()),
                [("local".into(), dir.path().to_str().unwrap().into())].into(),
            )
            .unwrap();
        let fields = WorkflowFields {
            name: "Review".into(),
            instructions: "Read\n\tcarefully".into(),
            ..Default::default()
        };
        let workflow = store
            .save_workflow(&project.id, None, fields.clone())
            .unwrap();
        let options = LaunchOptions {
            workflow_id: workflow.id,
            prompt: "Task\n\tline".into(),
            ..Default::default()
        };
        assert!(resolve_settings(&store.data, &workstream.id, &options).is_ok());
        for control in ['\x1b', '\x7f', '\r'] {
            let unsafe_text = format!("Text{control}more");
            let invalid_fields = WorkflowFields {
                instructions: unsafe_text.clone(),
                ..fields.clone()
            };
            assert!(validate_fields(&invalid_fields).is_err());
            let invalid_prompt = LaunchOptions {
                prompt: unsafe_text.clone(),
                ..options.clone()
            };
            assert!(resolve_settings(&store.data, &workstream.id, &invalid_prompt).is_err());
            let invalid_override = LaunchOptions {
                instructions: Some(unsafe_text),
                ..options.clone()
            };
            assert!(resolve_settings(&store.data, &workstream.id, &invalid_override).is_err());
        }
    }

    #[test]
    fn workflow_models_with_control_bytes_are_refused_before_launch() {
        for (cli, model) in [
            ("claude", "claude-test"),
            ("codex", "gpt-test"),
            ("opencode", "provider/model"),
        ] {
            for control in ['\0', '\u{1b}', '\u{7f}'] {
                let fields = WorkflowFields {
                    name: "Task".into(),
                    cli: Some(cli.into()),
                    model: Some(format!("{model}{control}")),
                    ..Default::default()
                };
                assert!(
                    validate_fields(&fields).is_err(),
                    "accepted {cli} model with control {control:?}"
                );
            }
        }
    }

    #[test]
    fn an_empty_saved_model_does_not_prevent_a_cli_override() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = crate::state::Store::open(dir.path().join("state.json")).unwrap();
        let p = store.create_project("P").unwrap();
        let w = store.create_workstream(&p.id, "W").unwrap();
        store
            .configure_project(
                &p.id,
                Some("local".into()),
                [("local".into(), dir.path().to_str().unwrap().into())].into(),
            )
            .unwrap();
        let workflow = store
            .save_workflow(
                &p.id,
                None,
                WorkflowFields {
                    name: "Task".into(),
                    cli: Some("claude".into()),
                    model: Some(String::new()),
                    ..Default::default()
                },
            )
            .unwrap();
        let options = LaunchOptions {
            workflow_id: workflow.id,
            cli: Some("codex".into()),
            prompt: "Task".into(),
            ..Default::default()
        };
        let launch = resolve(&store.data, &w.id, &options).unwrap();
        assert_eq!(launch.cli, "codex");
        assert_eq!(launch.model, None);
    }

    #[test]
    fn resolves_precedence_models_and_project_scope() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        s.configure_project(
            &p.id,
            Some("missing".into()),
            [("local".into(), dir.path().to_str().unwrap().into())].into(),
        )
        .unwrap();
        let f = s
            .save_workflow(
                &p.id,
                None,
                WorkflowFields {
                    agent_kind: None,
                    name: "Review".into(),
                    instructions: "Read carefully".into(),
                    cli: Some("claude".into()),
                    model: Some("sonnet".into()),
                    host: Some("local".into()),
                },
            )
            .unwrap();
        let mut o = LaunchOptions {
            workflow_id: f.id.clone(),
            prompt: "Review parser".into(),
            ..Default::default()
        };
        let resolved = resolve(&s.data, &w.id, &o).unwrap();
        assert_eq!(resolved.host, "local");
        assert_eq!(resolved.final_prompt, "Read carefully\n\nReview parser");
        o.host = Some("offline".into());
        assert!(resolve(&s.data, &w.id, &o)
            .unwrap_err()
            .to_string()
            .contains("unavailable"));
        o.host = None;
        o.cli = Some("codex".into());
        assert!(resolve(&s.data, &w.id, &o).is_err());
        o.model = Some("".into());
        assert_eq!(resolve(&s.data, &w.id, &o).unwrap().model, None);
        o.model = Some("sonnet".into());
        assert!(resolve(&s.data, &w.id, &o).is_err());
        let other = s.create_project("Other").unwrap();
        s.configure_project(
            &other.id,
            Some("local".into()),
            [("local".into(), dir.path().to_str().unwrap().into())].into(),
        )
        .unwrap();
        let other_ws = s.create_workstream(&other.id, "W").unwrap();
        o.cli = None;
        o.model = None;
        assert!(resolve(&s.data, &other_ws.id, &o)
            .unwrap_err()
            .to_string()
            .contains("does not belong to this project"));
        let run = s
            .create_run_with_launch(
                &w.id,
                &resolved.cli,
                &resolved.cwd,
                "demo",
                Some(resolved.clone()),
            )
            .unwrap();
        s.save_workflow(
            &p.id,
            Some(&f.id),
            WorkflowFields {
                name: "Edited".into(),
                instructions: "Different".into(),
                ..Default::default()
            },
        )
        .unwrap();
        drop(s);
        let s = Store::open(dir.path().join("state.json")).unwrap();
        assert_eq!(
            s.data.runs.iter().find(|r| r.id == run.id).unwrap().launch,
            Some(resolved)
        );
        assert_eq!(s.data.workflows[0].revision, 2);
    }
    #[test]
    fn defaults_select_local_but_missing_checkout_and_unknown_hosts_refuse_launch() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(dir.path().join("state.json")).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        let f = s
            .save_workflow(
                &p.id,
                None,
                WorkflowFields {
                    name: "F".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        let mut o = LaunchOptions {
            workflow_id: f.id,
            prompt: "Task".into(),
            ..Default::default()
        };
        assert!(resolve(&s.data, &w.id, &o)
            .unwrap_err()
            .to_string()
            .contains("checkout is missing"));
        o.host = Some("unconfigured".into());
        assert!(resolve(&s.data, &w.id, &o)
            .unwrap_err()
            .to_string()
            .contains("unavailable"));
        o.host = Some("local".into());
        assert!(resolve(&s.data, &w.id, &o)
            .unwrap_err()
            .to_string()
            .contains("checkout is missing"));
        assert!(s.data.runs.is_empty());
    }
    #[test]
    fn initial_prompt_intent_rolls_back_on_failed_save_and_recovers_without_retry() {
        for diagnostic in [
            crate::state::FIRST_PROMPT_TIMEOUT,
            "Workflow prompt was not sent: a verified idle pane was unavailable",
            "Workflow prompt was not sent: synthetic initial intent save failed",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("state.json");
            let mut s = Store::open(&path).unwrap();
            let p = s.create_project("P").unwrap();
            let w = s.create_workstream(&p.id, "W").unwrap();
            s.configure_project(
                &p.id,
                Some("local".into()),
                [("local".into(), dir.path().to_str().unwrap().into())].into(),
            )
            .unwrap();
            let f = s
                .save_workflow(
                    &p.id,
                    None,
                    WorkflowFields {
                        name: "F".into(),
                        ..Default::default()
                    },
                )
                .unwrap();
            let effective = resolve(
                &s.data,
                &w.id,
                &LaunchOptions {
                    workflow_id: f.id,
                    prompt: "Task".into(),
                    ..Default::default()
                },
            )
            .unwrap();
            let r = s
                .create_run_with_launch(
                    &w.id,
                    "claude",
                    effective.cwd.as_str(),
                    "demo",
                    Some(effective.clone()),
                )
                .unwrap();
            s.update_run(&r.id, |r| {
                r.status = crate::state::RunStatus::Running;
                r.detail = diagnostic.into();
            })
            .unwrap();
            std::fs::create_dir(path.with_extension("json.tmp")).unwrap();
            assert!(s
                .begin_launch_prompt(&r.id, Some("session".into()))
                .is_err());
            assert_eq!(s.data.runs[0].launch_prompt_outcome, None);
            assert_eq!(s.data.runs[0].agent_session, None);
            assert_eq!(s.data.runs[0].detail, diagnostic);
            std::fs::remove_dir(path.with_extension("json.tmp")).unwrap();
            assert!(s
                .begin_launch_prompt(&r.id, Some("session".into()))
                .unwrap());
            let sending: crate::state::StateData =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(
                sending.runs[0].launch_prompt_outcome,
                Some(crate::state::InputOutcome::Sending)
            );
            assert!(
                !sending.runs[0]
                    .detail
                    .starts_with("Workflow prompt was not sent:"),
                "{diagnostic}"
            );
            drop(s);
            let mut s = Store::open(&path).unwrap();
            assert_eq!(
                s.data.runs[0].launch_prompt_outcome,
                Some(crate::state::InputOutcome::DeliveryUnknown)
            );
            assert!(!s
                .begin_launch_prompt(&r.id, Some("session".into()))
                .unwrap());
            assert_eq!(s.data.runs[0].launch, Some(effective.clone()));
            assert!(!s.data.runs[0].detail.contains("restart"));
            let other = s
                .create_run_with_launch(
                    &w.id,
                    "claude",
                    effective.cwd.as_str(),
                    "demo",
                    Some(effective.clone()),
                )
                .unwrap();
            s.update_run(&other.id, |r| {
                r.status = crate::state::RunStatus::Running;
                r.detail = "Retain this unrelated diagnostic".into();
            })
            .unwrap();
            assert!(s
                .begin_launch_prompt(&other.id, Some("session".into()))
                .unwrap());
            assert_eq!(
                s.data
                    .runs
                    .iter()
                    .find(|r| r.id == other.id)
                    .unwrap()
                    .detail,
                "Retain this unrelated diagnostic"
            );
        }
    }
    #[test]
    fn workflow_confirmation_is_atomic_idempotent_and_bound_to_effective_request() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut s = Store::open(&path).unwrap();
        let p = s.create_project("P").unwrap();
        let w = s.create_workstream(&p.id, "W").unwrap();
        s.configure_project(
            &p.id,
            Some("local".into()),
            [("local".into(), dir.path().to_str().unwrap().into())].into(),
        )
        .unwrap();
        let f = s
            .save_workflow(
                &p.id,
                None,
                WorkflowFields {
                    name: "F".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        let mut options = LaunchOptions {
            workflow_id: f.id,
            prompt: "Original task".into(),
            ..Default::default()
        };
        let expected = resolve(&s.data, &w.id, &options).unwrap();
        assert!(options.agrees_with(&expected));
        std::fs::create_dir(path.with_extension("json.tmp")).unwrap();
        assert!(s
            .create_workflow_run("confirmation", expected.clone(), "demo", &options)
            .is_err());
        assert!(s.data.runs.is_empty());
        std::fs::remove_dir(path.with_extension("json.tmp")).unwrap();
        let (first, created) = s
            .create_workflow_run("confirmation", expected.clone(), "demo", &options)
            .unwrap();
        assert!(created);
        let (duplicate, created) = s
            .create_workflow_run("confirmation", expected.clone(), "demo", &options)
            .unwrap();
        assert!(!created);
        assert_eq!(first.id, duplicate.id);
        let mut different = expected.clone();
        different.workstream_id = "different".into();
        assert!(s
            .create_workflow_run("confirmation", different, "demo", &options)
            .is_err());
        s.save_workflow(
            &p.id,
            Some(&options.workflow_id),
            WorkflowFields {
                name: "Changed".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(s
            .create_workflow_run("new-stale-confirmation", expected.clone(), "demo", &options)
            .is_err());
        assert!(
            !s.create_workflow_run("confirmation", expected.clone(), "demo", &options)
                .unwrap()
                .1
        );
        let original_options = options.clone();
        options.prompt = "Different task".into();
        assert!(!options.agrees_with(&expected));
        drop(s);
        let mut s = Store::open(&path).unwrap();
        let (after_restart, created) = s
            .create_workflow_run("confirmation", expected, "demo", &original_options)
            .unwrap();
        assert!(!created);
        assert_eq!(after_restart.id, first.id);
        assert_eq!(s.data.runs.len(), 1);
    }
}
