use super::{git_rev_parse, matching_remotes, safe_fetch_ref};
use crate::cmd::CommandContext;
use crate::context::RepoContext;
use crate::error::AppError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Summary,
    First,
    Verbose,
}

pub(super) fn from_commits(
    ctx: &CommandContext,
    repo: &RepoContext,
    head: &str,
    base: &str,
    mode: Mode,
) -> Result<(String, Option<String>), AppError> {
    let (fork, branch) = head
        .split_once(':')
        .map_or((None, head), |(owner, branch)| (Some(owner), branch));
    let head_ref = format!("refs/heads/{branch}");
    let base_ref = format!("refs/heads/{base}");
    if !safe_fetch_ref(&head_ref) || !safe_fetch_ref(&base_ref) {
        return Err(AppError::Usage(
            "PR fill requires valid Git branch names".into(),
        ));
    }

    let tracked = |repo: &RepoContext, branch: &str| {
        matching_remotes(ctx, repo)
            .iter()
            .find_map(|remote| git_rev_parse(&format!("refs/remotes/{remote}/{branch}")))
    };
    let base_sha = tracked(repo, base)
        .or_else(|| git_rev_parse(&base_ref))
        .ok_or_else(|| {
            AppError::Usage(format!("fetch the PR base branch '{base}' before filling"))
        })?;
    let head_sha = match fork {
        Some(owner) if owner != repo.owner => tracked(
            &RepoContext {
                owner: owner.to_string(),
                ..repo.clone()
            },
            branch,
        ),
        _ => tracked(repo, branch).or_else(|| git_rev_parse(&head_ref)),
    }
    .ok_or_else(|| {
        AppError::Usage(format!(
            "fetch the PR source branch '{head}' before filling"
        ))
    })?;
    let git = |arguments: &[&str]| super::local_checkout::git_output(arguments, None);
    if !git(&["merge-base", &base_sha, &head_sha])?.status.success() {
        return Err(AppError::Usage(
            "PR fill requires a common ancestor; fetch complete branch history".into(),
        ));
    }
    let range = format!("{base_sha}..{head_sha}");
    let result = git(&[
        "log",
        "--encoding=UTF-8",
        "--topo-order",
        "--reverse",
        "--no-merges",
        "-z",
        "--format=%s%x00%b",
        &range,
        "--",
    ])?;
    if !result.status.success() {
        return Err(AppError::Other("could not read the PR commit range".into()));
    }
    let text = String::from_utf8(result.stdout)
        .map_err(|_| AppError::Other("PR commit messages are not valid UTF-8".into()))?;
    let fields: Vec<_> = text.split_terminator('\0').collect();
    let (commits, rest) = fields.as_chunks::<2>();
    if !rest.is_empty() {
        return Err(AppError::Other("could not parse PR commit messages".into()));
    }
    let [subject, first_body] = commits.first().ok_or_else(|| {
        AppError::Usage(
            "no non-merge commits in the PR range; supply a title and body explicitly".into(),
        )
    })?;
    let body = if mode == Mode::First || commits.len() == 1 {
        first_body.trim_end_matches('\n').to_string()
    } else if mode == Mode::Summary {
        commits
            .iter()
            .map(|[subject, _]| format!("- {subject}"))
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        commits
            .iter()
            .map(|[subject, body]| {
                let body = body.trim_end_matches('\n');
                if body.is_empty() {
                    subject.to_string()
                } else {
                    format!("{subject}\n\n{body}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    Ok((subject.to_string(), (!body.is_empty()).then_some(body)))
}
