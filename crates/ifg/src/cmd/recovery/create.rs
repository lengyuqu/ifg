//! First execution and continuation of recoverable issue and PR creation.

use std::path::PathBuf;

use ifg_client::{ApiRequest, AttachmentTarget, RecoverableUpload};
use reqwest::{
    header::{HeaderName, HeaderValue},
    Method,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;

use super::{InputFile, Journal, Object, Operation, Scope};
use crate::{
    cli::Cli,
    cmd::{attachment::PreparedUpload, project_links::RecoveryTarget, CommandContext},
    context::RepoContext,
    error::AppError,
    output,
};

#[derive(Default)]
pub(in crate::cmd) struct CreateInput<'a> {
    pub title: Option<&'a str>,
    pub body: Option<&'a str>,
    pub body_file: Option<&'a str>,
    pub head: Option<&'a str>,
    pub base: Option<&'a str>,
}

impl CreateInput<'_> {
    fn has_overrides(&self) -> bool {
        self.title.is_some()
            || self.body.is_some()
            || self.body_file.is_some()
            || self.head.is_some()
            || self.base.is_some()
    }

    fn apply(&self, journal: &mut Journal) -> Result<Value, AppError> {
        let original_stdin = self.body_file == Some("-")
            && journal
                .record
                .body_file
                .as_ref()
                .is_some_and(|file| file.path == std::path::Path::new("-"));
        let replace_body = self.body.is_some() || (self.body_file.is_some() && !original_stdin);
        let mut request = if replace_body {
            journal.record.request.clone()
        } else {
            journal.request(original_stdin)?
        };
        if !self.has_overrides()
            || (original_stdin
                && self.title.is_none()
                && self.head.is_none()
                && self.base.is_none())
        {
            return Ok(request);
        }
        for (key, value) in [
            ("title", self.title),
            ("head", self.head),
            ("base", self.base),
        ] {
            if let Some(value) = value {
                request[key] = Value::String(value.into());
            }
        }
        let file = if let Some(body) = self.body {
            request["body"] = Value::String(body.into());
            None
        } else if replace_body {
            let source = self.body_file.expect("replacement file");
            let value = crate::cmd::read_input(source, "body")?;
            let body = crate::cmd::strip_bom(&value);
            let file = InputFile::body(source, body)?;
            request["body"] = Value::String(body.into());
            Some(file)
        } else {
            journal.record.body_file.take()
        };
        journal.update_input(request.clone(), file)?;
        Ok(request)
    }
}

#[derive(Default, Serialize, Deserialize)]
pub(in crate::cmd) struct FollowUps {
    pub projects: Vec<RecoveryTarget>,
    pub uploads: Vec<Upload>,
    pub reviewers: Vec<String>,
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
    pub projects_done: usize,
    pub reviewers_done: bool,
    pub labels_done: bool,
    pub assignees_done: bool,
}

#[derive(Serialize, Deserialize)]
pub(in crate::cmd) struct Upload {
    operation_id: String,
    pub(super) path: PathBuf,
    pub(super) name: String,
    content_type: String,
    sha256: String,
    #[serde(default)]
    confirmed_id: Option<i64>,
}

impl Upload {
    pub async fn prepare(files: &[PreparedUpload]) -> Result<Vec<Self>, AppError> {
        let mut uploads = Vec::with_capacity(files.len());
        let mut paths = std::collections::HashSet::new();
        for file in files {
            let path = std::fs::canonicalize(&file.path)
                .map_err(|error| AppError::Io(format!("cannot inspect attachment: {error}")))?;
            if !paths.insert(path.clone()) {
                return Err(AppError::Usage(format!(
                    "attachment {} was selected more than once",
                    output::sanitize(&file.filename),
                )));
            }
            let sha256 = file_digest(&path).await?;
            uploads.push(Self {
                operation_id: super::new_id()?,
                path,
                name: file.filename.clone(),
                content_type: file.content_type.into(),
                sha256,
                confirmed_id: None,
            });
        }
        Ok(uploads)
    }

    pub async fn validate_original(&self) -> Result<(), AppError> {
        if file_digest(&self.path).await? != self.sha256 {
            return Err(AppError::Other(format!(
                "attachment {} changed since preflight; restore the original file before resuming",
                output::sanitize(&self.name),
            )));
        }
        Ok(())
    }

    pub async fn apply(
        &mut self,
        ctx: &CommandContext,
        repo: &RepoContext,
        scope: &Scope,
        target: AttachmentTarget,
        parent: Object,
        recovering: bool,
    ) -> Result<Value, AppError> {
        let assets = ctx.client.attachments(&repo.owner, &repo.name);
        if let Some(id) = self.confirmed_id {
            return Ok(assets.view_raw(target, parent.number, id).await?);
        }
        if recovering {
            if let Some(receipt) =
                receipt(ctx, repo, scope, "attachment", &self.operation_id).await?
            {
                if receipt.number != parent.id {
                    return Err(AppError::Other(
                        "attachment receipt belongs to a different parent".into(),
                    ));
                }
                let value = assets.view_raw(target, parent.number, receipt.id).await?;
                self.confirmed_id = Some(receipt.id);
                return Ok(value);
            }
        }
        self.validate_original().await?;
        let value = assets
            .upload_recoverable(
                target,
                parent.number,
                &self.path,
                &self.name,
                &self.content_type,
                RecoverableUpload {
                    expected_object_id: parent.id,
                    sha256: &self.sha256,
                    recovery_header: &header_value(scope, &self.operation_id),
                },
            )
            .await?;
        let id = value["id"].as_i64().filter(|id| *id > 0).ok_or_else(|| {
            AppError::Other(
                "attachment response has no stable ID; check the receipt before retrying".into(),
            )
        })?;
        self.confirmed_id = Some(id);
        Ok(value)
    }
}

pub(in crate::cmd) async fn begin_create(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    scope: Scope,
    request: Value,
    body_file: Option<&str>,
    follow_ups: FollowUps,
) -> Result<(), AppError> {
    let file = match (body_file, request["body"].as_str()) {
        (Some(source), Some(body)) => Some(InputFile::body(source, body)?),
        _ => None,
    };
    let mut journal = Journal::begin(scope, request.clone(), file, as_json(&follow_ups)?)?;
    let result = async {
        let response = create_remote(ctx, repo, &journal, request).await?;
        complete(ctx, cli, repo, &mut journal, response, false).await
    }
    .await;
    match result {
        Ok(()) => journal.finish(),
        Err(error) => Err(journal.with_retry_hint(repo, error)),
    }
}

pub(in crate::cmd) async fn recover_create(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    operation: Operation,
    selection: &str,
    input: CreateInput<'_>,
) -> Result<(), AppError> {
    let scope = Scope::resolve(ctx, repo, operation).await?.ok_or_else(|| {
        AppError::Other(
            "this server does not advertise write recovery; upgrade IronForge before resuming"
                .into(),
        )
    })?;
    let mut journal = Journal::load(scope, selection)?;
    let result = async {
        let found = receipt(ctx, repo, journal.scope(), operation.name(), journal.id()).await?;
        let value = match found {
            Some(found) => {
                if input.has_overrides() {
                    return Err(AppError::Usage("the object is already created; run --recover without input flags to resume the remaining steps".into()));
                }
                journal.confirm_object(found)?;
                let row = get_parent(ctx, repo, operation.is_issue(), found.number).await?;
                if Object::from_response(&row)? != found || row["repo_id"].as_i64() != Some(journal.scope().repo_id) {
                    return Err(AppError::Other("the object from the receipt moved or its repository changed".into()));
                }
                row
            }
            None if journal.known_object().is_some() => return Err(AppError::Other(
                "the server lost the receipt for a known object; inspect the object on the server before making another write".into(),
            )),
            None => {
                let steps: FollowUps = serde_json::from_value(journal.follow_ups().clone())
                    .map_err(|_| AppError::Io("invalid recovery follow-up data".into()))?;
                for upload in steps.uploads {
                    upload.validate_original().await?;
                }
                let request = input.apply(&mut journal)?;
                create_remote(ctx, repo, &journal, request).await?
            }
        };
        complete(ctx, cli, repo, &mut journal, value, true).await
    }.await;
    match result {
        Ok(()) => journal.finish(),
        Err(error) => Err(journal.with_retry_hint(repo, error)),
    }
}

async fn create_remote(
    ctx: &CommandContext,
    repo: &RepoContext,
    journal: &Journal,
    request: Value,
) -> Result<Value, AppError> {
    let resource = if journal.scope().operation.is_issue() {
        "issues"
    } else {
        "pulls"
    };
    write(ctx, repo, journal.scope(), journal.id(), resource, request).await
}

async fn complete(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    journal: &mut Journal,
    value: Value,
    recovering: bool,
) -> Result<(), AppError> {
    let object = Object::from_response(&value)?;
    if value["repo_id"].as_i64() != Some(journal.scope().repo_id) {
        return Err(AppError::Other(
            "created object belongs to a different repository".into(),
        ));
    }
    journal.confirm_object(object)?;
    let mut steps: FollowUps = serde_json::from_value(journal.follow_ups().clone())
        .map_err(|_| AppError::Io("invalid recovery follow-up data".into()))?;
    let issue = journal.scope().operation.is_issue();
    let kind = if issue { "issue" } else { "pr" };
    for index in steps.projects_done..steps.projects.len() {
        steps.projects[index]
            .attach(ctx, repo, kind, object)
            .await?;
        steps.projects_done += 1;
        journal.checkpoint_follow_ups(as_json(&steps)?)?;
    }
    if !issue {
        let pulls = ctx.client.pulls(&repo.owner, &repo.name);
        let reviewers = if steps.reviewers_done || steps.reviewers.is_empty() {
            Vec::new()
        } else {
            crate::cmd::pr::reviewers::missing(&pulls, object.number, &steps.reviewers).await?
        };
        crate::cmd::pr::reviewers::require_team_support(&ctx.client, repo, &reviewers, None)
            .await?;
        let labels = if steps.labels_done || steps.labels.is_empty() {
            Vec::new()
        } else {
            let existing = pulls.list_labels_raw(object.number).await?;
            missing_names(&steps.labels, &existing["labels"], "name")?
        };
        let assignees = if steps.assignees_done || steps.assignees.is_empty() {
            Vec::new()
        } else {
            let existing = pulls.list_assignees_raw(object.number).await?;
            missing_names(&steps.assignees, &existing["assignees"], "username")?
        };
        let failures =
            crate::cmd::pr::follow_ups(&pulls, object.number, &reviewers, &labels, &assignees)
                .await;
        if !failures.is_empty() {
            if !cli.structured() {
                let title = output::sanitize(value["title"].as_str().unwrap_or_default());
                output::line!("Created {repo}#{}: {title}", object.number);
            }
            return Err(crate::cmd::pr::follow_up_error(
                ctx,
                repo,
                object.number,
                &failures,
            ));
        }
        steps.reviewers_done = true;
        steps.labels_done = true;
        steps.assignees_done = true;
        journal.checkpoint_follow_ups(as_json(&steps)?)?;
    }
    let target = if issue {
        AttachmentTarget::Issue
    } else {
        AttachmentTarget::PullRequest
    };
    let mut attachments = Vec::new();
    let mut completed = vec![kind.to_string()];
    completed.extend(
        steps
            .projects
            .iter()
            .map(|project| format!("project:{}", project.id)),
    );
    let mut incomplete = Vec::new();
    let mut failure = None;
    for index in 0..steps.uploads.len() {
        let upload = &mut steps.uploads[index];
        match upload
            .apply(ctx, repo, journal.scope(), target, object, recovering)
            .await
        {
            Ok(value) => {
                attachments.push(value);
                completed.push(format!("attachment:{}", upload.name));
                journal.checkpoint_follow_ups(as_json(&steps)?)?;
            }
            Err(error) => {
                incomplete.push(json!({
                    "file": upload.path, "name": upload.name,
                    "error": {"message": error.to_string(), "exit_code": error.exit_code()}
                }));
                failure.get_or_insert(error);
            }
        }
    }
    let report = if steps.uploads.is_empty() {
        value.clone()
    } else {
        let recovery = if failure.is_some() {
            vec![journal.retry_command(repo)]
        } else {
            vec![]
        };
        let field = if issue { "issue" } else { "pull_request" };
        json!({
            "ok": failure.is_none(), (field): value, "attachments": attachments,
            "completed": completed, "incomplete": incomplete,
            "partial": failure.is_some(), "recovery": recovery,
        })
    };
    if cli.structured() {
        crate::cmd::show(cli, &report);
    } else {
        let title = output::sanitize(value["title"].as_str().unwrap_or_default());
        let verb = if recovering { "Recovered" } else { "Created" };
        output::line!("{verb} {repo}#{}: {title}", object.number);
        for reviewer in &steps.reviewers {
            output::line!("Requested review from {}.", output::sanitize(reviewer));
        }
        if !steps.labels.is_empty() {
            output::line!(
                "Added labels: {}.",
                output::sanitize(&steps.labels.join(", "))
            );
        }
        if !steps.assignees.is_empty() {
            output::line!(
                "Assigned: {}.",
                output::sanitize(&steps.assignees.join(", "))
            );
        }
        for attachment in attachments {
            output::line!(
                "Attached {} (id {})",
                output::sanitize(attachment["name"].as_str().unwrap_or_default()),
                attachment["id"]
            );
        }
    }
    match failure {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

fn missing_names(names: &[String], existing: &Value, field: &str) -> Result<Vec<String>, AppError> {
    let items = existing.as_array().ok_or_else(|| {
        AppError::Other(
            "server gave an invalid PR metadata response; cannot decide which steps to resume"
                .into(),
        )
    })?;
    Ok(names
        .iter()
        .filter(|name| {
            !items
                .iter()
                .any(|item| item[field].as_str().or_else(|| item.as_str()) == Some(name.as_str()))
        })
        .cloned()
        .collect())
}

async fn file_digest(path: &std::path::Path) -> Result<String, AppError> {
    let io_error = |error| AppError::Io(format!("cannot read original attachment: {error}"));
    let mut file = tokio::fs::File::open(path).await.map_err(io_error)?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    let mut size = 0_u64;
    loop {
        let count = file.read(&mut buffer).await.map_err(io_error)?;
        if count == 0 {
            return Ok(super::hex(&digest.finalize()));
        }
        size += count as u64;
        if size > ifg_client::MAX_ATTACHMENT_SIZE {
            return Err(AppError::Usage(
                "attachment exceeds the 100 MiB file limit".into(),
            ));
        }
        digest.update(&buffer[..count]);
    }
}

pub(super) async fn get_parent(
    ctx: &CommandContext,
    repo: &RepoContext,
    issue: bool,
    number: i64,
) -> Result<Value, AppError> {
    Ok(if issue {
        ctx.client
            .issues(&repo.owner, &repo.name)
            .get_raw(number)
            .await?
    } else {
        ctx.client
            .pulls(&repo.owner, &repo.name)
            .get_raw(number)
            .await?
    })
}

fn repo_path(repo: &RepoContext) -> String {
    format!(
        "repos/{}/{}",
        ifg_client::path_segment(&repo.owner),
        ifg_client::path_segment(&repo.name)
    )
}

fn header_value(scope: &Scope, id: &str) -> String {
    format!("{id}:{}:{}", scope.repo_id, scope.actor_id)
}

pub(super) async fn write(
    ctx: &CommandContext,
    repo: &RepoContext,
    scope: &Scope,
    id: &str,
    path: &str,
    body: Value,
) -> Result<Value, AppError> {
    let response = ctx
        .client
        .send_api(&ApiRequest {
            method: Method::POST,
            path: format!("{}/{path}", repo_path(repo)),
            body: Some(body),
            headers: vec![(
                HeaderName::from_static("x-ironforge-write-recovery"),
                HeaderValue::from_str(&header_value(scope, id))
                    .map_err(|_| AppError::Other("invalid recovery header".into()))?,
            )],
        })
        .await?;
    serde_json::from_slice(&response.body).map_err(|_| {
        AppError::Other(
            "write response is invalid; check the recovery record before retrying".into(),
        )
    })
}

pub(super) async fn receipt(
    ctx: &CommandContext,
    repo: &RepoContext,
    scope: &Scope,
    operation: &str,
    id: &str,
) -> Result<Option<Object>, AppError> {
    if !super::valid_id(id) {
        return Err(AppError::Io("invalid stored receipt ID".into()));
    }
    let path = format!("{}/write-receipts/{operation}/{id}", repo_path(repo));
    let value: Value = ctx.client.send(Method::GET, &path, None).await?;
    if value["repo_id"].as_i64() != Some(scope.repo_id)
        || value["actor_id"].as_i64() != Some(scope.actor_id)
    {
        return Err(AppError::Other(
            "receipt lookup did not confirm the current recovery scope".into(),
        ));
    }
    match value.get("receipt") {
        Some(Value::Null) => Ok(None),
        Some(value) => Object::from_response(value).map(Some),
        None => Err(AppError::Other(
            "server did not confirm the receipt status".into(),
        )),
    }
}

fn as_json(value: &impl Serialize) -> Result<Value, AppError> {
    serde_json::to_value(value).map_err(|_| AppError::Io("cannot serialize recovery input".into()))
}
