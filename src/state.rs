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

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct StateData {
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
        Ok(Self { path, data })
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
