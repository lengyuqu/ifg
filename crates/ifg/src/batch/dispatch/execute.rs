use std::collections::{BTreeMap, BTreeSet};

use ifg_client::{collab_segment, SessionCredentials};
use serde_json::{json, Value};

use super::input::{Inputs, Target};
use super::journal::{Journal, Proof, Writer};
use super::plan::{self, Action, Kind};
use super::remote::{response_id, timed_read, timed_write, Remote};
use super::{changed, json_digest, Failure};
use crate::error::AppError;

pub(super) enum StepError {
    Local(AppError),
    Remote(Failure),
}

impl From<AppError> for StepError {
    fn from(error: AppError) -> Self {
        Self::Local(error)
    }
}

impl From<Failure> for StepError {
    fn from(error: Failure) -> Self {
        Self::Remote(error)
    }
}

pub(super) struct Execution<'a, 'b> {
    pub remote: &'a Remote<'b>,
    pub inputs: &'a Inputs,
    pub account: i64,
    pub sessions: &'a BTreeMap<String, SessionCredentials>,
    pub journal: &'a mut Journal,
    pub writer: &'a mut Writer<'a>,
    pub requests: usize,
}

impl Execution<'_, '_> {
    pub async fn action(&mut self, action: &Action) -> Result<String, StepError> {
        // Recheck stable repository identity, actor, current write permission
        // and capability before looking up or changing a remote object.
        check_access(self.remote, self.inputs, self.account, action).await?;
        if let Some(receipt) = self.journal.receipts.get(&action.op_id) {
            if let (Some(id), Some(proof)) = (&receipt.object_id, receipt.proof) {
                let id = id.clone();
                verify_object(self.remote, self.inputs, self.journal, action, &id).await?;
                if !receipt.verified {
                    self.writer
                        .received(self.journal, action, id.clone(), proof, true)?;
                }
                return Ok(id);
            }
        }

        if let Some(failure @ (Failure::KeyConflict | Failure::Rejected)) = self
            .journal
            .receipts
            .get(&action.op_id)
            .and_then(|receipt| receipt.last_failure)
        {
            return Err(failure.into());
        }
        if self.account != self.journal.plan.account_id {
            return Err(Failure::ActorChanged.into());
        }
        let session = self
            .sessions
            .get(&action.repo.name)
            .filter(|session| session.id == action.session_id)
            .ok_or(Failure::ActorChanged)?;
        self.remote.live_session(&action.repo, session).await?;
        let collab = self.remote.collab(&action.repo);
        let target = action.index.map(|index| &self.inputs.targets[index]);
        let group = group_id(self.journal);
        let body = match action.kind {
            Kind::Group => plan::group_body(action, self.inputs),
            Kind::Task => {
                let target = target.expect("task target");
                if group.is_none() {
                    return Err(Failure::Dependency.into());
                }
                if let Some(owner) = &target.template.owner_session_id {
                    self.remote.live_id(&target.repo, owner).await?;
                }
                let pinned = action.template.as_ref().expect("task template");
                // Use the frozen commit even if the source branch advanced.
                if plan::pin(self.remote, target, pinned.rules_commit.as_deref()).await? != *pinned
                {
                    return Err(Failure::Mismatch.into());
                }
                plan::task_body(action, target)
            }
            Kind::Link => {
                let index = action.index.expect("link target");
                let group = group.ok_or(Failure::Dependency)?;
                let task = task_id(self.journal, index).ok_or(Failure::Dependency)?;
                let task_action = &self.journal.plan.actions[index + 1];
                verify_task(self.remote, target.expect("link target"), task_action, task).await?;
                let (version, _) =
                    checked_group(self.remote, self.inputs, self.journal, group, None).await?;
                let expected = i64::try_from(index + 1).expect("bounded batch size");
                if version != expected
                    && (version != expected + 1
                        || !self.journal.receipts.contains_key(&action.op_id))
                {
                    return Err(Failure::GroupChanged.into());
                }
                plan::link_body(action, target.expect("link target"), task, expected)
            }
        };
        let replay = self.writer.begin(self.journal, action, &body)?;
        self.requests += 1;
        let response = match action.kind {
            Kind::Group => timed_write(collab.create_group(&body, Some(session))).await,
            Kind::Task => timed_write(collab.create_task_from_template(&body, session)).await,
            Kind::Link => {
                let group = group_id(self.journal).ok_or(Failure::Dependency)?;
                timed_write(collab.add_group_link(group, &body, Some(session))).await
            }
        };
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                self.writer.failed(self.journal, action, error)?;
                return Err(error.into());
            }
        };
        let object = if action.kind == Kind::Task {
            &response["task"]
        } else {
            &response
        };
        let id = response_id(object).map_err(|_| Failure::Unknown)?;
        let proof = if replay {
            Proof::SameRequestAcknowledged
        } else {
            Proof::RequestAcknowledged
        };
        self.writer
            .received(self.journal, action, id.clone(), proof, false)?;
        check_access(self.remote, self.inputs, self.account, action).await?;
        verify_object(self.remote, self.inputs, self.journal, action, &id).await?;
        self.writer
            .received(self.journal, action, id.clone(), proof, true)?;
        Ok(id)
    }

    pub async fn bind(&mut self, action: &Action, id: &str) -> Result<(), StepError> {
        let receipt = self
            .journal
            .receipts
            .get(&action.op_id)
            .ok_or(Failure::NotAttempted)?;
        if receipt
            .object_id
            .as_deref()
            .is_some_and(|existing| existing != id)
        {
            return Err(Failure::Mismatch.into());
        }
        check_access(self.remote, self.inputs, self.account, action).await?;
        verify_object(self.remote, self.inputs, self.journal, action, id).await?;
        self.inputs.check_current()?;
        let proof = receipt.proof.unwrap_or(Proof::OperatorBound);
        self.writer
            .received(self.journal, action, id.to_owned(), proof, true)?;
        Ok(())
    }
}

pub(super) async fn check_access(
    remote: &Remote<'_>,
    inputs: &Inputs,
    account: i64,
    action: &Action,
) -> Result<(), Failure> {
    let target = action.index.map(|index| &inputs.targets[index]);
    remote
        .check_repo(
            &action.repo,
            account,
            action.kind != Kind::Task,
            action.kind == Kind::Task
                && target.is_some_and(|target| target.template.rules_ref.is_some()),
        )
        .await?;
    if action.kind == Kind::Link {
        let target = target.expect("link target");
        remote
            .check_repo(&target.repo, account, false, false)
            .await?;
    }
    Ok(())
}

pub(super) fn group_id(journal: &Journal) -> Option<&str> {
    journal.bound_id(&journal.plan.actions[0])
}

pub(super) fn task_id(journal: &Journal, index: usize) -> Option<&str> {
    journal.bound_id(&journal.plan.actions[index + 1])
}

pub(super) async fn verify_object(
    remote: &Remote<'_>,
    inputs: &Inputs,
    journal: &Journal,
    action: &Action,
    id: &str,
) -> Result<(), Failure> {
    match action.kind {
        Kind::Group => {
            checked_group(remote, inputs, journal, id, None).await?;
        }
        Kind::Task => {
            let target = &inputs.targets[action.index.expect("task target")];
            verify_task(remote, target, action, id).await?;
        }
        Kind::Link => {
            let group = group_id(journal).ok_or(Failure::Dependency)?;
            checked_group(remote, inputs, journal, group, Some((action, id))).await?;
        }
    }
    Ok(())
}

async fn verify_task(
    remote: &Remote<'_>,
    target: &Target,
    action: &Action,
    id: &str,
) -> Result<(), Failure> {
    let collab = remote.collab(&target.repo);
    let pinned = action.template.as_ref().expect("task template");
    let task = remote
        .get(&target.repo, &format!("tasks/{}", collab_segment(id)))
        .await?;
    let link = timed_read(collab.task_template(id)).await?;
    if task["id"] != id
        || task["branch"] != target.item.branch
        || task["paths"] != json!(target.item.paths)
        || json_digest(&task["title"]) != pinned.title_digest
        || link["task_id"] != id
        || link["template_id"] != pinned.id
        || link["template_version"] != pinned.version
        || link["creator_kind"] != "session"
        || link["creator_id"] != action.session_id
        || link["rules_commit"] != json!(pinned.rules_commit)
        || json_digest(&link["snapshot"]) != pinned.snapshot_digest
    {
        return Err(Failure::Mismatch);
    }
    let expected = target.owner(&action.session_id);
    let current = task["owner_session_id"].as_str().ok_or(Failure::Mismatch)?;
    if current != expected {
        ownership::verify(remote, &target.repo, &task, expected, current).await?;
    }
    if target.observed_owner.get_or_init(|| current.to_owned()) != current {
        return Err(Failure::Mismatch);
    }
    Ok(())
}

mod ownership;

fn matches_link(row: &Value, group: &str, target: &Target, session: &str, task_id: &str) -> bool {
    row["group_id"] == group
        && row["target_repo"]["id"] == target.repo.id
        && row["task"]["id"] == task_id
        && row["commit"].is_null()
        && row["removed_at"].is_null()
        && row["created_by_kind"] == "session"
        && row["created_by_id"] == session
}

async fn checked_group(
    remote: &Remote<'_>,
    inputs: &Inputs,
    journal: &Journal,
    group_id: &str,
    candidate: Option<(&Action, &str)>,
) -> Result<(i64, Vec<Value>), Failure> {
    let group_action = &journal.plan.actions[0];
    let (group, rows) = remote.read_group(&inputs.anchor, group_id).await?;
    if group["title"] != inputs.group_title
        || group["description"] != ""
        || group["created_by_kind"] != "session"
        || group["created_by_id"] != group_action.session_id
    {
        return Err(Failure::Mismatch);
    }
    let version = group["version"].as_i64().ok_or(Failure::Mismatch)?;
    // Each append increments the counter. Any removal, concurrent mutation,
    // or hidden row makes a prefix unknowable even when remaining rows match.
    if version != i64::try_from(rows.len() + 1).map_err(|_| Failure::GroupChanged)?
        || rows.len() > inputs.targets.len()
    {
        return Err(Failure::GroupChanged);
    }

    let mut expected = BTreeSet::new();
    let mut read_ids = BTreeSet::new();
    let link_actions = &journal.plan.actions[1 + inputs.targets.len()..];
    for (index, action) in link_actions.iter().enumerate() {
        let receipt = journal.receipts.get(&action.op_id);
        let explicit = candidate
            .filter(|(op, _)| op.op_id == action.op_id)
            .map(|(_, id)| id);
        let object_id =
            explicit.or_else(|| receipt.and_then(|receipt| receipt.object_id.as_deref()));
        if receipt.is_none() && explicit.is_none() {
            continue;
        }
        let task = task_id(journal, index).ok_or(Failure::Dependency)?;
        let target = &inputs.targets[index];
        let mut matching = rows
            .iter()
            .filter(|row| matches_link(row, group_id, target, &action.session_id, task));
        match (object_id, matching.next(), matching.next()) {
            (Some(id), Some(row), None) if row["id"] == id => {
                expected.insert(index);
                read_ids.insert(id.to_owned());
            }
            // A pending request may have reached the server. The row may
            // justify replaying the persisted key, but does not prove that
            // key owns the row. Only a server response or explicit bind can.
            (None, Some(row), None) => {
                expected.insert(index);
                read_ids.insert(response_id(row)?);
            }
            (None, None, None) => {}
            _ => return Err(Failure::GroupChanged),
        }
    }
    if read_ids.len() != rows.len() || !expected.iter().copied().eq(0..rows.len()) {
        return Err(Failure::GroupChanged);
    }
    Ok((version, rows))
}

pub(super) fn validate_bindings(
    inputs: &Inputs,
    journal: Option<&Journal>,
) -> Result<(), AppError> {
    if inputs
        .existing_group
        .as_deref()
        .is_some_and(|group| journal.and_then(group_id) != Some(group))
        || inputs.targets.iter().enumerate().any(|(index, target)| {
            target
                .item
                .task_id
                .as_deref()
                .is_some_and(|id| journal.and_then(|journal| task_id(journal, index)) != Some(id))
        })
    {
        return Err(changed());
    }
    Ok(())
}
