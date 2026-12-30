use std::collections::{BTreeMap, BTreeSet};

use ifg_client::SessionCredentials;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::input::{Binding, Inputs, Repository, Target};
use super::remote::{timed_read, Remote};
use super::{json_digest, Failure};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Group,
    Task,
    Link,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PinnedTemplate {
    pub id: String,
    pub version: i64,
    pub snapshot_digest: String,
    pub title_digest: String,
    pub rules_commit: Option<String>,
    pub rules_digest: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Action {
    pub op_id: String,
    pub kind: Kind,
    pub index: Option<usize>,
    pub repo: Repository,
    pub session_id: String,
    pub template: Option<PinnedTemplate>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Plan {
    pub batch_id: String,
    pub revision: u64,
    pub manifest_digest: String,
    pub definition_digest: String,
    pub instance_digest: String,
    pub account_id: i64,
    pub binding: Binding,
    pub actions: Vec<Action>,
}

impl Plan {
    pub fn matches_inputs(&self, inputs: &Inputs, instance: &str) -> bool {
        self.batch_id == inputs.batch_id
            && self.definition_digest == inputs.definition_digest
            && self.instance_digest == instance
    }

    pub fn valid_layout(&self, inputs: &Inputs) -> bool {
        let count = inputs.targets.len();
        if self.actions.len() != 1 + 2 * count {
            return false;
        }
        let group = &self.actions[0];
        group.kind == Kind::Group
            && group.index.is_none()
            && group.repo == inputs.anchor
            && group.template.is_none()
            && inputs.targets.iter().enumerate().all(|(index, target)| {
                let task = &self.actions[index + 1];
                let link = &self.actions[index + 1 + count];
                task.kind == Kind::Task
                    && task.index == Some(index)
                    && task.repo == target.repo
                    && task.template.as_ref().is_some_and(|pinned| {
                        pinned.id == target.template.template_id
                            && pinned.version == target.template.version
                    })
                    && link.kind == Kind::Link
                    && link.index == Some(index)
                    && link.repo == group.repo
                    && link.session_id == group.session_id
                    && link.template.is_none()
            })
    }

    pub fn digest(&self) -> String {
        json_digest(&json!(self))
    }

    pub fn with_revision(&self, inputs: &Inputs) -> Self {
        Self {
            revision: inputs.revision,
            manifest_digest: inputs.manifest_digest.clone(),
            ..self.clone()
        }
    }

    pub fn compatible_revision(&self, inputs: &Inputs) -> bool {
        (self.revision == inputs.revision && self.manifest_digest == inputs.manifest_digest)
            || (inputs.previous_revision == Some(self.revision) && inputs.revision > self.revision)
    }
}

pub(super) async fn plan(
    remote: &Remote<'_>,
    inputs: &Inputs,
    instance_digest: String,
    account: i64,
    sessions: &BTreeMap<String, SessionCredentials>,
) -> Result<Plan, Failure> {
    let session = |repo: &Repository| sessions.get(&repo.name).ok_or(Failure::Session);
    remote
        .check_repo(&inputs.anchor, account, true, false)
        .await?;
    remote
        .live_session(&inputs.anchor, session(&inputs.anchor)?)
        .await?;
    let mut checked = BTreeSet::new();
    let mut owners = BTreeSet::new();
    let action = |kind,
                  repo: &Repository,
                  target: Option<(usize, &Target)>,
                  session: &SessionCredentials,
                  template| {
        let digest = json_digest(&json!([
            "ifg.collab.dispatch-action/1",
            inputs.batch_id,
            instance_digest,
            inputs.anchor.id,
            kind,
            repo.id,
            target.map(|(_, target)| &target.item.id)
        ]));
        Action {
            op_id: format!("ifg-dispatch-{}", digest.trim_start_matches("sha256:")),
            kind,
            repo: repo.clone(),
            index: target.map(|(index, _)| index),
            session_id: session.id.clone(),
            template,
        }
    };
    let mut actions = vec![action(
        Kind::Group,
        &inputs.anchor,
        None,
        session(&inputs.anchor)?,
        None,
    )];
    for (index, target) in inputs.targets.iter().enumerate() {
        let credentials = session(&target.repo)?;
        let rules = target.template.rules_ref.is_some();
        // Capabilities may differ by required feature in the same repository.
        if checked.insert((&target.repo, rules)) {
            remote
                .check_repo(&target.repo, account, false, rules)
                .await?;
            remote.live_session(&target.repo, credentials).await?;
        }
        let owner = target.owner(&credentials.id);
        if owner != credentials.id && owners.insert((&target.repo, owner)) {
            remote.live_id(&target.repo, owner).await?;
        }
        let pinned = pin(remote, target, target.template.rules_ref.as_deref()).await?;
        actions.push(action(
            Kind::Task,
            &target.repo,
            Some((index, target)),
            credentials,
            Some(pinned),
        ));
    }
    for (index, target) in inputs.targets.iter().enumerate() {
        actions.push(action(
            Kind::Link,
            &inputs.anchor,
            Some((index, target)),
            session(&inputs.anchor)?,
            None,
        ));
    }
    Ok(Plan {
        batch_id: inputs.batch_id.clone(),
        revision: inputs.revision,
        manifest_digest: inputs.manifest_digest.clone(),
        definition_digest: inputs.definition_digest.clone(),
        instance_digest,
        account_id: account,
        binding: inputs.binding,
        actions,
    })
}

pub(super) async fn pin(
    remote: &Remote<'_>,
    target: &Target,
    rules_ref: Option<&str>,
) -> Result<PinnedTemplate, Failure> {
    let template = &target.template;
    let collab = remote.collab(&target.repo);
    let response =
        timed_read(collab.get_template(&template.template_id, Some(template.version))).await?;
    if response["id"] != template.template_id
        || response["version"]["template_id"] != template.template_id
        || response["version"]["version"] != template.version
    {
        return Err(Failure::Mismatch);
    }
    let content = &response["version"];
    let pattern = content["title_pattern"].as_str().ok_or(Failure::Mismatch)?;
    let title = render_title(pattern, &template.params)?;
    if !response["name"].is_string()
        || !content["goal"].is_string()
        || !content["deliverables"].is_array()
        || !content["checklist"].is_array()
    {
        return Err(Failure::Mismatch);
    }
    let snapshot = json!({
        "template_id": template.template_id,
        "template_name": response["name"],
        "template_version": template.version,
        "title_pattern": pattern,
        "goal": content["goal"],
        "deliverables": content["deliverables"],
        "checklist": content["checklist"],
        "params": template.params,
        "rendered_title": title
    });
    let (rules_commit, rules_digest) = match rules_ref {
        Some(reference) => {
            let (commit, digest) = remote.rules(&target.repo, reference).await?;
            (Some(commit), Some(digest))
        }
        None => (None, None),
    };
    Ok(PinnedTemplate {
        id: template.template_id.clone(),
        version: template.version,
        snapshot_digest: json_digest(&snapshot),
        title_digest: json_digest(&json!(title)),
        rules_commit,
        rules_digest,
    })
}

fn render_title(pattern: &str, params: &BTreeMap<String, String>) -> Result<String, Failure> {
    let mut tail = pattern;
    let mut wanted = BTreeSet::new();
    while let Some((prefix, remainder)) = tail.split_once('{') {
        let (name, after) = remainder.split_once('}').ok_or(Failure::Mismatch)?;
        if prefix.contains('}')
            || name.is_empty()
            || name.len() > 32
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            return Err(Failure::Mismatch);
        }
        wanted.insert(name);
        tail = after;
    }
    if tail.contains('}') || !wanted.into_iter().eq(params.keys().map(String::as_str)) {
        return Err(Failure::InvalidParameters);
    }
    // Match the platform's deterministic order when replacement strings
    // themselves contain placeholders.
    let mut title = pattern.to_string();
    for (key, value) in params {
        title = title.replace(&format!("{{{key}}}"), value);
    }
    let title = title.trim();
    if !(1..=200).contains(&title.chars().count()) || title.chars().any(char::is_control) {
        return Err(Failure::InvalidParameters);
    }
    Ok(title.into())
}

pub(super) fn group_body(action: &Action, inputs: &Inputs) -> Value {
    json!({"client_request_id": action.op_id, "title": inputs.group_title, "description": ""})
}

pub(super) fn task_body(action: &Action, target: &Target) -> Value {
    let pinned = action.template.as_ref().expect("task has a template");
    json!({
        "client_task_id": action.op_id, "template_id": pinned.id, "version": pinned.version,
        "params": target.template.params, "owner_session_id": target.owner(&action.session_id),
        "branch": target.item.branch, "paths": target.item.paths, "rules_ref": pinned.rules_commit
    })
}

pub(super) fn link_body(action: &Action, target: &Target, task_id: &str, version: i64) -> Value {
    json!({
        "client_request_id": action.op_id, "target_repo_id": target.repo.id,
        "target_task_id": task_id, "expected_group_version": version
    })
}
