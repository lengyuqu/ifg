use std::collections::BTreeSet;

use serde_json::{json, Value};

use super::{seal, Atom, Document, Fields};
use crate::error::AppError;

pub(in crate::batch) fn append(
    header: &mut Value,
    rows: &mut Vec<Value>,
    prior: &Document,
    current: &Document,
    group: Option<&str>,
    selected: Option<&BTreeSet<&str>>,
) -> Result<(), AppError> {
    let mut changes = Vec::new();
    let mode = mode(prior, current);
    if matches!(mode, "same_revision" | "next_revision") {
        let ids: BTreeSet<_> = prior
            .deliveries
            .keys()
            .chain(current.deliveries.keys())
            .collect();
        let repos: BTreeSet<_> = ids
            .into_iter()
            .filter(|id| {
                selected.is_none_or(|items| {
                    items.contains(id.as_str())
                        || group.is_some_and(|group| {
                            prior
                                .deliveries
                                .get(*id)
                                .is_some_and(|entry| entry.group == group)
                        })
                })
            })
            .flat_map(|id| deliveries(&mut changes, prior, current, id))
            .collect();
        for repo in prior
            .repositories
            .keys()
            .chain(current.repositories.keys())
            .collect::<BTreeSet<_>>()
        {
            if selected.is_some() && !repos.contains(repo.as_str()) {
                continue;
            }
            let key = json!({"kind":"change","entity":"repository","id":repo});
            match (prior.repositories.get(repo), current.repositories.get(repo)) {
                (Some(before), Some(after)) => {
                    compare(&mut changes, &key, &before.fields, &after.fields, |_| true);
                }
                (Some(_), None) => entry(&mut changes, &key, "deleted", "complete_manifest"),
                (None, Some(_)) => entry(&mut changes, &key, "added", "complete_manifest"),
                (None, None) => {}
            }
        }
        if header["command"] == "integration" {
            integration(&mut changes, prior, current);
        }
    }
    header["comparison"] = json!({
        "mode":mode,
        "baseline":{
            "schema":prior.schema,"batch_id":prior.batch_id,"revision":prior.revision,
            "manifest_digest":prior.manifest_digest,"observed_at":prior.observed_at,
            "record_digest":seal(prior)?,"scope":prior.scope,"stage":prior.stage,
            "source":prior.source,"manifest_complete":prior.manifest_complete,
            "platform":prior.platform_capability,"remote_refs":prior.remote_capability,
            "deliveries":prior.deliveries.len(),"repositories":prior.repositories.len(),
        },
        "current":{
            "batch_id":current.batch_id,"revision":current.revision,
            "manifest_digest":current.manifest_digest,"stage":current.stage,
            "scope":header["scope"],"source":header["source"],
            "manifest_complete":current.manifest_complete,
            "platform":current.platform_capability,
        },
        "total":changes.len(),
    });
    rows.extend(changes);
    Ok(())
}

fn mode(prior: &Document, current: &Document) -> &'static str {
    if prior.batch_id != current.batch_id {
        return "different_batch";
    }
    let mut matched = false;
    for (id, repo) in &prior.repositories {
        if let Some(other) = current.repositories.get(id) {
            if other.identity_digest != repo.identity_digest {
                return "repository_identity_changed";
            }
            matched = true;
        }
    }
    if !matched {
        "repository_identity_changed"
    } else if prior.revision == current.revision {
        if prior.manifest_digest == current.manifest_digest {
            "same_revision"
        } else {
            "same_revision_manifest_changed"
        }
    } else if current.previous_revision == Some(prior.revision)
        && prior.revision.checked_add(1) == Some(current.revision)
    {
        "next_revision"
    } else {
        "revision_discontinuous"
    }
}

fn deliveries<'a>(
    rows: &mut Vec<Value>,
    prior: &'a Document,
    current: &'a Document,
    id: &str,
) -> Vec<&'a str> {
    let key = json!({"kind":"change","entity":"delivery","id":id});
    let (before, after) = (prior.deliveries.get(id), current.deliveries.get(id));
    let repos = before
        .into_iter()
        .chain(after)
        .map(|item| item.repo.as_str())
        .collect();
    let (before, after) = match (before, after) {
        (Some(before), Some(after)) => (before, after),
        (Some(_), None) => {
            entry(rows, &key, "deleted", "complete_manifest");
            return repos;
        }
        (None, Some(_)) => {
            entry(rows, &key, "added", "complete_manifest");
            return repos;
        }
        (None, None) => return repos,
    };
    if before.repo != after.repo {
        change(
            rows,
            &key,
            "repository",
            &json!(before.repo),
            &json!(after.repo),
            true,
        );
        return repos;
    }
    if before.group != after.group {
        change(
            rows,
            &key,
            "group",
            &json!(before.group),
            &json!(after.group),
            false,
        );
    }
    let same_stage = before.fields.get("evaluated_stage") == after.fields.get("evaluated_stage");
    let source = after.fields.get("delivery_source");
    let source_unavailable = matches!(source, Some(Atom::Text(s)) if matches!(s.as_str(), "unreadable" | "source_missing" | "not_queried"));
    if let Some(Atom::Text(status)) = source.filter(|_| source_unavailable) {
        if before.fields.get("delivery_source") != source {
            entry(rows, &key, status, "delivery_record");
        }
    }
    compare(
        rows,
        &key,
        &before.fields,
        &after.fields,
        |field| match field {
            "delivery_source" => false,
            "candidate_oid" | "delivery_digest" => !source_unavailable,
            "remote_oid" | "target_oid" => {
                before.fields.contains_key(field) && after.fields.contains_key(field)
            }
            "verdict" => same_stage,
            _ => true,
        },
    );
    if same_stage {
        for check in before
            .checks
            .keys()
            .chain(after.checks.keys())
            .collect::<BTreeSet<_>>()
        {
            let key = json!({"kind":"change","entity":"check","item":id,"id":check});
            match (before.checks.get(check), after.checks.get(check)) {
                (Some(first), Some(second)) => compare(rows, &key, first, second, |_| true),
                (None, Some(_)) => entry(rows, &key, "added", "evaluation"),
                (Some(_), None) if !source_unavailable => {
                    entry(rows, &key, "not_queried", "evaluation")
                }
                _ => {}
            }
        }
    }
    let active = matches!(after.fields.get("disposition"), Some(Atom::Text(s)) if s == "active");
    if prior.revision != current.revision && active {
        let mut row = key.clone();
        row["status"] = json!("retained");
        row["source"] = json!("complete_manifest");
        row["recheck"] = json!(after.fields.get("verdict") != Some(&Atom::Text("ready".into())));
        rows.push(row);
    }
    if before.platform != after.platform {
        match after.platform.as_str() {
            "observed" => entry(rows, &key, "source_now_observed", "ironforge"),
            "unavailable" => entry(rows, &key, "source_unavailable", "ironforge"),
            _ => {}
        }
    }
    repos
}

fn integration(rows: &mut Vec<Value>, prior: &Document, current: &Document) {
    for repo in prior
        .integration
        .keys()
        .chain(current.integration.keys())
        .collect::<BTreeSet<_>>()
    {
        let empty = Default::default();
        let before = prior.integration.get(repo).unwrap_or(&empty);
        let after = current.integration.get(repo).unwrap_or(&empty);
        for id in before.keys().chain(after.keys()).collect::<BTreeSet<_>>() {
            let key = json!({"kind":"change","entity":"stage","repo":(!repo.is_empty()).then_some(repo),"id":id});
            match (before.get(id), after.get(id)) {
                (Some(first), Some(second)) => compare(rows, &key, first, second, |_| true),
                (None, Some(_)) => entry(rows, &key, "added", "integration"),
                (Some(_), None) => entry(rows, &key, "source_missing", "integration"),
                (None, None) => {}
            }
        }
    }
}

fn compare(
    rows: &mut Vec<Value>,
    key: &Value,
    first: &Fields,
    second: &Fields,
    include: impl Fn(&str) -> bool,
) {
    for field in first.keys().chain(second.keys()).collect::<BTreeSet<_>>() {
        if include(field) && first.get(field) != second.get(field) {
            let recheck = matches!(
                field.as_str(),
                "candidate_oid"
                    | "local_oid"
                    | "remote_oid"
                    | "target_oid"
                    | "delivery"
                    | "delivery_digest"
                    | "evidence_id"
                    | "branch_digest"
                    | "policy_digest"
                    | "role"
                    | "validation_profile"
                    | "base_oid"
                    | "target_ref_digest"
                    | "oid"
                    | "tree_oid"
                    | "run_id"
            );
            change(
                rows,
                key,
                field,
                &json!(first.get(field)),
                &json!(second.get(field)),
                recheck,
            );
        }
    }
}

fn change(
    rows: &mut Vec<Value>,
    key: &Value,
    field: &str,
    before: &Value,
    after: &Value,
    recheck: bool,
) {
    let mut row = key.clone();
    row["status"] = json!(match (field, after.as_str()) {
        ("disposition", Some("replaced")) => "replaced",
        ("disposition", Some("cancelled")) => "cancelled",
        ("disposition", Some("not_applicable")) => "withdrawn",
        _ => "changed",
    });
    row["field"] = json!(field);
    row["before"] = before.clone();
    row["after"] = after.clone();
    if recheck {
        row["recheck"] = json!(true);
    }
    rows.push(row);
}

fn entry(rows: &mut Vec<Value>, key: &Value, status: &str, source: &str) {
    let mut row = key.clone();
    row["status"] = json!(status);
    row["source"] = json!(source);
    rows.push(row);
}
