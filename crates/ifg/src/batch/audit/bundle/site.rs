//! Compare with an explicitly trusted local batch, never a path from the bundle.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::SystemTime;

use serde_json::{json, Value};

use crate::batch::integration::audit;
use crate::batch::observe::records::Directory;
use crate::batch::run_record::{self, RunRecord};
use crate::batch::Worktree;
use crate::time::parse_rfc3339;

use super::super::{export, report, stable, Observation};
use super::{digest, Kind, Manifest};

pub(super) fn verify(
    manifest: &Manifest,
    rows: &[Value],
    path: Option<&Path>,
    reruns: &[String],
    consistent: bool,
) -> (Value, Value) {
    let unresolved = |status, reason| json!({"status":status, "reason":reason});
    let mut rerun = unresolved("not_provided", "NO_NEW_LOCAL_RUN_SELECTED");
    if !reruns.is_empty() {
        rerun = unresolved("unverified", "LOCAL_SITE_NOT_VERIFIED");
    }
    let Some(path) = path else {
        return (unresolved("not_bound", "LOCAL_BATCH_NOT_SELECTED"), rerun);
    };
    if !consistent {
        return (unresolved("unverified", "BUNDLE_NOT_CONSISTENT"), rerun);
    }
    let Some(manifest_bytes) = Directory::open(path)
        .ok()
        .and_then(|directory| directory.read_bytes(&["batch.json"]).ok())
    else {
        return (unresolved("unverified", "LOCAL_BATCH_UNAVAILABLE"), rerun);
    };
    if digest(&manifest_bytes) != manifest.manifest_digest {
        return (
            unresolved("different", "LOCAL_MANIFEST_DIGEST_MISMATCH"),
            rerun,
        );
    }
    let items: Vec<_> = manifest
        .scope
        .iter()
        .filter(|(_, item)| item.selected)
        .map(|(id, _)| id.clone())
        .collect();
    let Ok(observed) = audit::observation_time().and_then(|time| stable(path, &items, &time))
    else {
        return (
            unresolved("unverified", "LOCAL_OBSERVATION_UNAVAILABLE"),
            rerun,
        );
    };
    if observed.manifest_digest != manifest.manifest_digest {
        return (unresolved("unverified", "LOCAL_OBSERVATION_CHANGED"), rerun);
    }
    let (_, current) = report::project(&observed);
    let current: Vec<_> = current.iter().map(export::project).collect();
    let mut comparisons = Vec::new();
    for row in rows
        .iter()
        .filter(|row| row["kind"] == "item" && row["disposition"] == "active")
    {
        comparisons.push(compare_worktree(&observed, row));
        comparisons.push(compare_evidence(row, rows, &current));
    }
    comparisons.extend(
        rows.iter()
            .filter(|row| {
                row["kind"] == "integration"
                    && row["stage"] == "candidate"
                    && row["candidate_oid"].is_string()
            })
            .map(|row| compare_candidate(&observed, row)),
    );
    comparisons.extend(compare_integration_runs(rows, &current));
    let status = if comparisons.iter().any(|row| row["status"] == "different") {
        "different"
    } else if comparisons.is_empty() || comparisons.iter().any(|row| row["status"] != "consistent")
    {
        "unverified"
    } else {
        "consistent"
    };
    if status == "consistent" && !reruns.is_empty() {
        let runs: Vec<_> = reruns
            .iter()
            .map(|id| verify_run(manifest, rows, &observed, path, id))
            .collect();
        let passed = runs
            .iter()
            .all(|run| run["status"] == "passed_for_selection");
        rerun = json!({"status":if passed { "passed_for_selection" } else { "unverified" },
            "runs":runs, "reviewer_independence":"unverified"});
    }
    (
        json!({"status":status, "comparisons":comparisons, "platform":"not_queried"}),
        rerun,
    )
}

fn compare_worktree(observed: &Observation, row: &Value) -> Value {
    let facts = row["id"]
        .as_str()
        .and_then(|id| observed.snapshot.facts.get(id));
    let old_head = row["local_oid"]
        .as_str()
        .or_else(|| row["candidate_oid"].as_str());
    let old_target = row["target_oid"].as_str();
    let mut current_head = None;
    let mut current_target = None;
    let (status, reason) = match facts {
        Some(facts) if facts.worktree == Worktree::Dirty => ("different", "LOCAL_WORKTREE_DIRTY"),
        Some(facts) if matches!(facts.worktree, Worktree::Unrelated | Worktree::WrongBranch) => {
            ("different", "LOCAL_WORKTREE_BINDING_MISMATCH")
        }
        Some(facts) if facts.worktree == Worktree::Clean && row["worktree"] == "dirty" => {
            ("different", "HISTORICAL_WORKTREE_DIRTY")
        }
        Some(facts) if facts.worktree == Worktree::Clean => {
            current_head = facts.local_oid.as_deref();
            current_target = facts.target_oid.as_deref();
            match (old_head.zip(current_head), old_target.zip(current_target)) {
                (Some((old, current)), _) if old != current => ("different", "LOCAL_HEAD_MISMATCH"),
                (_, Some((old, current))) if old != current => {
                    ("different", "LOCAL_TARGET_MISMATCH")
                }
                (Some(_), target) if old_target.is_none() || target.is_some() => {
                    ("consistent", "LOCAL_CHECKOUT_MATCHED")
                }
                _ => ("unverified", "CHECKOUT_OR_TARGET_NOT_OBSERVED"),
            }
        }
        _ => ("unverified", "LOCAL_WORKTREE_UNAVAILABLE"),
    };
    json!({"item":row["id"], "repo":row["repo"], "status":status, "reason":reason,
        "historical_head":old_head, "current_head":current_head,
        "historical_target":old_target, "current_target":current_target})
}

fn compare_evidence(item: &Value, old: &[Value], current: &[Value]) -> Value {
    let id = &item["id"];
    let result =
        |status, reason| json!({"item":id, "repo":item["repo"], "status":status, "reason":reason});
    let Some(current_item) = current
        .iter()
        .find(|row| row["kind"] == "item" && row["id"] == *id)
    else {
        return result("unverified", "LOCAL_DELIVERY_UNAVAILABLE");
    };
    if item["delivery_digest"].is_string() && current_item["delivery_digest"].is_null() {
        return result("unverified", "LOCAL_DELIVERY_UNAVAILABLE");
    }
    if ["attempt", "delivery_digest", "candidate_oid"]
        .iter()
        .any(|&key| item[key] != current_item[key])
    {
        return result("different", "LOCAL_DELIVERY_CHANGED");
    }
    let (old_facts, old_originals) = evidence(old, id);
    let (current_facts, current_originals) = evidence(current, id);
    if old_originals.iter().any(|(id, digest)| {
        digest.is_some() && current_originals.get(id).is_some_and(Option::is_none)
    }) {
        return result("unverified", "LOCAL_RUN_ORIGINAL_UNAVAILABLE");
    }
    if old_facts != current_facts || old_originals != current_originals {
        return result("different", "LOCAL_EVIDENCE_CHANGED");
    }
    if item["delivery_digest"].is_null() || old_originals.values().any(Option::is_none) {
        return result("unverified", "DELIVERY_EVIDENCE_NOT_OBSERVED");
    }
    result("consistent", "LOCAL_EVIDENCE_MATCHED")
}

fn evidence<'a>(
    rows: &'a [Value],
    item: &Value,
) -> (BTreeSet<String>, BTreeMap<&'a str, Option<&'a str>>) {
    let mut facts = BTreeSet::new();
    let mut referenced = BTreeSet::new();
    for row in rows.iter().filter(|row| row["item"] == *item) {
        if matches!(
            row["kind"].as_str(),
            Some("check" | "evidence" | "run_reference")
        ) {
            facts.insert(row.to_string());
            referenced.extend(row["run_id"].as_str());
        }
    }
    let originals = rows
        .iter()
        .filter(|row| row["kind"] == "run")
        .filter_map(|row| {
            let id = row["id"].as_str().filter(|id| referenced.contains(id))?;
            Some((id, row["digest"].as_str()))
        })
        .collect();
    (facts, originals)
}

fn compare_integration_runs(old: &[Value], current: &[Value]) -> Vec<Value> {
    let mut runs = BTreeMap::new();
    for (index, rows) in [old, current].into_iter().enumerate() {
        for row in rows.iter().filter(|row| row["kind"] == "integration_run") {
            if let Some(id) = row["run_id"].as_str() {
                runs.entry(id).or_insert([None; 2])[index] = Some(row);
            }
        }
    }
    runs.into_iter()
        .map(|(id, [old, current])| {
            let (status, reason) = match (old, current) {
                (Some(old), Some(current))
                    if old["digest"].is_string() && current["digest"].is_null() =>
                {
                    ("unverified", "LOCAL_INTEGRATION_RUN_UNAVAILABLE")
                }
                (Some(old), Some(current))
                    if ["repo", "candidate_oid", "tree_oid", "digest", "reason"]
                        .iter()
                        .all(|&key| old[key] == current[key]) =>
                {
                    if old["digest"].is_string() {
                        ("consistent", "LOCAL_INTEGRATION_RUN_MATCHED")
                    } else {
                        ("unverified", "INTEGRATION_RUN_NOT_OBSERVED")
                    }
                }
                _ => ("different", "LOCAL_INTEGRATION_RUNS_CHANGED"),
            };
            json!({"run_id":id, "status":status, "reason":reason})
        })
        .collect()
}

fn compare_candidate(observed: &Observation, old: &Value) -> Value {
    let current = observed.integration.iter().find(|row| {
        row["kind"] == "integration" && row["stage"] == "candidate" && row["repo"] == old["repo"]
    });
    let (status, reason) = if let Some(current) = current {
        if current["candidate_oid"].is_string() && current["candidate_oid"] != old["candidate_oid"]
            || current["reason"] == "CANDIDATE_TARGET_CHANGED"
            || different_oid(old, current, "tree_oid")
            || different_oid(old, current, "target_oid")
        {
            ("different", "LOCAL_CANDIDATE_MISMATCH")
        } else if current["verdict"] == "ready"
            && current["candidate_oid"] == old["candidate_oid"]
            && ["tree_oid", "target_oid"]
                .iter()
                .all(|&key| old[key].is_null() || old[key] == current[key])
        {
            ("consistent", "LOCAL_CANDIDATE_MATCHED")
        } else {
            ("unverified", "LOCAL_CANDIDATE_NOT_VERIFIED")
        }
    } else {
        ("unverified", "LOCAL_CANDIDATE_NOT_RECORDED")
    };
    json!({"repo":old["repo"], "status":status, "reason":reason,
        "historical_candidate":old["candidate_oid"], "current_candidate":current.map(|row| &row["candidate_oid"]),
        "historical_target":old["target_oid"], "current_target":current.map(|row| &row["target_oid"])})
}

fn different_oid(old: &Value, current: &Value, key: &str) -> bool {
    old[key].is_string() && current[key].is_string() && old[key] != current[key]
}

fn verify_run(
    manifest: &Manifest,
    rows: &[Value],
    observed: &Observation,
    path: &Path,
    id: &str,
) -> Value {
    let unverified = |reason| json!({"run_id":id, "status":"unverified", "reason":reason});
    if manifest
        .files
        .iter()
        .any(|file| file.kind == Kind::IntegrationRun && file.record_id.as_deref() == Some(id))
    {
        return unverified("RUN_ALREADY_IN_BUNDLE");
    }
    let Ok(run) = run_record::load(path, id) else {
        return unverified("LOCAL_RUN_MISSING_OR_INVALID");
    };
    if run.manifest_digest != manifest.manifest_digest.trim_start_matches("sha256:") {
        return unverified("LOCAL_RUN_SCOPE_MISMATCH");
    }
    let observed_at = parse_rfc3339(&manifest.observed_at).expect("validated bundle timestamp");
    if parse_rfc3339(&run.observed_at)
        .is_none_or(|time| time <= observed_at || time > SystemTime::now())
    {
        return unverified("LOCAL_RUN_NOT_NEW");
    }
    if run.source != "controlled" || run.outcome != "passed" {
        return unverified("LOCAL_RUN_DID_NOT_PASS");
    }
    let matching = matching_original(rows, &run);
    if matching.is_empty() {
        return unverified("LOCAL_RUN_INPUTS_OR_SELECTION_MISMATCH");
    }
    let bound = observed.integration.iter().any(|row| {
        row["kind"] == "integration"
            && row["stage"] == "candidate"
            && row["verdict"] == "ready"
            && row["repo"] == run.repo
            && row["candidate_oid"] == run.candidate_oid
            && row["tree_oid"] == run.tree_oid
    });
    if !bound {
        return unverified("LOCAL_RUN_CANDIDATE_NOT_VERIFIED");
    }
    json!({"run_id":id, "status":"passed_for_selection", "repo":run.repo, "candidate_oid":run.candidate_oid,
        "tree_oid":run.tree_oid, "run_kind":run.kind, "selection":run.selection, "source_run_ids":matching,
        "scope":"recorded_selection"})
}

fn matching_original<'a>(rows: &'a [Value], run: &RunRecord) -> Vec<&'a str> {
    let Some(inputs) = audit::input_digest(run) else {
        return Vec::new();
    };
    rows.iter()
        .filter(|row| {
            row["kind"] == "integration_run"
                && row["source"] == "controlled"
                && row["reason"] == "INTEGRATION_RUN_ORIGINAL_VERIFIED"
                && row["repo"] == run.repo
                && row["candidate_oid"] == run.candidate_oid
                && row["tree_oid"] == run.tree_oid
                && row["run_kind"] == run.kind
                && row["selection"] == run.selection
                && row["input_digest"] == inputs
        })
        .filter_map(|row| row["run_id"].as_str())
        .collect()
}
