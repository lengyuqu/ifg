//! Local checkout helper for `ifg issue develop --checkout|--worktree`.
//!
//! The server creates the development branch; this module fetches that branch
//! into the local repository and checks it out in the current worktree or a
//! linked worktree. It never resets, overwrites, or stashes local work, and it
//! refuses an existing directory or a branch checked out elsewhere.

use std::path::{Path, PathBuf};

use crate::cmd::CommandContext;
use crate::cmd::{local_checkout, repo::http_clone_url, repo_publish::shell_quote};
use crate::context::RepoContext;
use crate::error::AppError;

pub(crate) fn run(
    ctx: &CommandContext,
    repo: &RepoContext,
    branch: &str,
    worktree: Option<&str>,
    report: bool,
) -> Result<(), AppError> {
    if branch.is_empty() || branch.starts_with('-') || branch.contains('\0') {
        return Err(AppError::Usage(format!(
            "server returned an unsafe branch name {branch:?}"
        )));
    }
    let refspec = format!("refs/heads/{branch}");
    if !local_checkout::safe_fetch_ref(&refspec) {
        return Err(AppError::Usage(format!(
            "server returned an unsafe branch name {branch:?}"
        )));
    }
    let target_url = http_clone_url(&ctx.host.url, repo);
    let worktree_path = worktree.map(PathBuf::from);

    // Pre-flight before fetching so conflicts do not leave half-created state.
    let reentry = match &worktree_path {
        Some(path) if path.exists() => {
            let entry = local_checkout::find_worktree(path)?.ok_or_else(|| {
                AppError::Usage(format!(
                    "path '{}' already exists and is not a worktree of this repository; \
                     choose another --worktree path",
                    path.display()
                ))
            })?;
            if entry.branch.as_deref() != Some(branch) {
                return Err(AppError::Usage(format!(
                    "worktree '{}' is checked out on {} instead of '{branch}'; \
                     choose another path",
                    path.display(),
                    entry
                        .branch
                        .as_deref()
                        .map(|name| format!("'{name}'"))
                        .unwrap_or_else(|| "a detached HEAD".into())
                )));
            }
            Some(entry)
        }
        Some(_) => {
            if let Some(other) = local_checkout::branch_worktree(branch) {
                return Err(AppError::Usage(format!(
                    "branch '{branch}' is already checked out at '{}'; \
                     choose another --worktree path",
                    other.display()
                )));
            }
            None
        }
        None => {
            let current = local_checkout::current_branch();
            if current.as_deref() != Some(branch) {
                if let Some(other) = local_checkout::branch_worktree(branch) {
                    return Err(AppError::Usage(format!(
                        "branch '{branch}' is already checked out at '{}'; \
                         use --worktree '{0}' or switch to it there",
                        other.display()
                    )));
                }
            }
            None
        }
    };

    let fetched = local_checkout::fetch_ref(ctx, &target_url, &refspec)?;

    match worktree_path {
        Some(path) => {
            if let Some(entry) = reentry {
                update_ff(&entry.path, &fetched, branch)?;
                if report {
                    crate::output::line!(
                        "Updated branch '{branch}' in worktree '{}'.",
                        entry.path.display()
                    );
                }
                return Ok(());
            }
            create_worktree(&path, branch, &fetched)?;
            if report {
                crate::output::line!(
                    "Checked out branch '{branch}' in worktree '{}'.",
                    path.display()
                );
            }
            Ok(())
        }
        None => {
            if local_checkout::current_branch().as_deref() == Some(branch) {
                update_ff(Path::new("."), &fetched, branch)?;
                if report {
                    crate::output::line!("Checked out branch '{branch}' (fast-forwarded).");
                }
                return Ok(());
            }
            if local_checkout::branch_exists(branch) {
                if !local_checkout::is_ancestor(&format!("refs/heads/{branch}"), &fetched) {
                    return Err(AppError::Other(format!(
                        "local branch '{branch}' has diverged from the server branch; \
                         nothing was reset or stashed"
                    )));
                }
                local_checkout::switch_branch(branch).map_err(|error| {
                    AppError::Other(format!(
                        "could not switch to '{branch}': {error}; no reset or stash was done"
                    ))
                })?;
                if let Err(error) = local_checkout::merge_ff_only_in(None, &fetched) {
                    return Err(AppError::Other(format!(
                        "switched to '{branch}', but fast-forward failed ({error}); \
                         the working tree was left as is and nothing was reset"
                    )));
                }
                if report {
                    crate::output::line!("Checked out branch '{branch}' (fast-forwarded).");
                }
                return Ok(());
            }
            if let Err(error) = local_checkout::create_branch_at(branch, &fetched) {
                if local_checkout::rev_parse(&format!("refs/heads/{branch}")).as_deref()
                    == Some(fetched.as_str())
                {
                    local_checkout::delete_created_branch(branch, &fetched);
                }
                return Err(AppError::Other(format!(
                    "could not check out '{branch}': {error}; no reset or stash was done"
                )));
            }
            if report {
                crate::output::line!("Checked out branch '{branch}'.");
            }
            Ok(())
        }
    }
}

fn update_ff(dir: &Path, fetched: &str, branch: &str) -> Result<(), AppError> {
    let cwd = if dir == Path::new(".") {
        None
    } else {
        Some(dir)
    };
    let head = local_checkout::head_sha_in(cwd);
    if head.as_deref() == Some(fetched) {
        return Ok(());
    }
    if !head
        .as_deref()
        .is_some_and(|sha| local_checkout::is_ancestor(sha, fetched))
    {
        return Err(AppError::Other(format!(
            "branch '{branch}' has diverged from the server branch; nothing was reset or stashed"
        )));
    }
    local_checkout::merge_ff_only_in(cwd, fetched).map_err(|error| {
        AppError::Other(format!(
            "branch '{branch}' has local changes that block a fast-forward \
             ({error}); nothing was reset or stashed"
        ))
    })
}

fn create_worktree(path: &Path, branch: &str, fetched: &str) -> Result<(), AppError> {
    if local_checkout::branch_exists(branch) {
        local_checkout::worktree_add_existing_branch(path, branch)?;
        if let Err(error) = update_ff(path, fetched, branch) {
            local_checkout::worktree_remove(path);
            return Err(AppError::Other(format!(
                "{error}; the new worktree was removed and branch '{branch}' was left unchanged"
            )));
        }
        return Ok(());
    }
    if let Err(error) = local_checkout::worktree_add_new_branch(path, branch, fetched) {
        if local_checkout::rev_parse(&format!("refs/heads/{branch}")).as_deref() == Some(fetched) {
            local_checkout::delete_created_branch(branch, fetched);
        }
        return Err(error);
    }
    Ok(())
}

/// Error text for a local checkout failure after the server created the branch.
/// Names the created branch and a recovery command, never a credential.
pub(crate) fn partial_error(
    ctx: &CommandContext,
    repo: &RepoContext,
    branch: &str,
    worktree: Option<&str>,
    cause: AppError,
) -> AppError {
    let target_url = shell_quote(&http_clone_url(&ctx.host.url, repo));
    let refspec = shell_quote(&format!("refs/heads/{branch}"));
    let quoted_branch = shell_quote(branch);
    let recovery = match worktree {
        Some(path) => format!(
            "git fetch --no-tags -- {target_url} {refspec} && git worktree add -b {quoted_branch} -- {} FETCH_HEAD",
            shell_quote(path)
        ),
        None => format!(
            "git fetch --no-tags -- {target_url} {refspec} && git switch -c {quoted_branch} FETCH_HEAD"
        ),
    };
    AppError::Other(format!(
        "branch '{branch}' was created on {repo}, but local checkout failed: {cause}; \
         the branch still exists on the server; recover with: {recovery}"
    ))
}
