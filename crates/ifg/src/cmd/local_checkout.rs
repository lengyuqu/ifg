//! Local Git checkout helpers shared by `pr checkout` and `issue develop`.
//!
//! Every operation here is deliberately conservative: branches and worktrees
//! are only created or fast-forwarded, never reset or overwritten, the working
//! tree is never stashed, and an existing directory or occupied branch is a
//! refusal instead of something to clobber.

use std::path::{Path, PathBuf};
use std::process::Output;

use crate::error::AppError;

pub(crate) fn git_output(args: &[&str], cwd: Option<&Path>) -> Result<Output, AppError> {
    let mut command = crate::git::command();
    if let Some(dir) = cwd {
        command.current_dir(dir);
    }
    command
        .args(args)
        .output()
        .map_err(|e| AppError::Other(format!("could not run git: {e}")))
}

pub(crate) fn git_ok(args: &[&str], cwd: Option<&Path>) -> bool {
    git_output(args, cwd)
        .map(|output| output.status.success())
        .unwrap_or(false)
}

pub(crate) fn git_stdout(args: &[&str], cwd: Option<&Path>) -> Result<String, AppError> {
    let output = git_output(args, cwd)?;
    if !output.status.success() {
        return Err(AppError::Other(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

pub(crate) fn git_success_in(args: &[&str], cwd: Option<&Path>) -> Result<(), AppError> {
    git_stdout(args, cwd).map(|_| ())
}

pub(crate) fn rev_parse(reference: &str) -> Option<String> {
    rev_parse_in(reference, None)
}

pub(crate) fn rev_parse_in(reference: &str, cwd: Option<&Path>) -> Option<String> {
    let output = git_output(&["rev-parse", "--verify", "--quiet", reference], cwd).ok()?;
    if !output.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!sha.is_empty()).then_some(sha)
}

pub(crate) fn branch_exists(name: &str) -> bool {
    rev_parse(&format!("refs/heads/{name}")).is_some()
}

pub(crate) fn validate_branch_name(name: &str) -> Result<(), AppError> {
    if name.is_empty()
        || name.starts_with('-')
        || name.contains('\0')
        || !git_ok(&["check-ref-format", "--branch", name], None)
    {
        return Err(AppError::Usage(format!("invalid branch name '{name}'")));
    }
    Ok(())
}

/// Validate a fully qualified ref (no wildcard, refspec, or option).
pub(crate) fn safe_fetch_ref(reference: &str) -> bool {
    reference.starts_with("refs/") && git_ok(&["check-ref-format", reference], None)
}

/// `git fetch <url> <refspec>` with the PAT passed through GIT_CONFIG_* so it
/// never lands in argv or a stored remote URL. Returns the fetched commit SHA.
pub(crate) fn fetch_ref(
    ctx: &crate::cmd::CommandContext,
    url: &str,
    refspec: &str,
) -> Result<String, AppError> {
    if !safe_fetch_ref(refspec) {
        return Err(AppError::Other(format!(
            "refusing to fetch an unsafe ref from the server: {refspec:?}"
        )));
    }
    let mut fetch = crate::git::command();
    fetch.args(["fetch", "--no-tags", "--", url, refspec]);
    if let Some(token) = &ctx.host.token {
        let existing = std::env::var("GIT_CONFIG_COUNT").ok();
        for (key, value) in crate::git::bearer_header_env(token.expose(), existing.as_deref()) {
            fetch.env(key, value);
        }
    }
    let output = fetch
        .output()
        .map_err(|e| AppError::Other(format!("could not run git fetch: {e}")))?;
    if !output.status.success() {
        return Err(AppError::Other(format!(
            "git fetch {url} {refspec} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    rev_parse("FETCH_HEAD").ok_or_else(|| {
        AppError::Other(format!(
            "git fetch {url} {refspec} did not leave FETCH_HEAD"
        ))
    })
}

#[derive(Debug, Clone)]
pub(crate) struct WorktreeEntry {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub detached: bool,
    pub bare: bool,
}

pub(crate) fn worktree_entries() -> Result<Vec<WorktreeEntry>, AppError> {
    let text = git_stdout(&["worktree", "list", "--porcelain"], None)?;
    let mut entries = Vec::new();
    let mut current: Option<WorktreeEntry> = None;
    for line in text.lines() {
        if line.trim().is_empty() {
            if let Some(entry) = current.take() {
                entries.push(entry);
            }
            continue;
        }
        if let Some(path) = line.strip_prefix("worktree ") {
            if let Some(entry) = current.take() {
                entries.push(entry);
            }
            current = Some(WorktreeEntry {
                path: PathBuf::from(path),
                branch: None,
                detached: false,
                bare: false,
            });
        } else if let Some(entry) = current.as_mut() {
            if let Some(branch) = line.strip_prefix("branch refs/heads/") {
                entry.branch = Some(branch.to_string());
            } else if line == "detached" {
                entry.detached = true;
            } else if line == "bare" {
                entry.bare = true;
            }
        }
    }
    if let Some(entry) = current {
        entries.push(entry);
    }
    Ok(entries)
}

pub(crate) fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        }
    })
}

pub(crate) fn find_worktree(path: &Path) -> Result<Option<WorktreeEntry>, AppError> {
    let wanted = canonical(path);
    Ok(worktree_entries()?
        .into_iter()
        .find(|entry| canonical(&entry.path) == wanted))
}

pub(crate) fn branch_worktree(branch: &str) -> Option<PathBuf> {
    worktree_entries()
        .ok()?
        .into_iter()
        .find(|entry| entry.branch.as_deref() == Some(branch))
        .map(|entry| entry.path)
}

pub(crate) fn current_branch() -> Option<String> {
    let output = crate::git::command()
        .args(["symbolic-ref", "--short", "HEAD"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let branch = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!branch.is_empty()).then_some(branch)
}

pub(crate) fn inside_git_worktree() -> bool {
    git_ok(&["rev-parse", "--is-inside-work-tree"], None)
}

/// `Ok(Some(branch))` on a branch, `Ok(None)` on a detached HEAD inside a Git
/// work tree, and a usage error outside one.
pub(crate) fn current_branch_or_detached() -> Result<Option<String>, AppError> {
    if let Some(branch) = current_branch() {
        return Ok(Some(branch));
    }
    if inside_git_worktree() {
        Ok(None)
    } else {
        Err(AppError::Usage(
            "not inside a git work tree; pass a PR number".into(),
        ))
    }
}

pub(crate) fn config_local(key: &str) -> Option<String> {
    let output = git_output(&["config", "--local", "--get", key], None).ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!value.is_empty()).then_some(value)
}

pub(crate) fn branch_marker(branch: &str) -> Option<String> {
    config_local(&format!("branch.{branch}.ifgPull"))
}

pub(crate) fn set_branch_marker(branch: &str, value: &str) -> Result<(), AppError> {
    git_success_in(
        &[
            "config",
            "--local",
            &format!("branch.{branch}.ifgPull"),
            value,
        ],
        None,
    )
}

pub(crate) fn unset_branch_marker(branch: &str) {
    let _ = git_output(
        &[
            "config",
            "--local",
            "--unset-all",
            &format!("branch.{branch}.ifgPull"),
        ],
        None,
    );
}

/// PR marker stored per worktree, so a detached HEAD can still identify the
/// pull request it was checked out for.
pub(crate) fn worktree_marker_in(dir: Option<&Path>) -> Option<String> {
    let output = git_output(&["config", "--worktree", "--get", "ifg.pull"], dir).ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!value.is_empty()).then_some(value)
}

pub(crate) fn set_worktree_marker(dir: Option<&Path>, value: &str) -> Result<(), AppError> {
    // `git config --worktree` needs the repository extension enabled. Enabling
    // it is a repository setting but does not move or alter any checkout.
    if !git_ok(
        &["config", "--local", "extensions.worktreeConfig", "true"],
        dir,
    ) {
        // A repository may already have it in config; verify rather than fail
        // on the write attempt itself.
        let enabled = git_output(&["config", "--get", "extensions.worktreeConfig"], dir)
            .ok()
            .filter(|o| o.status.success())
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .trim()
                    .eq_ignore_ascii_case("true")
            })
            .unwrap_or(false);
        if !enabled {
            return Err(AppError::Other(
                "could not enable extensions.worktreeConfig for per-worktree PR markers".into(),
            ));
        }
    }
    let head =
        head_sha_in(dir).ok_or_else(|| AppError::Other("cannot identify detached HEAD".into()))?;
    git_success_in(&["config", "--worktree", "ifg.pull", value], dir)?;
    git_success_in(&["config", "--worktree", "ifg.pullHead", &head], dir)?;
    if worktree_marker_in(dir).as_deref() != Some(value) {
        return Err(AppError::Other(
            "could not persist the per-worktree PR marker".into(),
        ));
    }
    Ok(())
}

pub(crate) fn is_ancestor(ancestor: &str, descendant: &str) -> bool {
    git_ok(&["merge-base", "--is-ancestor", ancestor, descendant], None)
}

pub(crate) fn head_sha_in(dir: Option<&Path>) -> Option<String> {
    rev_parse_in("HEAD", dir)
}

/// `git switch` / `worktree add` without guessing a remote-tracking branch.
pub(crate) fn create_branch_at(branch: &str, sha: &str) -> Result<(), AppError> {
    git_success_in(&["switch", "--no-guess", "-c", branch, sha], None)
}

pub(crate) fn switch_branch(branch: &str) -> Result<(), AppError> {
    git_success_in(&["switch", "--no-guess", branch], None)
}

pub(crate) fn switch_detached(sha: &str) -> Result<(), AppError> {
    git_success_in(&["switch", "--detach", "--no-guess", sha], None)
}

pub(crate) fn merge_ff_only_in(dir: Option<&Path>, sha: &str) -> Result<(), AppError> {
    git_success_in(&["merge", "--ff-only", sha], dir)
}

pub(crate) fn worktree_add_new_branch(
    path: &Path,
    branch: &str,
    sha: &str,
) -> Result<(), AppError> {
    git_success_in(
        &[
            "worktree",
            "add",
            "--no-track",
            "-b",
            branch,
            &path.to_string_lossy(),
            sha,
        ],
        None,
    )
}

pub(crate) fn worktree_add_existing_branch(path: &Path, branch: &str) -> Result<(), AppError> {
    // `--no-track` is only valid with `-b`; an existing branch keeps its own
    // configuration.
    git_success_in(&["worktree", "add", &path.to_string_lossy(), branch], None)
}

pub(crate) fn worktree_add_detached(path: &Path, sha: &str) -> Result<(), AppError> {
    git_success_in(
        &["worktree", "add", "--detach", &path.to_string_lossy(), sha],
        None,
    )
}

pub(crate) fn worktree_remove(path: &Path) {
    let _ = git_output(&["worktree", "remove", &path.to_string_lossy()], None);
}

/// Delete a branch ref that this invocation created at `sha`, using a
/// compare-and-swap so an existing or moved branch is never deleted.
pub(crate) fn delete_created_branch(branch: &str, sha: &str) {
    let _ = git_output(
        &["update-ref", "-d", &format!("refs/heads/{branch}"), sha],
        None,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_name_validation_rejects_refspecs_and_options() {
        assert!(validate_branch_name("feature/x").is_ok());
        assert!(validate_branch_name("-bad").is_err());
        assert!(validate_branch_name("a..b").is_err());
        assert!(validate_branch_name("").is_err());
        assert!(safe_fetch_ref("refs/pull/1/head"));
        assert!(!safe_fetch_ref("+refs/heads/x:refs/heads/y"));
        assert!(!safe_fetch_ref("refs/heads/a b"));
    }
}
