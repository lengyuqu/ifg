//! Shared pull-request selector resolution: a PR number, a full PR URL on the
//! same host, or a branch name. Commands, `pr status`, and `ifg status` all
//! call this module so they identify the same pull request.
//!
//! A local checkout marker records the exact host/repository/PR that created
//! a branch (or a detached worktree); a name like `pr-12` alone never selects
//! a PR.

use crate::cmd::local_checkout;
use crate::cmd::CommandContext;
use crate::context::RepoContext;
use crate::error::AppError;
use serde_json::Value;

/// A permanent link to one pull request on one deployment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedPullUrl {
    /// API base URL (scheme + authority + deployment base path, no `/git`).
    pub(crate) base_url: String,
    pub(crate) owner: String,
    pub(crate) name: String,
    pub(crate) number: i64,
}

pub(crate) fn is_url_like(raw: &str) -> bool {
    raw.starts_with("http://") || raw.starts_with("https://")
}

/// Parse `{base}/{owner}/{name}/pull(s)/{number}` (optional trailing path).
pub(crate) fn parse_pull_url(raw: &str) -> Option<ParsedPullUrl> {
    let url = url::Url::parse(raw.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let segments: Vec<String> = url
        .path_segments()?
        .filter(|segment| !segment.is_empty())
        .map(str::to_string)
        .collect();
    let len = segments.len();
    if len < 4 {
        return None;
    }
    let marker = segments[len - 2].as_str();
    if marker != "pull" && marker != "pulls" {
        return None;
    }
    let number: i64 = segments[len - 1].parse().ok()?;
    if number <= 0 {
        return None;
    }
    let name = segments[len - 3].clone();
    let owner = segments[len - 4].clone();
    if owner.is_empty()
        || name.is_empty()
        || matches!(owner.as_str(), "." | "..")
        || matches!(name.as_str(), "." | "..")
    {
        return None;
    }
    let mut base_url = url.origin().ascii_serialization();
    let base_path = segments[..len - 4].join("/");
    if !base_path.is_empty() {
        base_url.push('/');
        base_url.push_str(&base_path);
    }
    Some(ParsedPullUrl {
        base_url,
        owner,
        name,
        number,
    })
}

pub(crate) fn marker_value(host_url: &str, repo: &RepoContext, number: i64) -> String {
    format!("{}/git/{repo}.git#{number}", host_url.trim_end_matches('/'))
}

fn parse_marker(value: &str, host_url: &str, repo: &RepoContext) -> Option<i64> {
    let prefix = format!("{}/git/{repo}.git#", host_url.trim_end_matches('/'));
    let number = value.strip_prefix(&prefix)?.parse::<i64>().ok()?;
    (number > 0).then_some(number)
}

/// The PR recorded for the current checkout. On a branch this is
/// `branch.<name>.ifgPull`; on a detached HEAD it is the worktree's
/// `ifg.pull`. A marker for another host or repository is ignored.
pub(crate) fn checkout_marker(
    ctx: &CommandContext,
    repo: &RepoContext,
    branch: Option<&str>,
) -> Option<i64> {
    let value = match branch {
        Some(branch) => local_checkout::branch_marker(branch)?,
        None => {
            // Git keeps worktree config across subsequent manual checkouts.
            // Do not infer a PR for an unrelated detached commit.
            let expected = local_checkout::git_stdout(
                &["config", "--worktree", "--get", "ifg.pullHead"],
                None,
            )
            .ok()?;
            if local_checkout::head_sha_in(None)? != expected {
                return None;
            }
            local_checkout::worktree_marker_in(None)?
        }
    };
    parse_marker(&value, &ctx.host.url, repo)
}

/// Whether a pull request matches the current checkout. A validated marker
/// wins over a same-named branch; without one, only a same-repository PR whose
/// head branch equals the current branch matches.
pub(crate) fn matches_checkout(pr: &Value, checkout: Option<i64>, branch: Option<&str>) -> bool {
    match checkout {
        Some(number) => pr["number"].as_i64() == Some(number),
        None => branch.is_some_and(|branch| {
            pr["head_branch"].as_str() == Some(branch) && pr["head_repo_id"].is_null()
        }),
    }
}

enum Selector {
    Number(i64),
    Url(ParsedPullUrl),
    Branch(String),
}

fn parse_selector(raw: &str) -> Result<Selector, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::Usage("empty pull request selector".into()));
    }
    if is_url_like(trimmed) {
        return parse_pull_url(trimmed)
            .map(Selector::Url)
            .ok_or_else(|| {
                AppError::Usage(format!(
                    "invalid pull request URL '{trimmed}'; expected https://HOST[/BASE]/OWNER/REPO/pull/NUMBER"
                ))
            });
    }
    if trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
        let number: i64 = trimmed
            .parse()
            .map_err(|_| AppError::Usage(format!("invalid pull request number '{trimmed}'")))?;
        if number <= 0 {
            return Err(AppError::Usage(format!(
                "invalid pull request number '{trimmed}'"
            )));
        }
        return Ok(Selector::Number(number));
    }
    Ok(Selector::Branch(trimmed.to_string()))
}

/// Verify that a PR URL names the selected host and repository. Cross-host
/// URLs and contradictions with `-R` are refused, never reinterpreted.
pub(crate) fn validate_url_for(
    parsed: &ParsedPullUrl,
    ctx: &CommandContext,
    repo: &RepoContext,
) -> Result<(), AppError> {
    if !crate::config::same_base_url(&parsed.base_url, &ctx.host.url) {
        return Err(AppError::Usage(format!(
            "pull request URL is on {}, but the selected host is {}",
            parsed.base_url, ctx.host.url
        )));
    }
    if parsed.owner != repo.owner || parsed.name != repo.name {
        return Err(AppError::Usage(format!(
            "pull request URL points at {}/{}, but the target repository is {repo}",
            parsed.owner, parsed.name
        )));
    }
    Ok(())
}

fn has_matching_remote(ctx: &CommandContext, repo: &RepoContext) -> bool {
    crate::git::git_remotes().iter().any(|(_, remote)| {
        remote.owner == repo.owner
            && remote.name == repo.name
            && crate::context::remote_matches_url(remote, &ctx.host.url)
    })
}

async fn find_open_for_branch(
    ctx: &CommandContext,
    repo: &RepoContext,
    branch: &str,
) -> Result<Option<i64>, AppError> {
    let mut pages = ctx
        .client
        .pulls(&repo.owner, &repo.name)
        .list_raw(Some("open"));
    let mut found: Vec<i64> = Vec::new();
    while let Some(page) = pages.next_page().await? {
        for pull in page.data {
            if matches_checkout(&pull, None, Some(branch)) {
                let number = pull["number"]
                    .as_i64()
                    .ok_or_else(|| AppError::Other("missing PR number".into()))?;
                if !found.contains(&number) {
                    found.push(number);
                }
            }
        }
    }
    match found.as_slice() {
        [] => Ok(None),
        [number] => Ok(Some(*number)),
        many => Err(AppError::Usage(format!(
            "multiple open pull requests use branch '{branch}' ({}); pass a PR number or URL",
            many.iter()
                .map(|number| format!("#{number}"))
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

/// Resolve an explicit selector. `None` uses the current checkout association
/// or the unique open same-repository PR for the current branch.
pub(crate) async fn resolve_number(
    ctx: &CommandContext,
    repo: &RepoContext,
    raw: Option<&str>,
) -> Result<i64, AppError> {
    let Some(raw) = raw else {
        let branch = local_checkout::current_branch_or_detached()?;
        if let Some(number) = checkout_marker(ctx, repo, branch.as_deref()) {
            return Ok(number);
        }
        let Some(branch) = branch else {
            return Err(AppError::Usage(
                "detached HEAD has no pull request association; pass a PR number, URL or branch"
                    .into(),
            ));
        };
        if !has_matching_remote(ctx, repo) {
            return Err(AppError::Usage(
                "no matching remote for this checkout; pass a PR number".into(),
            ));
        }
        return find_open_for_branch(ctx, repo, &branch)
            .await?
            .ok_or_else(|| {
                AppError::NotFound(format!("no open PR for {repo}:{branch}; pass a PR number"))
            });
    };
    match parse_selector(raw)? {
        Selector::Number(number) => Ok(number),
        Selector::Url(parsed) => {
            validate_url_for(&parsed, ctx, repo)?;
            Ok(parsed.number)
        }
        Selector::Branch(branch) => {
            if local_checkout::current_branch().as_deref() == Some(branch.as_str()) {
                if let Some(number) = checkout_marker(ctx, repo, Some(&branch)) {
                    return Ok(number);
                }
            }
            find_open_for_branch(ctx, repo, &branch)
                .await?
                .ok_or_else(|| {
                    AppError::NotFound(format!(
                        "no open PR for {repo}:{branch}; pass a PR number or URL"
                    ))
                })
        }
    }
}

/// The positional target of a PR subcommand, when it takes one.
pub(crate) fn command_target(command: &crate::cli::PrCommand) -> Option<&str> {
    use crate::cli::{PrCommand, PrQueueCommand, PrReviewersCommand, PrSuggestionCommand};
    match command {
        PrCommand::View { target, .. }
        | PrCommand::Diff { target, .. }
        | PrCommand::Timeline { target, .. }
        | PrCommand::Commits { target, .. }
        | PrCommand::Edit { target, .. }
        | PrCommand::Close { target, .. }
        | PrCommand::Lock { target, .. }
        | PrCommand::Unlock { target }
        | PrCommand::Comment { target, .. }
        | PrCommand::Reviews { target, .. }
        | PrCommand::Merge { target, .. }
        | PrCommand::Readiness { target, .. }
        | PrCommand::UpdateBranch { target, .. }
        | PrCommand::Review { target, .. }
        | PrCommand::Ready { target, .. }
        | PrCommand::Checks { target, .. } => target.as_deref(),
        PrCommand::Reopen { target, .. }
        | PrCommand::Resolve { target, .. }
        | PrCommand::Revert { target, .. }
        | PrCommand::DismissReview { target, .. }
        | PrCommand::Checkout { target, .. } => Some(target.as_str()),
        PrCommand::Suggestion { command } => match command {
            PrSuggestionCommand::Preview { target, .. }
            | PrSuggestionCommand::Apply { target, .. } => Some(target.as_str()),
        },
        PrCommand::Queue { command } => match command {
            PrQueueCommand::Add { target, .. } | PrQueueCommand::Remove { target } => {
                Some(target.as_str())
            }
            PrQueueCommand::List => None,
        },
        PrCommand::Reviewers { command } => match command {
            PrReviewersCommand::List { target }
            | PrReviewersCommand::Add { target, .. }
            | PrReviewersCommand::Remove { target, .. } => Some(target.as_str()),
        },
        _ => None,
    }
}

/// The full URL a command received as its positional target, if any. `main`
/// hands this to host resolution before `bootstrap`, matching how a
/// `repo view <URL>` target selects its deployment.
pub(crate) fn positional_url(command: &crate::cli::Command) -> Option<String> {
    let crate::cli::Command::Pr { command } = command else {
        return None;
    };
    command_target(command)
        .filter(|target| is_url_like(target))
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pull_urls_parse_with_and_without_a_base_path() {
        let plain = parse_pull_url("https://forge.example.com/alice/demo/pulls/12").unwrap();
        assert_eq!(plain.base_url, "https://forge.example.com");
        assert_eq!(
            (plain.owner.as_str(), plain.name.as_str()),
            ("alice", "demo")
        );
        assert_eq!(plain.number, 12);

        let singular = parse_pull_url("https://forge.example.com/team/alice/demo/pull/7").unwrap();
        assert_eq!(singular.base_url, "https://forge.example.com/team");
        assert_eq!(singular.number, 7);

        assert!(parse_pull_url("https://forge.example.com/alice/demo/issues/1").is_none());
        assert!(parse_pull_url("https://forge.example.com/alice/demo/pulls/0").is_none());
        assert!(parse_pull_url("ftp://forge.example.com/alice/demo/pulls/1").is_none());
    }

    #[test]
    fn markers_only_match_the_same_host_and_repository() {
        let repo = RepoContext {
            owner: "alice".into(),
            name: "demo".into(),
        };
        let marker = marker_value("https://forge.example.com", &repo, 9);
        assert_eq!(
            parse_marker(&marker, "https://forge.example.com", &repo),
            Some(9)
        );
        assert_eq!(
            parse_marker(&marker, "https://other.example.com", &repo),
            None
        );
        let other = RepoContext {
            owner: "bob".into(),
            name: "demo".into(),
        };
        assert_eq!(
            parse_marker(&marker, "https://forge.example.com", &other),
            None
        );
    }

    #[test]
    fn selectors_keep_numbers_urls_and_branches_distinct() {
        assert!(matches!(
            parse_selector("12").unwrap(),
            Selector::Number(12)
        ));
        assert!(matches!(
            parse_selector("feature/c++").unwrap(),
            Selector::Branch(_)
        ));
        assert!(matches!(
            parse_selector("https://forge.example.com/alice/demo/pull/3").unwrap(),
            Selector::Url(_)
        ));
        assert!(parse_selector("https://forge.example.com/alice/demo/issues/3").is_err());
        assert!(parse_selector("0").is_err());
    }
}
