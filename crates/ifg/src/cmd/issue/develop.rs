use std::path::Path;

use ifg_client::DevelopIssueOptions;

use crate::cli::Cli;
use crate::cmd::{issue_checkout, local_checkout, CommandContext};
use crate::context::{resolve_repo, RepoContext};
use crate::error::AppError;
use crate::output;

use super::{endpoint_error, print_value};

pub(super) struct Options<'a> {
    pub branch_repo: Option<&'a str>,
    pub base: Option<String>,
    pub name: Option<String>,
    pub list: bool,
    pub checkout: bool,
    pub worktree: Option<&'a str>,
}

pub(super) async fn run(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    number: i64,
    options: Options<'_>,
) -> Result<(), AppError> {
    let issues = ctx.client.issues(&repo.owner, &repo.name);
    if options.list {
        if options.base.is_some() || options.name.is_some() {
            return Err(AppError::Usage(
                "--list cannot be combined with --base or --name".into(),
            ));
        }
        if cli.structured() {
            let value = issues
                .develop_list_raw(number)
                .await
                .map_err(|error| endpoint_error("issue develop --list", error))?;
            print_value(cli, &value);
            return Ok(());
        }
        let branches = issues
            .develop_list(number)
            .await
            .map_err(|error| endpoint_error("issue develop --list", error))?;
        if branches.branches.is_empty() {
            output::line!("No linked branches for {repo}#{number}.");
        } else {
            let source = repo.to_string();
            for branch in branches.branches {
                let name = output::sanitize(&branch.name);
                match branch.branch_repo.as_deref() {
                    Some(target) if target != source => {
                        output::line!("{name}\t{}", output::sanitize(target));
                    }
                    _ => output::line!("{name}"),
                }
            }
        }
        return Ok(());
    }

    if let Some(name) = options.name.as_deref() {
        let name = name.trim();
        if name.is_empty()
            || name.chars().count() > 255
            || name.split('/').any(|part| part.len() > 255)
        {
            return Err(AppError::Usage(
                "--name must be 1–255 characters, with at most 255 UTF-8 bytes per component"
                    .into(),
            ));
        }
    }
    let target = options
        .branch_repo
        .map(|value| branch_repo(ctx, value))
        .transpose()?;
    let local = options.checkout || options.worktree.is_some();
    if local {
        preflight(options.worktree)?;
    }
    let request = DevelopIssueOptions {
        name: options.name,
        base: options.base,
    };
    let result = match &target {
        Some(repo) => {
            issues
                .develop_in_repo(number, &request, &repo.to_string())
                .await
        }
        None => issues.develop(number, &request).await,
    };
    let value = result.map_err(|error| endpoint_error("issue develop", error))?;
    let target = match target {
        Some(requested) => {
            let actual = value["branch_repo"]
                .as_str()
                .and_then(|value| branch_repo(ctx, value).ok())
                .filter(|repo| repo == &requested)
                .ok_or_else(|| {
                    AppError::Other(format!(
                        "server did not confirm that the branch was created in {requested}. Inspect linked branches with ifg issue develop {number} --list -R {repo} before retrying."
                    ))
                })?;
            actual
        }
        None => repo.clone(),
    };
    let branch = value["name"].as_str().unwrap_or("?");
    if !cli.structured() {
        let base = output::sanitize(value["base"].as_str().unwrap_or("?"));
        let sha: String = value["sha"]
            .as_str()
            .unwrap_or("")
            .chars()
            .take(12)
            .collect();
        let branch = output::sanitize(branch);
        if &target == repo {
            output::line!(
                "Created branch {branch} from {base} for {repo}#{number} ({}).",
                output::sanitize(&sha)
            );
        } else {
            output::line!(
                "Created branch {branch} on {target} from {base} for {repo}#{number} ({}).",
                output::sanitize(&sha)
            );
        }
    }
    if local {
        issue_checkout::run(ctx, &target, branch, options.worktree, !cli.structured()).map_err(
            |error| issue_checkout::partial_error(ctx, &target, branch, options.worktree, error),
        )?;
    }
    if cli.structured() {
        print_value(cli, &value);
    }
    Ok(())
}

fn branch_repo(ctx: &CommandContext, value: &str) -> Result<RepoContext, AppError> {
    let (owner, name) = value
        .split_once('/')
        .filter(|(owner, name)| {
            [*owner, *name].into_iter().all(|component| {
                !component.is_empty()
                    && !component.contains("..")
                    && component
                        .chars()
                        .all(|ch| ch.is_alphanumeric() || "-._".contains(ch))
            })
        })
        .ok_or_else(|| {
            AppError::Usage("--branch-repo requires OWNER/REPO on the same host".into())
        })?;
    resolve_repo(Some(&format!("{owner}/{name}")), &ctx.host)
}

fn preflight(worktree: Option<&str>) -> Result<(), AppError> {
    if !local_checkout::inside_git_worktree() {
        return Err(AppError::Usage(
            "--checkout/--worktree requires running inside a git work tree".into(),
        ));
    }
    if let Some(path) = worktree.map(Path::new) {
        if path.exists() && local_checkout::find_worktree(path)?.is_none() {
            return Err(AppError::Usage(format!(
                "path '{}' already exists and is not a worktree of this repository; choose another --worktree path",
                path.display()
            )));
        }
    }
    Ok(())
}
