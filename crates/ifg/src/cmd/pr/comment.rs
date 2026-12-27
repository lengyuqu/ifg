//! `ifg pr comment`: general PR comments (post, edit-last, delete-last,
//! create-if-none) and inline review comments / replies / suggestions.
//!
//! General comments are review rows with `action = "comment"` and a body that
//! have no inline review comments attached; review threads live in
//! `review_comments` and are never selected by `--edit-last`/`--delete-last`.
//! Only your own latest general comment can be edited or deleted; someone
//! else's latest comment is reported, never modified.

use serde_json::Value;

use crate::cli::Cli;
use crate::cmd::{recovery, CommandContext};
use crate::context::RepoContext;
use crate::error::AppError;
use crate::output;
use ifg_client::{CreateReviewCommentOptions, ReviewAction};

pub(super) struct CommentRequest {
    pub number: i64,
    pub attachments: Vec<String>,
    pub body: Option<String>,
    pub body_file: Option<String>,
    pub editor: bool,
    pub edit_last: bool,
    pub delete_last: bool,
    pub create_if_none: bool,
    pub yes: bool,
    pub path: Option<String>,
    pub line: Option<i64>,
    pub side: Option<String>,
    pub start_line: Option<i64>,
    pub start_side: Option<String>,
    pub suggestion: Option<String>,
    pub reply_to: Option<i64>,
}

fn normalize_side(side: Option<&str>, default: &str) -> String {
    side.unwrap_or(default).to_ascii_uppercase()
}

fn review_is_general(review: &Value, inline_review_ids: &std::collections::HashSet<i64>) -> bool {
    if review["action"].as_str() != Some("comment") {
        return false;
    }
    if !review["body"]
        .as_str()
        .is_some_and(|body| !body.trim().is_empty())
    {
        return false;
    }
    match review["id"].as_i64() {
        Some(id) => !inline_review_ids.contains(&id),
        None => false,
    }
}

async fn general_comments(
    pulls: &ifg_client::Pulls<'_>,
    number: i64,
) -> Result<Vec<Value>, AppError> {
    let reviews = pulls.reviews_raw(number).await?;
    let Some(reviews) = reviews.as_array() else {
        return Err(AppError::Other(
            "reviews response is not an array; cannot locate general PR comments".into(),
        ));
    };
    let inline = pulls.comments_raw(number).await?;
    let inline_review_ids: std::collections::HashSet<i64> = inline
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|comment| comment["review_id"].as_i64())
        .collect();
    let mut general: Vec<Value> = reviews
        .iter()
        .filter(|review| review_is_general(review, &inline_review_ids))
        .cloned()
        .collect();
    general.sort_by(|left, right| {
        let lk = (
            left["created_at"].as_str().unwrap_or("").to_string(),
            left["id"].as_i64().unwrap_or(0),
        );
        let rk = (
            right["created_at"].as_str().unwrap_or("").to_string(),
            right["id"].as_i64().unwrap_or(0),
        );
        lk.cmp(&rk)
    });
    Ok(general)
}

fn comment_endpoint_error(action: &str, error: ifg_client::Error) -> AppError {
    let html = matches!(&error, ifg_client::Error::Decode { body_snippet, .. }
        if body_snippet.trim_start().to_ascii_lowercase().starts_with("<!doctype html"));
    if error.status() == Some(404) || html {
        AppError::NotFound(format!(
            "server does not support {action} for general pull request comments; upgrade IronForge (HTTP 404)"
        ))
    } else {
        AppError::Client(error)
    }
}

pub(super) async fn run(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    req: CommentRequest,
) -> Result<(), AppError> {
    if req.delete_last && (req.body.is_some() || req.body_file.is_some()) {
        return Err(AppError::Usage(
            "--delete-last does not take a comment body".into(),
        ));
    }
    let body_file = req.body_file.as_deref();
    let body = match (req.body, body_file) {
        (Some(_), Some(_)) => {
            return Err(AppError::Usage(
                "-b and --body-file are mutually exclusive".into(),
            ))
        }
        (Some(body), None) => Some(body),
        (None, Some(file)) => Some(
            super::super::strip_bom(&super::super::read_input(file, "comment body")?).to_string(),
        ),
        (None, None) if req.editor => Some(super::super::edit_comment_body()?),
        (None, None) => None,
    };
    if req.edit_last && body.is_none() {
        return Err(AppError::Usage(
            "--edit-last needs a new body via -b or --body-file".into(),
        ));
    }
    if req.create_if_none && body.is_none() {
        return Err(AppError::Usage(
            "--create-if-none needs a body via -b or --body-file".into(),
        ));
    }
    if !req.edit_last && !req.delete_last && body.is_none() {
        return Err(AppError::Usage(
            "comment body required (-b BODY or --body-file FILE)".into(),
        ));
    }
    if let Some(body) = &body {
        if body.trim().is_empty() {
            return Err(AppError::Usage("comment body must not be empty".into()));
        }
    }
    let pulls = ctx.client.pulls(&repo.owner, &repo.name);
    let number = req.number;

    let review_target = req.path.is_none() && req.reply_to.is_none();
    let attachment_plan =
        recovery::batch::Plan::prepare(ctx, repo, &req.attachments, false, review_target).await?;
    if req.edit_last || req.delete_last || req.create_if_none {
        let general = general_comments(&pulls, number).await?;
        if req.create_if_none {
            if let Some(existing) = general.last() {
                if cli.structured() {
                    let value = serde_json::json!({
                        "created": false,
                        "skipped": true,
                        "reason": "comment_exists",
                        "comment": existing,
                    });
                    super::show_value(cli, &value);
                } else {
                    output::line!(
                        "Comment #{} already exists on {repo}#{number}; nothing was created.",
                        existing["id"].as_i64().unwrap_or(0)
                    );
                }
                return Ok(());
            }
            let body = body.expect("validated body");
            if let Some(plan) = attachment_plan {
                return plan
                    .create_review(
                        ctx,
                        cli,
                        repo,
                        number,
                        recovery::batch::Target::Review,
                        body_file,
                        serde_json::json!({"action":"comment","body":body}),
                    )
                    .await;
            }
            let value = pulls
                .review_raw(number, ReviewAction::Comment, Some(&body))
                .await
                .map_err(|error| comment_endpoint_error("commenting", error))?;
            super::show_value(cli, &value);
            return Ok(());
        }
        let me = ctx.client.users().me().await?;
        let own = general
            .iter()
            .rev()
            .find(|review| review["reviewer_id"].as_i64() == Some(me.id));
        let Some(target) = own else {
            let latest = general.last();
            let reason = match latest {
                Some(other) => format!(
                    "you have no general comment on {repo}#{number}; the latest comment (#{}) belongs to another user and cannot be edited or deleted",
                    other["id"].as_i64().unwrap_or(0)
                ),
                None => format!("you have no general comment on {repo}#{number}"),
            };
            return Err(AppError::NotFound(reason));
        };
        let id = target["id"].as_i64().unwrap_or(0);
        if req.edit_last {
            let body = body.expect("validated body");
            let attachment_parent = if let Some(plan) = &attachment_plan {
                Some(recovery::batch::checked_parent(ctx, repo, &plan.scope, number, None).await?)
            } else {
                None
            };
            let value = pulls
                .update_comment_raw(number, id, &body)
                .await
                .map_err(|error| comment_endpoint_error("editing", error))?;
            if let (Some(plan), Some(parent)) = (attachment_plan, attachment_parent) {
                if value["id"].as_i64() != Some(id) || value["pr_id"].as_i64() != Some(parent.id) {
                    return Err(AppError::Other(
                        "PR comment changed identity during edit".into(),
                    ));
                }
                return plan
                    .attach_existing(
                        ctx,
                        cli,
                        repo,
                        parent,
                        recovery::batch::Target::Review,
                        value,
                    )
                    .await;
            }

            if cli.structured() {
                super::show_value(cli, &value);
            } else {
                output::line!("Updated comment {id} on {repo}#{number}.");
            }
            return Ok(());
        }
        if !req.yes
            && !super::super::confirm(&format!("Delete your comment {id} on {repo}#{number}?"))?
        {
            output::line!("Aborted.");
            return Ok(());
        }
        pulls
            .delete_comment(number, id)
            .await
            .map_err(|error| comment_endpoint_error("deleting", error))?;
        if cli.structured() {
            let value = serde_json::json!({"deleted": true, "id": id});
            super::show_value(cli, &value);
        } else {
            output::line!("Deleted comment {id} on {repo}#{number}.");
        }
        return Ok(());
    }

    let body = body.expect("validated body");
    if let Some(parent_id) = req.reply_to {
        let comments = pulls.comments_raw(number).await?;
        let parent = comments
            .as_array()
            .into_iter()
            .flatten()
            .find(|comment| comment["id"].as_i64() == Some(parent_id))
            .ok_or_else(|| {
                AppError::NotFound(format!(
                    "inline comment #{parent_id} was not found on {repo}#{number}"
                ))
            })?;
        let path = parent["path"]
            .as_str()
            .ok_or_else(|| AppError::Other("parent comment has no path".into()))?
            .to_string();
        let options = CreateReviewCommentOptions {
            path,
            body,
            reply_to_id: Some(parent_id),
            ..Default::default()
        };
        if let Some(plan) = attachment_plan {
            let request = serde_json::to_value(&options)
                .map_err(|_| AppError::Other("cannot serialize inline reply input".into()))?;
            return plan
                .create_review(
                    ctx,
                    cli,
                    repo,
                    number,
                    recovery::batch::Target::Inline,
                    body_file,
                    request,
                )
                .await;
        }
        let value = pulls.create_comment_raw(number, &options).await?;
        if cli.structured() {
            super::show_value(cli, &value);
        } else {
            output::line!("Replied to comment #{parent_id} on {repo}#{number}.");
        }
        return Ok(());
    }

    let Some(path) = req.path.as_ref() else {
        if let Some(plan) = attachment_plan {
            return plan
                .create_review(
                    ctx,
                    cli,
                    repo,
                    number,
                    recovery::batch::Target::Review,
                    body_file,
                    serde_json::json!({"action":"comment","body":body}),
                )
                .await;
        }
        let value = pulls
            .review_raw(number, ReviewAction::Comment, Some(&body))
            .await?;
        super::show_value(cli, &value);
        return Ok(());
    };
    let line = req
        .line
        .ok_or_else(|| AppError::Usage("an inline comment requires --line".into()))?;
    let side = normalize_side(req.side.as_deref(), "RIGHT");
    let start_side = req
        .start_side
        .as_deref()
        .map(|value| normalize_side(Some(value), "RIGHT"));
    if let Some(start_line) = req.start_line {
        if start_line < 1 || start_line > line {
            return Err(AppError::Usage(
                "--start-line must be a positive line not after --line".into(),
            ));
        }
    }
    if let Some(suggestion) = &req.suggestion {
        if side != "RIGHT" || start_side.as_deref().is_some_and(|side| side != "RIGHT") {
            return Err(AppError::Usage(
                "a suggestion must target a RIGHT-side range".into(),
            ));
        }
        if suggestion.is_empty() && req.start_line.is_none() && line < 1 {
            return Err(AppError::Usage("invalid suggestion range".into()));
        }
    }
    let options = CreateReviewCommentOptions {
        path: path.clone(),
        body,
        line: Some(line),
        start_line: req.start_line,
        side: Some(side),
        start_side,
        suggestion: req.suggestion.clone(),
        commit_id: None,
        reply_to_id: None,
        review_id: None,
    };
    if let Some(plan) = attachment_plan {
        let request = serde_json::to_value(&options)
            .map_err(|_| AppError::Other("cannot serialize inline comment input".into()))?;
        return plan
            .create_review(
                ctx,
                cli,
                repo,
                number,
                recovery::batch::Target::Inline,
                body_file,
                request,
            )
            .await;
    }
    let value = pulls.create_comment_raw(number, &options).await?;
    if cli.structured() {
        super::show_value(cli, &value);
        return Ok(());
    }
    if req.suggestion.is_some() {
        output::line!("Suggested a change on {repo}#{number} ({path}:{line}).");
    } else {
        output::line!("Commented on {repo}#{number} ({path}:{line}).");
    }
    Ok(())
}
