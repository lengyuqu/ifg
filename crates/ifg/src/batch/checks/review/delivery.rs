use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{json, Value};

use super::{epoch, evidence_for_check, make_evidence, same_run_inputs, Inventory, Subject};
use crate::batch::checks::{policy, record_id, usage, Sealed, Selection, MAX_RUNS};
use crate::batch::observe::records::{self, Directory, RecordError};
use crate::batch::{Batch, Check, Facts, Item};
use crate::error::AppError;

#[derive(Clone, Debug)]
pub(in crate::batch) enum RunEvidence {
    Unknown,
    Failed(Vec<String>),
}

#[derive(Clone, Debug, Default)]
pub(in crate::batch) struct AuditRuns {
    pub records: Vec<Value>,
    pub issue: Option<&'static str>,
}

#[derive(Default)]
pub(super) struct Assessment {
    pub(super) rows: Vec<Value>,
    pub(super) failures: BTreeMap<String, Vec<String>>,
}

fn uses_run(record: &Value) -> bool {
    record["details"].get("run_id").is_some()
}

fn backed_by_runs(delivery: &Value) -> bool {
    delivery.get("p1_run_ids").is_some()
        || delivery["evidence"]
            .as_array()
            .into_iter()
            .flatten()
            .any(uses_run)
}

pub(super) fn run_ids(delivery: &Value) -> Result<Vec<String>, AppError> {
    let ids = delivery["p1_run_ids"]
        .as_array()
        .filter(|ids| !ids.is_empty() && ids.len() <= MAX_RUNS)
        .and_then(|ids| {
            ids.iter()
                .map(|id| id.as_str().filter(|id| record_id(id)).map(str::to_owned))
                .collect::<Option<Vec<_>>>()
        })
        .filter(|ids| ids.windows(2).all(|pair| pair[0] < pair[1]))
        .ok_or_else(|| usage("RUN_REFERENCES_INVALID"))?;
    Ok(ids)
}

fn checks<'a>(batch: &'a Batch, item: &'a Item) -> impl Iterator<Item = (&'a Check, Selection)> {
    item.required_checks.iter().filter_map(|id| {
        let check = policy(batch, id)?;
        let selection = Selection::for_check(check).ok()?;
        check
            .accepts
            .iter()
            .any(|source| source == "local_review")
            .then_some((check, selection))
    })
}

fn subjects(batch: &Batch, item: &Item, head: Option<&str>) -> BTreeSet<Subject> {
    let Some(head) = head.filter(|oid| records::full_oid(oid)) else {
        return BTreeSet::new();
    };
    checks(batch, item)
        .map(|(_, selection)| Subject::new(item, head, &selection.label()))
        .collect()
}

fn audit_subjects(batch: &Batch, item: &Item, facts: &Facts) -> BTreeSet<Subject> {
    subjects(
        batch,
        item,
        facts.delivery["candidate_oid"]
            .as_str()
            .or(facts.local_oid.as_deref()),
    )
}

pub(super) fn assessment(
    path: &Path,
    directory: &Directory,
    batch: &Batch,
    manifest: &str,
    item: &Item,
    delivery: &Value,
) -> Result<Assessment, AppError> {
    run_ids(delivery)?;
    let inventory = Inventory::scan(
        path,
        directory,
        batch,
        manifest,
        &subjects(batch, item, delivery["candidate_oid"].as_str()),
        false,
    )?;
    assess(directory, batch, manifest, item, delivery, &inventory)
}

fn assess(
    directory: &Directory,
    batch: &Batch,
    manifest: &str,
    item: &Item,
    delivery: &Value,
    inventory: &Inventory,
) -> Result<Assessment, AppError> {
    let head = delivery["candidate_oid"].as_str().unwrap_or_default();
    let repo = batch
        .repos
        .iter()
        .find(|repo| repo.id == item.repo)
        .expect("declared repository");
    let subjects = subjects(batch, item, Some(head));
    let mut originals = BTreeMap::new();
    for id in run_ids(delivery)? {
        let Some(sealed) = original(inventory, &subjects, &id) else {
            let (record, _) = directory
                .read(&["p1", "runs", &id, "result.json"])
                .map_err(|err| err.input("run result"))?;
            Sealed::validate(record, &id, batch, manifest)?;
            return Err(usage(
                "RUN_NOT_APPLICABLE: original result differs from the delivery",
            ));
        };
        if !applicable(sealed, item, &repo.base_oid, head) {
            return Err(usage(
                "RUN_NOT_APPLICABLE: original result differs from the delivery",
            ));
        }
        originals.insert(id, sealed);
    }
    let mut assessment = Assessment::default();
    for (check, selection) in checks(batch, item) {
        let label = selection.label();
        let definition = selection.definition();
        let original_rows = evidence_for_check(check, &originals, |run| {
            run.selection == label && run.definition_digest == definition
        })?;
        let subject = Subject::new(item, head, &label);
        for row in &original_rows {
            let id = row["details"]["run_id"].as_str().expect("generated run ID");
            let original = &originals[id].result;
            if inventory.broken_for(&subject, &original.snapshot) {
                return Err(usage(
                    "RUN_RECORD_INVALID: an applicable result cannot be read",
                ));
            }
            for (new_id, sealed) in inventory.sealed.get(&subject).into_iter().flatten() {
                let new = &sealed.result;
                if !originals.contains_key(new_id)
                    && new.eligible
                    && new.case.is_none()
                    && same_run_inputs(new, original)
                    && make_evidence(new, check, &[])?.is_some_and(|row| row["outcome"] == "failed")
                {
                    let failures = assessment.failures.entry(check.id.clone()).or_default();
                    if !failures.contains(new_id) {
                        failures.push(new_id.clone());
                    }
                }
            }
        }
        assessment.rows.extend(original_rows);
        if assessment.rows.len() > MAX_RUNS {
            return Err(usage("too many evidence entries for one attempt"));
        }
    }
    let recorded: Vec<_> = delivery["evidence"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| uses_run(row))
        .collect();
    if assessment.rows.is_empty() || !assessment.rows.iter().eq(recorded) {
        return Err(usage(
            "DELIVERY_EVIDENCE_MISMATCH: evidence differs from the original results",
        ));
    }
    Ok(assessment)
}

fn original<'a>(
    inventory: &'a Inventory,
    subjects: &BTreeSet<Subject>,
    id: &str,
) -> Option<&'a Sealed> {
    subjects
        .iter()
        .filter_map(|key| inventory.sealed.get(key))
        .find_map(|runs| runs.get(id))
}

fn applicable(sealed: &Sealed, item: &Item, base: &str, head: &str) -> bool {
    let run = &sealed.result;
    run.eligible
        && run.case.is_none()
        && !run.snapshot.dirty
        && run.repo == item.repo
        && run.branch == item.branch
        && run.snapshot.head.eq_ignore_ascii_case(head)
        && run.snapshot.base_oid.eq_ignore_ascii_case(base)
}

fn record_details(sealed: &Sealed) -> Value {
    let run = &sealed.result;
    json!({
        "id":run.run_id, "digest":sealed.record_digest, "revision":run.revision,
        "candidate_oid":records::full_oid(&run.snapshot.head).then_some(&run.snapshot.head),
        "tree_oid":records::full_oid(&run.snapshot.tree_oid).then_some(&run.snapshot.tree_oid),
        "source":"controlled",
        "selection": (run.selection.len() <= 200).then_some(&run.selection),
        "outcome": matches!(run.result.outcome.as_str(), "passed" | "failed" | "unknown" | "incomplete")
            .then_some(&run.result.outcome),
        "supersedes":run.supersedes.iter().filter(|id| record_id(id)).collect::<Vec<_>>(),
    })
}

fn diagnostic(
    directory: &Directory,
    batch: &Batch,
    manifest: &str,
    item: &Item,
    delivery: &Value,
    inventory: Option<&Inventory>,
    assessment: Result<&Assessment, &AppError>,
) -> AuditRuns {
    let subjects = subjects(batch, item, delivery["candidate_oid"].as_str());
    let (ids, issue) = match run_ids(delivery) {
        Ok(ids) => (ids, None),
        Err(_) => (Vec::new(), Some("RUN_REFERENCES_INVALID")),
    };
    let head = delivery["candidate_oid"].as_str().unwrap_or_default();
    let base = &batch
        .repos
        .iter()
        .find(|repo| repo.id == item.repo)
        .expect("declared repo")
        .base_oid;
    let mut records = BTreeMap::new();
    for id in &ids {
        let (mut row, reason) =
            if let Some(sealed) = inventory.and_then(|runs| original(runs, &subjects, id)) {
                let reason = if applicable(sealed, item, base, head) {
                    if sealed
                        .result
                        .supersedes
                        .iter()
                        .any(|old| !ids.contains(old))
                    {
                        "RUN_REPLACEMENT_UNBOUND"
                    } else {
                        "RUN_ORIGINAL_VERIFIED"
                    }
                } else {
                    "RUN_NOT_APPLICABLE"
                };
                (record_details(sealed), reason)
            } else {
                match directory.read(&["p1", "runs", id, "result.json"]) {
                    Ok((value, _)) => match Sealed::verify(value, id) {
                        Ok(sealed) => {
                            let reason = if sealed.result.batch_id == batch.batch_id
                                && sealed.result.revision < batch.revision
                            {
                                "RUN_REVISION_OUTDATED"
                            } else if !sealed.in_scope(batch, manifest) {
                                "RUN_SCOPE_MISMATCH"
                            } else if inventory.is_none() {
                                "RUN_INVENTORY_UNAVAILABLE"
                            } else {
                                "RUN_NOT_APPLICABLE"
                            };
                            (record_details(&sealed), reason)
                        }
                        Err(_) => (json!({"id": id}), "RUN_RECORD_INVALID"),
                    },
                    Err(RecordError::Missing) => (json!({"id": id}), "RUN_RECORD_MISSING"),
                    Err(RecordError::Invalid) => (json!({"id": id}), "RUN_RECORD_INVALID"),
                    Err(RecordError::Unavailable) => (json!({"id": id}), "RUN_RECORD_UNAVAILABLE"),
                }
            };
        row["reason"] = reason.into();
        records.insert(id.clone(), row);
    }
    if let (Some(inventory), Ok(assessment)) = (inventory, assessment) {
        for id in assessment.failures.values().flatten() {
            if let Some(sealed) = original(inventory, &subjects, id) {
                let mut row = record_details(sealed);
                row["reason"] = "UNSUBMITTED_RUN_FAILURE".into();
                records.insert(id.clone(), row);
            }
        }
    }
    for id in inventory
        .into_iter()
        .flat_map(|inventory| inventory.unfinished_ids(&subjects))
    {
        records.entry(id.to_owned()).or_insert_with(|| {
            json!({
                "id": id, "source":"controlled", "reason":"RUN_UNFINISHED", "unreferenced":true,
            })
        });
    }
    let issue = issue.or_else(|| match assessment.err() {
        Some(AppError::Usage(error)) if error.starts_with("DELIVERY_EVIDENCE_MISMATCH") => {
            Some("DELIVERY_EVIDENCE_MISMATCH")
        }
        Some(AppError::Usage(error)) if error.starts_with("RETRY_SCOPE_MISMATCH") => {
            Some("RUN_REPLACEMENT_INVALID")
        }
        Some(AppError::Usage(error)) if error.starts_with("RUN_RECORD_INVALID: an applicable") => {
            Some("APPLICABLE_RUN_UNVERIFIABLE")
        }
        _ => None,
    });
    AuditRuns {
        records: records.into_values().collect(),
        issue,
    }
}

pub(in crate::batch) fn observe(
    path: &Path,
    batch: &Batch,
    manifest: &str,
    facts: &mut BTreeMap<String, Facts>,
    audit: bool,
) {
    let items: Vec<_> = batch
        .items
        .iter()
        .filter(|item| {
            item.disposition.as_deref().unwrap_or("active") == "active"
                && facts.get(&item.id).is_some_and(|fact| {
                    backed_by_runs(&fact.delivery) || (audit && fact.local_oid.is_some())
                })
        })
        .collect();
    if items.is_empty() {
        return;
    }
    let inventory_subjects = items
        .iter()
        .flat_map(|item| {
            let facts = &facts[&item.id];
            if audit {
                audit_subjects(batch, item, facts)
            } else {
                subjects(batch, item, facts.delivery["candidate_oid"].as_str())
            }
        })
        .collect();
    let observed = (|| {
        let directory = Directory::open(path).map_err(|err| err.input("batch directory"))?;
        let before = epoch(&directory)?;
        let inventory = Inventory::scan(
            path,
            &directory,
            batch,
            manifest,
            &inventory_subjects,
            audit,
        )?;
        Ok::<_, AppError>((directory, before, inventory))
    })();
    for item in &items {
        let fact = facts.get_mut(&item.id).expect("observed item");
        let backed = backed_by_runs(&fact.delivery);
        if let Ok((directory, _, inventory)) = &observed {
            if backed {
                let result = assess(directory, batch, manifest, item, &fact.delivery, inventory);
                if audit {
                    fact.audit_runs = diagnostic(
                        directory,
                        batch,
                        manifest,
                        item,
                        &fact.delivery,
                        Some(inventory),
                        result.as_ref(),
                    );
                }
                if let Ok(assessment) = result {
                    fact.run_evidence = assessment
                        .failures
                        .into_iter()
                        .map(|(check, ids)| (check, RunEvidence::Failed(ids)))
                        .collect();
                } else {
                    unavailable(item, fact);
                }
            } else if audit {
                let keys = audit_subjects(batch, item, fact);
                fact.audit_runs.records = inventory.unfinished_ids(&keys).map(|id| json!({
                    "id":id, "source":"controlled", "reason":"RUN_UNFINISHED", "unreferenced":true,
                })).collect();
            }
        } else if backed {
            unavailable(item, fact);
            if audit {
                let directory = Directory::open(path);
                let error = observed.as_ref().err().expect("inventory error");
                fact.audit_runs = match directory {
                    Ok(directory) => diagnostic(
                        &directory,
                        batch,
                        manifest,
                        item,
                        &fact.delivery,
                        None,
                        Err(error),
                    ),
                    Err(_) => AuditRuns::default(),
                };
                if matches!(error, AppError::Other(_)) {
                    fact.audit_runs.issue = Some("OBSERVATION_CHANGED");
                } else if fact.audit_runs.records.is_empty() && fact.audit_runs.issue.is_none() {
                    fact.audit_runs.issue = Some("RUN_INVENTORY_UNAVAILABLE");
                }
            }
        }
    }
    if let Ok((directory, before, _)) = observed {
        if !epoch(&directory).is_ok_and(|after| after == before) {
            for item in items {
                let fact = facts.get_mut(&item.id).expect("observed item");
                if backed_by_runs(&fact.delivery) {
                    unavailable(item, fact);
                    if audit {
                        fact.audit_runs = AuditRuns {
                            issue: Some("OBSERVATION_CHANGED"),
                            ..Default::default()
                        };
                    }
                }
            }
        }
    }
}

fn unavailable(item: &Item, fact: &mut Facts) {
    // A mixed historical delivery can still carry unrelated manual evidence.
    let rows = fact.delivery["evidence"].as_array();
    let automated = |id: &str| {
        rows.into_iter()
            .flatten()
            .any(|row| row["check_id"] == id && uses_run(row))
    };
    let identified = item.required_checks.iter().any(|id| automated(id));
    fact.run_evidence = item
        .required_checks
        .iter()
        .filter(|id| !identified || automated(id))
        .map(|id| (id.clone(), RunEvidence::Unknown))
        .collect();
}
