//! `ifg ci environment …`: deployment environment approval gates.
//!
//! Wraps the existing `/repos/{owner}/{name}/actions/environments` routes.
//! Reads need repository read access; writes and deletes need repository
//! admin. Environment names are unique per repository; updates send the full
//! configuration object because the server replaces all fields.

use serde_json::{json, Value};

use super::{map_unavailable, show, CommandContext};
use crate::cli::{CiEnvironmentCommand, Cli};
use crate::context::RepoContext;
use crate::error::AppError;
use crate::output;

pub async fn run(
    command: &CiEnvironmentCommand,
    cli: &Cli,
    ctx: &CommandContext,
    repo: &RepoContext,
) -> Result<(), AppError> {
    let environments = ctx.client.environments(&repo.owner, &repo.name);
    let feature = "`ifg ci environment`";
    match command {
        CiEnvironmentCommand::List => {
            let value = environments
                .list_raw()
                .await
                .map_err(|error| map_unavailable(error, feature, "CI environments"))?;
            if cli.structured() {
                show(cli, &value);
                return Ok(());
            }
            let items = value.as_array().cloned().unwrap_or_default();
            if items.is_empty() {
                output::line!("No deployment environments in {repo}.");
                return Ok(());
            }
            let rows: Vec<Vec<String>> = items
                .iter()
                .map(|env| {
                    vec![
                        env["id"]
                            .as_i64()
                            .map(|id| id.to_string())
                            .unwrap_or_default(),
                        output::sanitize(env["name"].as_str().unwrap_or("")),
                        if env["protected"].as_bool() == Some(true) {
                            "yes".into()
                        } else {
                            "no".into()
                        },
                        env["required_approvals"].to_string(),
                        approver_summary(env),
                    ]
                })
                .collect();
            output::print_table(
                &["ID", "NAME", "PROTECTED", "APPROVALS", "APPROVERS"],
                &rows,
            );
            Ok(())
        }
        CiEnvironmentCommand::Create {
            name,
            protected,
            required_approvals,
            approvers,
        } => {
            let name = validate_name(name)?;
            let approvers = validated_approvers(approvers, false)?;
            validate_policy(*protected, *required_approvals, &approvers)?;
            let body = json!({
                "name": name,
                "protected": protected,
                "required_approvals": required_approvals,
                "allowed_approver_ids": approvers,
            });
            let value = environments
                .create_raw(&body)
                .await
                .map_err(|error| map_write_error(error, feature, "environment"))?;
            if cli.structured() {
                show(cli, &value);
            } else {
                output::line!(
                    "Created environment {} (id {}) in {repo}.",
                    output::sanitize(&name),
                    value["id"].as_i64().unwrap_or(0)
                );
            }
            Ok(())
        }
        CiEnvironmentCommand::Update {
            selector,
            name,
            protected,
            required_approvals,
            approvers,
            clear_approvers,
        } => {
            if name.is_none()
                && protected.is_none()
                && required_approvals.is_none()
                && approvers.is_empty()
                && !clear_approvers
            {
                return Err(AppError::Usage(
                    "ci environment update needs at least one change flag (--name, --protected, --required-approvals, --approver or --clear-approvers)"
                        .into(),
                ));
            }
            let new_name = match name {
                Some(raw) => Some(validate_name(raw)?),
                None => None,
            };
            let listed = environments
                .list_raw()
                .await
                .map_err(|error| map_unavailable(error, feature, "CI environments"))?;
            let existing = resolve_environment(&listed, selector)?;
            let id = existing["id"]
                .as_i64()
                .ok_or_else(|| AppError::Other("environment response lacks id".into()))?;
            let old_approvers: Vec<i64> = existing["allowed_approver_ids"]
                .as_array()
                .map(|items| items.iter().filter_map(Value::as_i64).collect())
                .unwrap_or_default();
            let merged_approvers = if *clear_approvers {
                Vec::new()
            } else if !approvers.is_empty() {
                validated_approvers(approvers, false)?
            } else {
                old_approvers
            };
            let merged_protected =
                protected.unwrap_or(existing["protected"].as_bool().unwrap_or(false));
            let merged_required = required_approvals.unwrap_or(
                existing["required_approvals"]
                    .as_i64()
                    .and_then(|value| i32::try_from(value).ok())
                    .unwrap_or(1),
            );
            validate_policy(merged_protected, merged_required, &merged_approvers)?;
            let final_name = new_name
                .unwrap_or_else(|| existing["name"].as_str().unwrap_or("").trim().to_string());
            let body = json!({
                "name": final_name,
                "protected": merged_protected,
                "required_approvals": merged_required,
                "allowed_approver_ids": merged_approvers,
            });
            let value = environments
                .update_raw(id, &body)
                .await
                .map_err(|error| map_write_error(error, feature, "environment"))?;
            if cli.structured() {
                show(cli, &value);
            } else {
                output::line!(
                    "Updated environment {id} ({}) in {repo}.",
                    output::sanitize(&final_name)
                );
            }
            Ok(())
        }
        CiEnvironmentCommand::Delete { selector, yes } => {
            let listed = environments
                .list_raw()
                .await
                .map_err(|error| map_unavailable(error, feature, "CI environments"))?;
            let existing = resolve_environment(&listed, selector)?;
            let id = existing["id"]
                .as_i64()
                .ok_or_else(|| AppError::Other("environment response lacks id".into()))?;
            let name = existing["name"].as_str().unwrap_or("").to_string();
            if !yes
                && !super::confirm(&format!(
                    "Delete environment {} (id {id}) from {repo}? Jobs waiting for its approval will no longer have a gate.",
                    output::sanitize(&name)
                ))?
            {
                output::line!("Aborted.");
                return Ok(());
            }
            environments
                .delete_raw(id)
                .await
                .map_err(|error| map_write_error(error, feature, "environment"))?;
            if cli.structured() {
                show(cli, &json!({"id": id, "deleted": true}));
            } else {
                output::line!(
                    "Deleted environment {id} ({}) in {repo}.",
                    output::sanitize(&name)
                );
            }
            Ok(())
        }
    }
}

fn validate_name(raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 255 || trimmed.chars().any(char::is_control) {
        return Err(AppError::Usage(
            "environment name must contain 1-255 printable characters".into(),
        ));
    }
    Ok(trimmed.to_string())
}

fn validated_approvers(approvers: &[i64], clear: bool) -> Result<Vec<i64>, AppError> {
    if clear && !approvers.is_empty() {
        return Err(AppError::Usage(
            "--clear-approvers cannot be combined with --approver".into(),
        ));
    }
    let mut sorted = approvers.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    if sorted.len() != approvers.len() {
        return Err(AppError::Usage(
            "--approver must not repeat the same user id".into(),
        ));
    }
    Ok(approvers.to_vec())
}

fn validate_policy(
    protected: bool,
    required_approvals: i32,
    approvers: &[i64],
) -> Result<(), AppError> {
    if !(1..=10).contains(&required_approvals) {
        return Err(AppError::Usage(
            "--required-approvals must be between 1 and 10".into(),
        ));
    }
    if protected && !approvers.is_empty() && required_approvals as usize > approvers.len() {
        return Err(AppError::Usage(format!(
            "--required-approvals ({required_approvals}) exceeds the approver list ({} users)",
            approvers.len()
        )));
    }
    Ok(())
}

fn approver_summary(env: &Value) -> String {
    let ids: Vec<String> = env["allowed_approver_ids"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_i64)
                .map(|id| id.to_string())
                .collect()
        })
        .unwrap_or_default();
    if ids.is_empty() {
        "any admin".into()
    } else {
        ids.join(",")
    }
}

fn resolve_environment(listed: &Value, selector: &str) -> Result<Value, AppError> {
    let items = listed.as_array().cloned().unwrap_or_default();
    if let Ok(id) = selector.parse::<i64>() {
        if let Some(found) = items.iter().find(|env| env["id"].as_i64() == Some(id)) {
            return Ok(found.clone());
        }
    }
    let by_name: Vec<&Value> = items
        .iter()
        .filter(|env| env["name"].as_str() == Some(selector))
        .collect();
    match by_name.as_slice() {
        [found] => Ok((*found).clone()),
        [] => {
            let names: Vec<String> = items
                .iter()
                .map(|env| {
                    format!(
                        "{} ({})",
                        env["name"].as_str().unwrap_or("?"),
                        env["id"].as_i64().unwrap_or(0)
                    )
                })
                .collect();
            Err(AppError::NotFound(if names.is_empty() {
                "no deployment environments exist in this repository".into()
            } else {
                format!(
                    "no environment '{selector}'; available: {}",
                    names.join(", ")
                )
            }))
        }
        many => Err(AppError::Usage(format!(
            "environment name '{selector}' is ambiguous; pass the id instead: {}",
            many.iter()
                .filter_map(|env| env["id"].as_i64())
                .map(|id| id.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

fn map_write_error(error: ifg_client::Error, feature: &str, what: &str) -> AppError {
    if error.status() == Some(409) {
        AppError::Other(format!("conflict: {error}"))
    } else {
        map_unavailable(error, feature, what)
    }
}
