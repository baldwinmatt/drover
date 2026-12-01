//! Durable hub state, persisted as `state.json`.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const MAX_NAME: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Project {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Workstream {
    pub id: String,
    pub project_id: String,
    pub name: String,
}

/// `launching` → `running` | `failed` | `unknown`. `failed` means Drover
/// confirmed nothing started; `unknown` means a launch may have succeeded.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Launching,
    Running,
    Failed,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Run {
    /// Permanent Drover run ID.
    pub id: String,
    pub workstream_id: String,
    pub cli: String,
    pub cwd: String,
    pub status: RunStatus,
    /// Human-readable launch progress or failure detail.
    pub detail: String,
    pub herdr_session: String,
    /// Where the live instance was last seen. Locates, does not identify.
    pub pane_id: Option<String>,
    pub terminal_id: Option<String>,
    pub created_ms: u64,
    /// True when the owner adopted an already running pane.
    #[serde(default)]
    pub adopted: bool,
    /// Agent conversation seen when the run was adopted. A different session
    /// in the same pane is a different agent.
    #[serde(default)]
    pub agent_session: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct StateData {
    #[serde(default)]
    pub runs: Vec<Run>,
    #[serde(default)]
    pub projects: Vec<Project>,
    #[serde(default)]
    pub workstreams: Vec<Workstream>,
}

pub struct Store {
    path: PathBuf,
    pub data: StateData,
}

fn clean_name(raw: &str, what: &str) -> Result<String> {
    let name = raw.trim();
    if name.is_empty() {
        bail!("{what} name must not be empty");
    }
    if name.chars().count() > MAX_NAME {
        bail!("{what} name must be at most {MAX_NAME} characters");
    }
    Ok(name.to_string())
}

impl Store {
    /// Load `state.json` from `path`, or start empty if it does not exist.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let data = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("{} is not valid state JSON", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => StateData::default(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let mut store = Self { path, data };
        // A hub that died mid-launch cannot know how the launch ended.
        let mut dirty = false;
        for r in store
            .data
            .runs
            .iter_mut()
            .filter(|r| r.status == RunStatus::Launching)
        {
            r.status = RunStatus::Unknown;
            r.detail = "Launch outcome unknown: the hub stopped while launching".into();
            dirty = true;
        }
        if dirty {
            store.save()?;
        }
        Ok(store)
    }

    /// Write atomically: temp file in the same directory, fsync, rename.
    fn save(&self) -> Result<()> {
        use std::io::Write;
        let tmp = self.path.with_extension("json.tmp");
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&serde_json::to_vec_pretty(&self.data)?)?;
        f.sync_all()?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    pub fn has_workstream(&self, id: &str) -> bool {
        self.data.workstreams.iter().any(|w| w.id == id)
    }

    /// Record a new run in `launching` state.
    pub fn create_run(
        &mut self,
        workstream_id: &str,
        cli: &str,
        cwd: &str,
        herdr_session: &str,
    ) -> Result<Run> {
        if !self.data.workstreams.iter().any(|w| w.id == workstream_id) {
            bail!("unknown workstream {workstream_id}");
        }
        let run = Run {
            id: format!("run_{}", crate::random_hex(6)),
            workstream_id: workstream_id.to_string(),
            cli: cli.to_string(),
            cwd: cwd.to_string(),
            status: RunStatus::Launching,
            detail: "Creating a Herdr tab".into(),
            herdr_session: herdr_session.to_string(),
            pane_id: None,
            terminal_id: None,
            created_ms: now_ms(),
            adopted: false,
            agent_session: None,
        };
        self.data.runs.push(run.clone());
        if let Err(e) = self.save() {
            self.data.runs.pop();
            return Err(e);
        }
        Ok(run)
    }

    /// Record an adopted, already running agent as a `running` run.
    pub fn adopt_run(
        &mut self,
        workstream_id: &str,
        cli: &str,
        herdr_session: &str,
        pane: &crate::herdr::Pane,
    ) -> Result<Run> {
        let mut run = self.create_run(
            workstream_id,
            cli,
            pane.cwd.as_deref().unwrap_or(""),
            herdr_session,
        )?;
        let update = |r: &mut Run| {
            r.status = RunStatus::Running;
            r.detail = "Adopted a running pane".into();
            r.adopted = true;
            r.pane_id = Some(pane.pane_id.clone());
            r.terminal_id = pane.terminal_id.clone();
            r.agent_session = pane.agent_session.clone();
        };
        update(&mut run);
        // Persist in one step so a crash cannot leave a half-adopted `launching` run.
        let id = run.id.clone();
        self.update_run(&id, update)
    }

    /// Mutate a run and persist. The change is kept in memory even if the
    /// write fails, so the next successful save carries it.
    pub fn update_run(&mut self, id: &str, f: impl FnOnce(&mut Run)) -> Result<Run> {
        let r = self
            .data
            .runs
            .iter_mut()
            .find(|r| r.id == id)
            .with_context(|| format!("unknown run {id}"))?;
        f(r);
        let r = r.clone();
        self.save()?;
        Ok(r)
    }

    pub fn create_project(&mut self, name: &str) -> Result<Project> {
        let name = clean_name(name, "project")?;
        let p = Project {
            id: format!("prj_{}", crate::random_hex(6)),
            name,
        };
        self.data.projects.push(p.clone());
        if let Err(e) = self.save() {
            self.data.projects.pop();
            return Err(e);
        }
        Ok(p)
    }

    pub fn create_workstream(&mut self, project_id: &str, name: &str) -> Result<Workstream> {
        let name = clean_name(name, "workstream")?;
        if !self.data.projects.iter().any(|p| p.id == project_id) {
            bail!("unknown project {project_id}");
        }
        let w = Workstream {
            id: format!("ws_{}", crate::random_hex(6)),
            project_id: project_id.to_string(),
            name,
        };
        self.data.workstreams.push(w.clone());
        if let Err(e) = self.save() {
            self.data.workstreams.pop();
            return Err(e);
        }
        Ok(w)
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

pub fn state_path(dir: &Path) -> PathBuf {
    dir.join("state.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persists_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        let mut s = Store::open(&path).unwrap();
        let p = s.create_project("  Alpha ").unwrap();
        assert_eq!(p.name, "Alpha");
        let w = s.create_workstream(&p.id, "feature").unwrap();
        drop(s);
        let s = Store::open(&path).unwrap();
        assert_eq!(s.data.projects, vec![p]);
        assert_eq!(s.data.workstreams, vec![w]);
    }

    #[test]
    fn interrupted_launch_becomes_unknown_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        let mut s = Store::open(&path).unwrap();
        let p = s.create_project("A").unwrap();
        let w = s.create_workstream(&p.id, "w").unwrap();
        let r = s.create_run(&w.id, "claude", "/tmp", "demo").unwrap();
        assert_eq!(r.status, RunStatus::Launching);
        assert!(s.create_run("ws_nope", "claude", "/tmp", "demo").is_err());
        drop(s);
        let s = Store::open(&path).unwrap();
        assert_eq!(s.data.runs[0].id, r.id);
        assert_eq!(s.data.runs[0].status, RunStatus::Unknown);
        assert!(s.data.runs[0].detail.contains("unknown"));
    }

    #[test]
    fn rejects_bad_input() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(state_path(dir.path())).unwrap();
        assert!(s.create_project("   ").is_err());
        assert!(s.create_workstream("prj_missing", "x").is_err());
        assert!(s.data.projects.is_empty() && s.data.workstreams.is_empty());
    }

    #[test]
    fn corrupt_state_is_an_error_not_a_reset() {
        let dir = tempfile::tempdir().unwrap();
        let path = state_path(dir.path());
        std::fs::write(&path, b"{nope").unwrap();
        assert!(Store::open(&path).is_err());
    }
}
