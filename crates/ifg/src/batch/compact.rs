//! Small, paginated projections of the authoritative collaboration reports.
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::path::Path;

use serde_json::{json, Value};

use crate::error::AppError;

use super::observe::records::Directory;
use super::run_record::hash;
use super::{handoff, paging, snapshot, Batch, Facts, Snapshot};

pub(crate) struct ResumeOptions<'a> {
    pub group: Option<&'a str>,
    pub cursor: Option<&'a str>,
    pub ironforge: bool,
    pub since: Option<&'a Path>,
}

pub(crate) fn current_manifest(dir: &Path, observed_digest: &str) -> Result<bool, AppError> {
    let directory = Directory::open(dir).map_err(|err| err.input("batch directory"))?;
    let (_, bytes) = directory
        .read(&["batch.json"])
        .map_err(|err| err.input("batch.json"))?;
    Ok(observed_digest.strip_prefix("sha256:") == Some(hash(&bytes).as_str()))
}

pub(crate) fn resume(
    snapshot: &Snapshot,
    report: &Value,
    manifest_digest: &str,
    offline: bool,
    args: ResumeOptions<'_>,
    prior: Option<&snapshot::Document>,
    detail_rows: Vec<Value>,
) -> Result<Value, AppError> {
    let mut rows = deliveries(snapshot, report, true);
    let first = rows
        .iter()
        .find(|row| row["kind"] == "item" && row["required"] == true && row["verdict"] != "ready")
        .map(|row| {
            project(
                row,
                &["id", "repo", "stage", "verdict", "next_action", "reason"],
            )
        });
    let continuing = rows
        .iter()
        .filter(|row| row["can_continue"] == true)
        .count();
    let mut header = json!({
        "schema":"ifg.collab.compact/1", "command":"resume",
        "batch_id":report["batch_id"], "revision":report["revision"],
        "manifest_digest":manifest_digest, "observed_at":report["observed_at"],
        "source":if offline {"offline"} else {"configured_sources"},
        "handoffs_requested":args.ironforge,
        "stage":report["stage"], "verdict":report["verdict"], "complete":report["complete"],
        "scope":{
            "kind":if args.group.is_some() {"group"} else {report["scope"]["kind"].as_str().unwrap_or("subset")},
            "group":args.group, "known":report["scope"]["known"],
            "selected":entries(&report["scope"]["selected"]).count(),
            "added_dependencies":entries(&report["scope"]["added_dependencies"]).count(),
        },
        "counts":report["counts"],
        "batch_counts":batch_counts(&snapshot.batch, report["scope"]["kind"] == "batch"),
        "integration_scope":report["integration_scope"]["kind"],
        "first_incomplete":first,
        "can_continue_count":continuing,
        "expand":["collab resume --batch BATCH", "collab batch integration --batch BATCH --compact",
                  "collab batch runs --batch BATCH show RUN_ID", "collab handoff list TASK_ID"],
    });
    let mut reasons = entries(&report["reasons"])
        .map(reason_row)
        .collect::<Vec<_>>();
    if let Some(first_reason) = reasons.first() {
        header["reason"] = first_reason["code"].clone();
        if header["first_incomplete"].is_null() {
            header["first_incomplete"] = json!({
                "stage":report["stage"], "source":"batch_evaluate",
                "reason":first_reason["code"], "next_action":"review_batch_scope",
            });
        }
    }
    for reason in &mut reasons {
        reason["kind"] = json!("scope_reason");
    }
    rows.splice(0..0, reasons);
    if args.group.is_some() {
        for item in entries(&report["items"]) {
            let task = platform_task(
                item,
                item["id"].as_str().and_then(|id| snapshot.facts.get(id)),
            );
            rows.extend(handoff::live_rows(snapshot, item, task, args.ironforge));
        }
        rows.extend(detail_rows);
    }
    if let Some(prior) = prior {
        let current =
            snapshot::Document::collect(snapshot, report, manifest_digest, args.ironforge, []);
        let selection = (report["scope"]["kind"] != "batch").then(|| {
            entries(&report["items"])
                .filter_map(|item| item["id"].as_str())
                .collect()
        });
        snapshot::append(
            &mut header,
            &mut rows,
            prior,
            &current,
            args.group,
            selection.as_ref(),
        )?;
    }
    paging::page(header, "entries", rows, args.cursor)
}

pub(super) fn batch_counts(batch: &Batch, evaluated: bool) -> Value {
    let active = || {
        batch
            .items
            .iter()
            .filter(|item| item.disposition.as_deref().unwrap_or("active") == "active")
    };
    let groups: BTreeSet<_> = active().map(|item| &item.group).collect();
    let branches: BTreeSet<_> = active().map(|item| (&item.repo, &item.branch)).collect();
    json!({
        "deliveries":batch.items.len(), "active":active().count(),
        "required":active().filter(|item| item.required).count(),
        "inactive":batch.items.len()-active().count(), "groups":groups.len(),
        "branches":branches.len(), "evaluated":evaluated,
    })
}

pub(super) fn deliveries(
    snapshot: &Snapshot,
    report: &Value,
    show_handoff_details: bool,
) -> Vec<Value> {
    let positions: BTreeMap<_, _> = snapshot
        .batch
        .items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let repo = snapshot
                .batch
                .repos
                .iter()
                .position(|repo| repo.id == item.repo);
            (item.id.as_str(), (repo, index))
        })
        .collect();
    let added: BTreeSet<_> = entries(&report["scope"]["added_dependencies"])
        .filter_map(Value::as_str)
        .collect();
    let warnings =
        entries(&report["warnings"]).fold(BTreeMap::<_, Vec<_>>::new(), |mut acc, row| {
            if let Some(item) = row["item"].as_str() {
                acc.entry(item).or_default().push(row["code"].clone());
            }
            acc
        });
    let mut items: Vec<_> = entries(&report["items"]).collect();
    items.sort_by_key(|row| {
        let blocked = row["required"] == true && row["verdict"] != "ready";
        let priority = match (blocked, row["own_verdict"] == "ready") {
            (true, false) => 0,
            (true, true) => 1,
            _ => 2,
        };
        (
            priority,
            row["evaluated_stage"] == "combine",
            row["id"].as_str().and_then(|id| positions.get(id)),
        )
    });
    items
        .into_iter()
        .flat_map(|item| {
            let id = item["id"].as_str().unwrap_or_default();
            delivery(
                item,
                snapshot.facts.get(id),
                added.contains(id),
                warnings.get(id),
                show_handoff_details,
            )
        })
        .collect()
}

fn delivery(
    item: &Value,
    facts: Option<&Facts>,
    prerequisite: bool,
    warnings: Option<&Vec<Value>>,
    show_handoff_details: bool,
) -> Vec<Value> {
    let mut row = project(
        item,
        &[
            "id",
            "repo",
            "group",
            "required",
            "verdict",
            "own_verdict",
            "handoff_verdict",
            "candidate_oid",
            "next_action",
            "disposition",
            "replaced_by",
        ],
    );
    row["kind"] = json!("item");
    row["stage"] = item["evaluated_stage"].clone();
    row["source"] = json!("batch_evaluate");
    row["scope"] = json!(if prerequisite {
        "prerequisite"
    } else {
        "selected"
    });
    row["can_continue"] = json!(
        item["disposition"] == "active"
            && entries(&item["dependencies"]).all(|dep| dep["verdict"] == "ready")
    );
    if item["owner"].is_string() && (show_handoff_details || item["owner"] != item["group"]) {
        row["owner_label"] = item["owner"].clone();
    }
    let platform_task = platform_task(item, facts);
    row["owner"] = owner(platform_task);
    if row["owner"]["status"] != "unverified" {
        if let Some(context) = facts.and_then(|facts| facts.handoff_context.as_object()) {
            if let Some(state) = context.get("owner_state") {
                row["owner"]["session_state"] = state.clone();
            }
            if let Some(eligibility) = context.get("claim") {
                row["owner"]["claim"] = eligibility.clone();
            }
        }
    }
    if let Some(task) = platform_task {
        let status = task["status"].as_str().filter(|status| {
            matches!(
                *status,
                "open" | "in_progress" | "waiting" | "blocked" | "done"
            )
        });
        row["platform"] = json!({
            "id":task["id"], "version":task["version"], "status":status, "source":"ironforge",
            "completion":platform_completion(task, facts.map(|facts| &facts.completion)),
        });
    } else if item["task_id"].is_string() {
        row["platform"] = json!({"status":"unverified", "task_id":item["task_id"]});
    }
    if let Some(facts) = facts {
        if let Some(digest) = facts.digest.as_ref().filter(|_| show_handoff_details) {
            row["delivery_digest"] = json!(digest);
        }
        if item["task_id"].is_string() {
            row["platform_handoff"] = if facts.handoff.is_null() {
                json!({"status":"not_queried"})
            } else if platform_task.is_some() {
                facts.handoff.clone()
            } else {
                json!({"status":"unavailable","source":"ironforge"})
            };
        }
    }
    let mut reasons = entries(&item["reasons"])
        .map(reason_row)
        .collect::<Vec<_>>();
    reasons.sort_by(|left, right| left["code"].as_str().cmp(&right["code"].as_str()));
    if let Some(reason) = entries(&item["reasons"]).next() {
        row["reason"] = reason["code"].clone();
    }
    let checks = entries(&item["checks"])
        .map(|check| project(check, &["id", "verdict", "source", "evidence_id"]));
    let dependencies = entries(&item["dependencies"]).map(|dependency| {
        let mut result = project(
            dependency,
            &["item", "task_id", "resolved_item", "requires", "verdict"],
        );
        result["source"] = json!(if dependency["task_id"].is_string() {
            "ironforge"
        } else {
            "manifest"
        });
        result
    });
    let conditions = ["default_conditions", "custom_conditions"]
        .into_iter()
        .flat_map(|section| entries(&item["platform"][section]))
        .map(|condition| {
            project(
                condition,
                &["id", "verdict", "reason", "source", "custom", "evidence_id"],
            )
        });
    let mut details = Vec::new();
    append_detail(&mut row, &mut details, "reasons", reasons);
    append_detail(&mut row, &mut details, "dependencies", dependencies);
    append_detail(&mut row, &mut details, "checks", checks);
    append_detail(&mut row, &mut details, "platform_conditions", conditions);
    if !show_handoff_details && item["verdict"] == "ready" {
        if let Some(fields) = row.as_object_mut() {
            for key in ["own_verdict", "handoff_verdict", "scope", "can_continue"] {
                fields.remove(key);
            }
        }
    }
    append_detail(
        &mut row,
        &mut details,
        "warnings",
        warnings
            .into_iter()
            .flatten()
            .filter(|warning| show_handoff_details || **warning != "CI_NOT_QUERIED")
            .cloned(),
    );
    let mut result = vec![row];
    result.extend(details);
    result
}

fn append_detail(
    item: &mut Value,
    details: &mut Vec<Value>,
    section: &str,
    values: impl IntoIterator<Item = Value>,
) {
    let records: Vec<_> = values.into_iter().collect();
    if records.is_empty() {
        return;
    }
    // A dense item can have hundreds of dependencies or checks. Keep its
    // headline together and let the same cursor cover the excess details.
    if item.to_string().len() + Value::Array(records.clone()).to_string().len() <= 1800 {
        item[section] = Value::Array(records);
    } else {
        for value in records {
            details.push(json!({
                "kind":"item_detail", "item":item["id"], "section":section, "detail":value,
            }));
        }
    }
}

fn platform_task<'a>(item: &Value, facts: Option<&'a Facts>) -> Option<&'a Value> {
    let facts = facts?;
    let task = &facts.task;
    let task_id = item["task_id"].as_str()?;
    // The normal judge validates the task before checking completion.
    // The completion response can be absent while the task itself is current.
    (!facts.issues.iter().any(|reason| {
        matches!(
            reason.as_str(),
            "OBSERVATION_CHANGED"
                | "PLATFORM_UNBOUND"
                | "PLATFORM_MISMATCH"
                | "PLATFORM_UNAVAILABLE"
        )
    }) && task["id"] == task_id
        && item["declared_status"].is_string()
        && !entries(&item["reasons"]).any(|row| row["code"] == "PLATFORM_MISMATCH"))
    .then_some(task)
}

fn platform_completion(task: &Value, completion: Option<&Value>) -> Value {
    let Some(completion) = completion.filter(|completion| {
        completion["task_id"] == task["id"]
            && completion["task_version"] == task["version"]
            && completion["declared_status"] == task["status"]
    }) else {
        return Value::Null;
    };
    let overall = |value: &Value| {
        value
            .as_str()
            .filter(|state| matches!(*state, "all_satisfied" | "unsatisfied" | "incomplete"))
            .map(str::to_owned)
    };
    json!({
        "overall":overall(&completion["overall"]),
        "defined_overall":overall(&completion["defined"]["overall"]),
        "declared_done_without_evidence":completion["declared_done_without_evidence"].as_bool(),
    })
}

fn owner(task: Option<&Value>) -> Value {
    let Some(task) = task else {
        return json!({"status":"unverified"});
    };
    match task.get("owner_session_id") {
        Some(Value::Null) => json!({"status":"unassigned","source":"ironforge"}),
        Some(Value::String(session))
            if session.len() == 36
                && session.bytes().enumerate().all(|(index, byte)| {
                    if matches!(index, 8 | 13 | 18 | 23) {
                        byte == b'-'
                    } else {
                        byte.is_ascii_hexdigit()
                    }
                }) =>
        {
            json!({"status":"observed","source":"ironforge","session_id":session})
        }
        _ => json!({"status":"unverified"}),
    }
}

pub(super) fn entries(array: &Value) -> impl Iterator<Item = &Value> {
    array.as_array().into_iter().flatten()
}

pub(super) fn project(value: &Value, keys: &[&str]) -> Value {
    Value::Object(
        keys.iter()
            .filter_map(|key| {
                value
                    .get(*key)
                    .filter(|value| !value.is_null())
                    .map(|value| ((*key).to_owned(), value.clone()))
            })
            .collect(),
    )
}

fn reason_row(value: &Value) -> Value {
    project(
        value,
        &[
            "code",
            "item",
            "resolved_item",
            "task_id",
            "requires",
            "check_id",
            "evidence_id",
            "condition_id",
            "source",
        ],
    )
}

pub(crate) fn write(value: &Value) -> Result<(), AppError> {
    let mut stdout = io::stdout().lock();
    let error = || AppError::Io("could not write compact collaboration report".into());
    serde_json::to_writer(&mut stdout, value).map_err(|_| error())?;
    writeln!(stdout).map_err(|_| error())?;
    stdout.flush().map_err(|_| error())
}
