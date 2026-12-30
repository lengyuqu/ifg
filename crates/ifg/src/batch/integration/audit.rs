//! Offline projection of the original records referenced by integration state.

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::{json, Value};

use crate::batch::run_record::{self, RunRecord};
use crate::error::AppError;

use super::{candidate, report, RunRef, Scope, State};

pub(in crate::batch) fn observation_time() -> Result<String, AppError> {
    super::timestamp()
}

pub(in crate::batch) fn collect(
    path: &Path,
    manifest: &str,
    deliveries: &Value,
) -> Result<Vec<Value>, AppError> {
    let scope = Scope::open(path)?;
    if manifest.strip_prefix("sha256:") != Some(&scope.digest) {
        return Ok(vec![issue("OBSERVATION_CHANGED", "integration", true)]);
    }
    let (state, bytes) = match scope.load() {
        Ok(value) => value,
        Err(AppError::Io(_)) => {
            return Ok(vec![issue(
                "INTEGRATION_RECORD_UNAVAILABLE",
                "integration",
                true,
            )]);
        }
        Err(_) => {
            return Ok(vec![issue(
                "INTEGRATION_RECORD_INVALID",
                "integration",
                true,
            )])
        }
    };
    if bytes.is_none() {
        return Ok(vec![issue(
            "INTEGRATION_NOT_RECORDED",
            "integration",
            false,
        )]);
    }
    let selected_repos: BTreeSet<_> = deliveries["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| item["disposition"] == "active")
        .filter_map(|item| item["repo"].as_str())
        .collect();
    let run_refs = &state.runs;
    let originals: Vec<_> = run_refs
        .iter()
        .map(|reference| check_run(&scope, reference))
        .collect();
    let runs = originals
        .iter()
        .zip(run_refs)
        .filter_map(|(result, reference)| match result {
            Ok(run) if selected_repos.contains(run.repo.as_str()) => Some(Ok(run.clone())),
            Ok(_) => None,
            Err(_) => Some(Err(reference.id.as_str())),
        })
        .collect::<Vec<_>>();
    let mut rows = report::audit_stages(&scope, &state, &selected_repos, &runs);
    if !scope.integration.resolved() {
        rows.push(issue("INTEGRATION_SCOPE_UNRESOLVED", "integration", true));
    }
    for row in &mut rows {
        row["path"] = format!("p1/integration/{}/state.json", scope.digest).into();
    }
    let mut seen = BTreeSet::new();
    for (reference, result) in run_refs.iter().zip(&originals) {
        let stage = if reference.post_sync {
            "smoke"
        } else {
            "validation"
        };
        let mut record = match result {
            Ok(run) if selected_repos.contains(run.repo.as_str()) => {
                run_row(&scope, &state, run, reference)
            }
            Ok(_) => continue,
            Err((reason, repo)) => {
                if repo
                    .as_ref()
                    .is_some_and(|id| !selected_repos.contains(id.as_str()))
                {
                    continue;
                }
                let mut row = issue(reason, stage, true);
                row["repo"] = json!(repo);
                row["candidate_scope"] = if repo.is_some() { "known" } else { "unknown" }.into();
                row
            }
        };
        if !seen.insert(&reference.id) {
            record["reason"] = "INTEGRATION_RUN_REFERENCE_DUPLICATE".into();
            record["required"] = true.into();
        }
        record["kind"] = "integration_run".into();
        record["run_id"] = if run_record::valid_id(&reference.id) {
            json!(reference.id)
        } else {
            Value::Null
        };
        rows.push(record);
    }
    Ok(rows)
}

fn check_run(
    scope: &Scope,
    reference: &RunRef,
) -> Result<RunRecord, (&'static str, Option<String>)> {
    let run = run_record::read(&scope.directory, &reference.id).map_err(|error| {
        let reason = match error {
            AppError::NotFound(_) => "INTEGRATION_RUN_MISSING",
            AppError::Io(_) => "INTEGRATION_RUN_UNAVAILABLE",
            _ => "INTEGRATION_RUN_INVALID",
        };
        (reason, None)
    })?;
    if run.record_digest != reference.digest {
        return Err(("INTEGRATION_RUN_DIGEST_MISMATCH", None));
    }
    if !run.matches_batch(&scope.batch, &scope.digest) {
        return Err(("INTEGRATION_RUN_SCOPE_MISMATCH", Some(run.repo)));
    }
    Ok(run)
}

fn run_row(scope: &Scope, state: &State, run: &RunRecord, reference: &RunRef) -> Value {
    let repository = state.repositories.get(&run.repo);
    let bound_candidate = repository
        .into_iter()
        .flat_map(|repo| &repo.candidates)
        .any(|candidate| {
            candidate.repo == run.repo
                && candidate.oid == run.candidate_oid
                && candidate.tree_oid == run.tree_oid
        });
    let historical_target = repository
        .into_iter()
        .flat_map(|repo| &repo.pulls)
        .filter_map(|binding| binding.observation.as_ref())
        .any(|observation| observation.target_oid == run.candidate_oid);
    let observed_tree = scope
        .repo(&run.repo)
        .ok()
        .and_then(|repo| candidate::root(repo, &scope.local).ok())
        .and_then(|root| candidate::tree(&root, &run.candidate_oid));
    let (reason, required) = if observed_tree
        .as_ref()
        .is_some_and(|tree| tree != &run.tree_oid)
    {
        ("INTEGRATION_RUN_TREE_MISMATCH", true)
    } else if !bound_candidate && !historical_target {
        if reference.post_sync && observed_tree.is_some() {
            // The live target used to bind a smoke run is not automatically saved.
            ("INTEGRATION_RUN_TARGET_NOT_QUERIED", false)
        } else {
            ("INTEGRATION_RUN_CANDIDATE_UNVERIFIED", true)
        }
    } else if run.source == "manual" {
        ("MANUAL_RUN_RECORDED", false)
    } else {
        ("INTEGRATION_RUN_ORIGINAL_VERIFIED", false)
    };
    json!({
        "repo":run.repo, "stage":if reference.post_sync { "smoke" } else { "validation" },
        "reason":reason, "required":required, "source":run.source, "outcome":run.outcome,
        "candidate_oid":run.candidate_oid, "tree_oid":run.tree_oid, "digest":run.record_digest,
        "selection":run.selection, "run_kind":run.kind, "recorded_at":run.observed_at,
        "bundle_inputs":{
            "input_digest":input_digest(run),
            "input_platform":run.inputs.as_ref().map(|inputs| &inputs.platform),
            "lock_digest":run.inputs.as_ref().and_then(|inputs| inputs.lock_sha256.as_deref()),
            "image_id":run.build.as_ref().and_then(|build| build.image_id.as_deref()),
            "server_commit":run.build.as_ref().and_then(|build| build.server_commit.as_deref()),
            "binary_digest":run.build.as_ref().and_then(|build| build.binary_sha256.as_deref()),
        },
    })
}

fn issue(reason: &str, stage: &str, required: bool) -> Value {
    json!({"kind":"integration", "stage":stage, "reason":reason, "required":required})
}

/// Compare the captured inputs and execution shape without exporting raw metadata.
pub(in crate::batch) fn input_digest(run: &RunRecord) -> Option<String> {
    let inputs = run.inputs.as_ref()?;
    let policy = run.allowed_skips.keys().collect::<Vec<_>>();
    let steps = run
        .steps
        .iter()
        .map(|step| step.id.as_str())
        .collect::<Vec<_>>();
    let identity = json!([inputs, run.build, steps, policy]);
    Some(format!(
        "sha256:{}",
        run_record::hash(identity.to_string().as_bytes())
    ))
}
