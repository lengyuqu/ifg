use std::collections::BTreeMap;
use std::fs::File;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::input::{object_id, read_manifest, Inputs};
use super::plan::{Action, Plan};
use super::{changed, digest, json_digest, now, Failure};
use crate::batch::prepare::files;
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

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Publication {
    pub revision: u64,
    pub manifest_digest: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Journal {
    pub plan: Plan,
    pub receipts: BTreeMap<String, Receipt>,
    pub publication: Option<Publication>,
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
    let stored: Stored = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    let record = stored.data;
    if stored.schema != SCHEMA
        || stored.record_digest != json_digest(&json!(record))
        || record.plan.actions.is_empty()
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
    Ok((Some(record), Some(bytes)))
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

    pub fn save(&mut self, journal: &Journal, recheck_inputs: bool) -> Result<(), AppError> {
        let _batch_lock = files::lock(&self.inputs.root.join(LOCK))?;
        if recheck_inputs {
            self.inputs.check_current()?;
        }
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
        let (mut manifest, previous) = read_manifest(&self.inputs.root)?;
        if journal.publication.as_ref().is_some_and(|published| {
            published.revision == self.inputs.revision
                && published.manifest_digest == digest(&previous)
        }) {
            return Ok(false);
        }
        self.inputs.check_current()?;
        let anchor = self.inputs.anchor_key.as_ref().ok_or_else(|| {
            AppError::Usage("publication requires a manifest anchor repository".into())
        })?;
        let group = journal
            .bound_id(&journal.plan.actions[0])
            .ok_or_else(changed)?;
        if self
            .inputs
            .existing_group
            .as_deref()
            .is_some_and(|id| id != group)
        {
            return Err(changed());
        }
        let revision = journal.plan.revision.checked_add(1).ok_or_else(changed)?;
        manifest["previous_revision"] = json!(journal.plan.revision);
        manifest["revision"] = json!(revision);
        manifest["change_note"] = json!("Bind verified IronForge dispatch group and tasks.");
        manifest["anchor"] = json!(anchor);
        manifest["group_id"] = json!(group);
        let entries = manifest["items"].as_array_mut().ok_or_else(invalid)?;
        for action in &journal.plan.actions {
            let Some(index) = action.index else { continue };
            if action.kind != super::plan::Kind::Task {
                continue;
            }
            let target = &self.inputs.targets[index];
            let entry = entries
                .iter_mut()
                .find(|entry| entry["id"] == target.item.id)
                .ok_or_else(invalid)?;
            let task = journal.bound_id(action).ok_or_else(changed)?;
            if !entry["task_id"].is_null() && entry["task_id"] != task {
                return Err(changed());
            }
            entry["task_id"] = json!(task);
        }
        crate::batch::observe::records::parse_manifest(manifest.clone())?;
        let mut next = serde_json::to_vec_pretty(&manifest).map_err(|_| invalid())?;
        next.push(b'\n');
        journal.publication = Some(Publication {
            revision,
            manifest_digest: digest(&next),
        });
        self.save(journal, true)?;
        let _batch_lock = files::lock(&self.inputs.root.join(LOCK))?;
        self.inputs.check_current()?;
        files::publish(&self.inputs.root.join("batch.json"), &next, Some(&previous))?;
        Ok(true)
    }
}
