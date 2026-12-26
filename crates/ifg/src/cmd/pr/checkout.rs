//! `ifg pr checkout`: fetch a PR head and check it out in the current
//! checkout, a named branch, a detached HEAD, or a linked worktree.
//!
//! Safety properties:
//! - never resets, force-switches, overwrites dirty files, or stashes;
//! - an existing branch without this PR's marker, or a branch checked out in
//!   another worktree, is refused instead of reused;
//! - a non-worktree directory at `--worktree` is refused;
//! - re-running for the same PR fast-forwards and reports divergence instead
//!   of moving the branch backwards;
//! - markers carry the exact host/repository/PR, so custom branch names and
//!   detached worktrees identify their PR without guessing from `pr-N`.

use std::path::{Path, PathBuf};

use super::resolve;
use crate::cmd::local_checkout::{self, WorktreeEntry};
use crate::cmd::CommandContext;
use crate::context::RepoContext;
use crate::error::AppError;
use crate::output;

pub(super) async fn run(
    ctx: &CommandContext,
    repo: &RepoContext,
    target: &str,
    branch: Option<&str>,
    detach: bool,
    worktree: Option<&str>,
    recurse_submodules: bool,
) -> Result<(), AppError> {
    let number = resolve::resolve_number(ctx, repo, Some(target)).await?;
    let pr = ctx
        .client
        .pulls(&repo.owner, &repo.name)
        .get(number)
        .await?;
    let head_branch = pr.head_branch.clone();

    let local_branch = if detach {
        None
    } else {
        let name = branch
            .map(str::to_string)
            .unwrap_or_else(|| format!("pr-{number}"));
        local_checkout::validate_branch_name(&name)?;
        Some(name)
    };
    let marker = resolve::marker_value(&ctx.host.url, repo, number);

    // Pre-flight local state before fetching: conflicts are reported without
    // changing anything or making network calls.
    let worktree_path = worktree.map(PathBuf::from);
    let reentry = match &worktree_path {
        Some(path) if path.exists() => {
            let entry = local_checkout::find_worktree(path)?.ok_or_else(|| {
                AppError::Usage(format!(
                    "path '{}' already exists and is not a worktree of this repository; \
                     choose another --worktree path",
                    path.display()
                ))
            })?;
            validate_reentry(&entry, local_branch.as_deref(), detach, &marker, path)?;
            Some(entry)
        }
        Some(path) => {
            prepare_new_worktree(path, local_branch.as_deref(), detach, &marker, number, repo)?;
            None
        }
        None => {
            prepare_current_checkout(local_branch.as_deref(), detach, &marker, number)?;
            None
        }
    };

    // Fetch the live source branch first; if it or the fork is gone, fall
    // back to the target repository's pull head mirror.
    let target_url = format!(
        "{}/git/{}/{}.git",
        ctx.host.url.trim_end_matches('/'),
        repo.owner,
        repo.name
    );
    let (clone_url, origin_label) = match pr.head_repo_id {
        None => (Some(target_url.clone()), repo.to_string()),
        Some(_) => match (pr.head_repo_owner.as_deref(), pr.head_repo_name.as_deref()) {
            (Some(owner), Some(name)) => (
                Some(format!(
                    "{}/git/{owner}/{name}.git",
                    ctx.host.url.trim_end_matches('/')
                )),
                format!("{owner}/{name}"),
            ),
            // The fork may have been deleted. Its PR mirror is still owned by
            // the target repository and can be fetched without enrichment.
            _ => (None, "unavailable fork".into()),
        },
    };
    let branch_error = match clone_url {
        Some(url) => {
            local_checkout::fetch_ref(ctx, &url, &format!("refs/heads/{head_branch}")).err()
        }
        None => Some(AppError::Other(
            "fork head repository is unavailable".into(),
        )),
    };
    let fetched = match branch_error {
        None => local_checkout::rev_parse("FETCH_HEAD")
            .ok_or_else(|| AppError::Other("git fetch did not leave a FETCH_HEAD commit".into()))?,
        Some(branch_error) => {
            let pull_ref = format!("refs/pull/{number}/head");
            match local_checkout::fetch_ref(ctx, &target_url, &pull_ref) {
                Ok(sha) => {
                    eprintln!(
                        "ifg: note: branch '{head_branch}' is gone; fetched {pull_ref} instead (server mirror)"
                    );
                    sha
                }
                Err(mirror_error) => {
                    return Err(AppError::Other(format!(
                        "{branch_error}; target repository mirror is unavailable: {mirror_error}; \
                         this server may not publish fork PR head mirrors"
                    )))
                }
            }
        }
    };

    match worktree_path {
        Some(path) => {
            if let Some(entry) = reentry {
                update_worktree_in_place(&entry.path, &fetched, repo, number, &head_branch)?;
                if detach {
                    local_checkout::set_worktree_marker(Some(&entry.path), &marker)?;
                }
                update_submodules(recurse_submodules, &entry.path, number)?;
                output::line!(
                    "{}",
                    updated_message(
                        repo,
                        number,
                        &head_branch,
                        local_branch.as_deref(),
                        &entry.path
                    )
                );
                return Ok(());
            }
            create_worktree(
                &path,
                local_branch.as_deref(),
                detach,
                &marker,
                &fetched,
                repo,
                number,
                &head_branch,
            )?;
            update_submodules(recurse_submodules, &path, number)?;
            output::line!(
                "{}",
                created_worktree_message(
                    repo,
                    number,
                    &head_branch,
                    local_branch.as_deref(),
                    &path,
                    &origin_label
                )
            );
            Ok(())
        }
        None => update_current(
            local_branch.as_deref(),
            detach,
            &marker,
            &fetched,
            repo,
            number,
            &head_branch,
            &origin_label,
            recurse_submodules,
        ),
    }
}

fn validate_reentry(
    entry: &WorktreeEntry,
    local_branch: Option<&str>,
    detach: bool,
    marker: &str,
    path: &Path,
) -> Result<(), AppError> {
    if detach {
        if entry.branch.is_some() || !entry.detached {
            return Err(AppError::Usage(format!(
                "worktree '{}' has a branch checked out ({}) and is not a detached PR checkout; \
                 choose another path or branch",
                path.display(),
                entry.branch.as_deref().unwrap_or("unknown")
            )));
        }
        if local_checkout::worktree_marker_in(Some(path)).as_deref() != Some(marker) {
            return Err(AppError::Usage(format!(
                "worktree '{}' is detached for another pull request (or has no PR marker); \
                 choose another path",
                path.display()
            )));
        }
        return Ok(());
    }
    let wanted = local_branch.unwrap_or("pr");
    if entry.branch.as_deref() != Some(wanted) {
        return Err(AppError::Usage(format!(
            "worktree '{}' is checked out on {} instead of branch '{wanted}'; \
             choose another path or pass the matching --branch",
            path.display(),
            entry
                .branch
                .as_deref()
                .map(|b| format!("'{b}'"))
                .unwrap_or_else(|| "a detached HEAD".into())
        )));
    }
    if local_checkout::branch_marker(wanted).as_deref() != Some(marker) {
        return Err(AppError::Usage(format!(
            "worktree '{}' branch '{wanted}' is not associated with this pull request; \
             choose another path",
            path.display()
        )));
    }
    Ok(())
}

fn prepare_new_worktree(
    _path: &Path,
    local_branch: Option<&str>,
    detach: bool,
    marker: &str,
    number: i64,
    repo: &RepoContext,
) -> Result<(), AppError> {
    if detach {
        return Ok(());
    }
    let Some(branch) = local_branch else {
        return Ok(());
    };
    if let Some(other) = local_checkout::branch_worktree(branch) {
        return Err(AppError::Usage(format!(
            "branch '{branch}' is already checked out at '{}'; \
             choose another --branch or worktree path",
            other.display()
        )));
    }
    if local_checkout::branch_exists(branch)
        && local_checkout::branch_marker(branch).as_deref() != Some(marker)
    {
        return Err(AppError::Usage(format!(
            "local branch '{branch}' already exists and is not associated with PR #{number} \
             in {repo}; choose another --branch"
        )));
    }
    Ok(())
}

fn prepare_current_checkout(
    local_branch: Option<&str>,
    detach: bool,
    marker: &str,
    number: i64,
) -> Result<(), AppError> {
    if detach {
        return Ok(());
    }
    let Some(branch) = local_branch else {
        return Ok(());
    };
    let current = local_checkout::current_branch();
    if current.as_deref() == Some(branch) {
        if local_checkout::branch_marker(branch).as_deref() != Some(marker) {
            return Err(AppError::Usage(format!(
                "current branch '{branch}' is not the checkout branch for PR #{number}; \
                 choose another --branch"
            )));
        }
        return Ok(());
    }
    if let Some(other) = local_checkout::branch_worktree(branch) {
        return Err(AppError::Usage(format!(
            "branch '{branch}' is already checked out at '{}'; \
             choose another --branch or worktree path",
            other.display()
        )));
    }
    if local_checkout::branch_exists(branch)
        && local_checkout::branch_marker(branch).as_deref() != Some(marker)
    {
        return Err(AppError::Usage(format!(
            "local branch '{branch}' already exists and is not associated with PR #{number}; \
             choose another --branch"
        )));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn create_worktree(
    path: &Path,
    local_branch: Option<&str>,
    detach: bool,
    marker: &str,
    fetched: &str,
    repo: &RepoContext,
    number: i64,
    head_branch: &str,
) -> Result<(), AppError> {
    if detach {
        local_checkout::worktree_add_detached(path, fetched)?;
        if let Err(error) = local_checkout::set_worktree_marker(Some(path), marker) {
            local_checkout::worktree_remove(path);
            return Err(AppError::Other(format!(
                "detached worktree at '{}' was created, but saving its PR marker failed ({error}); \
                 the new worktree was removed",
                path.display()
            )));
        }
        return Ok(());
    }
    let branch = local_branch.expect("branch mode has a branch");
    let existed = local_checkout::branch_exists(branch);
    if !existed {
        local_checkout::set_branch_marker(branch, marker)?;
        if let Err(error) = local_checkout::worktree_add_new_branch(path, branch, fetched) {
            local_checkout::unset_branch_marker(branch);
            if local_checkout::rev_parse(&format!("refs/heads/{branch}")).as_deref()
                == Some(fetched)
            {
                local_checkout::delete_created_branch(branch, fetched);
            }
            return Err(error);
        }
        return Ok(());
    }
    // Existing branch with this PR's marker: attach and fast-forward only.
    local_checkout::worktree_add_existing_branch(path, branch)?;
    if let Err(error) = local_checkout::merge_ff_only_in(Some(path), fetched) {
        local_checkout::worktree_remove(path);
        return Err(AppError::Other(format!(
            "{repo}#{number} '{head_branch}': local branch {branch} has diverged or cannot be \
             fast-forwarded in the new worktree ({error}); the new worktree was removed and \
             {branch} was left unchanged; resolve it by hand or pass a fresh --branch"
        )));
    }
    Ok(())
}

fn update_worktree_in_place(
    path: &Path,
    fetched: &str,
    repo: &RepoContext,
    number: i64,
    head_branch: &str,
) -> Result<(), AppError> {
    let before = local_checkout::head_sha_in(Some(path));
    if before.as_deref() == Some(fetched) {
        return Ok(());
    }
    if !before
        .as_deref()
        .is_some_and(|sha| local_checkout::is_ancestor(sha, fetched))
    {
        return Err(AppError::Other(format!(
            "{repo}#{number} '{head_branch}': worktree '{}' has diverged from the PR head; \
             nothing was reset or stashed (inspect it with git log)",
            path.display()
        )));
    }
    local_checkout::merge_ff_only_in(Some(path), fetched).map_err(|error| {
        AppError::Other(format!(
            "{repo}#{number} '{head_branch}': worktree '{}' has local changes that block a \
             fast-forward ({error}); nothing was reset or stashed",
            path.display()
        ))
    })
}

#[allow(clippy::too_many_arguments)]
fn update_current(
    local_branch: Option<&str>,
    detach: bool,
    marker: &str,
    fetched: &str,
    repo: &RepoContext,
    number: i64,
    head_branch: &str,
    origin_label: &str,
    recurse_submodules: bool,
) -> Result<(), AppError> {
    let current_path = Path::new(".");
    if detach {
        let current_branch = local_checkout::current_branch();
        if current_branch.is_none() {
            let current_sha = local_checkout::rev_parse("HEAD");
            if local_checkout::worktree_marker_in(None).as_deref() == Some(marker) {
                if current_sha.as_deref() == Some(fetched) {
                    local_checkout::set_worktree_marker(None, marker)?;
                    update_submodules(recurse_submodules, current_path, number)?;
                    output::line!(
                        "{}",
                        updated_message(repo, number, head_branch, None, Path::new("."))
                    );
                    return Ok(());
                }
                let ancestor = current_sha
                    .as_deref()
                    .is_some_and(|sha| local_checkout::is_ancestor(sha, fetched));
                if !ancestor {
                    return Err(AppError::Other(format!(
                        "detached HEAD for PR #{number} has diverged from {origin_label}:{head_branch}; \
                         nothing was reset (inspect it with git log)"
                    )));
                }
                local_checkout::merge_ff_only_in(None, fetched).map_err(|error| {
                    AppError::Other(format!(
                        "could not update detached HEAD for PR #{number}: {error}; nothing was reset or stashed"
                    ))
                })?;
                local_checkout::set_worktree_marker(None, marker)?;
                update_submodules(recurse_submodules, current_path, number)?;
                output::line!(
                    "{}",
                    updated_message(repo, number, head_branch, None, Path::new("."))
                );
                return Ok(());
            }
        }
        local_checkout::switch_detached(fetched).map_err(|error| {
            AppError::Other(format!(
                "could not detach HEAD at {fetched}: {error}; working tree left untouched"
            ))
        })?;
        if let Err(error) = local_checkout::set_worktree_marker(None, marker) {
            return Err(AppError::Other(format!(
                "detached HEAD at {fetched}, but saving the PR marker failed ({error}); \
                 rerun pr checkout {number} --detach to restore the marker"
            )));
        }
        update_submodules(recurse_submodules, current_path, number)?;
        output::line!(
            "{repo}#{number} '{head_branch}' checked out detached at {} (from {origin_label})",
            short(fetched)
        );
        return Ok(());
    }

    let local = local_branch.expect("branch mode has a branch");
    let current = local_checkout::current_branch();
    if current.as_deref() == Some(local) {
        let head = local_checkout::rev_parse("HEAD");
        if head.as_deref() != Some(fetched) {
            if !head
                .as_deref()
                .is_some_and(|sha| local_checkout::is_ancestor(sha, fetched))
            {
                return Err(AppError::Other(format!(
                    "local branch {local} has diverged from {origin_label}:{head_branch}; \
                     resolve it by hand (git log {local}) or delete the branch and re-run"
                )));
            }
            if let Err(error) = local_checkout::merge_ff_only_in(None, fetched) {
                return Err(AppError::Other(format!(
                    "local branch {local} could not fast-forward to {origin_label}:{head_branch} \
                     ({error}); nothing was reset or stashed"
                )));
            }
        }
        update_submodules(recurse_submodules, current_path, number)?;
        output::line!(
            "{}",
            updated_message(repo, number, head_branch, Some(local), Path::new("."))
        );
        return Ok(());
    }
    if local_checkout::branch_exists(local) {
        if !local_checkout::is_ancestor(&format!("refs/heads/{local}"), fetched) {
            return Err(AppError::Other(format!(
                "local branch {local} has diverged from {origin_label}:{head_branch}; \
                 resolve it by hand (git log {local}) or delete the branch and re-run"
            )));
        }
        local_checkout::switch_branch(local).map_err(|error| {
            AppError::Other(format!(
                "could not switch to existing branch {local}: {error}; no reset or stash was done"
            ))
        })?;
        if let Err(error) = local_checkout::merge_ff_only_in(None, fetched) {
            return Err(AppError::Other(format!(
                "switched to {local}, but fast-forward to {origin_label}:{head_branch} failed \
                 ({error}); the working tree was left as is and nothing was reset"
            )));
        }
        update_submodules(recurse_submodules, current_path, number)?;
        output::line!(
            "{}",
            updated_message(repo, number, head_branch, Some(local), Path::new("."))
        );
        return Ok(());
    }
    local_checkout::set_branch_marker(local, marker)?;
    if let Err(error) = local_checkout::create_branch_at(local, fetched) {
        local_checkout::unset_branch_marker(local);
        if local_checkout::rev_parse(&format!("refs/heads/{local}")).as_deref() == Some(fetched) {
            local_checkout::delete_created_branch(local, fetched);
        }
        return Err(error);
    }
    update_submodules(recurse_submodules, current_path, number)?;
    output::line!("{repo}#{number} '{head_branch}' checked out as {local} (from {origin_label})");
    Ok(())
}

fn update_submodules(enabled: bool, path: &Path, number: i64) -> Result<(), AppError> {
    if !enabled {
        return Ok(());
    }
    // Use Git's checkout mode so configured merge/rebase update strategies
    // cannot move a submodule's local branch. No force option is used.
    local_checkout::git_success_in(
        &["submodule", "update", "--init", "--recursive", "--checkout"],
        Some(path),
    )
    .map_err(|error| {
        AppError::Other(format!(
            "PR #{number} was checked out in '{}', but the recursive submodule update failed ({error}). Resolve the Git error there and retry with --recurse-submodules.",
            path.display()
        ))
    })
}

fn short(sha: &str) -> String {
    sha.chars().take(12).collect()
}

fn updated_message(
    repo: &RepoContext,
    number: i64,
    head_branch: &str,
    local: Option<&str>,
    path: &Path,
) -> String {
    let target = match local {
        Some(branch) if path == Path::new(".") => branch.to_string(),
        Some(branch) => format!("{branch} in worktree '{}'", path.display()),
        None if path == Path::new(".") => "detached HEAD".to_string(),
        None => format!("detached HEAD in worktree '{}'", path.display()),
    };
    format!("{repo}#{number} updated ({head_branch} → {target})")
}

fn created_worktree_message(
    repo: &RepoContext,
    number: i64,
    head_branch: &str,
    local: Option<&str>,
    path: &Path,
    origin: &str,
) -> String {
    match local {
        Some(branch) => format!(
            "{repo}#{number} '{head_branch}' checked out as {branch} in worktree '{}' (from {origin})",
            path.display()
        ),
        None => format!(
            "{repo}#{number} '{head_branch}' checked out detached in worktree '{}' (from {origin})",
            path.display()
        ),
    }
}
