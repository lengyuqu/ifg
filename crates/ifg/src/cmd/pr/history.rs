//! `ifg pr timeline` and `ifg pr commits`: paginated PR history with fork
//! provenance. Pages are merged in server order; revision changes between
//! commit pages are refused instead of mixing two head states.

use serde_json::Value;

use super::resolve;
use crate::cli::Cli;
use crate::cmd::CommandContext;
use crate::context::RepoContext;
use crate::error::AppError;
use crate::output;

fn short_sha(sha: &str) -> String {
    output::sanitize(&sha.chars().take(12).collect::<String>())
}

fn short_date(iso: Option<&str>) -> String {
    crate::output::human_time(iso)
}

fn one_line(text: &str) -> String {
    output::sanitize(text.lines().next().unwrap_or("").trim())
}

pub(super) async fn timeline(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    target: Option<&str>,
    limit: Option<u64>,
) -> Result<(), AppError> {
    let number = resolve::resolve_number(ctx, repo, target).await?;
    let pulls = ctx.client.pulls(&repo.owner, &repo.name);
    let mut events: Vec<Value> = Vec::new();
    let mut offset = 0u64;
    let mut total: Option<u64> = None;
    loop {
        let remaining = limit.map(|l| l.saturating_sub(events.len() as u64));
        if remaining == Some(0) {
            break;
        }
        let page_size = remaining
            .map(|r| r.min(100))
            .filter(|r| *r > 0)
            .unwrap_or(100);
        let value = pulls.timeline_page_raw(number, offset, page_size).await?;
        if let Some(array) = value.as_array() {
            // An older server ignores `paginated=true` and answers with the
            // legacy flat array (the complete timeline). Say so instead of
            // pretending the requested paging happened.
            eprintln!(
                "ifg: server does not support paginated timelines; showing the complete timeline without server-side pagination"
            );
            events.extend(array.iter().cloned());
            break;
        }
        let batch = value["events"]
            .as_array()
            .ok_or_else(|| AppError::Other("timeline response lacks events array".into()))?;
        total = value["total"].as_u64();
        events.extend(batch.iter().cloned());
        match value["next_offset"].as_u64() {
            Some(next) if next > offset => offset = next,
            Some(_) => {
                return Err(AppError::Other(
                    "timeline pagination did not advance; aborting to avoid an incomplete timeline"
                        .into(),
                ))
            }
            None => break,
        }
        if batch.is_empty() {
            return Err(AppError::Other(
                "empty timeline page advertised more events".into(),
            ));
        }
    }
    if let Some(limit) = limit {
        events.truncate(limit as usize);
    }
    if cli.structured() {
        super::show_value(cli, &Value::Array(events));
        return Ok(());
    }
    if events.is_empty() {
        output::line!("No timeline events for {repo}#{number}.");
        return Ok(());
    }
    let truncated = total.is_some_and(|total| (events.len() as u64) < total);
    match (total, truncated) {
        (Some(total), true) => output::line!(
            "Timeline for {repo}#{number}: showing {} of {total} event(s)",
            events.len()
        ),
        (Some(total), false) => output::line!("Timeline for {repo}#{number}: {total} event(s)"),
        (None, _) => output::line!("Timeline for {repo}#{number}: {} event(s)", events.len()),
    }
    let rows: Vec<Vec<String>> = events
        .iter()
        .map(|event| {
            let kind = event["kind"].as_str().unwrap_or("?");
            let actor = event["actor"]["username"]
                .as_str()
                .map(output::sanitize)
                .unwrap_or_else(|| "—".into());
            let mut detail = event["body"].as_str().map(one_line).unwrap_or_default();
            if kind == "pull_request_opened" {
                let metadata = &event["metadata"];
                if metadata["is_fork"].as_bool() == Some(true) {
                    let owner = metadata["head_repo_owner"].as_str().unwrap_or("?");
                    let name = metadata["head_repo_name"].as_str().unwrap_or("?");
                    detail = format!("[fork: {owner}/{name}] {detail}");
                }
            }
            vec![
                short_date(event["created_at"].as_str()),
                output::sanitize(kind),
                actor,
                detail,
            ]
        })
        .collect();
    output::print_table(&["TIME", "KIND", "ACTOR", "DETAIL"], &rows);
    Ok(())
}

pub(super) async fn commits(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    target: Option<&str>,
    limit: Option<u64>,
) -> Result<(), AppError> {
    let number = resolve::resolve_number(ctx, repo, target).await?;
    let pulls = ctx.client.pulls(&repo.owner, &repo.name);
    let mut commits: Vec<Value> = Vec::new();
    let mut offset = 0u64;
    let mut snapshot: Option<String> = None;
    let mut revisions: Option<(String, String)> = None;
    let mut is_fork = false;
    let mut fork_source: Option<String> = None;
    let mut more = false;
    loop {
        let remaining = limit.map(|l| l.saturating_sub(commits.len() as u64));
        if remaining == Some(0) {
            break;
        }
        let page_limit = remaining
            .map(|r| r.min(50))
            .filter(|r| *r > 0)
            .unwrap_or(50);
        let page = pulls
            .commits_page_raw(number, offset, page_limit, snapshot.as_deref())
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
                    "pull request revisions changed while reading commits; rerun pr commits".into(),
                ));
            }
        } else {
            snapshot = Some(format!("{base_sha}:{head_sha}"));
            revisions = Some((base_sha, head_sha));
        }
        if page["is_fork"].as_bool() == Some(true) {
            is_fork = true;
            if let (Some(owner), Some(name)) = (
                page["head_repo_owner"].as_str(),
                page["head_repo_name"].as_str(),
            ) {
                fork_source = Some(format!("{owner}/{name}"));
            }
        }
        commits.extend(list.iter().cloned());
        let next = page["next_offset"].as_u64();
        if let Some(limit) = limit {
            if commits.len() as u64 >= limit {
                more = next.is_some() || list.len() as u64 > limit;
                commits.truncate(limit as usize);
                break;
            }
        }
        match next {
            Some(next) if next > offset => offset = next,
            Some(_) => {
                return Err(AppError::Other(
                    "commit pagination did not advance; aborting to avoid missing commits".into(),
                ))
            }
            None => break,
        }
        if list.is_empty() {
            return Err(AppError::Other(
                "empty commit page advertised more commits".into(),
            ));
        }
    }
    if cli.structured() {
        super::show_value(cli, &Value::Array(commits));
        return Ok(());
    }
    let (base_sha, head_sha) = revisions.unwrap_or_default();
    if commits.is_empty() && !more {
        output::line!(
            "No commits in {repo}#{number} ({}..{}).",
            short_sha(&base_sha),
            short_sha(&head_sha)
        );
        return Ok(());
    }
    let fork = if is_fork {
        match &fork_source {
            Some(source) => format!(" (fork {source})"),
            None => " (fork)".to_string(),
        }
    } else {
        String::new()
    };
    if more {
        output::line!(
            "Commits for {repo}#{number}{fork}: {}..{} (showing first {}, more available)",
            short_sha(&base_sha),
            short_sha(&head_sha),
            commits.len()
        );
    } else {
        output::line!(
            "Commits for {repo}#{number}{fork}: {}..{} ({} commit(s))",
            short_sha(&base_sha),
            short_sha(&head_sha),
            commits.len()
        );
    }
    let rows: Vec<Vec<String>> = commits
        .iter()
        .map(|commit| {
            vec![
                short_sha(commit["sha"].as_str().unwrap_or("")),
                output::sanitize(commit["author"].as_str().unwrap_or("—")),
                short_date(commit["date"].as_str()),
                one_line(commit["message"].as_str().unwrap_or("")),
            ]
        })
        .collect();
    output::print_table(&["SHA", "AUTHOR", "DATE", "MESSAGE"], &rows);
    Ok(())
}
