//! Version-guarded issue and PR discussion writes.
use reqwest::Method;
use serde_json::{json, Value};

use super::CommandContext;
use crate::{cli::Cli, context::RepoContext, error::AppError, output};

fn path(repo: &RepoContext, resource: &str, number: i64) -> String {
    format!(
        "repos/{}/{}/{resource}/{number}",
        ifg_client::path_segment(&repo.owner),
        ifg_client::path_segment(&repo.name)
    )
}

pub(super) async fn reopen(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    resource: &str,
    number: i64,
    comment: &str,
) -> Result<(), AppError> {
    if comment.trim().is_empty() {
        return Err(AppError::Usage("reopening comment cannot be empty".into()));
    }
    let path = path(repo, resource, number);
    let current: Value = ctx.client.send(Method::GET, &path, None).await?;
    if current["supports_reopen_with_comment"] != true {
        return Err(AppError::Other(
            "server does not support reopening with a comment; upgrade IronForge before retrying"
                .into(),
        ));
    }
    let expected_id = current["id"]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or_else(|| AppError::Other("server did not return a stable object ID".into()))?;
    let version = current["updated_at"]
        .as_str()
        .ok_or_else(|| AppError::Other("server did not return an object version".into()))?;
    let body = json!({
        "expected_object_id": expected_id,
        "expected_updated_at": version,
        "expected_snapshot": current,
        "comment": comment,
    });
    let value: Value = ctx
        .client
        .send(Method::POST, &format!("{path}/reopen"), Some(&body))
        .await?;
    if cli.structured() {
        super::show(cli, &value);
    } else if value["reopened"] == true {
        output::line!("Reopened {repo}#{number} and posted the comment.");
    } else {
        output::line!("{repo}#{number} is already open.");
    }
    Ok(())
}

pub(super) async fn lock(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    resource: &str,
    number: i64,
    reason: &str,
) -> Result<(), AppError> {
    let path = path(repo, resource, number);
    let current: Value = ctx.client.send(Method::GET, &path, None).await?;
    if current["supports_lock_reason"] != true {
        return Err(AppError::Other(
            "server does not support discussion lock reasons; upgrade IronForge before retrying"
                .into(),
        ));
    }
    let method = if resource == "issues" {
        Method::POST
    } else {
        Method::PUT
    };
    let body = json!({ "reason": reason });
    let result: Value = ctx
        .client
        .send(method, &format!("{path}/lock"), Some(&body))
        .await?;
    if result["lock_reason"].as_str() != Some(reason) {
        return Err(AppError::Other(
            "server did not confirm the requested lock reason".into(),
        ));
    }
    if cli.structured() {
        super::show(cli, &result);
    } else {
        output::line!("Locked {repo}#{number} ({reason}).");
    }
    Ok(())
}
