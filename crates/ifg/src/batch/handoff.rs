//! Extra local and live observations for a group's handoff view.
use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{json, Value};

use super::changes;
use super::compact::entries;
use super::observe::records::{Directory, Local};
use super::preflight::inputs::ObservedRepo;
use super::{snapshot, Snapshot};
use crate::error::AppError;

pub(crate) fn local_rows(
    dir: &Path,
    observed: &Snapshot,
    report: &Value,
) -> Result<Vec<Value>, AppError> {
    let directory = Directory::open(dir).map_err(|error| error.input("batch directory"))?;
    let local = Local::load(&directory, &observed.batch)?;
    let mut rows = Vec::new();
    for repo in &observed.batch.repos {
        let items: Vec<_> = observed
            .batch
            .items
            .iter()
            .filter(|item| item.repo == repo.id && observed.facts.contains_key(&item.id))
            .collect();
        if items.is_empty() {
            continue;
        }
        let bound = ObservedRepo::read(repo, &items, &local);
        let mut path_reads = BTreeMap::new();
        for item in items {
            let row = entries(&report["items"]).find(|row| row["id"] == item.id);
            let Some(row) = row else { continue };
            for dep in &item.dependencies {
                let target = observed
                    .batch
                    .items
                    .iter()
                    .find(|candidate| candidate.id == dep.item);
                let status = match target {
                    None => "missing_local_item",
                    Some(other) if item.task_id.is_none() || other.task_id.is_none() => {
                        "no_platform_mapping"
                    }
                    Some(other) if other.repo != item.repo => "cross_repository",
                    Some(other) => {
                        let facts = &observed.facts[&item.id];
                        if facts.dependencies["task_id"].as_str() != item.task_id.as_deref()
                            || facts.dependencies["status_source"] != "declared"
                            || !facts.dependencies["dependencies"].is_array()
                            || entries(&row["reasons"]).any(|r| {
                                matches!(
                                    r["code"].as_str(),
                                    Some(
                                        "PLATFORM_DEPENDENCY_INVALID"
                                            | "PLATFORM_MISMATCH"
                                            | "PLATFORM_DEPENDENCIES_UNAVAILABLE"
                                            | "OBSERVATION_CHANGED"
                                    )
                                )
                            })
                        {
                            "platform_unverified"
                        } else if entries(&facts.dependencies["dependencies"]).any(|edge| {
                            edge["depends_on_task_id"].as_str() == other.task_id.as_deref()
                        }) {
                            // This is only a declaration edge. The manifest retains its stage gate.
                            "declaration_only"
                        } else {
                            "no_platform_edge"
                        }
                    }
                };
                rows.push(json!({
                    "kind":if status=="declaration_only" {"dependency_mapping"} else {"unmapped_dependency"},
                    "item":item.id,"dependency":dep.item, "at":dep.at,"requires":dep.requires,
                    "source":"manifest", "status":status,
                }));
            }
            let mut headline = json!({
                "kind":"path_comparison","item":item.id,"source":"local_git",
                "declared_count":item.paths.len(),"base_oid":repo.base_oid,
            });
            let paths = bound.as_ref().map_err(|reason| *reason).and_then(|bound| {
                let checkout = bound.items[&item.id]
                    .checkout
                    .as_ref()
                    .map_err(|reason| *reason)?
                    .as_ref()
                    .ok_or("WORKTREE_UNBOUND")?;
                let changes = path_reads
                    .entry(checkout.root.clone())
                    .or_insert_with(|| {
                        changes::collect(&checkout.root, &repo.base_oid)
                            .map_err(|_| "GIT_PATHS_UNAVAILABLE")
                    })
                    .as_ref()
                    .map_err(|reason| *reason)?;
                if !changes.complete || row["local_oid"] != changes.head {
                    return Err("GIT_PATHS_INCOMPLETE");
                }
                Ok(changes)
            });
            let changes = match paths {
                Ok(changes) => changes,
                Err(reason) => {
                    headline["status"] = json!("unavailable");
                    headline["reason"] = json!(reason);
                    rows.push(headline);
                    continue;
                }
            };
            let outside = changes
                .paths
                .iter()
                .filter(|path| !item.paths.iter().any(|scope| in_scope(path, scope)))
                .map(|path| ("actual_outside_declaration", path));
            let unused = item
                .paths
                .iter()
                .filter(|scope| !changes.paths.iter().any(|path| in_scope(path, scope)))
                .map(|path| ("declared_without_observed_change", path));
            let mut differences = Vec::new();
            let mut omitted = 0;
            for (status, path) in outside.chain(unused) {
                if differences.len() < 256 && safe_path(path) {
                    differences.push(json!({
                        "kind":"path_difference","item":item.id,"status":status,"path":path,"source":"local_git",
                    }));
                } else {
                    omitted += 1;
                }
            }
            headline["status"] = json!(if differences.is_empty() && omitted == 0 {
                "matched"
            } else {
                "different"
            });
            headline["head_oid"] = json!(changes.head);
            headline["dirty"] = json!(changes.dirty);
            headline["actual_count"] = json!(changes.paths.len());
            headline["difference_count"] = json!(differences.len() + omitted);
            headline["omitted_count"] = json!(omitted);
            rows.push(headline);
            rows.extend(differences);
        }
    }
    Ok(rows)
}

fn in_scope(path: &str, scope: &str) -> bool {
    let scope = scope.trim_end_matches('/');
    path == scope
        || path
            .strip_prefix(scope)
            .is_some_and(|part| part.starts_with('/'))
}

fn safe_path(path: &str) -> bool {
    path.len() <= 2048
        && !path.chars().any(char::is_control)
        && !path.starts_with(['/', '\\'])
        && !path.contains("://")
        && !path.contains("ifp_")
        && !crate::context::env_pat()
            .as_deref()
            .is_some_and(|token| path.contains(token))
}

pub(super) fn live_rows(
    observed: &Snapshot,
    item: &Value,
    task: Option<&Value>,
    requested: bool,
) -> Vec<Value> {
    let id = &item["id"];
    let facts = id.as_str().and_then(|id| observed.facts.get(id));
    let context = match (task, facts) {
        (Some(_), Some(facts)) => &facts.handoff_context,
        _ => &Value::Null,
    };
    let mut rows = Vec::new();
    for section in ["questions", "decisions", "takeovers"] {
        let page = &context[section];
        let status = page["status"].as_str().unwrap_or_else(|| {
            if !item["task_id"].is_string() {
                "unbound"
            } else if requested {
                "unavailable"
            } else {
                "not_queried"
            }
        });
        rows.push(json!({
            "kind":"handoff_section","item":id,"section":section,"status":status,
            "source":"ironforge","reason":page["reason"],"count":entries(&page["items"]).count(),
        }));
        rows.extend(entries(&page["items"]).map(|record| json!({
            "kind":"handoff_record","item":id,"section":section,"source":"ironforge","record":record,
        })));
    }
    rows
}

pub(super) fn valid_reference(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|id| snapshot::identifier(id) && !id.starts_with("ifp_"))
}
