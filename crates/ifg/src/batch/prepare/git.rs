use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use crate::batch::observe::records::full_oid;
use crate::error::AppError;

use super::{files, invalid};

const NULL: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

fn command(root: &Path) -> Command {
    let mut command = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            command.env_remove(key);
        }
    }
    command
        .current_dir(root)
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", NULL)
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_PROTOCOL_FROM_USER", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_GRAFT_FILE", NULL)
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "--no-pager",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.untrackedCache=false",
            "-c",
            "core.sparseCheckout=false",
            "-c",
            "core.sparseCheckoutCone=false",
            "-c",
            "submodule.recurse=false",
            "-c",
            "checkout.recurseSubmodules=false",
            "-c",
            "maintenance.auto=false",
            "-c",
            "gc.auto=0",
            "-c",
            "worktree.guessRemote=false",
        ])
        .arg("-c")
        .arg(format!("core.hooksPath={NULL}"))
        .arg("-c")
        .arg(format!("core.attributesFile={NULL}"))
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    command
}

fn failure(root: &Path, cmd: &str, output: &Output) -> AppError {
    AppError::Other(format!(
        "GIT_FAILED: {cmd} in {} ({})",
        root.display(),
        output.status
    ))
}

fn run(root: &Path, args: &[&str]) -> Result<Output, AppError> {
    command(root)
        .args(args)
        .output()
        .map_err(|error| files::io_error(root, error))
}

pub(super) fn text(root: &Path, args: &[&str]) -> Result<String, AppError> {
    let output = run(root, args)?;
    if !output.status.success() {
        return Err(failure(root, args[0], &output));
    }
    let text = String::from_utf8(output.stdout)
        .map_err(|_| invalid(format!("invalid Git output in {}", root.display())))?;
    let line = text.trim_end_matches(['\n', '\r']);
    if line.is_empty() || line.chars().any(char::is_control) {
        return Err(invalid(format!("invalid Git output in {}", root.display())));
    }
    Ok(line.to_owned())
}

pub(super) fn common(root: &Path) -> Result<PathBuf, AppError> {
    git_dir(root, "--git-common-dir")
}

pub(super) fn admin(root: &Path) -> Result<PathBuf, AppError> {
    git_dir(root, "--git-dir")
}

fn git_dir(root: &Path, key: &str) -> Result<PathBuf, AppError> {
    files::existing_dir(Path::new(&text(
        root,
        &["rev-parse", "--path-format=absolute", key],
    )?))
}

pub(super) fn verify_root(root: &Path, common: &Path) -> Result<(), AppError> {
    let bare = text(root, &["rev-parse", "--is-bare-repository"])?;
    let matches = if bare == "true" {
        root == common
    } else {
        git_dir(root, "--show-toplevel")? == root
    };
    if !matches {
        return Err(invalid(format!(
            "not a Git repository root: {}",
            root.display()
        )));
    }
    Ok(())
}

pub(super) fn branch(root: &Path) -> Result<String, AppError> {
    text(root, &["symbolic-ref", "--quiet", "HEAD"])
}

pub(super) fn commit(root: &Path, revision: &str) -> Result<String, AppError> {
    let revision = format!("{revision}^{{commit}}");
    let oid = text(
        root,
        &["rev-parse", "--verify", "--end-of-options", &revision],
    )?;
    if !full_oid(&oid) {
        return Err(invalid(format!(
            "Git returned an invalid commit in {}",
            root.display()
        )));
    }
    Ok(oid)
}

pub(super) fn includes(root: &Path, base: &str, candidate: &str) -> Result<bool, AppError> {
    let output = run(root, &["merge-base", "--is-ancestor", base, candidate])?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(failure(root, "merge-base", &output)),
    }
}

pub(super) fn references(root: &Path, prefix: &str) -> Result<BTreeMap<String, String>, AppError> {
    let output = run(
        root,
        &[
            "for-each-ref",
            "--format=%(refname)%09%(objectname)%09%(symref)",
            "--",
            prefix,
        ],
    )?;
    if !output.status.success() {
        return Err(failure(root, "for-each-ref", &output));
    }
    let output = String::from_utf8(output.stdout).map_err(|_| {
        invalid(format!(
            "invalid Git reference output in {}",
            root.display()
        ))
    })?;
    let mut refs = BTreeMap::new();
    for line in output.lines() {
        let mut columns = line.split('\t');
        let (Some(name), Some(oid), Some(symref), None) = (
            columns.next(),
            columns.next(),
            columns.next(),
            columns.next(),
        ) else {
            return Err(invalid("invalid Git reference output"));
        };
        if !full_oid(oid) {
            return Err(invalid("invalid Git reference object ID"));
        }
        if symref.is_empty() {
            refs.insert(name.to_owned(), oid.to_owned());
        } else {
            // Preserve symbolic refs for collision detection, without treating
            // their resolved OID as proof of a directly created branch.
            refs.insert(name.to_owned(), String::new());
        }
    }
    Ok(refs)
}

#[derive(Default)]
pub(super) struct Checkout {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub lock: Option<String>,
    pub prunable: bool,
}

pub(super) fn worktrees(root: &Path) -> Result<Vec<Checkout>, AppError> {
    let output = run(root, &["worktree", "list", "--porcelain", "-z"])?;
    if !output.status.success() {
        return Err(failure(root, "worktree list", &output));
    }
    let output = String::from_utf8(output.stdout)
        .map_err(|_| invalid(format!("invalid Git worktree output in {}", root.display())))?;
    let mut checkouts = Vec::new();
    let mut checkout = Checkout::default();
    for field in output.split('\0') {
        let (kind, value) = field.split_once(' ').unwrap_or((field, ""));
        match kind {
            "" if !checkout.path.as_os_str().is_empty() => {
                checkouts.push(std::mem::take(&mut checkout));
            }
            "worktree" => checkout.path = PathBuf::from(value),
            "branch" => checkout.branch = Some(value.to_owned()),
            "locked" => checkout.lock = Some(value.to_owned()),
            "prunable" => checkout.prunable = true,
            _ => {}
        }
    }
    Ok(checkouts)
}

pub(super) fn create_branch(
    root: &Path,
    branch: &str,
    marker: &str,
    base: &str,
) -> Result<(), AppError> {
    // A single local Git ref transaction establishes branch ownership. An
    // existing branch with the same name and OID is never sufficient proof.
    let mut child = command(root)
        .args(["update-ref", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .map_err(|error| files::io_error(root, error))?;
    let write = child
        .stdin
        .take()
        .ok_or_else(|| AppError::Other("GIT_FAILED: update-ref input unavailable".into()))?
        .write_all(
            format!("start\ncreate {branch} {base}\ncreate {marker} {base}\nprepare\ncommit\n")
                .as_bytes(),
        );
    let status = child.wait().map_err(|error| files::io_error(root, error))?;
    write.map_err(|error| files::io_error(root, error))?;
    if !status.success() {
        return Err(AppError::Other(format!(
            "GIT_FAILED: create branch {branch} in {} ({status})",
            root.display()
        )));
    }
    Ok(())
}

pub(super) fn add_worktree(
    root: &Path,
    path: &Path,
    branch: &str,
    token: &str,
) -> Result<(), AppError> {
    check_filters(root)?;
    mutate(
        root,
        &[
            "worktree".as_ref(),
            "add".as_ref(),
            "--lock".as_ref(),
            "--reason".as_ref(),
            token.as_ref(),
            "--no-guess-remote".as_ref(),
            "--".as_ref(),
            path.as_os_str(),
            branch.as_ref(),
        ],
        "worktree add",
    )
}

pub(super) fn unlock(root: &Path, path: &Path) -> Result<(), AppError> {
    mutate(
        root,
        &[
            "worktree".as_ref(),
            "unlock".as_ref(),
            "--".as_ref(),
            path.as_os_str(),
        ],
        "worktree unlock",
    )
}

fn mutate(root: &Path, args: &[&OsStr], op: &str) -> Result<(), AppError> {
    let output = command(root)
        .args(args)
        .output()
        .map_err(|error| files::io_error(root, error))?;
    if !output.status.success() {
        return Err(failure(root, op, &output));
    }
    Ok(())
}

fn check_filters(root: &Path) -> Result<(), AppError> {
    let output = run(
        root,
        &["config", "--name-only", "--get-regexp", "^filter\\."],
    )?;
    match output.status.code() {
        Some(1) => Ok(()),
        Some(0) => Err(invalid(format!(
            "CHECKOUT_FILTER_CONFIGURED: {}",
            root.display()
        ))),
        _ => Err(failure(root, "config", &output)),
    }
}

pub(super) fn dirty(root: &Path, admin: &Path) -> Result<bool, AppError> {
    check_filters(root)?;
    // A worktree left before checkout completion must not be taken over or
    // reset during recovery, even when Git can still resolve its HEAD.
    let index = admin.join("index");
    let info = fs::symlink_metadata(&index).map_err(|error| files::io_error(&index, error))?;
    if !info.is_file() || info.file_type().is_symlink() {
        return Err(invalid(format!(
            "invalid worktree index: {}",
            index.display()
        )));
    }
    let output = run(
        root,
        &["status", "--porcelain=v2", "-z", "--ignore-submodules=all"],
    )?;
    if !output.status.success() {
        return Err(failure(root, "status", &output));
    }
    Ok(!output.stdout.is_empty())
}
