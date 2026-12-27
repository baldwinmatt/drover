use super::*;
use crate::doctor::RunResult;
use std::sync::Mutex;

/// Stands in for `claude mcp`: records each call and writes the entry it adds.
struct Claude {
    config: PathBuf,
    calls: Mutex<Vec<Vec<String>>>,
    fails: bool,
}

impl FixRunner for Claude {
    async fn run(&self, program: &str, args: &[String], _: Duration) -> RunResult {
        assert_eq!(program, "claude");
        self.calls.lock().unwrap().push(args.to_vec());
        if !self.fails && args[1] == "add" {
            let server = serde_json::json!({"command": args[6], "args": &args[7..]});
            let config = serde_json::json!({"mcpServers": {"drover": server}});
            std::fs::write(&self.config, config.to_string()).unwrap();
        }
        RunResult::Exited {
            code: Some(i32::from(self.fails)),
            output: String::new(),
        }
    }
}

struct Rig {
    dir: tempfile::TempDir,
    standing: Standing,
}

impl Rig {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let standing = Standing {
            drover: "/opt/drover".into(),
            socket: "/state/hub.sock".into(),
            config: dir.path().join(".claude.json"),
            settings: dir.path().join("settings.json"),
        };
        Self { dir, standing }
    }

    async fn fix(&self, dry_run: bool, fails: bool) -> (Vec<Vec<String>>, String) {
        let claude = Claude {
            config: self.standing.config.clone(),
            calls: Mutex::default(),
            fails,
        };
        let mut err = Vec::new();
        self.standing.fix(dry_run, &claude, &mut err).await;
        (
            claude.calls.into_inner().unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    fn outcomes(&self) -> Vec<Outcome> {
        self.standing.checks().iter().map(|c| c.outcome).collect()
    }

    fn write_entry(&self, command: &str, args: &[&str]) {
        let config =
            serde_json::json!({"mcpServers": {"drover": {"command": command, "args": args}}});
        std::fs::write(&self.standing.config, config.to_string()).unwrap();
    }
}

#[tokio::test]
async fn fix_adds_the_entry_and_the_rule_once() {
    let rig = Rig::new();
    assert_eq!(rig.outcomes(), [Outcome::Warn, Outcome::Warn]);
    let (calls, _) = rig.fix(false, false).await;
    assert_eq!(
        calls,
        [[
            "mcp",
            "add",
            "--scope",
            "user",
            "drover",
            "--",
            "/opt/drover",
            "mcp",
            "--standing",
            "--socket",
            "/state/hub.sock"
        ]]
    );
    assert_eq!(rig.outcomes(), [Outcome::Pass, Outcome::Pass]);
    let written = std::fs::read(&rig.standing.settings).unwrap();
    assert!(rig.fix(false, false).await.0.is_empty());
    assert_eq!(std::fs::read(&rig.standing.settings).unwrap(), written);
}

#[tokio::test]
async fn a_dry_run_or_a_failed_add_leaves_the_settings_alone() {
    let rig = Rig::new();
    let (calls, err) = rig.fix(true, false).await;
    assert!(calls.is_empty() && err.contains("would run") && err.contains("would add"));
    let (_, err) = rig.fix(false, true).await;
    assert!(err.contains("failed (exit 1)"), "{err}");
    assert!(!rig.standing.settings.exists());
}

#[tokio::test]
async fn a_stale_entry_is_replaced_and_a_foreign_one_is_left_alone() {
    let rig = Rig::new();
    rig.write_entry(
        "/old/drover",
        &["mcp", "--standing", "--socket", "/old.sock"],
    );
    let (calls, _) = rig.fix(false, false).await;
    assert_eq!(
        calls.iter().map(|c| c[1].as_str()).collect::<Vec<_>>(),
        ["remove", "add"]
    );

    let rig = Rig::new();
    rig.write_entry("node", &["server.js"]);
    let (calls, err) = rig.fix(false, false).await;
    assert!(calls.is_empty() && err.contains("another server"), "{err}");
    assert!(!rig.standing.settings.exists());
    assert!(rig.standing.checks()[0].remedy.is_none());
}

#[test]
fn allowing_the_rule_keeps_the_rest_of_a_symlinked_settings_file() {
    let rig = Rig::new();
    let real = rig.dir.path().join("dotfiles.json");
    std::fs::write(
        &real,
        "{\n  \"theme\": \"dark\",\n  \"permissions\": {\n    \"deny\": [\"Bash(rm:*)\"],\n    \"allow\": [\"Read\"]\n  },\n  \"alpha\": {\"z\": 1, \"a\": 2}\n}\n",
    )
    .unwrap();
    std::os::unix::fs::symlink(&real, &rig.standing.settings).unwrap();
    allow(&rig.standing.settings, "mcp__drover").unwrap();
    assert!(std::fs::symlink_metadata(&rig.standing.settings)
        .unwrap()
        .is_symlink());
    assert_eq!(
        std::fs::read_to_string(&real).unwrap(),
        "{\n  \"theme\": \"dark\",\n  \"permissions\": {\n    \"deny\": [\"Bash(rm:*)\"],\n    \"allow\": [\n      \"Read\",\n      \"mcp__drover\"\n    ]\n  },\n  \"alpha\": {\"z\": 1, \"a\": 2}\n}\n"
    );
}
