//! Export only the local audit fields needed to transfer review context.
use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{json, Value};

use crate::error::AppError;

use super::super::Worktree;
use super::bundle::{self, Artifact, Kind, Manifest, ScopeItem};
use super::Observation;

pub(super) fn write(
    path: &Path,
    observed: &Observation,
    header: &Value,
    rows: Vec<Value>,
) -> Result<Value, AppError> {
    let mut scope = BTreeMap::new();
    let mut deliveries = Vec::new();
    let mut findings = Vec::new();
    let mut runs = BTreeMap::new();
    for mut row in rows {
        let kind = row["kind"].as_str().unwrap_or_default();
        match kind {
            "item" => {
                let id = row["id"].as_str().expect("projected item").to_owned();
                let item = observed
                    .snapshot
                    .batch
                    .items
                    .iter()
                    .find(|item| item.id == id)
                    .expect("observed item");
                scope.insert(
                    id.clone(),
                    ScopeItem {
                        repo: item.repo.clone(),
                        selected: row["selected"] == true,
                        required: row["required"] == true,
                    },
                );
                row["worktree"] = json!(worktree(observed.snapshot.facts[&id].worktree));
                row["replaced_by"] = json!(item.replaced_by);
                row["base_oid"] = json!(observed
                    .snapshot
                    .batch
                    .repos
                    .iter()
                    .find(|repo| repo.id == item.repo)
                    .map(|repo| &repo.base_oid));
                deliveries.push(project(&row));
            }
            "run" | "integration_run" => {
                let (kind, key) = if kind == "run" {
                    (Kind::Run, "id")
                } else {
                    (Kind::IntegrationRun, "run_id")
                };
                if let Some(id) = row[key].as_str().map(str::to_owned) {
                    if let std::collections::btree_map::Entry::Vacant(entry) =
                        runs.entry((kind, id.clone()))
                    {
                        if kind == Kind::IntegrationRun {
                            if let Some(original) = observed.integration.iter().find(|record| {
                                record["kind"] == "integration_run" && record["run_id"] == id
                            }) {
                                if let Some(inputs) = original["bundle_inputs"].as_object() {
                                    row.as_object_mut()
                                        .expect("integration run row")
                                        .extend(inputs.clone());
                                }
                            }
                        }
                        entry.insert(project(&row));
                        continue;
                    }
                }
                row["kind"] = "integration".into();
                findings.push(project(&row));
            }
            _ => findings.push(project(&row)),
        }
    }
    // Carry references even when their originals were unreadable, invalid,
    // or outside the observations. A placeholder is itself a valid projection.
    for row in &findings {
        for &(key, kind) in run_references(row) {
            if let Some(id) = row[key].as_str() {
                runs.entry((kind, id.to_owned())).or_insert_with(|| match kind {
                    Kind::Run => json!({"kind":"run", "id":id, "reason":"SOURCE_RUN_NOT_AVAILABLE"}),
                    _ => json!({"kind":"integration_run", "run_id":id, "reason":"SOURCE_RUN_NOT_AVAILABLE"}),
                });
            }
        }
    }
    let manifest = Manifest::new(header, scope);
    let combined: Vec<_> = deliveries
        .iter()
        .chain(&findings)
        .chain(runs.values())
        .cloned()
        .collect();
    let artifact = |kind, id: Option<String>, rows| Artifact {
        kind,
        items: bundle::footprint(&manifest, kind, id.as_deref(), &combined),
        record_id: id,
        rows,
    };
    let mut artifacts = vec![
        artifact(Kind::Deliveries, None, deliveries),
        artifact(Kind::Findings, None, findings),
    ];
    artifacts.extend(
        runs.into_iter()
            .map(|((kind, id), row)| artifact(kind, Some(id), vec![row])),
    );
    let files = manifest.encode(artifacts)?;
    bundle::publish(path, &files)?;
    Ok(json!({
        "schema":"ifg.collab.audit-bundle-export/1", "batch_id":header["batch_id"],
        "revision":header["revision"], "manifest_digest":header["manifest_digest"],
        "observed_at":header["observed_at"], "scope":header["scope"],
        "required_gaps":header["required_gaps"], "file_count":files.len(),
        "source_originals":"not_included", "platform":{"status":"not_queried", "reason":"OFFLINE"},
    }))
}

pub(super) fn project(value: &Value) -> Value {
    let mut value = value.clone();
    if let Some(reference) = value.get_mut("ref") {
        *reference = bundle::opaque(reference);
    }
    let id_key = match value["kind"].as_str() {
        Some("check") => Some("evidence_id"),
        Some("evidence") => Some("id"),
        _ => None,
    };
    if let Some(key) = id_key {
        value[key] = bundle::opaque(&value[key]);
    }
    bundle::row(&value).expect("known audit row")
}

fn run_references(row: &Value) -> &'static [(&'static str, Kind)] {
    match row["kind"].as_str() {
        Some("run_replacement") => &[("run_id", Kind::Run), ("supersedes", Kind::Run)],
        Some("run_reference" | "evidence") => &[("run_id", Kind::Run)],
        Some("integration") => &[("run_id", Kind::IntegrationRun)],
        _ => &[],
    }
}

fn worktree(tree: Worktree) -> &'static str {
    match tree {
        Worktree::Clean => "clean",
        Worktree::Dirty => "dirty",
        Worktree::Unrelated => "unrelated",
        Worktree::WrongBranch => "wrong_branch",
        Worktree::Unavailable => "unavailable",
        Worktree::Unbound => "unbound",
    }
}
