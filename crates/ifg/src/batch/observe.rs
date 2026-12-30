use std::collections::{BTreeMap, VecDeque};
use std::path::Path;

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::error::AppError;

use super::{Batch, Facts, Item, Snapshot};
use records::{Directory, Local, RecordError};

pub(crate) mod git;
pub(crate) mod inventory;
pub(crate) mod records;

#[cfg(test)]
mod tests;

/// Observe only the explicitly chosen delivery records and trusted Git bindings.
pub fn collect(dir: &Path, offline: bool) -> Result<Snapshot, AppError> {
    collect_selected(dir, offline, "combine", &[])
}

/// Read facts for the requested items and prerequisites at the given stage.
pub fn collect_selected(
    dir: &Path,
    offline: bool,
    stage: &str,
    selected: &[String],
) -> Result<Snapshot, AppError> {
    Ok(collect_with_scope(dir, offline, stage, selected, None)?.snapshot)
}

pub(crate) struct SelectedSnapshot {
    pub snapshot: Snapshot,
    pub manifest_digest: String,
    pub selected_items: Vec<String>,
}

/// Resolve an optional manifest group against the same revision used for observation.
pub(crate) fn collect_with_scope(
    dir: &Path,
    offline: bool,
    stage: &str,
    selected: &[String],
    group: Option<&str>,
) -> Result<SelectedSnapshot, AppError> {
    let mut data = read_inputs(dir, offline, stage, selected, group)?;
    super::checks::review::observe(
        dir,
        &data.snapshot.batch,
        &data.manifest_digest,
        &mut data.snapshot.facts,
    );
    Ok(data)
}

fn read_inputs(
    dir: &Path,
    offline: bool,
    stage: &str,
    selected: &[String],
    group: Option<&str>,
) -> Result<SelectedSnapshot, AppError> {
    let directory = Directory::open(dir).map_err(|err| err.input("batch directory"))?;
    let (batch, bytes) = records::manifest(&directory)?;
    let selected_items = match group {
        Some(group) => {
            let items: Vec<_> = batch
                .items
                .iter()
                .filter(|item| item.group == group)
                .map(|item| item.id.clone())
                .collect();
            if items.is_empty() {
                return Err(AppError::NotFound("group is absent from batch.json".into()));
            }
            items
        }
        None => selected.to_vec(),
    };
    let scope = observation_scope(&batch, stage, &selected_items)?;
    let local = Local::load(&directory, &batch)?;
    let review = directory.optional("review.json")?;
    let selections = match review.as_ref() {
        Some(review) => records::selections(review, &batch)?,
        None => BTreeMap::new(),
    };

    let mut facts = BTreeMap::new();
    for item in batch
        .items
        .iter()
        .filter(|item| scope.contains_key(item.id.as_str()))
    {
        let mut observed = Facts::default();
        if let Some(Some(selection)) = selections.get(item.id.as_str()) {
            let attempt = selection["attempt_id"]
                .as_str()
                .expect("validated attempt ID");
            let filename = format!("{attempt}.json");
            match directory.read(&["deliveries", &item.id, &filename]) {
                Ok((delivery, bytes)) => {
                    observed.delivery = delivery;
                    observed.digest = Some(format!("sha256:{:x}", Sha256::digest(&bytes)));
                }
                Err(err) => issue(
                    &mut observed,
                    match err {
                        RecordError::Missing => "DELIVERY_MISSING",
                        RecordError::Invalid => "DELIVERY_INVALID",
                        RecordError::Unavailable => "DELIVERY_UNAVAILABLE",
                    },
                ),
            }
        }
        facts.insert(item.id.clone(), observed);
    }
    let (binding, issues) = super::dispatch::publication_issues(&directory, &batch, &bytes);
    for (item, code) in issues {
        if let Some(facts) = facts.get_mut(item) {
            facts.publication_issue = Some(code);
        }
    }
    let mut batch = batch;
    batch.platform_binding = binding;
    drop(directory);

    for repo in &batch.repos {
        let items = batch
            .items
            .iter()
            .filter(|item| item.repo == repo.id && scope.contains_key(item.id.as_str()))
            .collect::<Vec<_>>();
        git::observe(repo, &items, &local, &selections, offline, &mut facts);
    }
    let manifest_digest = format!("sha256:{:x}", Sha256::digest(bytes));
    Ok(SelectedSnapshot {
        snapshot: Snapshot {
            batch,
            review: review.unwrap_or(Value::Null),
            facts,
        },
        manifest_digest,
        selected_items,
    })
}

fn observation_scope(
    batch: &Batch,
    stage: &str,
    selected: &[String],
) -> Result<BTreeMap<String, bool>, AppError> {
    let combine = match stage {
        "handoff" => false,
        "combine" => true,
        _ => return Err(AppError::Usage("unknown observation stage".into())),
    };
    if selected.is_empty() {
        return Ok(batch
            .items
            .iter()
            .map(|item| (item.id.clone(), combine))
            .collect());
    }
    let items: BTreeMap<&str, &Item> = batch
        .items
        .iter()
        .map(|item| (item.id.as_str(), item))
        .collect();
    let mut pending = VecDeque::new();
    for id in selected {
        let item = items
            .get(id.as_str())
            .ok_or_else(|| AppError::NotFound("item is absent from batch.json".into()))?;
        pending.push_back((*item, combine));
    }
    let mut observed = BTreeMap::new();
    while let Some((item, combine)) = pending.pop_front() {
        if observed
            .get(item.id.as_str())
            .is_some_and(|previous| *previous || !combine)
        {
            continue;
        }
        observed.insert(item.id.clone(), combine);
        match item.disposition.as_deref().unwrap_or("active") {
            "replaced" => {
                if let Some(replacement) = item.replaced_by.as_deref().and_then(|id| items.get(id))
                {
                    pending.push_back((*replacement, combine));
                }
            }
            "active" => {
                for dependency in item
                    .dependencies
                    .iter()
                    .filter(|dependency| combine || dependency.at == "handoff")
                {
                    if let Some(prerequisite) = items.get(dependency.item.as_str()) {
                        pending.push_back((*prerequisite, dependency.requires == "combine"));
                    }
                }
                if item.task_id.is_some()
                    && batch
                        .repos
                        .iter()
                        .any(|repo| repo.id == item.repo && repo.kind == "ironforge")
                {
                    // Platform task edges are discovered later from the selected repository.
                    for peer in batch
                        .items
                        .iter()
                        .filter(|peer| peer.repo == item.repo && peer.task_id.is_some())
                    {
                        pending.push_back((peer, false));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(observed)
}

fn issue(facts: &mut Facts, code: &str) {
    facts.issues.push(code.into());
}

/// Preserve the selected scope while asking the normal evidence observer for
/// its per-run findings. Never enable remote reads for a local audit.
pub(super) fn collect_for_audit(
    dir: &Path,
    selected: &[String],
) -> Result<(Snapshot, String), AppError> {
    if selected.iter().any(|id| id.is_empty()) {
        return Err(AppError::Usage("empty audit item selection".into()));
    }
    let mut data = read_inputs(dir, true, "combine", selected, None)?;
    debug_assert_eq!(data.selected_items, selected);
    super::checks::review::observe_with_audit(
        dir,
        &data.snapshot.batch,
        &data.manifest_digest,
        &mut data.snapshot.facts,
        true,
    );
    Ok((data.snapshot, data.manifest_digest))
}
