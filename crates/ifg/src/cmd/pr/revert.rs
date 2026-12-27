//! `ifg pr revert`: revert a merged pull request on an independent branch and
//! open a revert pull request. It never writes to the base branch: the branch
//! is created at the base tip, `commit revert` runs on it (same dry-run
//! preview, expected-SHA pinning and mainline rule), and a PR is opened from
//! that branch back to the base branch.
//!
//! When the revert target is not uniquely determined by the merged PR alone
//! (a merge commit without `--mainline`, or a rebase merge with several
//! commits without explicit `--commit` values), the command refuses and says
//! which input is needed instead of guessing.

use serde_json::{json, Value};

use super::resolve;
use crate::cli::Cli;
use crate::cmd::CommandContext;
use crate::context::RepoContext;
use crate::error::AppError;
use crate::output;
use ifg_client::{CreatePrOptions, PickKind, PickRequest};

pub(super) struct RevertArgs {
    pub target: String,
    pub mainline: Option<u32>,
    pub commits: Vec<String>,
    pub branch: Option<String>,
    pub title: Option<String>,
    pub body: Option<String>,
    pub body_file: Option<String>,
    pub draft: bool,
    pub dry_run: bool,
}

fn valid_branch_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.starts_with('/')
        && !name.ends_with('/')
        && !name.ends_with('.')
        && !name.contains("..")
        && !name.contains("//")
        && !name.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
        })
}

async fn pr_commits(pulls: &ifg_client::Pulls<'_>, number: i64) -> Result<Vec<Value>, AppError> {
    let mut commits = Vec::new();
    let mut offset = 0u64;
    let mut snapshot: Option<String> = None;
    let mut revisions: Option<(String, String)> = None;
    loop {
        let page = pulls
            .commits_page_raw(number, offset, 50, snapshot.as_deref())
            .await?;
        let Some(list) = page["commits"].as_array() else {
            return Err(AppError::Other(
                "pull request commits response lacks commits array".into(),
            ));
        };
        let base_sha = page["base_sha"].as_str().unwrap_or_default().to_string();
        let head_sha = page["head_sha"].as_str().unwrap_or_default().to_string();
        if base_sha.is_empty() || head_sha.is_empty() {
            return Err(AppError::Other(
                "pull request commits response lacks revision ids".into(),
            ));
        }
        if let Some((expected_base, expected_head)) = &revisions {
            if *expected_base != base_sha || *expected_head != head_sha {
                return Err(AppError::Other(
                    "pull request revisions changed while reading commits".into(),
                ));
            }
        } else {
            snapshot = Some(format!("{base_sha}:{head_sha}"));
            revisions = Some((base_sha, head_sha));
        }
        commits.extend(list.iter().cloned());
        match page["next_offset"].as_u64() {
            Some(next) if next > offset => offset = next,
            Some(_) => return Err(AppError::Other("commit pagination did not advance".into())),
            None => break,
        }
        if list.is_empty() {
            return Err(AppError::Other(
                "empty commit page advertised more commits".into(),
            ));
        }
    }
    Ok(commits)
}

pub(super) async fn run(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    args: RevertArgs,
) -> Result<(), AppError> {
    let body = match (args.body.clone(), args.body_file.as_deref()) {
        (Some(_), Some(_)) => {
            return Err(AppError::Usage(
                "-b/--body and --body-file are mutually exclusive".into(),
            ))
        }
        (Some(body), None) => Some(body),
        (None, Some(file)) => {
            Some(super::super::strip_bom(&super::super::read_input(file, "PR body")?).to_string())
        }
        (None, None) => None,
    };
    let number = resolve::resolve_number(ctx, repo, Some(&args.target)).await?;
    let pulls = ctx.client.pulls(&repo.owner, &repo.name);
    let pr = pulls.get_raw(number).await?;
    let state = pr["state"].as_str().unwrap_or("");
    if state != "merged" {
        return Err(AppError::Usage(format!(
            "only a merged pull request can be reverted; {repo}#{number} is {state}"
        )));
    }
    let base_branch = pr["base_branch"]
        .as_str()
        .filter(|base| !base.is_empty())
        .ok_or_else(|| AppError::Other("merged pull request has no base branch".into()))?
        .to_string();
    let strategy = pr["merge_strategy"].as_str().unwrap_or("");
    let merge_commit = pr["merge_commit_sha"]
        .as_str()
        .filter(|sha| !sha.is_empty())
        .map(str::to_string);

    let (sources, mainline) = if !args.commits.is_empty() {
        (
            args.commits
                .iter()
                .map(|sha| sha.trim().to_string())
                .filter(|sha| !sha.is_empty())
                .collect::<Vec<_>>(),
            args.mainline,
        )
    } else {
        let merge_commit = merge_commit.clone().ok_or_else(|| {
            AppError::Other(format!(
                "merged pull request {repo}#{number} has no merge_commit_sha; pass --commit SHA to name the commit to revert"
            ))
        })?;
        match strategy {
            "merge" => {
                if args.mainline.is_none() {
                    return Err(AppError::Usage(format!(
                        "{repo}#{number} was merged with a merge commit; the revert needs a mainline. Pass --mainline 1 to revert the change brought into '{base_branch}'"
                    )));
                }
                (vec![merge_commit], args.mainline)
            }
            "squash" => {
                if args.mainline.is_some() {
                    return Err(AppError::Usage(format!(
                        "{repo}#{number} was squash-merged into one commit; --mainline only applies to a merge commit"
                    )));
                }
                (vec![merge_commit], None)
            }
            "rebase" => {
                if args.mainline.is_some() {
                    return Err(AppError::Usage(format!(
                        "{repo}#{number} was rebase-merged; --mainline only applies to a merge commit"
                    )));
                }
                let commits = pr_commits(&pulls, number).await.map_err(|error| {
                    AppError::Usage(format!(
                        "could not list the commits of rebase-merged {repo}#{number} ({error}); pass --commit SHA for each commit on '{base_branch}' to revert"
                    ))
                })?;
                match commits.len() {
                    0 => {
                        return Err(AppError::Usage(format!(
                            "the revert range of rebase-merged {repo}#{number} is not uniquely identified; pass --commit SHA for each commit on '{base_branch}' to revert"
                        )))
                    }
                    1 => (vec![merge_commit], None),
                    count => {
                        return Err(AppError::Usage(format!(
                            "{repo}#{number} was rebase-merged with {count} commits; its revert range is not uniquely identified from the PR alone. Pass --commit SHA (repeatable, in revert order) for the commits on '{base_branch}' to revert"
                        )))
                    }
                }
            }
            _ => {
                return Err(AppError::Usage(format!(
                    "{repo}#{number} has no recorded merge strategy; pass --commit SHA (and --mainline N if it is a merge commit) to identify what to revert"
                )))
            }
        }
    };
    if sources.is_empty() {
        return Err(AppError::Usage(
            "--commit requires at least one commit SHA".into(),
        ));
    }
    let branch = args
        .branch
        .clone()
        .unwrap_or_else(|| format!("revert-pr-{number}"));
    if !valid_branch_name(&branch) || branch == base_branch {
        return Err(AppError::Usage(format!(
            "invalid revert branch name '{branch}'"
        )));
    }

    // Read the base tip without writing; it is the expected SHA for the
    // preview and the starting point for the revert branch.
    let compare = pulls.compare_raw(&base_branch, &base_branch).await?;
    let base_sha = compare["base_sha"]
        .as_str()
        .or_else(|| compare["head_sha"].as_str())
        .filter(|sha| !sha.is_empty())
        .ok_or_else(|| AppError::Other("branch comparison lacks base_sha".into()))?
        .to_string();

    let branch_api = ctx.client.branches(&repo.owner, &repo.name);
    let commits_api = ctx.client.commits(&repo.owner, &repo.name);

    if args.dry_run {
        // The commit-revert preview runs against a real branch; create a
        // temporary branch, preview, and remove it again so nothing persists.
        let created = branch_api
            .create_raw(&branch, &format!("refs/heads/{base_branch}"))
            .await
            .map_err(revert_branch_error)?;
        let tip = created["sha"]
            .as_str()
            .unwrap_or(base_sha.as_str())
            .to_string();
        let preview = commits_api
            .pick_raw(&PickRequest {
                kind: PickKind::Revert,
                sha: &sources[0],
                branch: &branch,
                expected_sha: &tip,
                mainline,
                message: None,
                dry_run: true,
            })
            .await;
        let cleanup = branch_api.delete_raw(&branch, Some(&tip), false).await;
        let preview = match preview {
            Ok(value) => value,
            Err(error) => {
                if cleanup.is_err() {
                    eprintln!(
                        "ifg: preview failed and temporary branch '{branch}' could not be removed; delete it with `ifg branch delete {branch} --expected-sha {tip}`"
                    );
                }
                return Err(map_revert_error(error));
            }
        };
        if let Err(error) = cleanup {
            eprintln!(
                "ifg: preview succeeded but temporary branch '{branch}' could not be removed ({error}); delete it with `ifg branch delete {branch} --expected-sha {tip}`"
            );
        }
        let mut not_evaluated = vec!["webhook", "ci_trigger", "notification"];
        if sources.len() > 1 {
            not_evaluated.push("later_revert_commits");
        }
        let mut report = json!({
            "dry_run": true,
            "branch": branch,
            "base_branch": base_branch,
            "base_sha": base_sha,
            "reverted": [{"source_sha": sources[0], "preview": preview}],
            "would": [
                {"effect": "branch_create", "branch": branch, "base": base_branch, "base_sha": base_sha},
                {"effect": "revert", "source_sha": sources[0], "mainline": mainline},
                {"effect": "pull_request_create", "head": branch, "base": base_branch},
            ],
            "not_evaluated": not_evaluated,
        });
        if args.draft {
            report["would"][2]["draft"] = json!(true);
        }
        if cli.structured() {
            super::show_value(cli, &report);
            return Ok(());
        }
        output::line!("Dry run: no branch, commit or pull request was kept for {repo}#{number}.");
        output::line!(
            "would create branch {} from {} ({})",
            output::sanitize(&branch),
            output::sanitize(&base_branch),
            &base_sha[..base_sha.len().min(12)]
        );
        output::line!(
            "would revert {} onto {}",
            output::sanitize(&sources[0]),
            output::sanitize(&branch)
        );
        if args.draft {
            output::line!("would open a draft pull request");
        }
        if sources.len() > 1 {
            output::line!(
                "later commits ({}) were not previewed; they run sequentially after the first",
                sources[1..].join(", ")
            );
        }
        output::print_json(&report);
        return Ok(());
    }

    let created = branch_api
        .create_raw(&branch, &format!("refs/heads/{base_branch}"))
        .await
        .map_err(revert_branch_error)?;
    let tip = created["sha"]
        .as_str()
        .filter(|sha| !sha.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| base_sha.clone());

    // Preview before committing: a conflict leaves no commit behind, and the
    // branch created above is removed again when the preview refuses.
    let preview = commits_api
        .pick_raw(&PickRequest {
            kind: PickKind::Revert,
            sha: &sources[0],
            branch: &branch,
            expected_sha: &tip,
            mainline,
            message: None,
            dry_run: true,
        })
        .await;
    if let Err(error) = preview {
        if let Err(cleanup) = branch_api.delete_raw(&branch, Some(&tip), false).await {
            eprintln!(
                "ifg: revert preview failed and branch '{branch}' could not be removed ({cleanup}); delete it with `ifg branch delete {branch} --expected-sha {tip}`"
            );
        }
        return Err(map_revert_error(error));
    }

    let mut expected_sha = tip.clone();
    let mut reverted: Vec<Value> = Vec::new();
    for source in &sources {
        let value = commits_api
            .pick_raw(&PickRequest {
                kind: PickKind::Revert,
                sha: source,
                branch: &branch,
                expected_sha: &expected_sha,
                mainline,
                message: None,
                dry_run: false,
            })
            .await;
        match value {
            Ok(value) => {
                let commit_sha = value["commit_sha"]
                    .as_str()
                    .filter(|sha| !sha.is_empty())
                    .ok_or_else(|| {
                        AppError::Other(format!(
                            "revert response for {source} lacks commit_sha; branch '{branch}' may be partially updated"
                        ))
                    })?
                    .to_string();
                reverted.push(json!({"source_sha": source, "commit_sha": commit_sha}));
                expected_sha = commit_sha;
            }
            Err(error) => {
                let done = if reverted.is_empty() {
                    "no commit was created".to_string()
                } else {
                    format!(
                        "{} commit(s) were already created on '{branch}': {}",
                        reverted.len(),
                        reverted
                            .iter()
                            .filter_map(|item| item["commit_sha"].as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                };
                return Err(AppError::Other(format!(
                    "reverting {source} failed after branch '{branch}' was created ({}): {}; recover with `ifg -R {repo} pr create --head {branch} --base {base_branch}` or delete the branch",
                    error, done
                )));
            }
        }
    }

    let title = args.title.clone().unwrap_or_else(|| {
        format!(
            "Revert \"{}\"",
            pr["title"].as_str().unwrap_or(&format!("PR #{number}"))
        )
    });
    let body = body.unwrap_or_else(|| {
        let mut text = format!("Reverts pull request #{number}.");
        for item in &reverted {
            text.push_str(&format!(
                "\n\nReverts commit {}.",
                item["source_sha"].as_str().unwrap_or("")
            ));
        }
        text
    });
    let options = CreatePrOptions {
        title: title.clone(),
        body: Some(body),
        head: branch.clone(),
        base: base_branch.clone(),
        draft: args.draft,
        milestone_id: None,
        dry_run: false,
    };
    let draft_option = if args.draft { " --draft" } else { "" };
    let created_pr = pulls.create_raw(&options).await.map_err(|error| {
        AppError::Other(format!(
            "branch '{branch}' and {} revert commit(s) were created. Check for an existing PR from '{branch}' before recovering with `ifg -R {repo} pr create --head {branch} --base {base_branch} --title <title>{draft_option}`: {error}",
            reverted.len()
        ))
    })?;
    let draft_confirmed = !args.draft || created_pr["is_draft"] == true;
    let report = json!({
        "ok": draft_confirmed,
        "branch": branch,
        "base_branch": base_branch,
        "base_sha": tip,
        "reverted": reverted,
        "pull_request": created_pr,
    });
    if cli.structured() {
        super::show_value(cli, &report);
    }
    let pr_number = created_pr["number"].as_i64().unwrap_or(0);
    if !draft_confirmed {
        return Err(AppError::Other(format!(
            "the server did not confirm that the revert pull request for '{branch}' is a draft. Inspect the existing pull request before retrying"
        )));
    }
    if cli.structured() {
        return Ok(());
    }
    output::line!(
        "Reverted {repo}#{number} on branch {} ({} commit(s)).",
        output::sanitize(&branch),
        reverted.len()
    );
    output::line!(
        "Opened {}revert pull request {repo}#{pr_number}: {}",
        if args.draft { "draft " } else { "" },
        output::sanitize(&title)
    );
    Ok(())
}

fn revert_branch_error(error: ifg_client::Error) -> AppError {
    let html = matches!(&error, ifg_client::Error::Decode { body_snippet, .. }
        if body_snippet.trim_start().to_ascii_lowercase().starts_with("<!doctype html"));
    if error.status() == Some(404) || html {
        return AppError::NotFound(
            "server does not support creating branches through the API; upgrade IronForge (HTTP 404)"
                .into(),
        );
    }
    if error.status() == Some(409) {
        return AppError::Other(format!(
            "revert branch could not be created (it may already exist; pass --branch NAME): {error}"
        ));
    }
    AppError::Client(error)
}

fn map_revert_error(error: ifg_client::Error) -> AppError {
    let code = error.code().or_else(|| error.reason()).unwrap_or("");
    if code == "MAINLINE_REQUIRED" {
        return AppError::Usage(format!(
            "this is a merge commit; pass --mainline N to choose the parent to treat as the mainline ({error})"
        ));
    }
    if code == "MAINLINE_INVALID" {
        return AppError::Usage(format!(
            "--mainline only applies to a merge commit and must be a valid parent number ({error})"
        ));
    }
    AppError::Client(error)
}
