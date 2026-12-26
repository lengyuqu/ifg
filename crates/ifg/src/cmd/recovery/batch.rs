//! Resumable attachments for edits, reviews and PR comments.
use ifg_client::AttachmentTarget;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{create, InputFile, Journal, Object, Operation, Scope, Upload};
use crate::{cli::Cli, cmd::CommandContext, context::RepoContext, error::AppError, output};

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(in crate::cmd) enum Target {
    Root,
    Review,
    Inline,
}

#[derive(Serialize, Deserialize)]
struct Batch {
    parent: Object,
    target: Target,
    uploads: Vec<Upload>,
    /// An existing review has no creation step. For new reviews and
    /// comments the server receipt is authoritative even after a disconnect.
    creates_target: bool,
}

pub(in crate::cmd) struct Plan {
    pub scope: Scope,
    uploads: Vec<Upload>,
}

impl Plan {
    pub async fn prepare(
        ctx: &CommandContext,
        repo: &RepoContext,
        files: &[String],
        issue: bool,
        review: bool,
    ) -> Result<Option<Self>, AppError> {
        if files.is_empty() {
            return Ok(None);
        }
        let files = crate::cmd::attachment::prepare_uploads(files).await?;
        let uploads = Upload::prepare(&files).await?;
        let operation = if issue {
            Operation::IssueAttachments
        } else {
            Operation::PrAttachments
        };
        let scope = Scope::resolve(ctx, repo, operation).await?
            .filter(|scope| scope.recoverable_attachments && (!review || scope.review_attachments))
            .ok_or_else(|| AppError::Other("server does not advertise the required recoverable attachments; upgrade IronForge before retrying".into()))?;
        Ok(Some(Self { scope, uploads }))
    }

    pub async fn attach_existing(
        self,
        ctx: &CommandContext,
        cli: &Cli,
        repo: &RepoContext,
        parent: Object,
        target: Target,
        value: Value,
    ) -> Result<(), AppError> {
        let (mut journal, mut batch) = self.journal(parent, target, false, Value::Null, None)?;
        let result = async {
            let object = Object {
                id: value["id"].as_i64().filter(|id| *id > 0).ok_or_else(|| {
                    AppError::Other("attachment parent response has no stable ID".into())
                })?,
                number: parent.number,
            };
            journal.confirm_object(object)?;
            apply(
                ctx,
                cli,
                repo,
                &mut journal,
                &mut batch,
                object,
                value,
                false,
            )
            .await
        }
        .await;
        finish(repo, journal, result)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn create_review(
        self,
        ctx: &CommandContext,
        cli: &Cli,
        repo: &RepoContext,
        number: i64,
        target: Target,
        body_file: Option<&str>,
        request: Value,
    ) -> Result<(), AppError> {
        let parent = checked_parent(ctx, repo, &self.scope, number, None).await?;
        let file = match (body_file, request["body"].as_str()) {
            (Some(file), Some(body)) => Some(InputFile::body(file, body)?),
            _ => None,
        };
        let (mut journal, mut batch) = self.journal(parent, target, true, request.clone(), file)?;
        let result = async {
            let (object, value) = create_review(ctx, repo, &mut journal, &batch, request).await?;
            apply(
                ctx,
                cli,
                repo,
                &mut journal,
                &mut batch,
                object,
                value,
                false,
            )
            .await
        }
        .await;
        finish(repo, journal, result)
    }

    fn journal(
        self,
        parent: Object,
        target: Target,
        creates_target: bool,
        request: Value,
        file: Option<InputFile>,
    ) -> Result<(Journal, Batch), AppError> {
        let batch = Batch {
            parent,
            target,
            uploads: self.uploads,
            creates_target,
        };
        let steps = serde_json::to_value(&batch)
            .map_err(|_| AppError::Io("cannot serialize attachment recovery plan".into()))?;
        let journal = Journal::begin(self.scope, request, file, steps)?;
        Ok((journal, batch))
    }
}

pub(in crate::cmd) async fn resume(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    issue: bool,
    id: &str,
    stdin: bool,
) -> Result<(), AppError> {
    let operation = if issue {
        Operation::IssueAttachments
    } else {
        Operation::PrAttachments
    };
    let scope = Scope::resolve(ctx, repo, operation).await?
        .filter(|scope| scope.recoverable_attachments)
        .ok_or_else(|| AppError::Other("server does not advertise recoverable attachments; upgrade IronForge before resuming".into()))?;
    let mut journal = Journal::load(scope, id)?;
    let result = async {
        let mut batch: Batch = serde_json::from_value(journal.follow_ups().clone())
            .map_err(|_| AppError::Io("invalid attachment recovery plan".into()))?;
        checked_parent(ctx, repo, journal.scope(), batch.parent.number, Some(batch.parent)).await?;
        let receipt = if batch.creates_target {
            let (operation, _) = review_route(&batch);
            create::receipt(ctx, repo, journal.scope(), operation, journal.id()).await?
        } else {
            journal.known_object()
        };
        let (object, value) = match receipt {
            Some(object) => {
                if object.number != batch.parent.number {
                    return Err(AppError::Other("review receipt belongs to a different pull request".into()));
                }
                journal.confirm_object(object)?;
                let value = json!({"id": object.id, "number": object.number});
                (object, value)
            }
            None if !batch.creates_target || journal.known_object().is_some() => {
                return Err(AppError::Other("server did not confirm the recorded attachment parent; inspect it before retrying".into()));
            }
            None => {
                for upload in &batch.uploads {
                    upload.validate_original().await?;
                }
                let request = journal.request(stdin)?;
                create_review(ctx, repo, &mut journal, &batch, request).await?
            }
        };
        apply(ctx, cli, repo, &mut journal, &mut batch, object, value, true).await
    }.await;
    finish(repo, journal, result)
}

fn review_route(batch: &Batch) -> (&'static str, String) {
    let (operation, resource) = if matches!(batch.target, Target::Inline) {
        ("inline-review-comment", "comments")
    } else {
        ("pr-review", "reviews")
    };
    let path = format!(
        "pulls/{}/{resource}?expected_object_id={}",
        batch.parent.number, batch.parent.id
    );
    (operation, path)
}

async fn create_review(
    ctx: &CommandContext,
    repo: &RepoContext,
    journal: &mut Journal,
    batch: &Batch,
    request: Value,
) -> Result<(Object, Value), AppError> {
    let (_, path) = review_route(batch);
    let value = create::write(ctx, repo, journal.scope(), journal.id(), &path, request).await?;
    let id = value["id"]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or_else(|| AppError::Other("comment or review response has no stable ID".into()))?;
    if value["pr_id"].as_i64() != Some(batch.parent.id) {
        return Err(AppError::Other(
            "comment or review response belongs to a different pull request".into(),
        ));
    }
    let object = Object {
        id,
        number: batch.parent.number,
    };
    journal.confirm_object(object)?;
    Ok((object, value))
}

pub(in crate::cmd) async fn checked_parent(
    ctx: &CommandContext,
    repo: &RepoContext,
    scope: &Scope,
    number: i64,
    expected: Option<Object>,
) -> Result<Object, AppError> {
    let row = create::get_parent(ctx, repo, scope.operation.is_issue(), number).await?;
    let object = Object::from_response(&row)?;
    if row["repo_id"].as_i64() != Some(scope.repo_id)
        || object.number != number
        || expected.is_some_and(|expected| expected != object)
    {
        return Err(AppError::Other(
            "attachment parent moved or changed identity".into(),
        ));
    }
    Ok(object)
}

fn finish(
    repo: &RepoContext,
    journal: Journal,
    result: Result<(), AppError>,
) -> Result<(), AppError> {
    match result {
        Ok(()) => journal.finish(),
        Err(error) => Err(journal.with_retry_hint(repo, error)),
    }
}

#[allow(clippy::too_many_arguments)]
async fn apply(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    journal: &mut Journal,
    batch: &mut Batch,
    object: Object,
    mut value: Value,
    recovering: bool,
) -> Result<(), AppError> {
    let (target, coordinate) = match batch.target {
        Target::Root if journal.scope().operation.is_issue() => {
            (AttachmentTarget::Issue, object.number)
        }
        Target::Root => (AttachmentTarget::PullRequest, object.number),
        Target::Review => (
            AttachmentTarget::PrReview {
                pull_number: object.number,
            },
            object.id,
        ),
        Target::Inline => (AttachmentTarget::ReviewComment, object.id),
    };
    let mut attachments = Vec::new();
    let mut incomplete = Vec::new();
    let mut failure = None;
    for index in 0..batch.uploads.len() {
        let upload = &mut batch.uploads[index];
        match upload
            .apply(
                ctx,
                repo,
                journal.scope(),
                target,
                Object {
                    id: object.id,
                    number: coordinate,
                },
                recovering,
            )
            .await
        {
            Ok(value) => {
                attachments.push(value);
                let steps = serde_json::to_value(&*batch).map_err(|_| {
                    AppError::Io("cannot serialize attachment recovery checkpoint".into())
                })?;
                journal.checkpoint_follow_ups(steps)?;
            }
            Err(error) => {
                incomplete.push(
                    json!({"file": upload.path, "name": upload.name, "message": error.to_string()}),
                );
                failure.get_or_insert(error);
            }
        }
    }
    if cli.structured() {
        value["attachments"] = json!(attachments);
        value["incomplete"] = json!(incomplete);
        value["partial"] = json!(failure.is_some());
        if failure.is_some() {
            value["recovery"] = json!(journal.retry_command(repo));
        }
        crate::cmd::show(cli, &value);
    } else {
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
