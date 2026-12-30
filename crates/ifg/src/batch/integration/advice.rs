use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{json, Value};

use crate::batch::changes::{self, revision};
use crate::batch::checks::impact;
use crate::batch::run_record::{hash, RunRecord};

use super::{candidate, report, Scope, State};

/// Apply the formal gates to the saved PR observations as historical inputs.
pub(in crate::batch) fn historical(
    batch: &Path,
    manifest_digest: &str,
    deliveries: &Value,
    time: &str,
) -> Value {
    match read(batch, manifest_digest, deliveries, time) {
        Ok(value) => value,
        Err(reason) => json!({"source":"historical", "status":"unknown", "reasons":[reason]}),
    }
}

fn read(
    batch: &Path,
    manifest_digest: &str,
    deliveries: &Value,
    time: &str,
) -> Result<Value, &'static str> {
    let scope = Scope::open(batch).map_err(|_| "INTEGRATION_CONTEXT_UNAVAILABLE")?;
    if scope.digest != manifest_digest {
        return Err("BATCH_CHANGED");
    }
    let (state, bytes) = scope.load().map_err(|_| "INTEGRATION_RECORD_INVALID")?;
    let observations = scope
        .repos()
        .filter_map(|repo| {
            let observation = state.pull(&repo.id)?.observation.clone()?;
            crate::time::parse_rfc3339(&observation.observed_at)?;
            Some((repo.id.clone(), Ok(observation)))
        })
        .collect::<BTreeMap<_, _>>();
    let original_runs = run_refs(&scope, &state);
    let unavailable_runs: Vec<_> = state
        .runs
        .iter()
        .zip(&original_runs)
        .filter_map(|(reference, observed)| observed.is_none().then_some(reference.id.as_str()))
        .collect();
    let formal = serde_json::to_value(report::Report::make(
        &scope,
        &state,
        deliveries,
        &observations,
        time,
        (false, false),
        false,
    ))
    .map_err(|_| "INTEGRATION_GATES_UNAVAILABLE")?;
    let full = formal["stages"]
        .as_array()
        .ok_or("INTEGRATION_GATES_UNAVAILABLE")?;
    let rows: Vec<_> = scope.repos().map(|repo| {
        let own: Vec<_> = full.iter().filter(|stage| stage["repo"] == repo.id).collect();
        let mut relevant: Vec<_> = full.iter().filter(|stage| {
            stage["repo"].is_null() || stage["repo"] == repo.id
        }).collect();
        let contract = scope.integration.repositories.get(&repo.id)
            .and_then(|plan| plan.contract.as_ref())
            .filter(|contract| contract.requires_baseline_evidence());
        if let Some(contract) = contract {
            relevant.extend(full.iter().filter(|stage| stage["repo"] == contract.server));
        }
        let gates: Vec<_> = relevant.iter().filter(|stage| {
            stage["id"] != "resources" && stage["id"] != "smoke"
        }).map(|stage| json!({
            "id":stage["id"], "repository":stage["repo"], "verdict_with_saved_observation":stage["verdict"],
            "source":stage["source"], "required":stage["required"], "reasons":stage["reasons"],
            "run_id":stage["details"]["run_id"], "selection":stage["details"]["selection"],
            "baseline_reasons":stage["details"]["baseline_reasons"],
            "observed_at":stage["details"]["observed_at"],
        })).collect();
        let missing: Vec<_> = relevant.iter().filter(|stage| {
            stage["required"] == true && stage["id"] != "smoke" && stage["verdict"] != "ready"
        }).map(|stage| json!({
            "repository":stage["repo"], "stage":stage["id"], "action":stage["action"],
            "reasons":stage["reasons"],
        })).collect();
        let revalidation_gates: Vec<_> = relevant
            .iter()
            .copied()
            .filter(|stage| stage["required"] == true && stage["id"] != "resources" && stage["id"] != "smoke")
            .map(|stage| gate_advice(stage, &scope, &unavailable_runs))
            .collect();
        let own_stage = |name: &str| own.iter().copied().find(|stage| stage["id"] == name);
        let full_gate = own_stage("server_full").or_else(|| own_stage("client_full")).or_else(|| own_stage("client_docs"));
        let full_run = full_gate
            .filter(|gate| gate["verdict"] == "ready" && gate["details"]["kind"] == "full")
            .and_then(|gate| gate["details"]["run_id"].as_str())
            .and_then(|id| crate::batch::run_record::load(&scope.dir, id).ok());
        let assessment = (|| {
            let candidate = state.scoped_candidate(&scope, &repo.id)?;
            let root = candidate::root(repo, &scope.local).ok()?;
            let local_oid = revision(&root, &repo.target_ref)?;
            let local_tree = candidate::tree(&root, &local_oid)?;
            let saved = observations.get(&repo.id).and_then(|observed| observed.as_ref().ok());
            let (merge_oid, merge_tree, saved_target) = saved
                .and_then(|observation| {
                    let merge = observation.merge_oid.as_ref()?;
                    Some((Some(merge), candidate::tree(&root, merge), Some(&observation.target_oid)))
                })
                .unwrap_or_default();
            let local_paths = if local_tree != candidate.tree_oid && candidate::tree(&root, &candidate.oid).is_some() {
                changes::diff_paths(&root, &candidate.oid, &local_oid).ok()
            } else {
                Some(Default::default())
            };
            let targets = local_paths.as_ref().map(|paths| {
                let paths: Vec<_> = paths.iter().cloned().collect();
                let mut targets = BTreeSet::new();
                for item in scope.batch.items.iter().filter(|item| {
                    item.repo == repo.id && item.disposition.as_deref().unwrap_or("active") == "active"
                }) {
                    let report = impact::report(&scope.batch, item, &paths);
                    targets.extend(report["suggestions"].as_array().into_iter().flatten()
                        .filter_map(|target| target["selection"].as_str()).map(str::to_owned));
                }
                targets
            });
            let mut changed = Vec::new();
            let baseline_changed = own_stage("baseline").is_some_and(|stage| stage["verdict"] == "stale")
                || own_stage("client_e2e").and_then(|stage| stage["details"]["baseline_reasons"].as_array())
                    .is_some_and(|reasons| reasons.iter().any(|reason| matches!(reason.as_str(),
                        Some("BASELINE_CLIENT_CANDIDATE_CHANGED" | "IMAGE_MERGE_CHANGED"
                            | "IMAGE_COMMIT_MISMATCH" | "IMAGE_SOURCE_NOT_CLEAN" | "OPENAPI_SNAPSHOT_MISMATCH"
                            | "BATCH_EXEMPTIONS_REMAIN" | "BATCH_OPERATIONS_MISSING"))));
            let e2e_changed = own_stage("client_e2e").is_some_and(|stage| stage["verdict"] == "stale");
            if baseline_changed {
                changed.push("server_baseline");
            }
            if e2e_changed {
                changed.push("combined_e2e_inputs");
            }
            if saved_target.is_some_and(|oid| oid != &local_oid) {
                changed.push("local_target_oid");
            }
            if local_tree != candidate.tree_oid {
                changed.push("local_target_tree");
            }
            if merge_tree.as_ref().is_some_and(|tree| tree != &candidate.tree_oid) {
                changed.push("merge_tree");
            }
            if let Some(paths) = &local_paths {
                changed.extend(path_inputs(paths.iter().map(String::as_str)));
            }
            if image_binding(&root, &candidate.oid).zip(image_binding(&root, &local_oid))
                .is_some_and(|(candidate, local)| candidate != local)
            {
                changed.push("server_image_binding");
            }
            changed.sort_unstable();
            changed.dedup();
            let lock_matches = full_run.as_ref()
                .and_then(|run| run.inputs.as_ref())
                .and_then(|inputs| inputs.lock_sha256.as_deref())
                .is_some_and(|expected| candidate::blob(&root, &local_oid, "Cargo.lock").is_ok_and(|bytes| {
                    hash(&bytes) == expected
                }));
            let platform_matches = full_run.as_ref()
                .and_then(|run| run.inputs.as_ref())
                .is_some_and(|inputs| inputs.platform == format!("{}/{}", std::env::consts::OS, std::env::consts::ARCH));
            let accepted_merge = saved
                .is_some_and(|observation| report::confirmed_merge(&root, candidate, observation).is_ok());
            let same_merge_tree = merge_tree.as_deref() == Some(&candidate.tree_oid);
            let same_target_tree = local_tree == candidate.tree_oid;
            let sync_stage = own_stage("sync");
            let local_behind = sync_stage.and_then(|stage| stage["reasons"].as_array())
                .is_some_and(|reasons| reasons.contains(&json!("LOCAL_TARGET_BEHIND")));
            let sync = sync_stage.is_some_and(|stage| stage["verdict"] == "ready")
                && saved_target == Some(&local_oid)
                && report::synced_target(&root, repo, &local_oid);
            let gate_equivalence = missing.is_empty() && accepted_merge && same_merge_tree
                && same_target_tree && sync && lock_matches && platform_matches;
            let smoke_recorded = own_stage("smoke").is_some_and(|stage| stage["verdict"] == "ready");
            let status = if gate_equivalence {
                if smoke_recorded { "smoke_recorded_if_remote_unchanged" } else { "smoke_only_if_remote_unchanged" }
            } else if !same_merge_tree && merge_tree.is_some()
                || !same_target_tree && accepted_merge && !local_behind
                || full_run.is_some() && ((!lock_matches && !local_behind) || !platform_matches)
                || baseline_changed || e2e_changed
            {
                "retest"
            } else {
                "confirm"
            };
            let action = if gate_equivalence {
                if contract.is_some() {
                    "refresh_bound_pr_target_and_server_baseline"
                } else {
                    "refresh_bound_pr_and_target"
                }
            } else if (baseline_changed || e2e_changed) && same_merge_tree && same_target_tree {
                "revalidate_baseline_and_combined_e2e"
            } else if status == "retest" {
                "revalidate_affected_paths_then_full_gate_for_final_candidate"
            } else {
                "resolve_unproven_gate_then_compare_merge_and_target"
            };
            let mut unknown_conditions = vec!["LIVE_MERGE_AND_TARGET_UNCONFIRMED"];
            if contract.is_some() {
                unknown_conditions.push("CURRENT_SERVER_BASELINE_UNCONFIRMED");
            }
            if !gate_equivalence {
                unknown_conditions.push("GATE_EQUIVALENCE_UNPROVEN");
            }
            Some(json!({
                "repository":repo.id, "status":status, "next_action":action,
                "source":"historical", "observed_at":saved.map(|observation| &observation.observed_at),
                "pr_number":state.pull(&repo.id).map(|pull| pull.number),
                "run":full_run.as_ref().map(run_source),
                "candidate_oid":candidate.oid,"candidate_tree":candidate.tree_oid,
                "merge_oid":merge_oid,"merge_tree":merge_tree,
                "observed_target_oid":saved_target,"local_target_oid":local_oid,
                "local_target_tree":local_tree,"changed_paths":local_paths,"changed_inputs":changed,
                "suggested_targets":targets,"missing_gates":missing,"gates":gates,
                "revalidation_gates":revalidation_gates,
                "merged_candidate_plan":{
                    "scope":"merged_candidate", "repository":repo.id, "status":status,
                    "next_action":action, "candidate_oid":candidate.oid, "merge_oid":merge_oid,
                    "observed_target_oid":saved_target, "local_target_oid":local_oid,
                    "original_run":full_run.as_ref().map(run_source),
                    "gate":"post_merge_smoke_and_current_target",
                },
                "conditions":{
                    "full_original":full_run.is_some(), "merge_ancestry":accepted_merge,
                    "same_merge_tree":same_merge_tree,"same_target_tree":same_target_tree,
                    "lock_matches":lock_matches,"platform_matches":platform_matches,"local_sync_matches_observation":sync,
                    "current_remote_merge_and_target":null,
                    "requires_server_baseline":contract.is_some(),
                },
                "unknown_conditions":unknown_conditions,
            }))
        })();
        assessment.unwrap_or_else(|| {
            let mut unknown_conditions = vec!["CANDIDATE_OR_LOCAL_TARGET_UNAVAILABLE"];
            if contract.is_some() {
                unknown_conditions.push("CURRENT_SERVER_BASELINE_UNCONFIRMED");
            }
            json!({
                "repository":repo.id, "source":"historical", "status":"confirm", "missing_gates":missing,
                "gates":gates, "run":full_run.as_ref().map(run_source),
                "revalidation_gates":revalidation_gates,
                "merged_candidate_plan":{
                    "scope":"merged_candidate", "repository":repo.id, "status":"confirm",
                    "gate":"post_merge_smoke_and_current_target",
                    "next_action":"resolve_unproven_gate_then_compare_merge_and_target",
                },
                "unknown_conditions":unknown_conditions,
                "next_action":"resolve_unproven_gate_then_compare_merge_and_target",
            })
        })
    }).collect();
    if Scope::fingerprints(&scope.directory).ok() != Some(scope.plan_inputs.clone())
        || scope.load().ok().and_then(|(_, current)| current) != bytes
        || run_refs(&scope, &state) != original_runs
    {
        return Err("INTEGRATION_INPUTS_CHANGED_DURING_READ");
    }
    Ok(json!({"source":"historical", "status":"observed", "repositories":rows}))
}

fn gate_advice(stage: &Value, scope: &Scope, unavailable_runs: &[&str]) -> Value {
    let verdict = stage["verdict"].as_str();
    let name = stage["id"].as_str();
    let is_validation = matches!(
        name,
        Some("server_full" | "client_full" | "client_docs" | "client_e2e")
    );
    let reasons: BTreeSet<_> = stage["reasons"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let (status, action) = if verdict == Some("ready") {
        (
            "observed_ready",
            "retain_candidate_bound_gate_pending_live_confirmation",
        )
    } else if is_validation
        && (reasons.contains("RUN_RECORD_MISSING_OR_INVALID")
            || (!unavailable_runs.is_empty() && reasons.contains("NO_MATCHING_CONTROLLED_RUN")))
    {
        ("confirm", "recover_original_integration_run_or_repeat_gate")
    } else if is_validation
        && (matches!(verdict, Some("stale" | "blocked"))
            || reasons.contains("NO_MATCHING_CONTROLLED_RUN")
            || reasons.contains("RUN_DID_NOT_PROVE_SUCCESS"))
    {
        ("retest", "run_required_gate_on_final_candidate")
    } else {
        ("confirm", "resolve_missing_or_unconfirmed_gate_inputs")
    };
    let original = stage["details"]["run_id"]
        .as_str()
        .and_then(|id| crate::batch::run_record::load(&scope.dir, id).ok());
    let fallback_selection = stage["repo"]
        .as_str()
        .and_then(|repo| scope.integration.repositories.get(repo))
        .filter(|_| matches!(name, Some("server_full" | "client_full" | "client_docs")))
        .map(|repo| repo.validation_profile.selection());
    json!({
        "scope":"combined_candidate","execution_policy":"integration_gate",
        "repository":stage["repo"],"stage":name,"status":status,"next_action":action,
        "verdict_with_saved_observation":verdict,"formal_action":stage["action"],
        "selection":stage["details"]["selection"].as_str().or(fallback_selection),"reasons":reasons,
        "baseline_reasons":stage["details"]["baseline_reasons"],
        "unavailable_run_refs":if is_validation { unavailable_runs } else { &[] },
        "observed_at":stage["details"]["observed_at"], "original_run":original.as_ref().map(run_source),
    })
}

fn run_refs(scope: &Scope, state: &State) -> Vec<Option<String>> {
    state
        .runs(&scope.dir)
        .into_iter()
        .map(|result| result.ok().map(|record| record.record_digest))
        .collect()
}

fn run_source(run: &RunRecord) -> Value {
    json!({
        "id":run.run_id,"digest":run.record_digest,"observed_at":run.observed_at,"selection":run.selection,
        "execution_policy":"integration_run","environment_sha256":run.inputs.as_ref().map(|inputs| &inputs.environment_sha256),
        "platform":run.inputs.as_ref().map(|inputs| &inputs.platform),
        "lock_sha256":run.inputs.as_ref().and_then(|inputs| inputs.lock_sha256.as_ref()),
        "candidate_oid":run.candidate_oid,"tree_oid":run.tree_oid,"kind":run.kind,"outcome":run.outcome,
    })
}

fn image_binding(root: &Path, oid: &str) -> Option<(Option<String>, Option<String>)> {
    let bytes = candidate::blob(root, oid, "Cargo.toml").ok()?;
    let data: toml::Value = toml::from_str(std::str::from_utf8(&bytes).ok()?).ok()?;
    let metadata = data
        .get("workspace")
        .and_then(|value| value.get("metadata"))
        .and_then(|value| value.get("ifg"));
    let value = |name| {
        metadata
            .and_then(|value| value.get(name))
            .and_then(toml::Value::as_str)
            .map(str::to_owned)
    };
    Some((
        value("ironforge_image_id"),
        value("ironforge_reported_commit"),
    ))
}

pub(in crate::batch) fn path_inputs<'a>(
    paths: impl IntoIterator<Item = &'a str>,
) -> Vec<&'static str> {
    let mut changed = Vec::new();
    for path in paths {
        let file = path.rsplit('/').next().unwrap_or(path);
        if file == "Cargo.lock" {
            changed.push("cargo_lock");
        }
        if file == "Cargo.toml" {
            changed.push("cargo_manifest");
        }
        if matches!(file, "rust-toolchain" | "rust-toolchain.toml")
            || path.starts_with(".cargo/")
            || path.contains("/.cargo/")
        {
            changed.push("build_configuration");
        }
        if path.starts_with("fixtures/openapi/")
            || path.starts_with("docs/openapi/")
            || path == "scripts/sync-openapi.sh"
            || path.starts_with("crates/ifg-client/")
        {
            changed.push("client_contract");
        }
        if path.starts_with("scripts/") || path.starts_with(".github/workflows/") {
            changed.push("validation_policy");
        }
        if path.starts_with("crates/ifg/src/batch/checks/")
            || path == "crates/ifg/src/batch/targets.rs"
        {
            changed.push("check_selection_policy");
        }
        if path.contains("/tests/") {
            changed.push("test_coverage");
        }
    }
    changed.sort_unstable();
    changed.dedup();
    changed
}
