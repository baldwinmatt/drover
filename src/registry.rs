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
    /// Read so the key is accepted; the value is not used until settings move here.
    #[allow(dead_code)]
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
    /// Read so the key is accepted; the value is not used until settings move here.
    #[allow(dead_code)]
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

fn line_of(text: &str, offset: usize) -> usize {
    text[..offset.min(text.len())].matches('\n').count() + 1
}

fn failure(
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

/// Parse `text`. Every failure names the file and, where known, the line.
pub fn parse(path: &Path, text: &str) -> Result<Registry> {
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

fn record_table<T: Serialize>(record: &T) -> Result<Table> {
    Ok(toml_edit::ser::to_document(record)?.into_table())
}

fn bare(value: &Value) -> String {
    value.clone().decorated("", "").to_string()
}

/// Make `table` hold `wanted`'s values for the keys Drover owns, in place.
fn merge_table(table: &mut Table, wanted: &Table, owned: &[&str]) {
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
            // A hand-written entry may leave defaults out; do not add them back.
            (Some(new), None) => {
                let default = new.as_value().map(bare).is_some_and(|v| {
                    matches!(
                        (*key, v.as_str()),
                        ("slug", "\"\"") | ("priority", "\"next\"") | ("created", "0")
                    )
                });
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

fn id_of(table: &Table) -> Option<String> {
    table.get("id")?.as_str().map(str::to_string)
}

/// The text of `existing` with `registry` applied. Entries are matched by id;
/// each keeps its comments and any keys Drover does not own. Order follows
/// `registry`. With no existing text, a fresh file is produced.
pub fn render(existing: Option<&str>, registry: &Registry) -> Result<String> {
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
            .context("registry section vanished")?;
        for new in wanted {
            let id = id_of(&new).context("a registry record has no id")?;
            let mut table = old.remove(&id).unwrap_or_default();
            merge_table(&mut table, &new, owned);
            // Parsed tables keep their old document position; emit in our order.
            table.set_position(None);
            rebuilt.push(table);
        }
    }
    Ok(document.to_string())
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
