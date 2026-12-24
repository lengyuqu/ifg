//! `ifg branch …` and `ifg tag …`: repository branches and tags.

use std::io::IsTerminal;

use super::bootstrap;
use crate::cli::{BranchCommand, Cli, TagCommand};
use crate::context::resolve_repo;
use crate::error::AppError;
use crate::output;

/// Refuse a confirmation-required command before any network request when the
/// user cannot be asked (non-interactive stdin or --no-input).
fn require_confirmable(question: &str, dry_run: bool, yes: bool) -> Result<(), AppError> {
    if dry_run || yes {
        return Ok(());
    }
    if crate::input::enabled() {
        return Err(AppError::Usage(format!(
            "{question} (--no-input forbids prompting; pass --yes to confirm)"
        )));
    }
    if !std::io::stdin().is_terminal() {
        return Err(AppError::Usage(format!(
            "{question} — rerun with --yes to confirm non-interactively"
        )));
    }
    Ok(())
}

fn short_sha(value: &serde_json::Value) -> String {
    value["sha"]
        .as_str()
        .map(|sha| output::sanitize(&sha.chars().take(12).collect::<String>()))
        .unwrap_or_else(|| "unknown".to_string())
}

async fn default_source(
    ctx: &super::CommandContext,
    owner: &str,
    name: &str,
) -> Result<String, AppError> {
    let repo = ctx
        .client
        .repos()
        .get(owner, name)
        .await
        .map_err(|error| super::repo::capability_hint(error, "repository branches"))?;
    Ok(format!("refs/heads/{}", repo.default_branch))
}

pub async fn run(command: &BranchCommand, cli: &Cli) -> Result<(), AppError> {
    let ctx = bootstrap(cli)?;
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    let branches = ctx.client.branches(&repo.owner, &repo.name);
    match command {
        BranchCommand::List => {
            let names = ctx
                .client
                .repos()
                .list_branches(&repo.owner, &repo.name)
                .await?;
            show_names(cli, names, "No branches.")
        }
        BranchCommand::Create { name, source } => {
            let source = match source {
                Some(source) => source.clone(),
                None => default_source(&ctx, &repo.owner, &repo.name).await?,
            };
            let value = branches
                .create_raw(name, &source)
                .await
                .map_err(|error| super::repo::capability_hint(error, "branch creation"))?;
            if cli.structured() {
                super::show(cli, &value);
            } else {
                output::line!(
                    "Created branch {} ({}).",
                    output::sanitize(name),
                    short_sha(&value)
                );
            }
            Ok(())
        }
        BranchCommand::Rename {
            name,
            new_name,
            expected_sha,
            dry_run,
            yes,
        } => {
            let question = format!(
                "Rename branch '{}' to '{}'?",
                output::sanitize(name),
                output::sanitize(new_name)
            );
            require_confirmable(&question, *dry_run, *yes)?;
            // Preview first: it checks the source branch, protection and open
            // pull requests and returns the SHA the real rename must pin.
            let preview = branches
                .rename_raw(name, new_name, None, true)
                .await
                .map_err(|error| super::repo::capability_hint(error, "branch rename"))?;
            if let Some(expected) = expected_sha {
                if preview["sha"].as_str() != Some(expected.as_str()) {
                    return Err(AppError::Other(format!(
                        "branch '{}' is at {}, not at expected {expected}; preview it again",
                        output::sanitize(name),
                        short_sha(&preview)
                    )));
                }
            }
            if *dry_run {
                if cli.structured() {
                    super::show(cli, &preview);
                } else {
                    output::line!("Dry run: nothing was renamed. The server would do this:");
                    output::print_json(&preview);
                }
                return Ok(());
            }
            if !*yes
                && !super::confirm(&format!(
                    "Rename branch '{}' to '{}' at {}?",
                    output::sanitize(name),
                    output::sanitize(new_name),
                    short_sha(&preview)
                ))?
            {
                output::line!("Aborted.");
                return Ok(());
            }
            let expected = preview["sha"].as_str().ok_or_else(|| {
                AppError::Other("server preview did not report the branch SHA".into())
            })?;
            let value = branches
                .rename_raw(name, new_name, Some(expected), false)
                .await
                .map_err(|error| super::repo::capability_hint(error, "branch rename"))?;
            if cli.structured() {
                super::show(cli, &value);
            } else {
                output::line!(
                    "Renamed branch {} to {} ({}).",
                    output::sanitize(name),
                    output::sanitize(new_name),
                    short_sha(&value)
                );
            }
            Ok(())
        }
        BranchCommand::Delete {
            name,
            expected_sha,
            dry_run,
            yes,
        } => {
            // A dry run deletes nothing, so there is nothing to confirm.
            if !*dry_run
                && !*yes
                && !super::confirm(&format!(
                    "Delete branch '{}' from {repo}?",
                    output::sanitize(name)
                ))?
            {
                output::line!("Aborted.");
                return Ok(());
            }
            let value = branches
                .delete_raw(name, expected_sha.as_deref(), *dry_run)
                .await?;
            if cli.structured() {
                super::show(cli, &value);
                return Ok(());
            }
            if *dry_run {
                output::line!("Dry run: nothing was deleted. The server would do this:");
                output::print_json(&value);
                return Ok(());
            }
            let sha = value["sha"]
                .as_str()
                .map(|sha| output::sanitize(&sha.chars().take(12).collect::<String>()));
            match sha {
                Some(sha) => output::line!("Deleted branch {} ({sha}).", output::sanitize(name)),
                None => output::line!("Deleted branch {}.", output::sanitize(name)),
            }
            Ok(())
        }
    }
}

pub async fn run_tag(command: &TagCommand, cli: &Cli) -> Result<(), AppError> {
    let ctx = bootstrap(cli)?;
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    let tags = ctx.client.tags(&repo.owner, &repo.name);
    match command {
        TagCommand::List => {
            let names = ctx
                .client
                .repos()
                .list_tags(&repo.owner, &repo.name)
                .await?;
            show_names(cli, names, "No tags.")
        }
        TagCommand::Create { name, source } => {
            let source = match source {
                Some(source) => source.clone(),
                None => default_source(&ctx, &repo.owner, &repo.name).await?,
            };
            let value = tags
                .create_raw(name, &source)
                .await
                .map_err(|error| super::repo::capability_hint(error, "tag creation"))?;
            if cli.structured() {
                super::show(cli, &value);
            } else {
                output::line!(
                    "Created tag {} ({}).",
                    output::sanitize(name),
                    short_sha(&value)
                );
            }
            Ok(())
        }
        TagCommand::Delete {
            name,
            expected_sha,
            dry_run,
            yes,
        } => {
            let question = format!("Delete tag '{}' from {repo}?", output::sanitize(name));
            require_confirmable(&question, *dry_run, *yes)?;
            let preview = tags
                .delete_raw(name, None, true)
                .await
                .map_err(|error| super::repo::capability_hint(error, "tag deletion"))?;
            if let Some(expected) = expected_sha {
                if preview["sha"].as_str() != Some(expected.as_str()) {
                    return Err(AppError::Other(format!(
                        "tag '{}' is at {}, not at expected {expected}; preview it again",
                        output::sanitize(name),
                        short_sha(&preview)
                    )));
                }
            }
            if *dry_run {
                if cli.structured() {
                    super::show(cli, &preview);
                } else {
                    output::line!("Dry run: nothing was deleted. The server would do this:");
                    output::print_json(&preview);
                }
                return Ok(());
            }
            if !*yes
                && !super::confirm(&format!(
                    "Delete tag '{}' from {repo} at {}?",
                    output::sanitize(name),
                    short_sha(&preview)
                ))?
            {
                output::line!("Aborted.");
                return Ok(());
            }
            let expected = preview["sha"].as_str().ok_or_else(|| {
                AppError::Other("server preview did not report the tag SHA".into())
            })?;
            let value = tags
                .delete_raw(name, Some(expected), false)
                .await
                .map_err(|error| super::repo::capability_hint(error, "tag deletion"))?;
            if cli.structured() {
                super::show(cli, &value);
            } else {
                output::line!(
                    "Deleted tag {} ({}).",
                    output::sanitize(name),
                    short_sha(&value)
                );
            }
            Ok(())
        }
    }
}

fn show_names(cli: &Cli, names: Vec<String>, empty: &str) -> Result<(), AppError> {
    if cli.structured() {
        super::show(cli, &serde_json::json!(names));
    } else if names.is_empty() {
        output::line!("{empty}");
    } else {
        for name in names {
            output::line!("{}", output::sanitize(&name));
        }
    }
    Ok(())
}
