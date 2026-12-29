//! Collaboration templates, coordination groups, health metrics and live
//! search.
//!
//! These commands reuse the existing collaboration session file, idempotency
//! keys (`client_*_id` fields) and repository authorization. Requests read or
//! write structured bodies from `--file PATH|-` unchanged, just like
//! `collab condition set`.

use std::path::Path;

use ifg_client::{Collaboration, SessionCredentials};
use serde_json::{json, Value};

use crate::cli::{
    Cli, CollabCommand, CollabGroupCommand, CollabHealthCommand, CollabTemplateCommand,
};
use crate::context::{resolve_repo, RepoContext};
use crate::error::AppError;
use crate::output;

use super::collab::{load_session, session_path, show};

/// Read a structured JSON object from a file or stdin (`-`).
fn read_json_object(source: &str, what: &str) -> Result<Value, AppError> {
    let text = super::read_input(source, what)?;
    let value: Value = serde_json::from_str(super::strip_bom(&text))
        .map_err(|e| AppError::Usage(format!("{what} file is not valid JSON: {e}")))?;
    if !value.is_object() {
        return Err(AppError::Usage(format!(
            "{what} file must contain a JSON object"
        )));
    }
    Ok(value)
}

fn required_session(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    file: Option<&Path>,
) -> Result<SessionCredentials, AppError> {
    let path = session_path(file)?;
    load_session(path, &ctx.host.url, &repo.to_string())
}

fn optional_session(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    file: Option<&Path>,
) -> Result<Option<SessionCredentials>, AppError> {
    match file {
        Some(path) => Ok(Some(load_session(path, &ctx.host.url, &repo.to_string())?)),
        None => Ok(None),
    }
}

/// Map a collaboration request failure: keep structured server errors (for
/// example a missing template), but name an older server when the answer is a
/// bare 404/405 or an HTML page where JSON was expected.
fn request_error(error: ifg_client::Error, feature: &str, what: &str) -> AppError {
    if error.status() == Some(405) || (error.status() == Some(404) && error.code().is_none()) {
        return AppError::NotFound(format!(
            "{what} was not found: the server may predate {feature} (the API answered {}); {error}",
            error.status().unwrap_or(404)
        ));
    }
    if let ifg_client::Error::Decode { body_snippet, .. } = &error {
        let lower = body_snippet.to_ascii_lowercase();
        if lower.contains("<!doctype html") || lower.contains("<html") {
            return AppError::Other(format!(
                "{what}: the server returned an HTML page instead of JSON; the instance may be older than {feature} or a proxy intercepted the request"
            ));
        }
    }
    AppError::Client(error)
}

pub async fn run(command: &CollabCommand, file: Option<&Path>, cli: &Cli) -> Result<(), AppError> {
    let ctx = super::bootstrap(cli)?;
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    let collab = ctx.client.collaboration(&repo.owner, &repo.name);
    match command {
        CollabCommand::Template { command } => {
            template(&ctx, &repo, &collab, command, file, cli).await
        }
        CollabCommand::Group { command } => group(&ctx, &repo, &collab, command, file, cli).await,
        CollabCommand::Health { command } => health(&collab, command, cli).await,
        CollabCommand::Search {
            kind,
            q,
            limit,
            cursor,
        } => {
            let value = collab
                .search(kind, q, *limit, cursor.as_deref())
                .await
                .map_err(|e| {
                    request_error(e, "collaboration live search", "collaboration search")
                })?;
            show(cli, &value);
            Ok(())
        }
        _ => unreachable!("collab_registry handles collaboration registry commands only"),
    }
}

async fn template(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    collab: &Collaboration<'_>,
    command: &CollabTemplateCommand,
    file: Option<&Path>,
    cli: &Cli,
) -> Result<(), AppError> {
    const FEATURE: &str = "collaboration templates";
    let value = match command {
        CollabTemplateCommand::List { cursor, limit } => collab
            .list_templates(*limit, cursor.as_deref())
            .await
            .map_err(|e| request_error(e, FEATURE, "collaboration template list"))?,
        CollabTemplateCommand::View { id, version } => collab
            .get_template(id, *version)
            .await
            .map_err(|e| request_error(e, FEATURE, "collaboration template view"))?,
        CollabTemplateCommand::Create { source } => {
            let body = read_json_object(source, "template")?;
            collab
                .create_template(&body)
                .await
                .map_err(|e| request_error(e, FEATURE, "collaboration template create"))?
        }
        CollabTemplateCommand::Publish { id, source } => {
            let body = read_json_object(source, "template version")?;
            collab
                .new_template_version(id, &body)
                .await
                .map_err(|e| request_error(e, FEATURE, "collaboration template publish"))?
        }
        CollabTemplateCommand::CreateTask { source } => {
            let body = read_json_object(source, "task from template")?;
            let session = required_session(ctx, repo, file)?;
            collab
                .create_task_from_template(&body, &session)
                .await
                .map_err(|e| request_error(e, FEATURE, "collaboration task from template"))?
        }
        CollabTemplateCommand::Source { task_id } => collab
            .task_template(task_id)
            .await
            .map_err(|e| request_error(e, FEATURE, "collaboration task template source"))?,
    };
    show(cli, &value);
    Ok(())
}

async fn group(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    collab: &Collaboration<'_>,
    command: &CollabGroupCommand,
    file: Option<&Path>,
    cli: &Cli,
) -> Result<(), AppError> {
    const FEATURE: &str = "collaboration groups";
    let value = match command {
        CollabGroupCommand::List { .. } => unreachable!("group list uses read-only discovery"),
        CollabGroupCommand::Create {
            key,
            title,
            description,
        } => {
            let session = optional_session(ctx, repo, file)?;
            let body = json!({
                "client_request_id": key,
                "title": title,
                "description": description,
            });
            collab
                .create_group(&body, session.as_ref())
                .await
                .map_err(|e| request_error(e, FEATURE, "collaboration group create"))?
        }
        CollabGroupCommand::View { id, limit } => collab
            .get_group(id, *limit)
            .await
            .map_err(|e| request_error(e, FEATURE, "collaboration group view"))?,
        CollabGroupCommand::Links { id, limit, cursor } => collab
            .group_links(id, *limit, cursor.as_deref())
            .await
            .map_err(|e| request_error(e, FEATURE, "collaboration group links"))?,
        CollabGroupCommand::AddLink {
            id,
            key,
            target_repo_id,
            target_task,
            commit,
            expected_version,
        } => {
            if target_task.is_none() && commit.is_none() {
                return Err(AppError::Usage(
                    "a group link needs --target-task and/or --commit".into(),
                ));
            }
            let session = optional_session(ctx, repo, file)?;
            let body = json!({
                "client_request_id": key,
                "target_repo_id": target_repo_id,
                "target_task_id": target_task,
                "commit_sha": commit,
                "expected_group_version": expected_version,
            });
            collab
                .add_group_link(id, &body, session.as_ref())
                .await
                .map_err(|e| request_error(e, FEATURE, "collaboration group add-link"))?
        }
        CollabGroupCommand::RemoveLink {
            id,
            link_id,
            key,
            expected_version,
        } => {
            let session = optional_session(ctx, repo, file)?;
            let body = json!({
                "client_request_id": key,
                "expected_group_version": expected_version,
            });
            collab
                .remove_group_link(id, link_id, &body, session.as_ref())
                .await
                .map_err(|e| request_error(e, FEATURE, "collaboration group remove-link"))?
        }
    };
    show(cli, &value);
    Ok(())
}

async fn health(
    collab: &Collaboration<'_>,
    command: &CollabHealthCommand,
    cli: &Cli,
) -> Result<(), AppError> {
    const FEATURE: &str = "collaboration health";
    let value = match command {
        CollabHealthCommand::Show { from, to, metrics } => collab
            .health(from.as_deref(), to.as_deref(), metrics.as_deref())
            .await
            .map_err(|e| request_error(e, FEATURE, "collaboration health"))?,
        CollabHealthCommand::Tasks {
            metric,
            from,
            to,
            limit,
            cursor,
        } => collab
            .health_tasks(
                metric,
                from.as_deref(),
                to.as_deref(),
                *limit,
                cursor.as_deref(),
            )
            .await
            .map_err(|e| request_error(e, FEATURE, "collaboration health tasks"))?,
        CollabHealthCommand::Baseline { yes } => {
            if !*yes
                && !super::confirm(
                    "Record a collaboration health baseline for this repository? Objects without any recorded event will be recorded as observed now.",
                )?
            {
                output::line!("Aborted.");
                return Ok(());
            }
            collab
                .health_baseline()
                .await
                .map_err(|e| request_error(e, FEATURE, "collaboration health baseline"))?
        }
    };
    show(cli, &value);
    Ok(())
}
