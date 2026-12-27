//! `ifg status` — where am I: the current branch's pull request and the
//! latest pipeline runs for it. Pure aggregation of endpoints the other
//! commands already use.

use crate::cli::{Cli, Command};
use crate::cmd::bootstrap;
use crate::context::resolve_repo;
use crate::error::AppError;
use crate::output;
use serde_json::{json, Value};

pub async fn run(cli: &Cli) -> Result<(), AppError> {
    if let Command::Status {
        all,
        org,
        exclude,
        saved,
    } = &cli.command
    {
        if *all
            || org.is_some()
            || !exclude.is_empty()
            || saved.save_filter.is_some()
            || saved.use_filter.is_some()
        {
            use super::{dashboard, saved_filters};
            let ctx = bootstrap(cli)?;
            let mut filters = dashboard::DashboardFilters {
                org: org.clone(),
                exclude: exclude.clone(),
            };
            if let Some(name) = &saved.use_filter {
                if org.is_some() || !exclude.is_empty() {
                    return Err(AppError::Usage(
                        "--use-filter cannot be combined with --org or --exclude".into(),
                    ));
                }
                let path = saved_filters::path(&ctx, "status", name).await?;
                filters = saved_filters::read(&path)?;
            }
            let persist = if let Some(name) = &saved.save_filter {
                Some(saved_filters::path(&ctx, "status", name).await?)
            } else {
                None
            };
            return dashboard::run_filtered_sections(
                &ctx,
                cli,
                dashboard::ALL_SECTIONS,
                &filters,
                false,
                persist.as_deref(),
                false,
            )
            .await;
        }
    }
    let ctx = bootstrap(cli)?;
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    let branch_opt = crate::cmd::local_checkout::current_branch_or_detached()?;
    let branch = branch_opt
        .clone()
        .unwrap_or_else(|| "(detached)".to_string());

    let checkout = super::pr::resolve::checkout_marker(&ctx, &repo, branch_opt.as_deref());
    let pulls = ctx.client.pulls(&repo.owner, &repo.name);
    // Keep raw resource fields for JSON and templates, including fields added
    // by newer servers that the display DTOs do not declare yet.
    let mut pages = pulls.list_raw(Some("open"));
    let matching =
        loop {
            let Some(page) = pages.next_page().await? else {
                break None;
            };
            if let Some(pr) = page.data.into_iter().find(|pr| {
                super::pr::resolve::matches_checkout(pr, checkout, branch_opt.as_deref())
            }) {
                break Some(pr);
            }
        };

    // A synthetic pr-N branch (or a detached PR checkout) is local. Its name
    // (and a fork's branch name) cannot identify the correct runs in the
    // target repository.
    let checkout_head = matching
        .as_ref()
        .and_then(|pr| pr["head_sha"].as_str())
        .filter(|sha| !sha.is_empty());
    const WANTED: usize = 5;
    const SCAN_LIMIT: usize = 500;
    let mut paginator = ctx.client.ci(&repo.owner, &repo.name).list_raw();
    let mut runs: Vec<Value> = Vec::new();
    let mut scanned = 0usize;
    let missing_head = checkout.is_some() && checkout_head.is_none();
    let detached_unassociated = checkout.is_none() && branch_opt.is_none();
    if !missing_head && !detached_unassociated {
        while let Some(page) = paginator.next_page().await? {
            scanned += page.data.len();
            runs.extend(page.data.into_iter().filter(|pipeline| {
                if checkout.is_some() {
                    return pipeline["commit_sha"].as_str() == checkout_head;
                }
                pipeline["ref_name"]
                    .as_str()
                    .is_some_and(|reference| crate::git::matches_branch_ref(reference, &branch))
            }));
            if runs.len() >= WANTED || scanned >= SCAN_LIMIT {
                break;
            }
        }
    }
    runs.truncate(WANTED);
    if cli.structured() {
        let value = json!({
            "repository": repo.to_string(),
            "branch": branch,
            "pull": matching,
            "runs": runs,
            "scanned_runs": scanned,
        });
        match &cli.template {
            Some(template) => output::print_template(std::slice::from_ref(&value), template),
            None => output::print_json(&value),
        }
        return Ok(());
    }

    let matching: Option<ifg_client::PullRequest> = matching
        .map(serde_json::from_value)
        .transpose()
        .map_err(|e| AppError::Other(format!("could not decode pull request: {e}")))?;
    let runs: Vec<ifg_client::Pipeline> = runs
        .into_iter()
        .map(serde_json::from_value)
        .collect::<Result<_, _>>()
        .map_err(|e| AppError::Other(format!("could not decode pipeline: {e}")))?;

    output::line!("{repo}");
    output::line!("branch  {branch}");
    match matching {
        Some(pr) => output::line!(
            "pull    #{:<4} {} [{}] {} → {}{}",
            pr.number,
            output::sanitize(&pr.title),
            pr.state,
            pr.head_branch,
            pr.base_branch,
            if pr.is_draft { " (draft)" } else { "" }
        ),
        None => output::line!("pull    (no open pull request for this branch)"),
    }
    if runs.is_empty() {
        if checkout.is_some() {
            if missing_head {
                output::line!("runs    (no open pull request head available)");
            } else {
                output::line!("runs    (no pipeline runs for the PR head in the latest {scanned})");
            }
        } else if detached_unassociated {
            output::line!("runs    (detached HEAD has no pull request association)");
        } else {
            output::line!("runs    (no pipeline runs for this branch in the latest {scanned})");
        }
        return Ok(());
    }
    output::line!();
    let rows: Vec<Vec<String>> = runs
        .iter()
        .map(|pipeline| {
            vec![
                pipeline.id.to_string(),
                pipeline.status.clone(),
                pipeline.trigger_type.clone(),
                output::human_time(pipeline.created_at.as_deref()),
            ]
        })
        .collect();
    output::print_table(&["RUN", "STATUS", "TRIGGER", "CREATED"], &rows);
    Ok(())
}
