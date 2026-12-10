//! `registry.toml`: the owner's projects, workstreams and workflows.
//!
//! The file is hand-editable. Loading is strict: unknown keys, a missing or
//! duplicate `id` fail with the file, line and reason, and ids are never
//! generated. Saving edits the existing document in place through `toml_edit`,
//! so comments and ordering survive; it never rewrites through serde. Entry
//! order in the file is rank order. The hub never rewrites a file it could not
//! parse.
use crate::state::{AgentKind, Priority, Project, Workstream};
use crate::workflow::{Workflow, WorkflowFields};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use toml_edit::{DocumentMut, Item, Table, Value};

pub const FILE_NAME: &str = "registry.toml";

/// Keys the registry reserves for later features. They are accepted and kept
/// untouched.
const RESERVED: [&str; 3] = ["jobs", "web_tunnel", "ledger_backup"];

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Registry {
    pub projects: Vec<Project>,
    pub workstreams: Vec<Workstream>,
    pub workflows: Vec<Workflow>,
    /// Auto-close preferences written on the entries, by id. Settings owns them.
    pub project_auto_close: BTreeMap<String, bool>,
    pub workstream_auto_close: BTreeMap<String, bool>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectRecord {
    id: String,
    name: String,
    #[serde(default)]
    slug: String,
    #[serde(default)]
    priority: Priority,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    archive: Option<crate::lifecycle::Archive>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_host: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    checkouts: BTreeMap<String, String>,
    #[serde(default)]
    created: u64,
    #[serde(default, skip_serializing)]
    auto_close: Option<bool>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkstreamRecord {
    id: String,
    project_id: String,
    name: String,
    #[serde(default)]
    slug: String,
    #[serde(default)]
    priority: Priority,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    archive: Option<crate::lifecycle::Archive>,
    #[serde(default)]
    created: u64,
    #[serde(default, skip_serializing)]
    auto_close: Option<bool>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkflowRecord {
    id: String,
    project_id: String,
    revision: u64,
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent_kind: Option<AgentKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cli: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    host: Option<String>,
    instructions: String,
}

/// Which top-level array a record lives in, and the keys Drover owns in it.
/// Other keys in an existing entry (`auto_close`, owner annotations that
/// parse) are left exactly as written.
const SECTIONS: [(&str, &[&str]); 3] = [
    (
        "projects",
        &[
            "id",
            "name",
            "slug",
            "priority",
            "archive",
            "default_host",
            "checkouts",
            "created",
        ],
    ),
    (
        "workstreams",
        &[
            "id",
            "project_id",
            "name",
            "slug",
            "priority",
            "archive",
            "created",
        ],
    ),
    (
        "workflows",
        &[
            "id",
            "project_id",
            "revision",
            "name",
            "agent_kind",
            "cli",
            "model",
            "host",
            "instructions",
        ],
    ),
];

pub(crate) fn line_of(text: &str, offset: usize) -> usize {
    text[..offset.min(text.len())].matches('\n').count() + 1
}

pub(crate) fn failure(
    path: &Path,
    text: &str,
    span: Option<std::ops::Range<usize>>,
    reason: &str,
) -> anyhow::Error {
    match span {
        Some(span) => anyhow::anyhow!("{}:{}: {reason}", path.display(), line_of(text, span.start)),
        None => anyhow::anyhow!("{}: {reason}", path.display()),
    }
}

#[cfg(test)]
thread_local! {
    /// Calls to `parse` on this thread.
    pub(crate) static PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Parse `text`. Every failure names the file and, where known, the line.
pub fn parse(path: &Path, text: &str) -> Result<Registry> {
    #[cfg(test)]
    PARSES.with(|n| n.set(n.get() + 1));
    let document =
        toml_edit::Document::parse(text).map_err(|e| failure(path, text, e.span(), e.message()))?;
    let root = document.as_table();
    for (key, item) in root.iter() {
        let known = SECTIONS.iter().any(|(name, _)| *name == key) || RESERVED.contains(&key);
        if !known {
            let span = root.key(key).and_then(|k| k.span()).or_else(|| item.span());
            return Err(failure(path, text, span, &format!("unknown key `{key}`")));
        }
    }
    let mut registry = Registry::default();
    let mut seen = BTreeSet::new();
    for (name, _) in SECTIONS {
        let Some(item) = root.get(name) else { continue };
        let Some(tables) = item.as_array_of_tables() else {
            return Err(failure(
                path,
                text,
                item.span(),
                &format!("`{name}` must be an array of tables (`[[{name}]]`)"),
            ));
        };
        for table in tables.iter() {
            let span = table.span();
            match table.get("id") {
                None => {
                    return Err(failure(
                        path,
                        text,
                        span,
                        &format!("a `{name}` entry has no `id`; ids are never generated"),
                    ))
                }
                Some(id) => {
                    let Some(id) = id.as_str().filter(|id| !id.trim().is_empty()) else {
                        return Err(failure(
                            path,
                            text,
                            id.span(),
                            "`id` must be a non-empty string",
                        ));
                    };
                    if !seen.insert((name, id.to_string())) {
                        return Err(failure(
                            path,
                            text,
                            span,
                            &format!("duplicate {name} id `{id}`"),
                        ));
                    }
                }
            }
            let one = table.to_string();
            let reason = |e: toml_edit::de::Error| {
                // Spans are relative to the single table; report the entry's line.
                let inner = e.span().map_or(0, |s| line_of(&one, s.start));
                let base = span.as_ref().map_or(0, |s| line_of(text, s.start));
                anyhow::anyhow!("{}:{}: {}", path.display(), base + inner, e.message())
            };
            match name {
                "projects" => {
                    let r: ProjectRecord = toml_edit::de::from_str(&one).map_err(reason)?;
                    if let Some(on) = r.auto_close {
                        registry.project_auto_close.insert(r.id.clone(), on);
                    }
                    registry.projects.push(Project {
                        archive: r.archive,
                        default_host: r.default_host,
                        checkouts: r.checkouts,
                        id: r.id,
                        name: r.name,
                        slug: r.slug,
                        created_ms: r.created,
                        priority: r.priority,
                    });
                }
                "workstreams" => {
                    let r: WorkstreamRecord = toml_edit::de::from_str(&one).map_err(reason)?;
                    if let Some(on) = r.auto_close {
                        registry.workstream_auto_close.insert(r.id.clone(), on);
                    }
                    registry.workstreams.push(Workstream {
                        archive: r.archive,
                        id: r.id,
                        project_id: r.project_id,
                        name: r.name,
                        slug: r.slug,
                        created_ms: r.created,
                        priority: r.priority,
                    });
                }
                _ => {
                    let r: WorkflowRecord = toml_edit::de::from_str(&one).map_err(reason)?;
                    registry.workflows.push(Workflow {
                        id: r.id,
                        project_id: r.project_id,
                        revision: r.revision,
                        fields: WorkflowFields {
                            agent_kind: r.agent_kind,
                            name: r.name,
                            instructions: r.instructions,
                            cli: r.cli,
                            model: r.model,
                            host: r.host,
                        },
                    });
                }
            }
        }
    }
    Ok(registry)
}

/// Read `path` if it exists. `None` means no registry file.
pub fn load(path: &Path) -> Result<Option<(Registry, String)>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let registry = parse(path, &text)?;
    Ok(Some((registry, text)))
}

pub(crate) fn record_table<T: Serialize>(record: &T) -> Result<Table> {
    Ok(toml_edit::ser::to_document(record)?.into_table())
}

pub(crate) fn bare(value: &Value) -> String {
    value.clone().decorated("", "").to_string()
}

/// Make `table` hold `wanted`'s values for the keys Drover owns, in place.
/// A key missing from a hand-written table is not added back when `wanted`
/// holds its default (`defaults` is `(key, value text)` pairs).
pub(crate) fn merge_table(
    table: &mut Table,
    wanted: &Table,
    owned: &[&str],
    defaults: &[(&str, &str)],
) {
    for key in owned {
        match (wanted.get(key), table.get(key)) {
            (Some(new), Some(old)) => {
                if let (Some(new), Some(old)) = (new.as_value(), old.as_value()) {
                    if bare(new) == bare(old) {
                        continue;
                    }
                    let mut replacement = new.clone();
                    *replacement.decor_mut() = old.decor().clone();
                    table.insert(key, Item::Value(replacement));
                } else if new.to_string().trim() != old.to_string().trim() {
                    table.insert(key, new.clone());
                }
            }
            (Some(new), None) => {
                let default = new
                    .as_value()
                    .map(bare)
                    .is_some_and(|v| defaults.contains(&(*key, v.as_str())));
                if !default {
                    table.insert(key, new.clone());
                }
            }
            (None, Some(_)) => {
                table.remove(key);
            }
            (None, None) => {}
        }
    }
}

pub(crate) fn id_of(table: &Table) -> Option<String> {
    table.get("id")?.as_str().map(str::to_string)
}

#[cfg(test)]
thread_local! {
    /// How many times `render` ran on this thread, for tests of the skip.
    pub(crate) static RENDERS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The text of `existing` with `registry` applied. Entries are matched by id;
/// each keeps its comments and any keys Drover does not own. Order follows
/// `registry`. With no existing text, a fresh file is produced.
pub fn render(existing: Option<&str>, registry: &Registry) -> Result<String> {
    #[cfg(test)]
    RENDERS.with(|n| n.set(n.get() + 1));
    let mut document: DocumentMut = existing
        .unwrap_or("")
        .parse()
        .context("registry.toml does not parse")?;
    let sections: [(&str, Vec<Table>); 3] = [
        (
            "projects",
            registry
                .projects
                .iter()
                .map(|p| {
                    record_table(&ProjectRecord {
                        id: p.id.clone(),
                        name: p.name.clone(),
                        slug: p.slug.clone(),
                        priority: p.priority,
                        archive: p.archive.clone(),
                        default_host: p.default_host.clone(),
                        checkouts: p.checkouts.clone(),
                        created: p.created_ms,
                        auto_close: None,
                    })
                })
                .collect::<Result<_>>()?,
        ),
        (
            "workstreams",
            registry
                .workstreams
                .iter()
                .map(|w| {
                    record_table(&WorkstreamRecord {
                        id: w.id.clone(),
                        project_id: w.project_id.clone(),
                        name: w.name.clone(),
                        slug: w.slug.clone(),
                        priority: w.priority,
                        archive: w.archive.clone(),
                        created: w.created_ms,
                        auto_close: None,
                    })
                })
                .collect::<Result<_>>()?,
        ),
        (
            "workflows",
            registry
                .workflows
                .iter()
                .map(|w| {
                    record_table(&WorkflowRecord {
                        id: w.id.clone(),
                        project_id: w.project_id.clone(),
                        revision: w.revision,
                        name: w.fields.name.clone(),
                        agent_kind: w.fields.agent_kind,
                        cli: w.fields.cli.clone(),
                        model: w.fields.model.clone(),
                        host: w.fields.host.clone(),
                        instructions: w.fields.instructions.clone(),
                    })
                })
                .collect::<Result<_>>()?,
        ),
    ];
    for ((name, owned), (_, wanted)) in SECTIONS.iter().zip(sections) {
        if wanted.is_empty() && document.get(name).is_none() {
            continue;
        }
        rebuild_array(&mut document, name, wanted, owned, REGISTRY_DEFAULTS)?;
    }
    Ok(document.to_string())
}

const REGISTRY_DEFAULTS: &[(&str, &str)] =
    &[("slug", "\"\""), ("priority", "\"next\""), ("created", "0")];

/// Replace the array of tables `name` with `wanted`, matched by `id`. Each
/// existing entry keeps its comments and unowned keys; order follows `wanted`.
pub(crate) fn rebuild_array(
    document: &mut DocumentMut,
    name: &str,
    wanted: Vec<Table>,
    owned: &[&str],
    defaults: &[(&str, &str)],
) -> Result<()> {
    let mut old: BTreeMap<String, Table> = BTreeMap::new();
    if let Some(existing) = document
        .get_mut(name)
        .and_then(Item::as_array_of_tables_mut)
    {
        while !existing.is_empty() {
            let table = existing.remove(0);
            if let Some(id) = id_of(&table) {
                old.insert(id, table);
            }
        }
    } else if document.get(name).is_some() {
        bail!("`{name}` is not an array of tables");
    } else {
        document.insert(name, Item::ArrayOfTables(Default::default()));
    }
    let rebuilt = document
        .get_mut(name)
        .and_then(Item::as_array_of_tables_mut)
        .context("section vanished")?;
    for new in wanted {
        let id = id_of(&new).context("a record has no id")?;
        let mut table = old.remove(&id).unwrap_or_default();
        merge_table(&mut table, &new, owned, defaults);
        // Parsed tables keep their old document position; emit in our order.
        table.set_position(None);
        rebuilt.push(table);
    }
    Ok(())
}

/// `text` with `auto_close` set on the entries named in the maps and removed
/// from every other entry. Nothing else in the file changes.
pub fn set_auto_close(
    text: &str,
    projects: &BTreeMap<String, bool>,
    workstreams: &BTreeMap<String, bool>,
) -> Result<String> {
    let mut document: DocumentMut = text.parse().context("registry.toml does not parse")?;
    for (name, wanted) in [("projects", projects), ("workstreams", workstreams)] {
        let Some(tables) = document
            .get_mut(name)
            .and_then(Item::as_array_of_tables_mut)
        else {
            continue;
        };
        for table in tables.iter_mut() {
            let wanted = id_of(table).and_then(|id| wanted.get(&id).copied());
            match (wanted, table.get("auto_close").and_then(Item::as_bool)) {
                (Some(new), Some(old)) if new == old => {}
                (Some(new), Some(_)) => {
                    let decor = table["auto_close"].as_value().map(|v| v.decor().clone());
                    let mut value = Value::from(new);
                    if let Some(decor) = decor {
                        *value.decor_mut() = decor;
                    }
                    table.insert("auto_close", Item::Value(value));
                }
                (Some(new), None) => {
                    table.insert("auto_close", toml_edit::value(new));
                }
                (None, Some(_)) => {
                    table.remove("auto_close");
                }
                (None, None) => {}
            }
        }
    }
    Ok(document.to_string())
}

/// Create `path` for a hub that starts without a registry: it takes the
/// projects, workstreams and workflows an existing `state.json` holds (none on
/// a fresh install), so that from now on they live in owner data and not in
/// disposable machine state. An unreadable `state.json` imports nothing; the
/// store reports it when it opens.
pub fn create_initial(path: &Path, state_path: &Path) -> Result<()> {
    let mut registry = Registry::default();
    if let Some(map) = std::fs::read(state_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
    {
        let list = |key: &str| map.get(key).cloned().unwrap_or(serde_json::json!([]));
        registry.projects = serde_json::from_value(list("projects")).unwrap_or_default();
        registry.workstreams = serde_json::from_value(list("workstreams")).unwrap_or_default();
        registry.workflows = serde_json::from_value(list("workflows")).unwrap_or_default();
    }
    let text = render(None, &registry)?;
    crate::durable::replace(
        path,
        text.as_bytes(),
        crate::durable::Temp::Fixed("toml.tmp"),
    )?
    .require_synced()
}

/// The registry file shared by the store (entries) and settings (auto-close):
/// the path and the exact text last read or written.
#[derive(Clone)]
pub struct RegistryHandle(std::sync::Arc<std::sync::Mutex<RegistryFile>>);

impl std::fmt::Debug for RegistryHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RegistryHandle")
    }
}

pub struct RegistryFile {
    pub path: std::path::PathBuf,
    pub text: String,
}

impl RegistryHandle {
    /// Load `path` if it exists. A file that does not parse is an error.
    pub fn open(path: &Path) -> Result<Option<(Self, Registry)>> {
        Ok(load(path)?.map(|(registry, text)| {
            let file = RegistryFile {
                path: path.to_path_buf(),
                text,
            };
            (
                Self(std::sync::Arc::new(std::sync::Mutex::new(file))),
                registry,
            )
        }))
    }
    pub fn lock(&self) -> std::sync::MutexGuard<'_, RegistryFile> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Result<Registry> {
        parse(Path::new("registry.toml"), text)
    }

    #[test]
    fn missing_id_names_the_line() {
        let error = at("[[projects]]\nid = \"p1\"\nname = \"A\"\n\n[[projects]]\nname = \"B\"\n")
            .unwrap_err();
        let text = format!("{error:#}");
        assert!(text.contains("registry.toml:5"), "{text}");
        assert!(text.contains("no `id`"), "{text}");
    }

    #[test]
    fn duplicate_id_names_the_second_entry() {
        let error = at(
            "[[projects]]\nid = \"p1\"\nname = \"A\"\n\n[[projects]]\nid = \"p1\"\nname = \"B\"\n",
        )
        .unwrap_err();
        let text = format!("{error:#}");
        assert!(text.contains("registry.toml:5"), "{text}");
        assert!(text.contains("duplicate projects id `p1`"), "{text}");
    }

    #[test]
    fn unknown_keys_are_errors_but_reserved_names_are_kept() {
        let error = at("[[projects]]\nid = \"p1\"\nname = \"A\"\ncolour = \"red\"\n").unwrap_err();
        let text = format!("{error:#}");
        assert!(text.contains("registry.toml:"), "{text}");
        assert!(text.contains("colour"), "{text}");
        let typo = at("[[project]]\nid = \"p1\"\n").unwrap_err();
        assert!(format!("{typo:#}").contains("unknown key `project`"));
        let kept = "[jobs]\nnightly = true\n\n[[projects]]\nid = \"p1\"\nname = \"A\"\n";
        let registry = at(kept).unwrap();
        assert_eq!(render(Some(kept), &registry).unwrap(), kept);
    }

    #[test]
    fn a_bad_value_names_its_own_line() {
        let error = at("[[projects]]\nid = \"p1\"\nname = \"A\"\ncreated = \"x\"\n").unwrap_err();
        assert!(
            format!("{error:#}").contains("registry.toml:4"),
            "{error:#}"
        );
    }

    #[test]
    fn syntax_errors_name_the_line() {
        let error = at("[[projects]]\nid = \"p1\"\nname = \n").unwrap_err();
        assert!(
            format!("{error:#}").contains("registry.toml:3"),
            "{error:#}"
        );
    }

    #[test]
    fn an_unchanged_registry_round_trips_byte_identical() {
        let text = "# my projects\n[[projects]]  # first\nid = \"p1\"\nname = \"A\"   # shown\nslug = \"a\"\npriority = \"now\"\ncreated = 5\n";
        let registry = at(text).unwrap();
        assert_eq!(render(Some(text), &registry).unwrap(), text);
    }

    #[test]
    fn saving_keeps_comments_order_and_unowned_keys() {
        let text = "# my projects\n[[projects]]\nid = \"p1\"\nname = \"A\"   # shown\nslug = \"a\"\nauto_close = true\n\n# second\n[[projects]]\nid = \"p2\"\nname = \"B\"\nslug = \"b\"\n";
        let mut registry = at(text).unwrap();
        registry.projects[0].name = "Alpha".into();
        let saved = render(Some(text), &registry).unwrap();
        assert!(saved.contains("name = \"Alpha\"   # shown"), "{saved}");
        assert!(saved.contains("auto_close = true"), "{saved}");
        assert!(saved.contains("# second\n[[projects]]"), "{saved}");
        registry.projects.swap(0, 1);
        let moved = render(Some(&saved), &registry).unwrap();
        assert!(
            moved.find("p2").unwrap() < moved.find("p1").unwrap(),
            "{moved}"
        );
        assert!(moved.contains("# second"), "{moved}");
        assert_eq!(at(&moved).unwrap(), registry);
    }
}
