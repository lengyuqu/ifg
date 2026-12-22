//! Parent/child links and blocking dependencies between local issue numbers.
use super::CommandContext;
use crate::{
    cli::{Cli, IssueRelationCommand as Action},
    context::RepoContext,
    error::AppError,
    output,
};
use ifg_client::RelationChange;
use serde_json::Value;

pub(super) async fn run(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    number: Option<i64>,
    command: Option<&Action>,
) -> Result<(), AppError> {
    let (number, change, expected) = match (number, command) {
        (Some(n), None) => (n, None, None),
        (None, Some(Action::View { number })) => (*number, None, None),
        (
            None,
            Some(Action::SetParent {
                number,
                parent,
                expected_updated_at,
            }),
        ) => {
            reject_self(*number, *parent)?;
            (
                *number,
                Some(RelationChange::SetParent(*parent)),
                expected_updated_at.as_deref(),
            )
        }
        (
            None,
            Some(Action::ClearParent {
                number,
                yes,
                expected_updated_at,
            }),
        ) => {
            if !yes && !super::confirm(&format!("Clear the parent of {repo}#{number}?"))? {
                return Ok(());
            }
            (
                *number,
                Some(RelationChange::ClearParent),
                expected_updated_at.as_deref(),
            )
        }
        (
            None,
            Some(Action::AddDependency {
                number,
                blocker,
                expected_updated_at,
            }),
        ) => {
            reject_self(*number, *blocker)?;
            (
                *number,
                Some(RelationChange::AddDependency(*blocker)),
                expected_updated_at.as_deref(),
            )
        }
        (
            None,
            Some(Action::RemoveDependency {
                number,
                blocker,
                yes,
                expected_updated_at,
            }),
        ) => {
            reject_self(*number, *blocker)?;
            if !yes
                && !super::confirm(&format!(
                    "Remove #{blocker} as a blocker of {repo}#{number}?"
                ))?
            {
                return Ok(());
            }
            (
                *number,
                Some(RelationChange::RemoveDependency(*blocker)),
                expected_updated_at.as_deref(),
            )
        }
        _ => {
            return Err(AppError::Usage(
                "issue relation requires an issue number or subcommand".into(),
            ))
        }
    };
    let issues = ctx.client.issues(&repo.owner, &repo.name);
    let result = match change {
        None => issues.relations(number).await,
        Some(change) => issues.change_relation(number, change, expected).await,
    };
    let value = result.map_err(|error| match error {
        ifg_client::Error::Decode { ref body_snippet, .. }
            if body_snippet.trim_start().to_ascii_lowercase().starts_with("<!doctype html") =>
        {
            AppError::Other("issue relations unavailable on this server; upgrade IronForge".into())
        }
        _ if error.is_not_found() => AppError::NotFound(format!(
            "{repo}#{number}: issue or relationship endpoint not found; check both numbers and the IronForge version"
        )),
        _ => AppError::Client(error),
    })?;
    if !value
        .get("parent")
        .is_some_and(|v| v.is_null() || v.is_object())
        || !["children", "blocks", "blocked_by"]
            .iter()
            .all(|k| value[*k].is_array())
    {
        return Err(AppError::Other(
            "invalid issue relationship response; check the server version".into(),
        ));
    }
    if cli.structured() {
        super::show(cli, &value);
        return Ok(());
    }
    output::line!("{repo}#{number}");
    let mut rows = Vec::new();
    if !value["parent"].is_null() {
        rows.push(row("Parent", &value["parent"]));
    }
    for (key, label) in [
        ("children", "Child"),
        ("blocks", "Blocks"),
        ("blocked_by", "Blocked by"),
    ] {
        for item in value[key].as_array().into_iter().flatten() {
            rows.push(row(label, item));
        }
    }
    if rows.is_empty() {
        output::line!("No issue relationships.");
    } else {
        output::print_table(&["RELATION", "ISSUE", "STATE", "TITLE"], &rows);
    }
    Ok(())
}

fn reject_self(number: i64, target: i64) -> Result<(), AppError> {
    if number == target {
        return Err(AppError::Usage("an issue cannot link to itself".into()));
    }
    Ok(())
}

fn row(label: &str, item: &Value) -> Vec<String> {
    vec![
        label.to_string(),
        format!("#{}", item["number"]),
        item["state"].as_str().unwrap_or("?").to_string(),
        item["title"].as_str().unwrap_or("").to_string(),
    ]
}
