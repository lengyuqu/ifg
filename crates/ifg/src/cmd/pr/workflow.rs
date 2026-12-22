use super::*;
use crate::cmd::CommandContext;
use std::time::Duration;

pub(super) async fn resolve(
    ctx: &CommandContext,
    repo: &RepoContext,
    number: Option<i64>,
) -> Result<i64, AppError> {
    if let Some(n) = number {
        return Ok(n);
    }
    let branch = current_branch()
        .map_err(|_| AppError::Usage("pass a PR number outside a branch checkout".into()))?;
    if let Some(n) = checkout_number(ctx, repo, &branch) {
        return Ok(n);
    }
    if matching_remotes(ctx, repo).is_empty() {
        return Err(AppError::Usage(
            "no matching remote for this checkout; pass a PR number".into(),
        ));
    }
    let mut pages = ctx
        .client
        .pulls(&repo.owner, &repo.name)
        .list_raw(Some("open"));
    let mut found = None;
    while let Some(page) = pages.next_page().await? {
        for p in page.data {
            if matches_checkout(&p, None, &branch) {
                let n = p["number"]
                    .as_i64()
                    .ok_or_else(|| AppError::Other("missing PR number".into()))?;
                if found.replace(n).is_some() {
                    return Err(AppError::Usage(
                        "multiple open PRs for this branch; pass a PR number".into(),
                    ));
                }
            }
        }
    }
    found.ok_or_else(|| {
        AppError::NotFound(format!("no open PR for {repo}:{branch}; pass a PR number"))
    })
}

fn has_label(labels: &Value, label: &str) -> bool {
    match labels {
        Value::Array(a) => a.iter().any(|v| v == label || v["name"] == label),
        Value::String(s) => serde_json::from_str::<Vec<Value>>(s).map_or_else(
            |_| s.split(',').any(|l| l.trim() == label),
            |v| has_label(&Value::Array(v), label),
        ),
        _ => false,
    }
}

pub(super) async fn filtered(
    ctx: &CommandContext,
    repo: &RepoContext,
    state: &str,
    limit: u64,
    f: &PrFilters,
) -> Result<Vec<Value>, AppError> {
    let mut pages = ctx
        .client
        .pulls(&repo.owner, &repo.name)
        .list_raw((state != "all").then_some(state));
    let author = match f.author.as_deref() {
        Some("@me") => Some(ctx.client.users().me().await?.id),
        Some(name) => Some(ctx.client.users().get(name).await?.id),
        None => None,
    };
    let search = f.search.as_ref().map(|s| s.to_lowercase());
    let mut items = Vec::new();
    if author.is_none()
        && search.is_none()
        && f.draft.is_none()
        && f.base.is_none()
        && f.head.is_none()
        && f.label.is_empty()
    {
        return Ok(pages.limit(limit).collect().await?);
    }
    while (items.len() as u64) < limit {
        let Some(page) = pages.next_page().await? else {
            break;
        };
        for p in page.data {
            if author.is_some_and(|id| p["author_id"] != id)
                || f.head.as_deref().is_some_and(|b| p["head_branch"] != b)
                || f.base.as_deref().is_some_and(|b| p["base_branch"] != b)
                || f.draft
                    .is_some_and(|d| p["is_draft"].as_bool().unwrap_or(false) != d)
                || !f.label.iter().all(|l| has_label(&p["labels"], l))
                || search.as_ref().is_some_and(|q| {
                    !["title", "body"]
                        .iter()
                        .any(|k| p[*k].as_str().is_some_and(|s| s.to_lowercase().contains(q)))
                })
            {
                continue;
            }
            items.push(p);
            if items.len() as u64 == limit {
                break;
            }
        }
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
    let branch = current_branch().ok();
    let checkout = branch
        .as_deref()
        .and_then(|b| checkout_number(ctx, repo, b));
    let branch = branch.filter(|_| checkout.is_some() || !matching_remotes(ctx, repo).is_empty());
    let open = ctx
        .client
        .pulls(&repo.owner, &repo.name)
        .list_raw(Some("open"))
        .collect()
        .await?;
    let current: Vec<_> = open
        .iter()
        .filter(|p| {
            branch
                .as_deref()
                .is_some_and(|b| matches_checkout(p, checkout, b))
        })
        .collect();
    let authored: Vec<_> = open.iter().filter(|p| p["author_id"] == me.id).collect();
    let (requests, complete) = requested_reviews(ctx, repo).await?;
    if cli.json || cli.template.is_some() {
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
