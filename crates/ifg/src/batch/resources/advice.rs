use std::collections::BTreeSet;

use serde_json::{json, Value};

use crate::batch::checks::advice_inputs;
use crate::batch::integration::advice::{historical, path_inputs};
use crate::batch::observe::records::RecordError;
use crate::batch::{evaluate, integration, observe, Check, Facts, Item};
use crate::error::AppError;

use super::{snapshot, Context};

pub(super) fn run(ctx: &Context) -> Result<(), AppError> {
    let resources = snapshot::report(ctx)?;
    let time = integration::timestamp()?;
    let advice = evidence(ctx, &time);
    ctx.current()?;
    crate::output::print_json(&json!({
        "schema":"ifg.collab.resource-advice/1", "source":"local_offline",
        "batch_id":ctx.batch.batch_id, "revision":ctx.batch.revision, "manifest_digest":format!("sha256:{}", ctx.manifest_digest),
        "resources":resources,"revalidation":advice,
    }));
    Ok(())
}

fn evidence(ctx: &Context, time: &str) -> Value {
    let unknown = |reason| json!({"status":"unknown", "reasons":[reason]});
    let records = [&["review.json"][..], &["p1", "runs", "epoch.json"][..]];
    let fingerprint = |path: &[&str]| match ctx.directory.read(path) {
        Ok((_, bytes)) => Ok(crate::batch::run_record::hash(&bytes)),
        Err(RecordError::Missing) => Ok(String::new()),
        Err(_) => Err(()),
    };
    let before = records.map(fingerprint);
    let Ok(observed) = observe::collect(&ctx.dir, true) else {
        return unknown("FORMAL_DELIVERY_OBSERVATION_UNAVAILABLE");
    };
    let Ok(formal) = evaluate::evaluate(&observed, "verify", "combine", &[], time) else {
        return unknown("FORMAL_DELIVERY_VERDICT_UNAVAILABLE");
    };
    let mut items: Vec<_> = formal["items"].as_array().into_iter().flatten().filter_map(|row| {
        let item = ctx.batch.items.iter().find(|item| row["id"] == item.id)?;
        let fact = observed.facts.get(&item.id)?;
        let checks: Vec<_> = item.required_checks.iter().filter_map(|id| {
            ctx.batch.checks.iter().find(|definition| &definition.id == id)
                .map(|check| entry(ctx, item, check, row, fact))
        }).collect();
        Some(json!({
            "item":item.id,"group":item.group,"repository":item.repo,"disposition":row["disposition"],
            "formal_verdict":row["verdict"], "checks":checks,
        }))
    }).collect();
    let mut integration = historical(&ctx.dir, &ctx.manifest_digest, &formal, time);
    let changed = |item: &Value, facts: &Facts| {
        let Some(id) = item["item"].as_str() else {
            return true;
        };
        if let Some(attempt) = facts.delivery["attempt_id"]
            .as_str()
            .filter(|id| crate::batch::run_record::valid_id(id))
        {
            let filename = format!("{attempt}.json");
            let current = fingerprint(&["deliveries", id, &filename]);
            let expected = facts
                .digest
                .as_deref()
                .and_then(|digest| digest.strip_prefix("sha256:"));
            current.as_deref().ok() != expected
        } else {
            false
        }
    };
    let after = records.map(fingerprint);
    if before.iter().any(Result::is_err) || after.iter().any(Result::is_err) {
        return unknown("EVIDENCE_SELECTION_UNAVAILABLE");
    }
    let latest = (before != after).then(|| {
        let observed = observe::collect(&ctx.dir, true).ok()?;
        let formal = evaluate::evaluate(&observed, "verify", "combine", &[], time).ok()?;
        (after == records.map(fingerprint)).then_some((observed, formal))
    });
    for item in &mut items {
        let Some(id) = item["item"].as_str() else {
            continue;
        };
        let facts = &observed.facts[id];
        let not_stable = latest.as_ref().is_some_and(|latest| {
            let Some((now, evaluation)) = latest else {
                return true;
            };
            formal["items"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|row| row["id"] == id)
                != evaluation["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|row| row["id"] == id)
                || now
                    .facts
                    .get(id)
                    .is_none_or(|fresh| fresh.digest != facts.digest)
        });
        if not_stable || changed(item, facts) {
            item["formal_verdict"] = json!("unknown");
            for check in item["checks"].as_array_mut().into_iter().flatten() {
                check["status"] = json!("confirm");
                check["formal_verdict"] = json!("unknown");
                check["next_action"] = json!("refresh_evidence");
                check["unknown_conditions"] = json!(["EVIDENCE_SELECTION_CHANGED_DURING_READ"]);
            }
            integration = unknown("EVIDENCE_SELECTION_CHANGED_DURING_READ");
        }
    }
    json!({
        "status":"observed", "source":"offline_verify", "observed_at":time, "items":items, "integration":integration,
        "execution_policies": {
            "batch_check":"declared_worktree_selection",
            "integration_run":"isolated_candidate_and_gate",
            "interchangeability":"unproven",
        },
    })
}

fn entry(ctx: &Context, item: &Item, check: &Check, row: &Value, facts: &Facts) -> Value {
    let official = row["checks"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|decision| decision["id"] == check.id)
        .unwrap_or(&Value::Null);
    let evidence = facts.delivery["evidence"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|evidence| evidence["check_id"] == check.id)
        .collect::<Vec<_>>();
    let chosen = official["evidence_id"]
        .as_str()
        .and_then(|id| evidence.iter().copied().find(|entry| entry["id"] == id))
        .or_else(|| (evidence.len() == 1).then(|| evidence[0]));
    let run_id = chosen.and_then(|entry| entry["details"]["run_id"].as_str());
    let run_digest = chosen.and_then(|entry| entry["details"]["run_digest"].as_str());
    let recorded_candidate = chosen.and_then(|entry| entry["subject"]["oid"].as_str());
    let inputs = advice_inputs(
        &ctx.dir,
        &item.id,
        &check.id,
        run_id,
        run_digest,
        recorded_candidate,
    );
    let selection = inputs["selection"]
        .as_str()
        .or(check.expected["selection"].as_str());
    let mut changed: BTreeSet<_> = strings(&inputs["changed_inputs"]).collect();
    let mut unknown: BTreeSet<_> = strings(&inputs["unknown_conditions"]).collect();
    let impacted_paths = &inputs["path_impact"]["suggestions"];
    let paths = strings(&inputs["path_impact"]["uncovered_paths"]).chain(
        impacted_paths
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|target| {
                target["rules"]
                    .as_object()
                    .into_iter()
                    .flat_map(|rules| rules.values())
                    .flat_map(strings)
            }),
    );
    changed.extend(path_inputs(paths));
    if unknown.remove("CHECK_POLICY_OR_MANIFEST_CHANGED") {
        changed.insert("check_policy_or_manifest");
    }
    let mut reasons: BTreeSet<_> = reason_codes(row, check).collect();
    let counterexamples: BTreeSet<_> = row["reasons"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|reason| reason["check_id"] == check.id)
        .flat_map(|reason| strings(&reason["run_ids"]))
        .collect();
    let may_have_missing_result = evidence.is_empty()
        && row["disposition"] == "active"
        && matches!(check.kind.as_str(), "test" | "docs" | "build");
    let (status, action) = if row["disposition"] != "active" {
        ("inapplicable", "none")
    } else if run_id.is_some()
        && counterexamples.is_empty()
        && unknown
            .iter()
            .any(|reason| reason.starts_with("CHECK_ORIGINAL_"))
    {
        ("confirm", "recover_original_or_rerun_selected_check")
    } else if !changed.is_empty()
        || !counterexamples.is_empty()
        || matches!(official["verdict"].as_str(), Some("blocked" | "stale"))
        || may_have_missing_result
    {
        if may_have_missing_result {
            reasons.insert("REQUIRED_RESULT_MISSING");
        }
        ("retest", "run_relevant_check_then_review_evidence")
    } else if official["verdict"] == "ready"
        && official["evidence_id"].is_string()
        && unknown.is_empty()
        && run_id.is_some()
    {
        reasons.insert("CONTROLLED_ORIGINAL_AND_CURRENT_INPUTS_MATCH");
        ("reusable", "retain_current_acknowledgement")
    } else {
        if official["verdict"] != "ready" {
            unknown.insert("FORMAL_CHECK_APPROVAL_UNPROVEN");
        }
        ("confirm", "confirm_original_coverage_and_effective_inputs")
    };
    let mut suggested: BTreeSet<_> = impacted_paths
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|target| target["selection"].as_str())
        .collect();
    if status != "reusable" && status != "inapplicable" {
        suggested.extend(selection);
    }
    let combined_gate =
        if changed.contains("client_contract") || changed.contains("server_image_binding") {
            "affected_baseline_and_client_e2e"
        } else {
            "final_candidate_validation"
        };
    json!({
        "check":check.id,"scope":"branch_evidence_revalidation","status":status,"next_action":action,"selection":selection,
        "formal_verdict":official["verdict"],"source":official["source"],
        "original_run":run_id.map(|id| json!({
            "id":id,"digest":run_digest,"observed_at":inputs["run_observed_at"],
            "execution_policy":inputs["execution_policy"],
        })),
        "evidence_id":official["evidence_id"],"attempt_id":facts.delivery["attempt_id"],
        "applicable_failures":counterexamples,"changed_inputs":changed,"reasons":reasons,
        "unknown_conditions":unknown,"path_impact":inputs["path_impact"],
        "suggested_targets":suggested, "gate":combined_gate,
    })
}

fn strings(value: &Value) -> impl Iterator<Item = &str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

fn reason_codes<'a>(row: &'a Value, check: &'a Check) -> impl Iterator<Item = &'a str> {
    row["reasons"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(move |reason| reason["check_id"].is_null() || reason["check_id"] == check.id)
        .filter_map(|reason| reason["code"].as_str())
}
