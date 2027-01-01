//! The launch prompt of a map's build commander. It carries the skill itself, so
//! nothing has to be installed where the run starts.

use crate::cli_auth::quote;
use std::path::PathBuf;

const SKILL: &str = include_str!("../.agents/skills/build-commander/SKILL.md");
const WORKER_RULES: &str =
    include_str!("../.agents/skills/build-commander/references/worker-rules.md");
const REVIEWER: &str = include_str!("../.agents/skills/build-commander/references/reviewer.md");

/// How a command line reaches this hub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubCli {
    pub exe: PathBuf,
    pub socket: PathBuf,
}

fn skill_body() -> &'static str {
    SKILL
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .map_or(SKILL, |(_, body)| body)
        .trim()
}

pub(crate) fn prompt(hub: &HubCli, map_id: &str, source_path: &str) -> String {
    let exe = quote(&hub.exe.to_string_lossy());
    let socket = quote(&hub.socket.to_string_lossy());
    format!(
        "You are the build commander for the Drover map with ID {map_id} (source {source_path}). By confirming this launch the owner invoked the build-commander skill below for that map.\n\nWherever the skill says `drover wayfinder MAP N`, run `{exe} wayfinder --socket {socket} {map_id} N`. For `drover runs`, run `{exe} runs --socket {socket}`. These reach this hub: nothing needs to be installed or on `PATH`.\n\nThe two references the skill links to follow it here; do not look for them as files.\n\n{}\n\n{}\n\n{}",
        skill_body(),
        WORKER_RULES.trim(),
        REVIEWER.trim(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prompt_carries_the_skill_without_frontmatter_and_both_references() {
        let hub = HubCli {
            exe: "/opt/my tools/drover".into(),
            socket: "/state dir/hub.sock".into(),
        };
        let prompt = prompt(&hub, "map-1", "/repo/.scratch/effort/map.md");
        assert!(prompt.contains("ID map-1 (source /repo/.scratch/effort/map.md)"));
        assert!(prompt
            .contains("'/opt/my tools/drover' wayfinder --socket '/state dir/hub.sock' map-1 N"));
        assert!(!prompt.contains("disable-model-invocation"));
        assert!(prompt.contains("## What the invocation authorizes"));
        assert!(prompt.contains("# Worker rules"));
        assert!(prompt.contains("# Reviewer brief"));
        crate::workflow::validate_prompt_text(&prompt, "commander prompt").unwrap();
    }

    #[test]
    fn the_prompt_fits_the_task_limit_with_the_longest_paths() {
        let long = |name: &str| format!("/{}/{name}", "d".repeat(1024));
        let hub = HubCli {
            exe: long("drover").into(),
            socket: long("hub.sock").into(),
        };
        let prompt = prompt(&hub, &"a".repeat(32), &long("map.md"));
        assert!(
            prompt.chars().count() <= crate::state::MAX_TASK_PROMPT,
            "{} characters",
            prompt.chars().count()
        );
    }
}
