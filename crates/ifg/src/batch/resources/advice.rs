use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Value};

use crate::batch::checks::advice_inputs;
use crate::batch::integration::advice::{historical, path_inputs};
use crate::batch::observe::records::RecordError;
use crate::batch::{evaluate, integration, observe, Check, Facts, Item};
use crate::error::AppError;

use super::{budget, snapshot, Context};

pub(super) fn run(ctx: &Context, budget: Option<&budget::Input>) -> Result<(), AppError> {
    let resources = snapshot::report(ctx, budget)?;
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

pub(super) fn summary(ctx: &Context, budget: Option<&budget::Input>) -> Result<(), AppError> {
    let resources = snapshot::report(ctx, budget)?;
    let revalidation = evidence(ctx, &integration::timestamp()?);
    ctx.current()?;
    snapshot::summary(&resources);
    println!("Platform evidence unavailable in offline view");
    if let Some(plan) = revalidation["plan"].as_object() {
        for row in plan["branch"].as_array().into_iter().flatten() {
            let references = row["checks"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|entry| {
                    Some(format!(
                        "{}/{}",
                        entry["item"].as_str()?,
                        entry["check"].as_str()?
                    ))
                })
                .collect::<Vec<_>>()
                .join(", ");
            println!(
                "  branch {} {} · {} · {} · [{}]",
                row["repository"], row["branch"], row["status"], row["next_action"], references
            );
        }
        for row in plan["combined"].as_array().into_iter().flatten() {
            println!(
                "  combined {} {} · {}",
                row["repository"], row["stage"], row["next_action"]
            );
        }
        for row in plan["merged"].as_array().into_iter().flatten() {
            println!(
                "  merged {} · {} · {}",
                row["repository"], row["status"], row["next_action"]
            );
        }
        for row in plan["shared_inputs"].as_array().into_iter().flatten() {
            println!(
                "  combined {} · shared path {} · {}",
                row["repository"], row["path"], row["next_action"]
            );
        }
    } else {
        println!(
            "Revalidation {} · {}",
            revalidation["status"], revalidation["reasons"]
        );
    }
    Ok(())
}

fn evidence(ctx: &Context, time: &str) -> Value {
    let unknown = |reason| json!({"status":"unknown", "reasons":[reason]});
    let unavailable = |reason| {
        json!({
            "status":"unknown","reasons":[reason],
            "platform":{"status":"unavailable","reason":"OFFLINE_PLATFORM_NOT_QUERIED","complete":null},
        })
    };
    let records = [&["review.json"][..], &["p1", "runs", "epoch.json"][..]];
    let fingerprint = |path: &[&str]| match ctx.directory.read(path) {
        Ok((_, bytes)) => Ok(crate::batch::run_record::hash(&bytes)),
        Err(RecordError::Missing) => Ok(String::new()),
        Err(_) => Err(()),
    };
    let before = records.map(fingerprint);
    let Ok(observed) = observe::collect(&ctx.dir, true) else {
        return unavailable("FORMAL_DELIVERY_OBSERVATION_UNAVAILABLE");
    };
    let Ok(formal) = evaluate::evaluate(&observed, "verify", "combine", &[], time) else {
        return unavailable("FORMAL_DELIVERY_VERDICT_UNAVAILABLE");
    };
    let mut items: Vec<_> = formal["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let item = ctx.batch.items.iter().find(|item| row["id"] == item.id)?;
            let fact = observed.facts.get(&item.id)?;
            let checks: Vec<_> = item
                .required_checks
                .iter()
                .filter_map(|id| {
                    ctx.batch
                        .checks
                        .iter()
                        .find(|definition| &definition.id == id)
                        .map(|check| entry(ctx, item, check, row, fact))
                })
                .collect();
            Some(json!({
                "item":item.id,"group":item.group,"repository":item.repo,"branch":item.branch,
                "disposition":row["disposition"],
                "formal_verdict":row["verdict"], "checks":checks,
            }))
        })
        .collect();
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
        return unavailable("EVIDENCE_SELECTION_UNAVAILABLE");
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
                check["current_inputs"] = Value::Null;
                check["candidate_paths"] = json!([]);
            }
            integration = unknown("EVIDENCE_SELECTION_CHANGED_DURING_READ");
        }
    }
    let plan = revalidation_plan(&items, &integration);
    for item in &mut items {
        for check in item["checks"].as_array_mut().into_iter().flatten() {
            if let Some(check) = check.as_object_mut() {
                check.remove("candidate_paths");
            }
        }
    }
    json!({
        "status":"observed", "source":"offline_verify", "observed_at":time, "items":items, "integration":integration,
        "platform":{"status":"unavailable","reason":"OFFLINE_PLATFORM_NOT_QUERIED","complete":null},
        "plan": plan,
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
    if inputs["path_impact"]["uncovered_paths"]
        .as_array()
        .is_some_and(|paths| !paths.is_empty())
    {
        unknown.insert("UNMAPPED_CHANGED_PATHS_REVIEW_REQUIRED");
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
        "current_inputs":inputs["current_inputs"],"original_inputs":inputs["original_inputs"],
        "candidate_paths":inputs["candidate_paths"],
        "check_requirements_digest":crate::batch::run_record::hash(&json!([check.kind,check.expected]).to_string().into_bytes()),
        "applicable_failures":counterexamples,"changed_inputs":changed,"reasons":reasons,
        "unknown_conditions":unknown,"path_impact":inputs["path_impact"],
        "suggested_targets":suggested, "gate":combined_gate,
    })
}

fn revalidation_plan(items: &[Value], integration: &Value) -> Value {
    let mut branch = BTreeMap::<String, Value>::new();
    let mut changed_paths = BTreeMap::<(&str, &str), BTreeSet<(&str, &str, &str)>>::new();
    for item in items.iter().filter(|item| item["disposition"] == "active") {
        let (Some(repo), Some(name), Some(id), Some(group)) = (
            item["repository"].as_str(),
            item["branch"].as_str(),
            item["item"].as_str(),
            item["group"].as_str(),
        ) else {
            continue;
        };
        for check in item["checks"].as_array().into_iter().flatten() {
            for path in strings(&check["candidate_paths"]) {
                changed_paths
                    .entry((repo, path))
                    .or_default()
                    .insert((id, group, name));
            }
            let status = &check["status"];
            let action = &check["next_action"];
            // An unknown current site cannot prove that two executions would
            // use the same checkout and inputs.
            let local_identity = if check["current_inputs"].is_object() {
                Value::Null
            } else {
                json!([id, check["check"]])
            };
            let key = json!([
                repo,
                name,
                status,
                action,
                check["selection"],
                check["current_inputs"],
                check["check_requirements_digest"],
                local_identity,
                if status == "retest" {
                    Value::Null
                } else {
                    check["original_run"].clone()
                },
            ])
            .to_string();
            let row = branch.entry(key).or_insert_with(|| {
                json!({
                    "scope":"branch_evidence_revalidation","execution_policy":"batch_check",
                    "repository":repo,"branch":name,"selection":check["selection"],"status":status,
                    "next_action":action,"current_inputs":check["current_inputs"],"checks":[],
                })
            });
            if let Some(refs) = row["checks"].as_array_mut() {
                refs.push(json!({
                    "item":id,"check":check["check"],"original_run":check["original_run"],
                    "attempt_id":check["attempt_id"],"evidence_id":check["evidence_id"],
                    "formal_verdict":check["formal_verdict"],"applicable_failures":check["applicable_failures"],
                    "changed_inputs":check["changed_inputs"],"reasons":check["reasons"],
                    "unknown_conditions":check["unknown_conditions"],"suggested_targets":check["suggested_targets"],
                    "gate":check["gate"],
                }));
            }
        }
    }
    let mut combined = BTreeMap::<(String, String), Value>::new();
    let mut merged = Vec::new();
    for repository in integration["repositories"].as_array().into_iter().flatten() {
        if repository["merged_candidate_plan"].is_object() {
            merged.push(repository["merged_candidate_plan"].clone());
        }
        for stage in repository["revalidation_gates"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let key = (stage["repository"].to_string(), stage["stage"].to_string());
            let row = combined.entry(key).or_insert_with(|| {
                let mut stage = stage.clone();
                stage["applies_to"] = json!([]);
                stage
            });
            if let Some(applies_to) = row["applies_to"].as_array_mut() {
                if !applies_to.contains(&repository["repository"]) {
                    applies_to.push(repository["repository"].clone());
                }
            }
        }
    }
    let shared_inputs: Vec<_> = changed_paths
        .into_iter()
        .filter_map(|((repo, path), items)| {
            let groups: BTreeSet<_> = items.iter().map(|(_, group, _)| *group).collect();
            (groups.len() > 1).then(|| {
                json!({
                    "scope":"combined_candidate","repository":repo,"path":path,"groups":groups,
                    "items":items.iter().map(|(id, _, _)| *id).collect::<BTreeSet<_>>(),
                    "reason":"MULTIPLE_GROUPS_TOUCH_SAME_PATH",
                    "next_action":"verify_shared_behavior_on_combined_candidate",
                    "gate":"final_candidate_validation",
                })
            })
        })
        .collect();
    json!({
        "branch":branch.into_values().collect::<Vec<_>>(),
        "combined":combined.into_values().collect::<Vec<_>>(),
        "shared_inputs":shared_inputs, "merged":merged,
        "combined_status":integration["status"],
        "combined_unknown_conditions":integration["reasons"],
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
