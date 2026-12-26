use serde_json::Value;

use super::{print_value, short_date, DEFAULT_LIMIT};
use crate::cli::Cli;
use crate::cmd::{confirm, CommandContext};
use crate::context::RepoContext;
use crate::error::AppError;
use crate::output;

pub(super) async fn list(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    limit: Option<u64>,
) -> Result<(), AppError> {
    let issues = ctx.client.issues(&repo.owner, &repo.name);
    let items = issues
        .deleted_raw()
        .limit(limit.unwrap_or(DEFAULT_LIMIT))
        .collect()
        .await?;
    if cli.structured() {
        match &cli.template {
            Some(template) => output::print_template(&items, template),
            None => output::print_json(&Value::Array(items)),
        }
    } else if items.is_empty() {
        output::line!("No deleted issues in {repo}.");
    } else {
        let rows: Vec<_> = items
            .iter()
            .map(|issue| {
                vec![
                    format!("#{}", issue["number"]),
                    issue["state"].as_str().unwrap_or("—").into(),
                    issue["title"].as_str().unwrap_or("—").into(),
                    short_date(issue["deleted_at"].as_str()),
                ]
            })
            .collect();
        output::print_table(&["#", "STATE", "TITLE", "DELETED"], &rows);
    }
    Ok(())
}

pub(super) async fn set(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    number: i64,
    yes: bool,
    deleted: bool,
) -> Result<(), AppError> {
    let issues = ctx.client.issues(&repo.owner, &repo.name);
    let current = issues.lifecycle_raw(number).await?;
    let id = current["id"]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or_else(|| AppError::Other("issue lifecycle response lacks a stable ID".into()))?;
    if current["number"].as_i64() != Some(number) || current.get("deleted_at").is_none() {
        return Err(AppError::Other("invalid issue lifecycle response".into()));
    }
    let updated_at = current["updated_at"]
        .as_str()
        .ok_or_else(|| AppError::Other("issue lifecycle response lacks a version".into()))?;
    let verb = if deleted { "Delete" } else { "Restore" };
    if !yes && !confirm(&format!("{verb} {repo}#{number} (issue ID {id})?"))? {
        output::line!("Aborted.");
        return Ok(());
    }

    // Even if the lookup already showed the desired state, send the guarded
    // request so a concurrent change and a revoked grant are checked again.
    let result = issues
        .set_lifecycle_raw(number, id, updated_at, deleted)
        .await?;
    if result["id"].as_i64() != Some(id)
        || result["number"].as_i64() != Some(number)
        || result
            .get("deleted_at")
            .is_none_or(|value| value.is_string() != deleted)
    {
        return Err(AppError::Other(
            "server did not confirm the requested issue lifecycle state".into(),
        ));
    }
    if cli.structured() {
        print_value(cli, &result);
    } else if deleted {
        output::line!("Deleted {repo}#{number}.");
    } else {
        output::line!("Restored {repo}#{number}.");
    }
    Ok(())
}
