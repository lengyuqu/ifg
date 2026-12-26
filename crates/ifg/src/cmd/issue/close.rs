use crate::cli::Cli;
use crate::cmd::CommandContext;
use crate::context::RepoContext;
use crate::error::AppError;
use serde_json::{json, Value};

fn target(raw: &str, repo: &RepoContext) -> Result<Value, AppError> {
    let (owner, name, number) = if let Some((slug, number)) = raw.split_once('#') {
        if slug.is_empty() {
            (repo.owner.as_str(), repo.name.as_str(), number)
        } else {
            let (owner, name) = slug.split_once('/').ok_or_else(|| {
                AppError::Usage("duplicate target must be NUMBER or OWNER/REPO#NUMBER".into())
            })?;
            if owner.is_empty() || name.is_empty() || name.contains('/') {
                return Err(AppError::Usage(
                    "invalid duplicate target repository".into(),
                ));
            }
            (owner, name, number)
        }
    } else {
        (repo.owner.as_str(), repo.name.as_str(), raw)
    };
    let number: i64 = number
        .parse()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| AppError::Usage("duplicate target number must be positive".into()))?;
    Ok(json!({"owner":owner,"repo":name,"number":number}))
}

pub(super) async fn run(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    number: i64,
    comment: Option<&str>,
    reason: Option<&str>,
    duplicate_of: Option<&str>,
) -> Result<(), AppError> {
    if comment.is_some_and(|s| s.trim().is_empty()) {
        return Err(AppError::Usage("comment cannot be empty".into()));
    }
    let duplicate = duplicate_of.map(|value| target(value, repo)).transpose()?;
    let reason = match reason {
        None if duplicate.is_some() => "duplicate",
        None | Some("completed") => "completed",
        Some("not-planned" | "not_planned" | "not planned") => "not_planned",
        Some("duplicate") => "duplicate",
        Some(_) => {
            return Err(AppError::Usage(
                "reason must be completed, not-planned or duplicate".into(),
            ))
        }
    };
    if (reason == "duplicate") != duplicate.is_some() {
        return Err(AppError::Usage(
            "--reason duplicate requires --duplicate-of, which is not valid with another reason"
                .into(),
        ));
    }
    let issues = ctx.client.issues(&repo.owner, &repo.name);
    let current = issues.get_raw(number).await?;
    if current["supports_issue_close_metadata"] != true {
        return Err(AppError::Other("server does not support atomic issue close with metadata; upgrade IronForge. No change was requested.".into()));
    }
    let version = current["updated_at"].as_str().ok_or_else(|| {
        AppError::Other("issue response lacks version; no change was requested".into())
    })?;
    let result = issues.close_with_metadata_raw(number, &json!({"expected_updated_at":version,"expected_snapshot":current,"reason":reason,"duplicate_of":duplicate,"comment":comment})).await?;
    if cli.structured() {
        super::super::show(cli, &result);
    } else {
        crate::output::line!("{repo}#{number} is closed ({reason}).");
    }
    Ok(())
}
