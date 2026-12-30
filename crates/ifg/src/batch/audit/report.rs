use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Value};

use super::{values, Observation};

#[derive(Clone, Ord, PartialOrd, Eq, PartialEq)]
struct Impact<'a> {
    item: &'a str,
    stage: &'a str,
    indirect: bool,
    required: bool,
}

#[derive(Default)]
struct Gaps<'a>(BTreeMap<(&'static str, String, String), BTreeSet<Impact<'a>>>);

impl<'a> Gaps<'a> {
    fn add(&mut self, kind: &'static str, id: &str, reason: &str, impact: Impact<'a>) {
        self.0
            .entry((kind, id.into(), reason.into()))
            .or_default()
            .insert(impact);
    }

    fn rows(self, items: &[&'a Value]) -> Vec<Value> {
        let mut rows = Vec::new();
        for ((kind, id, reason), mut impacts) in self.0 {
            for item in items {
                if values(&item["root_causes"]).any(|root| {
                    let root = field(root, "item");
                    root != item["id"]
                        && impacts
                            .iter()
                            .any(|impact| !impact.indirect && impact.item == root)
                }) && !impacts.iter().any(|impact| impact.item == item["id"])
                {
                    impacts.insert(impact(item, true));
                }
            }
            let required = impacts.iter().any(|impact| impact.required);
            let key = json!([kind, id, reason]);
            let (category, action) = classify(&reason);
            rows.push(json!({
                "kind":"gap", "ref":key, "reason":reason, "category":category,
                "source":source(kind), "required":required, "action":action,
            }));
            rows.extend(impacts.into_iter().map(|impact| {
                json!({
                    "kind":"impact", "ref":key, "item":impact.item, "stage":impact.stage,
                    "indirect":impact.indirect, "required":impact.required,
                })
            }));
        }
        rows
    }
}

pub(super) fn project(observed: &Observation) -> (Value, Vec<Value>) {
    let report = &observed.evaluated;
    let selected: BTreeSet<_> = values(&report["scope"]["selected"])
        .filter_map(Value::as_str)
        .collect();
    let items: Vec<_> = values(&report["items"]).collect();
    let deps = values(&report["scope"]["added_dependencies"]).count();
    let mut gaps = Gaps::default();
    let mut run_rows = BTreeMap::new();
    let mut replacements = BTreeSet::new();
    let mut evidence_rows = Vec::new();
    for item in &items {
        let id = field(item, "id");
        let facts = &observed.snapshot.facts[id];
        let mut selections = values(&observed.snapshot.review["selections"])
            .filter(|selection| selection["item_id"] == id);
        let chosen = selections.next().filter(|_| selections.next().is_none());
        let attempt = chosen.and_then(|row| row["attempt_id"].as_str());
        let relative = attempt.map(|attempt| format!("deliveries/{id}/{attempt}.json"));
        let delivery_source = if facts.digest.is_none() {
            "unknown"
        } else if values(&facts.delivery["evidence"])
            .any(|row| row["details"].get("run_id").is_some())
        {
            if values(&facts.delivery["evidence"]).any(|row| row["source"] == "manual") {
                "mixed"
            } else {
                "controlled"
            }
        } else if values(&facts.delivery["evidence"]).any(|row| row["source"] == "manual") {
            "manual"
        } else {
            "legacy"
        };
        evidence_rows.push(json!({
            "kind":"item", "id":id, "repo":item["repo"], "selected":selected.contains(id),
            "required":item["required"], "stage":item["evaluated_stage"],
            "verdict":item["verdict"], "own_verdict":item["own_verdict"],
            "source":delivery_source, "candidate_oid":item["candidate_oid"],
            "local_oid":item["local_oid"], "remote_oid":item["remote_oid"],
            "target_oid":item["target_oid"], "disposition":item["disposition"],
            "attempt":attempt, "delivery_ref":relative, "delivery_digest":facts.digest,
            "recorded_revision":facts.delivery["revision"],
        }));
        let direct = impact(item, false);
        for reason in values(&item["reasons"]) {
            let code = field(reason, "code");
            if matches!(
                code,
                "DEPENDENCY_BLOCKED" | "DEPENDENCY_UNKNOWN" | "DEPENDENCY_STALE"
            ) {
                continue;
            }
            if code == "DELIVERY_RUN_FAILED"
                || (code == "RUN_RECORD_UNVERIFIABLE"
                    && (facts.audit_runs.issue.is_some()
                        || facts.audit_runs.records.iter().any(|row| {
                            row["unreferenced"] != true && row["reason"] != "RUN_ORIGINAL_VERIFIED"
                        })))
            {
                continue;
            }
            if code == "EVIDENCE_UNAVAILABLE" && facts.digest.is_none() {
                continue;
            }
            let (kind, reference) = match code {
                "DELIVERY_MISSING"
                | "DELIVERY_INVALID"
                | "DELIVERY_UNAVAILABLE"
                | "DELIVERY_DIGEST_UNAVAILABLE" => ("delivery", relative.as_deref().unwrap_or(id)),
                "REVIEW_INVALID" => ("review", "review.json"),
                "EVIDENCE_UNCONFIRMED" | "EVIDENCE_ID_CONFLICT" => (
                    "acknowledgement",
                    reason["evidence_id"].as_str().unwrap_or(id),
                ),
                _ => (reason_kind(code), id),
            };
            gaps.add(kind, reference, code, direct.clone());
        }
        if let Some(reason) = facts.audit_runs.issue {
            gaps.add(
                "delivery",
                relative.as_deref().unwrap_or(id),
                reason,
                direct.clone(),
            );
        }
        for run in &facts.audit_runs.records {
            let run_id = field(run, "id");
            let reason = field(run, "reason");
            if reason != "RUN_ORIGINAL_VERIFIED" {
                let mut affected = direct.clone();
                affected.required &= run["unreferenced"] != true;
                gaps.add("run", run_id, reason, affected);
            }
            let row = run_rows.entry(run_id).or_insert_with(|| {
                let mut row = run.clone();
                row["kind"] = "run".into();
                row.as_object_mut()
                    .expect("run projection")
                    .remove("supersedes");
                let file = if reason == "RUN_UNFINISHED" {
                    "intent.json"
                } else {
                    "result.json"
                };
                row["path"] = format!("p1/runs/{run_id}/{file}").into();
                row
            });
            // One original may be reported as a late failure for one item but
            // explicitly referenced by another. Preserve the verified record.
            if row["digest"].is_null() && run["digest"].is_string() {
                row["digest"] = run["digest"].clone();
            }
            for previous in values(&run["supersedes"]).filter_map(Value::as_str) {
                replacements.insert((run_id, previous));
            }
            evidence_rows.push(json!({
                "kind":"run_reference", "item":id, "stage":item["evaluated_stage"],
                "run_id":run_id, "reason":reason,
            }));
        }
        evidence_rows.extend(values(&item["dependencies"]).map(|edge| {
            json!({
                "kind":"dependency", "item":id, "stage":item["evaluated_stage"],
                "prerequisite":edge["item"], "resolved_item":edge["resolved_item"],
                "requires":edge["requires"], "verdict":edge["verdict"], "task_id":edge["task_id"],
            })
        }));
        for check in values(&item["checks"]) {
            let check_id = field(check, "id");
            evidence_rows.push(json!({
                "kind":"check", "item":id, "check_id":check_id,
                "verdict":check["verdict"], "source":check["source"],
                "evidence_id":check["evidence_id"],
            }));
            for evidence in values(&check["observations"]) {
                let reference = values(&facts.delivery["evidence"]).find(|row| {
                    row["id"] == evidence["evidence_id"] && row["check_id"] == check_id
                });
                evidence_rows.push(json!({
                    "kind":"evidence", "item":id, "check_id":check_id,
                    "id":evidence["evidence_id"], "source":evidence["declared_source"],
                    "acknowledged_source":evidence["source"], "recorded_outcome":evidence["outcome"],
                    "verdict":evidence["verdict"], "candidate_oid":evidence["evidence_oid"],
                    "run_id":reference.and_then(|row| row["details"]["run_id"].as_str())
                        .filter(|id| id.len() <= 128 && id.bytes().all(|ch| ch.is_ascii_alphanumeric() || b"._-".contains(&ch))),
                    "review_ref": "review.json",
                }));
            }
        }
    }
    for reason in values(&report["reasons"]) {
        let code = field(reason, "code");
        let (category, action) = classify(code);
        evidence_rows.push(json!({
            "kind":"gap", "reason":code, "category":category, "source":"manifest",
            "required":true, "action":action, "item":reason["item"],
        }));
    }
    let mut rows = gaps.rows(&items);
    for saved in &observed.integration {
        let mut row = saved.clone();
        row.as_object_mut()
            .expect("integration audit row")
            .remove("bundle_inputs");
        let reason = field(&row, "reason");
        let (category, action) = if row["verdict"] == "ready" {
            ("verified", "inspect_candidate")
        } else {
            classify(reason)
        };
        row["category"] = category.into();
        row["action"] = action.into();
        if row["kind"] == "integration_run" {
            if let Some(id) = row["run_id"].as_str() {
                row["path"] = format!("p1/integration-runs/{id}/result.json").into();
            }
        }
        if required_gap(&row) {
            let key = json!([
                row["kind"],
                row["repo"],
                row["stage"],
                row["run_id"],
                row["reason"],
            ]);
            row["ref"] = key.clone();
            rows.extend(
                items
                    .iter()
                    .filter(|item| item["disposition"] == "active")
                    .filter(|item| row["repo"].is_null() || item["repo"] == row["repo"])
                    .map(|item| {
                        json!({
                            "kind":"impact", "ref":key, "item":item["id"], "stage":row["stage"],
                            "indirect":false, "required":item["required"],
                            "potential":row["candidate_scope"] == "unknown",
                        })
                    }),
            );
        }
        rows.push(row);
    }
    // Show mandatory gaps first. Individual impact rows keep shared
    // references pageable regardless of how many deliveries they affect.
    rows.sort_by_key(|row| (!required_gap(row), row["required"] != true));
    rows.extend(evidence_rows);
    rows.extend(run_rows.into_values());
    rows.extend(replacements.into_iter().map(|(id, previous)| {
        json!({
            "kind":"run_replacement", "run_id":id, "supersedes":previous,
        })
    }));
    let mut required = rows.iter().filter(|row| required_gap(row));
    let first = required
        .next()
        .map(|row| json!({"reason": row["reason"], "action":row["action"], "ref":row["ref"]}));
    let required_gaps = required.count() + usize::from(first.is_some());
    let header = json!({
        "schema":"ifg.collab.audit/1", "batch_id":report["batch_id"], "revision":report["revision"],
        "manifest_digest":observed.manifest_digest, "observed_at":report["observed_at"],
        "scope":{"kind":report["scope"]["kind"], "selected_count":selected.len(), "dependency_count":deps},
        "source":"offline", "writes_performed":false, "verdict":report["verdict"],
        "scope_facts_digest": format!("sha256:{}", super::run_record::hash(
            json!(observed.item_tokens()).to_string().as_bytes()
        )),
        "counts":report["counts"], "required_gaps":required_gaps, "first_gap":first,
        "audit_status":if required_gaps == 0 { "complete" } else { "attention" },
    });
    (header, rows)
}

fn required_gap(row: &Value) -> bool {
    row["required"] == true
        && matches!(
            field(row, "kind"),
            "gap" | "integration" | "integration_run"
        )
        && row["verdict"] != "ready"
}

fn field<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or_default()
}

fn impact(item: &Value, indirect: bool) -> Impact<'_> {
    Impact {
        item: field(item, "id"),
        stage: field(item, "evaluated_stage"),
        indirect,
        required: item["required"] == true,
    }
}

fn reason_kind(code: &str) -> &'static str {
    if code.starts_with("DEPENDENCY_") {
        "dependency"
    } else if code.starts_with("PLATFORM_") {
        "platform"
    } else if code.starts_with("REMOTE_")
        || code.starts_with("LOCAL_")
        || code.starts_with("WORKTREE_")
    {
        "git"
    } else {
        "item"
    }
}

fn source(kind: &str) -> &'static str {
    match kind {
        "run" | "delivery" | "review" | "acknowledgement" => "local_record",
        "git" => "local_git",
        "platform" => "platform",
        _ => "delivery_evaluator",
    }
}

fn classify(reason: &str) -> (&'static str, &'static str) {
    match reason {
        "OBSERVATION_CHANGED" => ("unstable", "refresh_audit"),
        "RUN_UNFINISHED" => ("unfinished", "inspect_intent"),
        "UNSUBMITTED_RUN_FAILURE" | "CHECK_FAILED" | "RUN_DID_NOT_PROVE_SUCCESS" => {
            ("failed", "inspect_original")
        }
        "RUN_NOT_APPLICABLE"
        | "RUN_SCOPE_MISMATCH"
        | "EVIDENCE_INPUT_UNKNOWN"
        | "RUN_LOCKFILE_IDENTITY_UNCONFIRMED" => ("incomparable", "compare_record_inputs"),
        "CI_NOT_QUERIED"
        | "CI_LIVE_RESULT_UNAVAILABLE"
        | "PLATFORM_OFFLINE"
        | "PLATFORM_NOT_QUERIED"
        | "REMOTE_OFFLINE"
        | "PR_SOURCE_NOT_QUERIED"
        | "HISTORICAL_OBSERVATION_ONLY"
        | "INTEGRATION_RUN_TARGET_NOT_QUERIED"
        | "LIVE_PR_OBSERVATION_REQUIRED" => ("not_queried", "inspect_source"),
        "MANUAL_RUN_RECORDED" => ("manual", "inspect_original"),
        "INTEGRATION_RUN_ORIGINAL_VERIFIED" => ("verified", "inspect_original"),
        code if code.ends_with("_MISSING")
            || code.ends_with("_NOT_RECORDED")
            || code == "NOT_DELIVERED"
            || code == "NO_MATCHING_CONTROLLED_RUN" =>
        {
            ("missing", "locate_original")
        }
        code if code.ends_with("_INVALID")
            || code.ends_with("_MISMATCH")
            || code.ends_with("_CONFLICT") =>
        {
            ("invalid", "inspect_original")
        }
        code if code.ends_with("_UNAVAILABLE") || code.ends_with("_UNVERIFIABLE") => {
            ("unavailable", "inspect_source")
        }
        code if code.ends_with("_CHANGED") || code.ends_with("_OUTDATED") => {
            ("outdated", "compare_record_inputs")
        }
        _ => ("unconfirmed", "inspect_delivery"),
    }
}
