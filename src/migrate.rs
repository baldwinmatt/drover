//! Migration of the legacy one-directory layout to the three tiers
//! ([ADR 0008](../docs/adr/0008-doctor-migrates-the-legacy-layout.md)).
//!
//! Run by `drover doctor --fix --yes`. The steps copy and convert, verify by
//! size and by parsing with the startup validation, and only then retire the
//! legacy directory. Any failure removes what was created in the new tiers and
//! leaves the legacy files as they were. Nothing here deletes legacy data.
use crate::paths::Layout;
use crate::registry::Registry;
use anyhow::{bail, ensure, Context, Result};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// Files the migration converts itself; everything else in the legacy
/// directory is runtime state and is copied to the state tier.
const CONVERTED: [&str; 3] = ["config.json", "state.json", "ledger.jsonl"];

/// What doctor tells the owner when it finds a legacy layout.
pub fn detail(legacy: &Path, present: &[&str]) -> String {
    format!(
        "Legacy one-directory layout: {} holds {}. The hub will not start on it. Run `drover doctor --fix --yes` to migrate it to the config, state and share tiers (add `--dry-run` to see the steps)",
        legacy.display(),
        present.join(", ")
    )
}

/// The steps, as printed for `--dry-run` and before a real run.
pub fn steps(legacy: &Path, layout: &Layout, present: &[&str]) -> Vec<String> {
    let mut steps = vec![format!(
        "create {}, {} and {} (mode 0700)",
        layout.config.display(),
        layout.state.display(),
        layout.share.display()
    )];
    if present.contains(&"config.json") {
        steps.push(format!(
            "split config.json into {} and {}",
            layout.config.join(crate::settings::CONFIG_TOML).display(),
            layout.config.join(crate::settings::SETTINGS_TOML).display()
        ));
    }
    steps.push(format!(
        "write {} from the projects, workstreams, workflows and auto-close preferences",
        layout.registry_file().display()
    ));
    if present.contains(&"state.json") {
        steps.push(format!(
            "copy state.json (without the registry records) to {}",
            layout.state_file().display()
        ));
    }
    steps.push(format!(
        "copy runtime files (auth token, MCP configs) to {}",
        layout.state.display()
    ));
    if present.contains(&"ledger.jsonl") {
        steps.push(format!(
            "copy ledger.jsonl to {}, adding tombstones for earlier deletions",
            layout.ledger_file().display()
        ));
    }
    steps.push("verify sizes and parse every written file with startup validation".into());
    steps.push(format!(
        "retire {} as {} with a MIGRATED.txt pointer (never deleted)",
        legacy.display(),
        retired_name(legacy, "<date>")
    ));
    steps
}

fn retired_name(legacy: &Path, date: &str) -> String {
    let name = legacy
        .file_name()
        .map_or("drover-data".into(), |n| n.to_string_lossy().into_owned());
    format!("{name}.migrated-{date}")
}

/// Why the migration must not run now, if so. A preview: it takes the lock
/// and releases it again, so only [`migrate`] keeps a hub out.
pub fn blocker(legacy: &Path, layout: &Layout) -> Option<String> {
    acquire(legacy, layout).err()
}

/// Take the legacy hub lock, creating `hub.lock` when the directory has never
/// run a hub, then check the service. Fails with the reason the migration must
/// not run: a hub holds the lock, or a service is still installed under the
/// legacy directory's label. The caller holds the returned lock until done.
fn acquire(legacy: &Path, layout: &Layout) -> Result<std::fs::File, String> {
    let held = crate::startup::lock_hub(legacy).map_err(|error| {
        format!(
            "a hub holds the legacy lock in {}: {error:#}. Stop it, then run this again",
            legacy.display()
        )
    })?;
    let canonical = std::fs::canonicalize(legacy).unwrap_or_else(|_| legacy.to_path_buf());
    match crate::service::installation(&Layout::standalone(&canonical)) {
        Ok(None) => Ok(held),
        Ok(Some(_)) | Err(_) => {
            let flag = |dir: &Path| {
                format!(
                    " --state-dir {}",
                    crate::cli_auth::quote(&dir.to_string_lossy())
                )
            };
            let new_flag = if layout.state.starts_with(legacy) {
                flag(legacy)
            } else {
                String::new()
            };
            Err(format!(
                "a native service is installed under the legacy label. Doctor never stops anything; stop and remove it first, then reinstall it after the migration:\n  drover service uninstall{}\n  drover service install{}",
                flag(legacy),
                new_flag
            ))
        }
    }
}

/// Tracks what the migration created so a failure can remove exactly that.
#[derive(Default)]
struct Created(Vec<PathBuf>);

impl Created {
    fn dir(&mut self, path: &Path) -> Result<()> {
        let mut missing = Vec::new();
        let mut at = path;
        while !at.exists() {
            missing.push(at.to_path_buf());
            match at.parent() {
                Some(parent) => at = parent,
                None => break,
            }
        }
        for dir in missing.into_iter().rev() {
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&dir)
                .with_context(|| format!("creating {}", dir.display()))?;
            self.0.push(dir);
        }
        Ok(())
    }
    fn file(&mut self, path: &Path, bytes: &[u8]) -> Result<()> {
        ensure!(
            !path.exists(),
            "{} already exists; refusing to overwrite it",
            path.display()
        );
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("creating {}", path.display()))?;
        self.0.push(path.to_path_buf());
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    }
    fn copy_tree(&mut self, from: &Path, to: &Path) -> Result<()> {
        let metadata = std::fs::symlink_metadata(from)?;
        if metadata.is_dir() {
            self.dir(to)?;
            for entry in std::fs::read_dir(from)? {
                let entry = entry?;
                self.copy_tree(&entry.path(), &to.join(entry.file_name()))?;
            }
        } else if metadata.is_file() {
            self.file(to, &std::fs::read(from)?)?;
        }
        // Sockets, links and devices are not state a new hub can reuse.
        Ok(())
    }
    /// Remove everything created, newest first. Legacy files are never touched.
    fn undo(&self) {
        for path in self.0.iter().rev() {
            if path.is_dir() {
                let _ = std::fs::remove_dir(path);
            } else {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

/// An earlier backup beside or inside an override root, or its pointer. These
/// are never migrated, and a later retire leaves them where they are.
fn is_backup(legacy: &Path, name: &str) -> bool {
    let stem = retired_name(legacy, "");
    name == "MIGRATED.txt" || name.starts_with(&stem)
}

fn is_runtime(legacy: &Path, name: &str) -> bool {
    // Sockets and locks are recreated by the hub; temp files are leftovers.
    !(CONVERTED.contains(&name)
        || is_backup(legacy, name)
        || name.ends_with(".sock")
        || name.ends_with(".lock")
        || name.ends_with(".tmp"))
}

/// Run the migration. `date` names the retired directory. Returns the
/// directory the legacy files were retired to.
pub fn migrate(legacy: &Path, layout: &Layout, date: &str) -> Result<PathBuf> {
    migrate_with(legacy, layout, date, &mut || {})
}

/// `migrate`, calling `before_retire` after verification and before the
/// retire step (a test seam for what is held at that point).
fn migrate_with(
    legacy: &Path,
    layout: &Layout,
    date: &str,
    before_retire: &mut dyn FnMut(),
) -> Result<PathBuf> {
    ensure!(
        !layout.legacy_files(legacy).is_empty(),
        "no legacy layout to migrate"
    );
    // Held through convert, verify and retire (the flock follows the open file
    // across the directory rename), so no hub starts mid-migration.
    let _lock = acquire(legacy, layout).map_err(anyhow::Error::msg)?;
    // Re-check under the lock: the layout may have changed since the look above.
    ensure!(
        !layout.legacy_files(legacy).is_empty(),
        "no legacy layout to migrate"
    );
    let mut created = Created::default();
    match convert(legacy, layout, &mut created).and_then(|()| verify(legacy, layout)) {
        Ok(()) => {}
        Err(error) => {
            created.undo();
            return Err(error.context("migration failed; the new tiers were cleaned up and the legacy files are untouched"));
        }
    }
    before_retire();
    // The last step: retire the legacy files. Everything above only copied.
    match retire(legacy, layout, date) {
        Ok(retired) => Ok(retired),
        Err(error) => {
            created.undo();
            Err(error.context(
                "migration failed while retiring the legacy files; the new tiers were cleaned up",
            ))
        }
    }
}

fn convert(legacy: &Path, layout: &Layout, created: &mut Created) -> Result<()> {
    for tier in [&layout.config, &layout.state, &layout.share] {
        created.dir(tier)?;
    }
    let config = match std::fs::read(legacy.join("config.json")) {
        Ok(bytes) => Some(
            serde_json::from_slice::<crate::settings::Document>(&bytes)
                .context("reading config.json")?
                .config,
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).context("reading config.json"),
    };
    let mut state: Option<serde_json::Map<String, serde_json::Value>> =
        match std::fs::read(legacy.join("state.json")) {
            Ok(bytes) => match serde_json::from_slice(&bytes).context("reading state.json")? {
                serde_json::Value::Object(map) => Some(map),
                _ => bail!("state.json is not a JSON object"),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e).context("reading state.json"),
        };
    // Registry records leave state.json; the registry becomes their only home.
    let mut registry = Registry::default();
    let mut deleted: std::collections::BTreeSet<String> = Default::default();
    if let Some(map) = &mut state {
        let take = |map: &mut serde_json::Map<String, serde_json::Value>, key: &str| {
            map.remove(key).unwrap_or(serde_json::Value::Null)
        };
        let list = |value: serde_json::Value| -> serde_json::Value {
            if value.is_null() {
                serde_json::json!([])
            } else {
                value
            }
        };
        registry.projects = serde_json::from_value(list(take(map, "projects")))
            .context("reading projects from state.json")?;
        registry.workstreams = serde_json::from_value(list(take(map, "workstreams")))
            .context("reading workstreams from state.json")?;
        registry.workflows = serde_json::from_value(list(take(map, "workflows")))
            .context("reading workflows from state.json")?;
        if let Some(ids) = map.remove("ledger_deleted") {
            deleted = serde_json::from_value(ids).context("reading ledger_deleted")?;
        }
        map.remove("ledger_pending_purges");
    }
    let mut registry_text = crate::registry::render(None, &registry)?;
    if let Some(config) = &config {
        registry_text = crate::registry::set_auto_close(
            &registry_text,
            &config.project_auto_close,
            &config.workstream_auto_close,
        )?;
        // The registry tier always exists after a migration, so entries made
        // later land in owner data, never in disposable state.
        let mut owner = config.clone();
        owner.project_auto_close.clear();
        owner.workstream_auto_close.clear();
        created.file(
            &layout.config.join(crate::settings::CONFIG_TOML),
            crate::settings::render_config_toml("", &owner)?.as_bytes(),
        )?;
        created.file(
            &layout.config.join(crate::settings::SETTINGS_TOML),
            crate::settings::render_settings_toml("", &owner.defaults)?.as_bytes(),
        )?;
    }
    created.file(&layout.registry_file(), registry_text.as_bytes())?;
    if let Some(map) = state {
        created.file(
            &layout.state_file(),
            &serde_json::to_vec_pretty(&serde_json::Value::Object(map))?,
        )?;
    }
    for entry in std::fs::read_dir(legacy)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        // An override root holds its own tiers; they are not legacy files.
        if [&layout.config, &layout.state, &layout.share]
            .iter()
            .any(|tier| {
                tier.parent() == Some(legacy) && tier.file_name() == Some(&entry.file_name())
            })
        {
            continue;
        }
        if is_runtime(legacy, &name) {
            created.copy_tree(&entry.path(), &layout.state.join(&name))?;
        }
    }
    if legacy.join("ledger.jsonl").is_file() {
        created.file(
            &layout.ledger_file(),
            &std::fs::read(legacy.join("ledger.jsonl"))?,
        )?;
        let copied = std::fs::metadata(layout.ledger_file())?.len();
        let original = std::fs::metadata(legacy.join("ledger.jsonl"))?.len();
        ensure!(
            copied == original,
            "ledger.jsonl copy has {copied} bytes, expected {original}"
        );
    }
    if !deleted.is_empty() {
        crate::ledger::tombstone(&layout.ledger_file(), &deleted)
            .context("writing tombstones for earlier deletions")?;
        if !created.0.contains(&layout.ledger_file()) {
            created.0.push(layout.ledger_file());
        }
    }
    Ok(())
}

/// Parse every written file with the startup validation.
fn verify(legacy: &Path, layout: &Layout) -> Result<()> {
    let registry = crate::registry::RegistryHandle::open(&layout.registry_file())?;
    crate::settings::Settings::open_in(
        &layout.config,
        &layout.state,
        Default::default(),
        registry
            .as_ref()
            .map(|(handle, parsed)| (handle.clone(), parsed)),
    )
    .context("verifying the converted configuration")?;
    if layout.state_file().exists() {
        let bytes = std::fs::read(layout.state_file())?;
        serde_json::from_slice::<crate::state::StateData>(&bytes)
            .context("verifying the copied state.json")?;
    }
    let ledger = layout.ledger_file();
    if ledger.exists() {
        let copied = crate::ledger::read_with_count(&ledger)?;
        let original = crate::ledger::read_with_count(&legacy.join("ledger.jsonl"))?;
        ensure!(
            copied.skipped_records == original.skipped_records,
            "the copied ledger does not parse like the original"
        );
    }
    for entry in std::fs::read_dir(legacy)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let copied = layout.state.join(&name);
        // Not `Path::is_file`, which follows links that `copy_tree` skipped.
        if is_runtime(legacy, &name) && entry.file_type()?.is_file() {
            ensure!(
                std::fs::metadata(&copied)?.len() == entry.metadata()?.len(),
                "{} was not copied completely",
                copied.display()
            );
        }
    }
    Ok(())
}

/// Move the legacy files aside and leave a pointer. When the new tiers live
/// inside the legacy directory (an override root), its own files move into a
/// subdirectory instead; otherwise the directory is renamed.
fn retire(legacy: &Path, layout: &Layout, date: &str) -> Result<PathBuf> {
    let tiers_inside = [&layout.config, &layout.state, &layout.share]
        .iter()
        .any(|tier| tier.starts_with(legacy));
    let base = retired_name(legacy, date);
    let parent = if tiers_inside {
        legacy.to_path_buf()
    } else {
        legacy
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .to_path_buf()
    };
    let mut target = parent.join(&base);
    for n in 2.. {
        if !target.exists() {
            break;
        }
        target = parent.join(format!("{base}-{n}"));
    }
    if !tiers_inside {
        std::fs::rename(legacy, &target)?;
        // The move has happened: a failed sync must not undo the new tiers.
        if let Err(error) = crate::sync_parent(&target) {
            eprintln!("warning: could not sync {}: {error:#}", target.display());
        }
    } else {
        std::fs::DirBuilder::new().mode(0o700).create(&target)?;
        let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
        let result = (|| -> Result<()> {
            for entry in std::fs::read_dir(legacy)? {
                let entry = entry?;
                let from = entry.path();
                if is_backup(legacy, &entry.file_name().to_string_lossy())
                    || from == target
                    || [&layout.config, &layout.state, &layout.share]
                        .iter()
                        .any(|tier| **tier == from)
                {
                    continue;
                }
                let to = target.join(entry.file_name());
                std::fs::rename(&from, &to)?;
                moved.push((from, to));
            }
            Ok(())
        })();
        if let Err(error) = result {
            for (from, to) in moved.iter().rev() {
                let _ = std::fs::rename(to, from);
            }
            let _ = std::fs::remove_dir(&target);
            return Err(error);
        }
    }
    let note = format!(
        "These are the files Drover kept in one directory before it moved to three tiers.\nThey were migrated on {date} and are kept as your backup. Drover never deletes this directory.\n\nconfig (owner data): {}\nstate (machine state): {}\nshare (durable history): {}\n",
        layout.config.display(),
        layout.state.display(),
        layout.share.display()
    );
    // The pointer is a courtesy: the migration has already succeeded.
    if let Err(error) = std::fs::write(target.join("MIGRATED.txt"), note) {
        eprintln!("could not write MIGRATED.txt: {error}");
    }
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn legacy_dir() -> (tempfile::TempDir, PathBuf, Layout) {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join("drover-data");
        std::fs::create_dir(&legacy).unwrap();
        let tiers = Layout::override_root(&root.path().join("tiers"));
        (root, legacy, tiers)
    }

    fn seed(legacy: &Path) {
        let mut store = crate::state::Store::open(legacy.join("state.json")).unwrap();
        let project = store.create_project("Alpha").unwrap();
        store.create_workstream(&project.id, "Work").unwrap();
        let hidden = store.ledger_events().unwrap()[0].id.clone();
        drop(store);
        let mut json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(legacy.join("state.json")).unwrap()).unwrap();
        json["ledger_deleted"] = serde_json::json!([hidden]);
        std::fs::write(
            legacy.join("state.json"),
            serde_json::to_vec(&json).unwrap(),
        )
        .unwrap();
        let mut config = crate::settings::Config::default();
        config.defaults.agent_kind = crate::state::AgentKind::Research;
        config.project_auto_close.insert(project.id.clone(), true);
        let document = crate::settings::Document {
            revision: 3,
            config,
        };
        std::fs::write(
            legacy.join("config.json"),
            serde_json::to_vec(&document).unwrap(),
        )
        .unwrap();
        std::fs::write(legacy.join("auth-token"), "secret-token\n").unwrap();
        std::fs::create_dir(legacy.join("mcp")).unwrap();
        std::fs::write(legacy.join("mcp").join("run.json"), "{}").unwrap();
    }

    #[test]
    fn migration_splits_converts_copies_verifies_and_retires_the_legacy_files() {
        let (_root, legacy, layout) = legacy_dir();
        seed(&legacy);
        let ledger = std::fs::read(legacy.join("ledger.jsonl")).unwrap();
        let retired = migrate(&legacy, &layout, "2026-12-10").unwrap();
        assert!(retired.ends_with("drover-data.migrated-2026-12-10"));
        assert!(!legacy.exists(), "the legacy directory was renamed");
        assert!(retired.join("MIGRATED.txt").is_file());
        assert!(retired.join("state.json").is_file(), "kept as the backup");
        // Owner data.
        let registry = std::fs::read_to_string(layout.registry_file()).unwrap();
        assert!(registry.contains("name = \"Alpha\""), "{registry}");
        assert!(registry.contains("auto_close = true"), "{registry}");
        assert!(layout.config.join("config.toml").is_file());
        let settings = std::fs::read_to_string(layout.config.join("settings.toml")).unwrap();
        assert!(settings.contains("agent_kind = \"research\""), "{settings}");
        // Machine state keeps neither the registry records nor legacy deletions.
        let state: serde_json::Value =
            serde_json::from_slice(&std::fs::read(layout.state_file()).unwrap()).unwrap();
        for key in ["projects", "workstreams", "workflows", "ledger_deleted"] {
            assert!(state.get(key).is_none(), "{key}");
        }
        assert_eq!(
            std::fs::read_to_string(layout.state.join("auth-token")).unwrap(),
            "secret-token\n"
        );
        assert!(layout.state.join("mcp").join("run.json").is_file());
        // History: the old bytes plus a tombstone for the earlier deletion.
        let migrated = std::fs::read(layout.ledger_file()).unwrap();
        assert!(migrated.starts_with(&ledger));
        assert!(!crate::ledger::tombstones(&layout.ledger_file())
            .unwrap()
            .is_empty());
        // A fresh store reads it all back.
        let handle = crate::registry::RegistryHandle::open(&layout.registry_file()).unwrap();
        let store = crate::state::Store::open_full(layout.state_file(), handle, None).unwrap();
        assert_eq!(store.data.projects.len(), 1);
        assert_eq!(store.data.workstreams.len(), 1);
    }

    #[test]
    fn a_rerun_after_success_finds_nothing_to_do() {
        let (_root, legacy, layout) = legacy_dir();
        seed(&legacy);
        migrate(&legacy, &layout, "2026-12-10").unwrap();
        assert!(layout.legacy_files(&legacy).is_empty());
        assert!(migrate(&legacy, &layout, "2026-12-10").is_err());
    }

    #[test]
    fn a_failed_migration_removes_what_it_created_and_leaves_the_legacy_files() {
        let (_root, legacy, layout) = legacy_dir();
        seed(&legacy);
        // A config.json that cannot be converted fails after the tiers exist.
        std::fs::write(legacy.join("config.json"), "{ not json").unwrap();
        // Taking the hub lock may create an empty hub.lock; that is not a
        // legacy file and the hub recreates it anyway.
        let names = || {
            let mut names: Vec<_> = std::fs::read_dir(&legacy)
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .filter(|n| n != crate::state::HUB_LOCK)
                .collect();
            names.sort();
            names
        };
        let before = names();
        let error = migrate(&legacy, &layout, "2026-12-10").unwrap_err();
        assert!(format!("{error:#}").contains("untouched"), "{error:#}");
        assert!(!layout.config.exists() && !layout.state.exists() && !layout.share.exists());
        assert_eq!(names(), before);
        assert!(legacy.join("state.json").is_file());
    }

    #[test]
    fn a_hub_holding_the_legacy_lock_blocks_the_migration() {
        let (_root, legacy, layout) = legacy_dir();
        seed(&legacy);
        let _held = crate::startup::lock_hub(&legacy).unwrap();
        let reason = blocker(&legacy, &layout).unwrap();
        assert!(reason.contains("holds the legacy lock"), "{reason}");
        assert!(migrate(&legacy, &layout, "2026-12-10").is_err());
        assert!(legacy.join("state.json").is_file());
        assert!(!layout.state.exists());
    }

    #[test]
    fn an_override_root_retires_its_files_into_a_subdirectory() {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().to_path_buf();
        let layout = Layout::override_root(&legacy);
        seed(&legacy);
        let retired = migrate(&legacy, &layout, "2026-12-10").unwrap();
        assert!(retired.starts_with(&legacy));
        assert!(retired.join("state.json").is_file());
        assert!(retired.join("MIGRATED.txt").is_file());
        assert!(!legacy.join("state.json").exists());
        assert!(layout.state_file().is_file());
        assert!(layout.legacy_files(&legacy).is_empty());
    }

    #[test]
    fn a_symlink_in_the_legacy_directory_is_skipped_not_fatal() {
        let (root, legacy, layout) = legacy_dir();
        seed(&legacy);
        // A linked auth token is not copied (links are not state a new hub can
        // reuse), so the hub regenerates it; the migration must still succeed.
        std::fs::remove_file(legacy.join("auth-token")).unwrap();
        let target = root.path().join("real-token");
        std::fs::write(&target, "linked\n").unwrap();
        std::os::unix::fs::symlink(&target, legacy.join("auth-token")).unwrap();
        let retired = migrate(&legacy, &layout, "2026-12-10").unwrap();
        assert!(!layout.state.join("auth-token").exists());
        assert!(retired.join("auth-token").exists(), "kept in the backup");
        assert!(layout.state_file().is_file());
    }

    #[test]
    fn earlier_backups_and_the_pointer_in_an_override_root_are_not_migrated_or_nested() {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().to_path_buf();
        let layout = Layout::override_root(&legacy);
        seed(&legacy);
        let name = legacy.file_name().unwrap().to_string_lossy().into_owned();
        let old = legacy.join(format!("{name}.migrated-2026-12-01"));
        std::fs::create_dir(&old).unwrap();
        std::fs::write(old.join("state.json"), "{}").unwrap();
        std::fs::write(legacy.join("MIGRATED.txt"), "old pointer").unwrap();
        let retired = migrate(&legacy, &layout, "2026-12-10").unwrap();
        assert!(!layout.state.join("MIGRATED.txt").exists());
        assert!(!layout.state.join(old.file_name().unwrap()).exists());
        assert!(old.join("state.json").is_file(), "the old backup stays put");
        assert!(
            !retired.join(old.file_name().unwrap()).exists(),
            "not nested"
        );
        assert_eq!(
            std::fs::read_to_string(legacy.join("MIGRATED.txt")).unwrap(),
            "old pointer"
        );
        assert!(retired.join("MIGRATED.txt").is_file());
    }

    #[test]
    fn the_hub_lock_is_held_from_the_check_through_the_retire_and_taken_when_absent() {
        let (_root, legacy, layout) = legacy_dir();
        seed(&legacy);
        assert!(!legacy.join(crate::state::HUB_LOCK).exists());
        let mut checked = false;
        let retired = migrate_with(&legacy, &layout, "2026-12-10", &mut || {
            checked = true;
            assert!(
                crate::startup::lock_hub(&legacy).is_err(),
                "a hub could start between verify and retire"
            );
        })
        .unwrap();
        assert!(checked);
        // Released on return: the lock file moved with the retired directory.
        crate::startup::lock_hub(&retired).unwrap();
    }
}
