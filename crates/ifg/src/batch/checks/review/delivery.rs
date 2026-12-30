use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::Value;

use super::{epoch, evidence_for_check, make_evidence, same_run_inputs, Inventory, Subject};
use crate::batch::checks::{policy, record_id, usage, Sealed, Selection, MAX_RUNS};
use crate::batch::observe::records::{self, Directory};
use crate::batch::{Batch, Check, Facts, Item};
use crate::error::AppError;

#[derive(Clone, Debug)]
pub(in crate::batch) enum RunEvidence {
    Unknown,
    Failed(Vec<String>),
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

fn subjects(batch: &Batch, item: &Item, delivery: &Value) -> BTreeSet<Subject> {
    let Some(head) = delivery["candidate_oid"]
        .as_str()
        .filter(|oid| records::full_oid(oid))
    else {
        return BTreeSet::new();
    };
    checks(batch, item)
        .map(|(_, selection)| Subject::new(item, head, &selection.label()))
        .collect()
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
        &subjects(batch, item, delivery),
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
    let subjects = subjects(batch, item, delivery);
    let mut originals = BTreeMap::new();
    for id in run_ids(delivery)? {
        let Some(sealed) = subjects
            .iter()
            .filter_map(|key| inventory.sealed.get(key))
            .find_map(|runs| runs.get(&id))
        else {
            // Read a missing reference directly to distinguish a deleted
            // result, invalid bytes, or a result outside the delivery scope.
            let (record, _) = directory
                .read(&["p1", "runs", &id, "result.json"])
                .map_err(|err| err.input("run result"))?;
            Sealed::validate(record, &id, batch, manifest)?;
            return Err(usage(
                "RUN_NOT_APPLICABLE: original result differs from the delivery",
            ));
        };
        let run = &sealed.result;
        if !run.eligible
            || run.case.is_some()
            || run.snapshot.dirty
            || run.repo != item.repo
            || run.branch != item.branch
            || !run.snapshot.head.eq_ignore_ascii_case(head)
            || !run.snapshot.base_oid.eq_ignore_ascii_case(&repo.base_oid)
        {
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

pub(in crate::batch) fn observe(
    path: &Path,
    batch: &Batch,
    manifest: &str,
    facts: &mut BTreeMap<String, Facts>,
) {
    let items: Vec<_> = batch
        .items
        .iter()
        .filter(|item| {
            item.disposition.as_deref().unwrap_or("active") == "active"
                && facts
                    .get(&item.id)
                    .is_some_and(|fact| backed_by_runs(&fact.delivery))
        })
        .collect();
    if items.is_empty() {
        return;
    }
    let subjects = items
        .iter()
        .flat_map(|item| subjects(batch, item, &facts[&item.id].delivery))
        .collect();
    let observed = (|| {
        let directory = Directory::open(path).map_err(|err| err.input("batch directory"))?;
        let before = epoch(&directory)?;
        let inventory = Inventory::scan(path, &directory, batch, manifest, &subjects)?;
        Ok::<_, AppError>((directory, before, inventory))
    })();
    for item in &items {
        let fact = facts.get_mut(&item.id).expect("observed item");
        let result = observed
            .as_ref()
            .ok()
            .and_then(|(directory, _, inventory)| {
                assess(directory, batch, manifest, item, &fact.delivery, inventory).ok()
            });
        if let Some(assessment) = result {
            fact.run_evidence = assessment
                .failures
                .into_iter()
                .map(|(check, ids)| (check, RunEvidence::Failed(ids)))
                .collect();
        } else {
            unavailable(item, fact);
        }
    }
    if let Ok((directory, before, _)) = observed {
        if !epoch(&directory).is_ok_and(|after| after == before) {
            for item in items {
                unavailable(item, facts.get_mut(&item.id).expect("observed item"));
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
