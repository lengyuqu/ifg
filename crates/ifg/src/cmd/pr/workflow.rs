use super::*;
use crate::cmd::CommandContext;
use std::time::Duration;

pub(super) async fn resolve(
    ctx: &CommandContext,
    repo: &RepoContext,
    target: Option<&str>,
) -> Result<i64, AppError> {
    super::resolve::resolve_number(ctx, repo, target).await
}

pub(super) async fn filtered(
    ctx: &CommandContext,
    repo: &RepoContext,
    state: &str,
    limit: u64,
    f: &PrFilters,
) -> Result<Vec<Value>, AppError> {
    let mut author = None;
    let mut author_id = None;
    match f.author.as_deref() {
        Some("@me") => {
            let me = ctx.client.users().me().await?;
            author_id = Some(me.id);
            author = Some(me.username);
        }
        Some(name) => {
            let user = ctx.client.users().get(name).await?;
            author_id = Some(user.id);
            author = Some(name.to_string());
        }
        None => {}
    }
    let assignee = match f.assignee.as_deref() {
        Some("@me") => Some(ctx.client.users().me().await?.username),
        Some(name) => Some(name.to_string()),
        None => None,
    };
    let filter = ifg_client::PullListFilter {
        author,
        author_id,
        base: f.base.clone(),
        head: f.head.clone(),
        draft: f.draft,
        labels: f.label.clone(),
        search: f.search.clone(),
        assignee,
    };
    let pulls = ctx.client.pulls(&repo.owner, &repo.name);
    let (items, server_filtered) = pulls
        .list_filtered_raw((state != "all").then_some(state), &filter, limit)
        .await?;
    if !server_filtered && !filter.is_empty() {
        eprintln!(
            "ifg: server does not support server-side pull request filters; filtered locally across all pages"
        );
    }
    Ok(items)
}

// Only a missing route on the first page can mean an older server.
// Never hide a permission error or a failed subsequent page behind a preview.
async fn requested_reviews(
    ctx: &CommandContext,
    repo: &RepoContext,
) -> Result<(Vec<Value>, bool), AppError> {
    let mut pages = ctx
        .client
        .pulls(&repo.owner, &repo.name)
        .review_requests_raw();
    let mut items = Vec::new();
    loop {
        match pages.next_page().await {
            Ok(Some(page)) => {
                if page.data.is_empty() && page.pagination.has_next {
                    return Err(AppError::Other(
                        "empty review request page with more results advertised".into(),
                    ));
                }
                items.extend(page.data);
            }
            Ok(None) => return Ok((items, true)),
            // v0.6.0 with the web UI serves its SPA for unknown API routes.
            Err(ifg_client::Error::Decode { body_snippet, .. })
                if items.is_empty()
                    && body_snippet
                        .trim_start()
                        .to_ascii_lowercase()
                        .starts_with("<!doctype html") =>
            {
                break
            }
            Err(err) if items.is_empty() && err.status() == Some(404) => break,
            Err(err) => return Err(err.into()),
        }
    }
    let work: Value = ctx
        .client
        .send(ifg_client::Method::GET, "users/me/work", None)
        .await?;
    let preview = work["requested_reviews"]
        .as_array()
        .ok_or_else(|| AppError::Other("dashboard response lacks requested_reviews".into()))?;
    items.extend(
        preview
            .iter()
            .filter(|p| p["owner"] == repo.owner && p["repo"] == repo.name)
            .cloned(),
    );
    eprintln!(
        "ifg: repository review requests unavailable; the dashboard preview may be incomplete"
    );
    Ok((items, false))
}

pub(super) async fn status(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
) -> Result<(), AppError> {
    let me = ctx.client.users().me().await?;
    let branch = crate::cmd::local_checkout::current_branch();
    let checkout = super::resolve::checkout_marker(ctx, repo, branch.as_deref());
    let branch = branch.filter(|_| checkout.is_some() || !matching_remotes(ctx, repo).is_empty());
    let open = ctx
        .client
        .pulls(&repo.owner, &repo.name)
        .list_raw(Some("open"))
        .collect()
        .await?;
    let current: Vec<_> = open
        .iter()
        .filter(|p| super::resolve::matches_checkout(p, checkout, branch.as_deref()))
        .collect();
    let authored: Vec<_> = open.iter().filter(|p| p["author_id"] == me.id).collect();
    let (requests, complete) = requested_reviews(ctx, repo).await?;
    if cli.structured() {
        show_value(
            cli,
            &json!({
                "branch": branch, "current": current, "authored": authored,
                "requested_reviews": requests, "requested_reviews_complete": complete
            }),
        );
    } else {
        for (title, items) in [
            ("Current branch", current),
            ("Created by you", authored),
            (
                if complete {
                    "Review requested"
                } else {
                    "Review requests in dashboard preview"
                },
                requests.iter().collect(),
            ),
        ] {
            output::line!("{title} ({})", items.len());
            for p in items {
                output::line!("  #{}  {}", p["number"], check_text(p, "title"));
            }
        }
    }
    Ok(())
}

fn required_status(report: &Value, sha: &str) -> Result<Value, AppError> {
    let required = &report["required_checks"];
    let checks = required["checks"]
        .as_array()
        .ok_or_else(|| AppError::Other("required checks unavailable".into()))?;
    if [&report["head"]["sha"], &required["commit_sha"]]
        .iter()
        .any(|v| v.as_str().is_some_and(|s| s != sha))
    {
        return Err(AppError::Other("PR head changed; rerun pr checks".into()));
    }
    if report["gates"].as_array().is_some_and(|gates| {
        gates
            .iter()
            .any(|g| g["gate"] == "status_checks" && g["result"] == "UNKNOWN")
    }) {
        return Err(AppError::Other(
            "server could not evaluate required checks".into(),
        ));
    }
    // IronForge requires the whole pipeline as well as each named job.
    let pipeline = required["pipeline_status"].as_str();
    let active = matches!(
        pipeline,
        None | Some("pending" | "running" | "queued" | "manual" | "waiting_approval" | "blocked")
    );
    let mut combined =
        if required["source"] != "rule.required_status_checks" || pipeline == Some("success") {
            "success"
        } else if active {
            "pending"
        } else {
            "failure"
        };
    let mut rows = Vec::new();
    for c in checks {
        let result = c["result"].as_str();
        // A paused job blocks a merge now but can resume on this same run.
        let paused = active && matches!(c["status"].as_str(), Some("manual" | "waiting_approval"));
        let state = match result {
            Some("PASSED") => "success",
            Some("PENDING") => "pending",
            Some("MISSING") if active => "pending",
            Some("FAILED") if paused => "pending",
            _ => "failure",
        };
        if state == "failure" || combined == "success" {
            combined = state;
        }
        rows.push(json!({
            "context": c["name"], "state": state,
            "description": if paused { &c["status"] } else { &c["result"] }, "job_id": c["job_id"]
        }));
    }
    Ok(json!({"sha":sha,"state":combined,"total_count":rows.len(),"statuses":rows}))
}

pub(super) async fn wait(
    ctx: &CommandContext,
    repo: &RepoContext,
    number: i64,
    o: &CheckOptions,
) -> Result<(String, Value), AppError> {
    let polls = async {
        let pulls = ctx.client.pulls(&repo.owner, &repo.name);
        loop {
            let pr = pulls.get(number).await?;
            let sha = pr
                .head_sha
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    AppError::Other(format!(
                        "pull request #{number} has no head commit SHA; cannot read its checks"
                    ))
                })?;
            let status = if o.required {
                required_status(&pulls.merge_readiness_raw(number, None, None).await?, &sha)?
            } else {
                ctx.client
                    .repos()
                    .combined_status_raw(&repo.owner, &repo.name, &sha)
                    .await?
            };
            if status["sha"].as_str().is_some_and(|s| s != sha) {
                return Err(AppError::Other("status belongs to another commit".into()));
            }
            let pending = status["state"] == "pending"
                || status["statuses"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|c| c["state"] == "pending"));
            if !o.watch
                || !pending
                || (o.fail_fast && matches!(status["state"].as_str(), Some("failure" | "error")))
            {
                return Ok((sha, status));
            }
            eprintln!(
                "PR #{number} @ {}: waiting for checks",
                output::sanitize(&sha.chars().take(12).collect::<String>())
            );
            tokio::time::sleep(Duration::from_secs(o.interval)).await;
        }
    };
    if !o.watch {
        return polls.await;
    }
    tokio::time::timeout(Duration::from_secs(o.timeout), polls)
        .await
        .map_err(|_| AppError::Other(format!("timed out waiting for PR #{number} checks")))?
}

pub(super) fn fill(
    ctx: &CommandContext,
    repo: &RepoContext,
    head: &str,
    base: &str,
) -> Result<(String, Option<String>), AppError> {
    let reference = format!("refs/heads/{head}");
    if !safe_fetch_ref(&reference) || !safe_fetch_ref(&format!("refs/heads/{base}")) {
        return Err(AppError::Usage("--fill needs local branch names".into()));
    }
    let head_sha = git_rev_parse(&reference)
        .ok_or_else(|| AppError::Usage("--fill needs a local head branch".into()))?;
    let base_sha = matching_remotes(ctx, repo)
        .iter()
        .find_map(|r| git_rev_parse(&format!("refs/remotes/{r}/{base}")))
        .or_else(|| git_rev_parse(&format!("refs/heads/{base}")));
    let mut git = crate::git::command();
    git.args(["log", "--format=%s%x00%b%x00", "--reverse"]);
    if let Some(from) = base_sha {
        git.arg(format!("{from}..{head_sha}"));
    } else {
        git.args(["-1", &head_sha]);
    }
    let result = git
        .arg("--")
        .output()
        .map_err(|e| AppError::Io(e.to_string()))?;
    let text = String::from_utf8_lossy(&result.stdout);
    let parts: Vec<_> = text.split('\0').map(str::trim).collect();
    if !result.status.success() || parts.len() < 3 || parts[0].is_empty() {
        return Err(AppError::Usage("no commits found to fill the PR".into()));
    }
    let body = if parts.len() == 3 {
        parts[1].to_string()
    } else {
        parts
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| format!("- {}", p[0]))
            .collect::<Vec<_>>()
            .join("\n")
    };
    Ok((parts[0].to_string(), (!body.is_empty()).then_some(body)))
}

pub(super) async fn merge_and_clean(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    args: MergeArgs<'_>,
) -> Result<(), AppError> {
    let pr = ctx
        .client
        .pulls(&repo.owner, &repo.name)
        .get(args.number)
        .await?;
    let sha = pr
        .head_sha
        .as_deref()
        .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| {
            AppError::Usage("missing head SHA; cannot safely delete the branch".into())
        })?;
    let branch = &pr.head_branch;
    if pr.head_repo_id.is_some()
        || branch == &pr.base_branch
        || branch.starts_with('-')
        || !safe_fetch_ref(&format!("refs/heads/{branch}"))
    {
        return Err(AppError::Usage(
            "--delete-branch requires a same-repository source branch distinct from the base"
                .into(),
        ));
    }
    if args
        .expected_head
        .is_some_and(|s| !s.eq_ignore_ascii_case(sha))
    {
        return Err(AppError::Other("PR head changed before merge".into()));
    }
    merge(
        ctx,
        cli,
        repo,
        &MergeArgs {
            expected_head: Some(sha),
            ..args
        },
    )
    .await?;
    ctx.client
        .branches(&repo.owner, &repo.name)
        .delete_raw(branch, Some(sha), false)
        .await
        .map_err(|e| {
            AppError::Other(format!(
                "merged PR #{} but remote branch cleanup failed: {e}",
                pr.number
            ))
        })?;
    eprintln!("Deleted {repo}:{branch}.");
    if matching_remotes(ctx, repo).is_empty() || !branch_exists(branch) {
        return Ok(());
    }
    let local = format!("refs/heads/{branch}");
    if git_rev_parse(&local).as_deref() != Some(sha) {
        eprintln!("Kept local {branch}: it differs from the merged head.");
        return Ok(());
    }
    if current_branch().as_ref().ok() == Some(branch) {
        let base = &pr.base_branch;
        if !safe_fetch_ref(&format!("refs/heads/{base}"))
            || !branch_exists(base)
            || !crate::git::command()
                .args(["status", "--porcelain"])
                .output()
                .is_ok_and(|o| o.status.success() && o.stdout.is_empty())
            || git_success(&["switch", "--no-guess", "--", base]).is_err()
        {
            eprintln!("Kept local {branch}: could not safely switch to {base}.");
            return Ok(());
        }
    }
    if git_rev_parse(&local).as_deref() != Some(sha)
        || git_success(&["branch", "-d", "--", branch]).is_err()
    {
        eprintln!("Kept local {branch}: Git could not confirm a safe deletion.");
    } else {
        eprintln!("Deleted local {branch}.");
    }
    Ok(())
}

/// Close first, then delete only the exact source ref shown in the PR.
pub(super) async fn close_and_delete_branch(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    number: i64,
    yes: bool,
    comment: Option<&str>,
) -> Result<(), AppError> {
    let pulls = ctx.client.pulls(&repo.owner, &repo.name);
    let pr = pulls.get_raw(number).await?;
    if let Some(comment) = comment {
        if comment.trim().is_empty() {
            return Err(AppError::Usage("comment cannot be empty".into()));
        }
        if pr["supports_close_with_comment"] != true || pr["updated_at"].as_str().is_none() {
            return Err(AppError::Other("server lacks atomic PR close with comments or its version; no change was requested".into()));
        }
    }
    let target_id = pr["repo_id"]
        .as_i64()
        .ok_or_else(|| AppError::Other("PR response lacks target repository identity".into()))?;
    let source_id = match pr.get("head_repo_id") {
        Some(Value::Null) => target_id,
        Some(value) => value
            .as_i64()
            .ok_or_else(|| AppError::Other("invalid source repository identity".into()))?,
        None => {
            return Err(AppError::Other(
                "PR response lacks source repository identity".into(),
            ))
        }
    };
    let (owner, name) = if source_id == target_id {
        (repo.owner.as_str(), repo.name.as_str())
    } else {
        (
            pr["head_repo_owner"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AppError::Other("fork source owner unavailable; branch not deleted".into())
                })?,
            pr["head_repo_name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AppError::Other("fork source repository unavailable; branch not deleted".into())
                })?,
        )
    };
    let source = ctx.client.repos().get_raw(owner, name).await?;
    if source["id"].as_i64() != Some(source_id) {
        return Err(AppError::Other(
            "source repository identity changed; branch not deleted".into(),
        ));
    }
    if source["supports_guarded_branch_delete"] != true
        || source["supports_branch_delete_repo_id"] != true
    {
        return Err(AppError::Other("source server does not support repository-pinned guarded branch deletion; upgrade IronForge. No change was requested.".into()));
    }
    if source["archived"].as_bool().is_none() || source["viewer_can_write"].as_bool().is_none() {
        return Err(AppError::Other("source repository response lacks permission or archive status; no change was requested".into()));
    }
    if source["viewer_can_write"] != true || source["archived"] != false {
        return Err(AppError::Auth(
            "source repository is archived or you lack write access; no change was requested"
                .into(),
        ));
    }
    let branch = pr["head_branch"]
        .as_str()
        .filter(|b| safe_fetch_ref(&format!("refs/heads/{b}")))
        .ok_or_else(|| AppError::Usage("invalid source branch".into()))?;
    let default_branch = source["default_branch"]
        .as_str()
        .ok_or_else(|| AppError::Other("source default branch unavailable".into()))?;
    if branch == default_branch {
        return Err(AppError::Usage(
            "cannot delete the source repository's default branch".into(),
        ));
    }
    let sha = pr["head_sha"]
        .as_str()
        .filter(|s| s.len() == 40 && s.bytes().all(|c| c.is_ascii_hexdigit()))
        .ok_or_else(|| {
            AppError::Usage("missing full source head SHA; cannot safely delete branch".into())
        })?;
    if !yes
        && !super::super::confirm(&format!(
            "Close PR #{number} and delete {owner}/{name}:{branch} at {sha}?"
        ))?
    {
        output::line!("Aborted.");
        return Ok(());
    }
    let close_result = if let Some(comment) = comment {
        super::close_with_comment(&pulls, number, &pr, comment).await
    } else {
        match pr["state"].as_str() {
            Some("open") => pulls
                .update_raw(
                    number,
                    &UpdatePrOptions {
                        state: Some("closed".into()),
                        ..Default::default()
                    },
                )
                .await
                .map_err(AppError::from),
            Some("closed") => Ok(pr.clone()),
            _ => {
                return Err(AppError::Usage(
                    "only open or closed pull requests can be processed".into(),
                ))
            }
        }
    };
    let closed = match close_result {
        Ok(value) => value,
        Err(error) => {
            let recovery = format!("The close of PR #{number} was not confirmed. Inspect the PR before retrying; branch deletion was not requested.");
            if cli.structured() {
                show_value(
                    cli,
                    &json!({"close_state":"unconfirmed", "branch_deletion":{"attempted":false,"recovery":recovery}}),
                );
            } else {
                eprintln!("{recovery}");
            }
            return Err(error);
        }
    };
    if closed["state"] != "closed"
        || closed["repo_id"].as_i64() != Some(target_id)
        || closed["number"].as_i64() != Some(number)
        || match closed.get("head_repo_id") {
            Some(Value::Null) => target_id != source_id,
            Some(value) => value.as_i64() != Some(source_id),
            None => true,
        }
        || closed["head_branch"].as_str() != Some(branch)
        || closed["head_sha"].as_str() != Some(sha)
    {
        if cli.structured() {
            show_value(
                cli,
                &json!({"pull_request":closed,"branch_deletion":{"ok":false}}),
            );
        }
        return Err(AppError::Other(format!("PR #{number} changed or was not closed as expected; the source branch was not deleted. Inspect the PR and retry.")));
    }
    let branches = ctx.client.branches(owner, name);
    let recovery = format!("PR #{number} is closed; inspect {owner}/{name}:{branch}, then retry 'ifg pr close {number} --delete-branch'.");
    if let Err(error) = branches
        .delete_with_repo_id_raw(branch, Some(sha), Some(source_id), true)
        .await
    {
        if cli.structured() {
            show_value(
                cli,
                &json!({"pull_request":closed,"branch_deletion":{"ok":false,"recovery":recovery}}),
            );
        } else {
            eprintln!("{recovery}");
        }
        return Err(error.into());
    }
    match branches
        .delete_with_repo_id_raw(branch, Some(sha), Some(source_id), false)
        .await
    {
        Ok(result) => {
            if cli.structured() {
                show_value(
                    cli,
                    &json!({"pull_request":closed,"branch_deletion":{"ok":true,"result":result}}),
                );
            } else {
                show_value(cli, &closed);
                eprintln!("Deleted {owner}/{name}:{branch}.");
            }
            Ok(())
        }
        Err(error) => {
            if cli.structured() {
                show_value(
                    cli,
                    &json!({"pull_request":closed,"branch_deletion":{"ok":false,"recovery":recovery}}),
                );
            } else {
                eprintln!("{recovery}");
            }
            Err(error.into())
        }
    }
}
