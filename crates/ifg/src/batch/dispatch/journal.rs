use std::collections::BTreeMap;
use std::fs::File;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::input::{object_id, read_manifest, Inputs};
use super::plan::{Action, Plan};
use super::{changed, digest, json_digest, now, Failure};
use crate::batch::observe::records::{Directory, RecordError};
use crate::batch::prepare::{
    files,
    publication::{source_digest, Transition},
};
use crate::error::AppError;

const LOCK: &str = ".ifg-p1.lock";
const ROOT: &str = "p1/dispatch";
const SCHEMA: &str = "ifg.collab.dispatch-journal/1";

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Proof {
    RequestAcknowledged,
    SameRequestAcknowledged,
    OperatorBound,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Receipt {
    pub payload_digest: String,
    pub attempts: u64,
    pub observed_at: String,
    pub object_id: Option<String>,
    pub proof: Option<Proof>,
    pub last_failure: Option<Failure>,
    pub verified: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Publication {
    pub revision: u64,
    pub manifest_digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_prepare_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bindings: Option<PublishedBindings>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::batch) struct PublishedBindings {
    anchor: String,
    group_id: String,
    tasks: BTreeMap<String, String>,
}

impl PublishedBindings {
    fn from_journal(journal: &Journal, inputs: &Inputs) -> Result<Self, AppError> {
        let anchor = inputs.anchor_key.clone().ok_or_else(|| {
            AppError::Usage("publication requires a manifest anchor repository".into())
        })?;
        let group_id = journal
            .bound_id(&journal.plan.actions[0])
            .ok_or_else(changed)?;
        let tasks = journal
            .plan
            .actions
            .iter()
            .filter(|action| action.kind == super::plan::Kind::Task)
            .map(|action| {
                let index = action.index.ok_or_else(invalid)?;
                let task = journal.bound_id(action).ok_or_else(changed)?;
                Ok((inputs.targets[index].item.id.clone(), task.to_owned()))
            })
            .collect::<Result<_, AppError>>()?;
        Ok(Self {
            anchor,
            group_id: group_id.into(),
            tasks,
        })
    }

    pub(super) fn from_manifest(batch: &crate::batch::Batch) -> Result<Self, AppError> {
        Ok(Self {
            anchor: batch.anchor.clone().ok_or_else(changed)?,
            group_id: batch.group_id.clone().ok_or_else(changed)?,
            tasks: batch
                .items
                .iter()
                .filter_map(|item| {
                    item.task_id
                        .as_ref()
                        .map(|task| (item.id.clone(), task.clone()))
                })
                .collect(),
        })
    }

    pub(super) fn matches_published_batch(&self, batch: &crate::batch::Batch) -> bool {
        batch.anchor.as_deref() == Some(&self.anchor)
            && batch.group_id.as_deref() == Some(&self.group_id)
            && batch.items.iter().all(|item| {
                self.tasks
                    .get(&item.id)
                    .is_none_or(|id| item.task_id.as_ref() == Some(id))
            })
    }

    pub(in crate::batch) fn manifest(
        &self,
        mut manifest: Value,
        revision: u64,
    ) -> Result<Value, AppError> {
        let next_revision = revision.checked_add(1).ok_or_else(changed)?;
        if (!manifest["group_id"].is_null() && manifest["group_id"] != self.group_id)
            || (!manifest["anchor"].is_null() && manifest["anchor"] != self.anchor)
            || !matches!(manifest["revision"].as_u64(), Some(value) if value == revision || value == next_revision)
        {
            return Err(changed());
        }
        manifest["previous_revision"] = json!(revision);
        manifest["revision"] = json!(next_revision);
        manifest["change_note"] = json!("Bind verified IronForge dispatch group and tasks.");
        manifest["anchor"] = json!(self.anchor);
        manifest["group_id"] = json!(self.group_id);
        let entries = manifest["items"].as_array_mut().ok_or_else(invalid)?;
        for (item, task) in &self.tasks {
            let entry = entries
                .iter_mut()
                .find(|entry| entry["id"] == *item)
                .ok_or_else(changed)?;
            if !entry["task_id"].is_null() && entry["task_id"] != *task {
                return Err(changed());
            }
            entry["task_id"] = json!(task);
        }
        crate::batch::observe::records::parse_manifest(manifest.clone())?;
        Ok(manifest)
    }

    pub(in crate::batch) fn bytes(manifest: &Value) -> Result<Vec<u8>, AppError> {
        let mut bytes = serde_json::to_vec_pretty(manifest).map_err(|_| invalid())?;
        bytes.push(b'\n');
        Ok(bytes)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Journal {
    pub plan: Plan,
    pub receipts: BTreeMap<String, Receipt>,
    pub publication: Option<Publication>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prepared_plan_digest: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    schema: String,
    record_digest: String,
    data: Journal,
}

impl Journal {
    pub fn new(plan: Plan) -> Self {
        Self {
            plan,
            receipts: BTreeMap::new(),
            publication: None,
            prepared_plan_digest: None,
        }
    }

    pub fn bound_id(&self, action: &Action) -> Option<&str> {
        self.receipts
            .get(&action.op_id)
            .filter(|receipt| receipt.verified)
            .and_then(|receipt| receipt.object_id.as_deref())
    }
}

pub(super) fn read(root: &Path) -> Result<Option<Journal>, AppError> {
    load(root).map(|(journal, _)| journal)
}

fn load(root: &Path) -> Result<(Option<Journal>, Option<Vec<u8>>), AppError> {
    let Some(bytes) = files::bytes(&root.join(ROOT).join("journal.json"))? else {
        return Ok((None, None));
    };
    Ok((
        Some(parse(
            serde_json::from_slice(&bytes).map_err(|_| invalid())?,
        )?),
        Some(bytes),
    ))
}

pub(super) fn read_directory(directory: &Directory) -> Result<Option<Journal>, AppError> {
    match directory.read(&["p1", "dispatch", "journal.json"]) {
        Ok((value, _)) => parse(value).map(Some),
        Err(RecordError::Missing) => Ok(None),
        Err(_) => Err(invalid()),
    }
}

fn parse(value: Value) -> Result<Journal, AppError> {
    let stored: Stored = serde_json::from_value(value).map_err(|_| invalid())?;
    let record = stored.data;
    if stored.schema != SCHEMA
        || stored.record_digest != json_digest(&json!(record))
        || record.plan.actions.is_empty()
        || record
            .prepared_plan_digest
            .as_deref()
            .is_some_and(|digest| !valid_digest(digest))
        || record.publication.as_ref().is_some_and(|publication| {
            publication.revision < 2
                || publication.revision.saturating_sub(1) > record.plan.revision
                || !valid_digest(&publication.manifest_digest)
                || publication
                    .previous_prepare_digest
                    .as_deref()
                    .is_some_and(|value| !valid_digest(value))
                || publication.bindings.as_ref().is_some_and(|bindings| {
                    !object_id(&bindings.group_id)
                        || bindings.tasks.is_empty()
                        || bindings.tasks.values().any(|id| !object_id(id))
                })
        })
        || record.receipts.iter().any(|(id, receipt)| {
            !record.plan.actions.iter().any(|action| action.op_id == *id)
                || receipt.attempts == 0
                || receipt.object_id.is_some() != receipt.proof.is_some()
                || receipt.verified && receipt.object_id.is_none()
                || receipt
                    .object_id
                    .as_deref()
                    .is_some_and(|id| !object_id(id))
        })
    {
        return Err(invalid());
    }
    Ok(record)
}

fn valid_digest(value: &str) -> bool {
    value
        .strip_prefix("sha256:")
        .is_some_and(|hash| hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

fn invalid() -> AppError {
    AppError::Other(
        "DISPATCH_RECORD_INVALID: journal schema, digest, or receipt did not validate".into(),
    )
}

pub(super) struct Writer<'a> {
    inputs: &'a Inputs,
    _execution_lock: File,
    previous: Option<Vec<u8>>,
    pub wrote: bool,
}

impl<'a> Writer<'a> {
    pub fn open(inputs: &'a Inputs) -> Result<(Self, Option<Journal>), AppError> {
        let _batch_lock = files::lock(&inputs.root.join(LOCK))?;
        inputs.check_current()?;
        let path = inputs.root.join(ROOT);
        files::dir(&path, true)?;
        let execution_lock = files::lock(&path.join("execute.lock"))?;
        let (journal, previous) = load(&inputs.root)?;
        Ok((
            Self {
                inputs,
                _execution_lock: execution_lock,
                previous,
                wrote: false,
            },
            journal,
        ))
    }

    pub fn save_plan(&mut self, journal: &mut Journal) -> Result<(), AppError> {
        let _batch_lock = files::lock(&self.inputs.root.join(LOCK))?;
        self.inputs.check_current()?;
        journal.prepared_plan_digest = source_digest(
            &self.inputs.root,
            &self.inputs.batch_id,
            self.inputs.revision,
            &self.inputs.manifest_digest,
        )?;
        self.persist(journal)
    }

    pub fn save(&mut self, journal: &Journal, recheck_inputs: bool) -> Result<(), AppError> {
        let _batch_lock = files::lock(&self.inputs.root.join(LOCK))?;
        if recheck_inputs {
            self.inputs.check_current()?;
        }
        self.persist(journal)
    }

    fn persist(&mut self, journal: &Journal) -> Result<(), AppError> {
        let data = Stored {
            schema: SCHEMA.into(),
            record_digest: json_digest(&json!(journal)),
            data: journal.clone(),
        };
        let bytes = serde_json::to_vec_pretty(&data).map_err(|_| invalid())?;
        files::publish(
            &self.inputs.root.join(ROOT).join("journal.json"),
            &bytes,
            self.previous.as_deref(),
        )?;
        self.previous = Some(bytes);
        self.wrote = true;
        Ok(())
    }

    pub fn begin(
        &mut self,
        journal: &mut Journal,
        action: &Action,
        body: &Value,
    ) -> Result<bool, AppError> {
        let payload_digest = json_digest(body);
        let receipt = journal
            .receipts
            .entry(action.op_id.clone())
            .or_insert_with(|| Receipt {
                payload_digest: payload_digest.clone(),
                attempts: 0,
                observed_at: now(),
                object_id: None,
                proof: None,
                last_failure: None,
                verified: false,
            });
        if receipt.payload_digest != payload_digest || receipt.object_id.is_some() {
            return Err(changed());
        }
        let retry = receipt.attempts > 0;
        receipt.attempts = receipt.attempts.checked_add(1).ok_or_else(invalid)?;
        receipt.last_failure = None;
        receipt.observed_at = now();
        self.save(journal, true)?;
        Ok(retry)
    }

    pub fn failed(
        &mut self,
        journal: &mut Journal,
        action: &Action,
        error: Failure,
    ) -> Result<(), AppError> {
        let receipt = journal
            .receipts
            .get_mut(&action.op_id)
            .ok_or_else(invalid)?;
        receipt.last_failure = Some(error);
        receipt.observed_at = now();
        self.save(journal, false)
    }

    pub fn received(
        &mut self,
        journal: &mut Journal,
        action: &Action,
        id: String,
        proof: Proof,
        verified: bool,
    ) -> Result<(), AppError> {
        if journal.receipts.iter().any(|(other, receipt)| {
            other != &action.op_id && receipt.object_id.as_deref() == Some(id.as_str())
        }) {
            return Err(changed());
        }
        let receipt = journal
            .receipts
            .get_mut(&action.op_id)
            .ok_or_else(invalid)?;
        if receipt
            .object_id
            .as_ref()
            .is_some_and(|existing| *existing != id)
        {
            return Err(changed());
        }
        receipt.object_id = Some(id);
        receipt.proof = Some(proof);
        receipt.last_failure = None;
        receipt.verified = verified;
        receipt.observed_at = now();
        // A response can arrive after the coordinator replaces batch.json.
        // Retain its evidence under the original journal before stopping.
        self.save(journal, false)
    }

    pub fn publish(&mut self, journal: &mut Journal) -> Result<bool, AppError> {
        let _batch_lock = files::lock(&self.inputs.root.join(LOCK))?;
        self.inputs.check_current()?;
        let (manifest, previous) = read_manifest(&self.inputs.root)?;
        let bindings = PublishedBindings::from_journal(journal, self.inputs)?;
        let revision = journal.plan.revision.checked_add(1).ok_or_else(changed)?;
        let manifest = bindings.manifest(manifest, journal.plan.revision)?;
        let next = PublishedBindings::bytes(&manifest)?;
        let next_digest = digest(&next);
        let existing = journal
            .publication
            .as_ref()
            .filter(|published| published.revision == revision);
        let origin = existing
            .and_then(|publication| publication.previous_prepare_digest.as_deref())
            .or(journal.prepared_plan_digest.as_deref());
        if existing.is_some_and(|publication| {
            publication.manifest_digest != next_digest
                || publication
                    .bindings
                    .as_ref()
                    .is_some_and(|recorded| *recorded != bindings)
        }) {
            return Err(changed());
        }

        let transition = Transition::load(
            &self.inputs.root,
            &journal.plan.batch_id,
            journal.plan.revision,
            origin,
            &bindings,
            &next,
        )?;
        let publication = Publication {
            revision,
            manifest_digest: next_digest,
            previous_prepare_digest: transition
                .as_ref()
                .map(|plan| plan.origin_digest().to_owned()),
            bindings: Some(bindings),
        };
        let mut writes = journal.publication.as_ref() != Some(&publication);
        if writes {
            journal.publication = Some(publication);
            self.persist(journal)?;
        }
        if let Some(transition) = transition {
            transition.apply(&mut writes)?;
        } else if previous != next {
            files::publish(&self.inputs.root.join("batch.json"), &next, Some(&previous))?;
            writes = true;
        }
        Ok(writes)
    }
}
