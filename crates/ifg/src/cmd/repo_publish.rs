//! Publishing an existing local Git repository to a newly created IronForge
//! repository, optionally cloning the result. All local preflight checks run
//! before the create request so conflicts never leave a remote half-created
//! repository, and a post-create failure keeps the created repository and any
//! completed local steps while reporting recovery commands.

use std::path::{Path, PathBuf};
use std::process::Output;

use serde_json::{json, Value};

use super::CommandContext;
use crate::error::AppError;
use crate::output;

#[derive(Debug, Clone, Default)]
pub(crate) struct PublishRequest {
    pub source: Option<String>,
    pub push: bool,
    pub remote: Option<String>,
    pub clone: bool,
}

impl PublishRequest {
    pub(crate) fn active(&self) -> bool {
        self.source.is_some() || self.push || self.remote.is_some() || self.clone
    }
}

#[derive(Debug, Clone)]
struct SourceCheck {
    path: PathBuf,
    branch: Option<String>,
    remote: Option<String>,
    push: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct PublishPlan {
    source: Option<SourceCheck>,
    clone_target: Option<PathBuf>,
    pub(crate) source_branch: Option<String>,
}

pub(crate) fn clone_url(host_url: &str, owner: &str, name: &str) -> String {
    format!("{}/git/{owner}/{name}.git", host_url.trim_end_matches('/'))
}

fn run_git(path: Option<&Path>, args: &[&str]) -> Result<Output, AppError> {
    let mut command = crate::git::command();
    if let Some(path) = path {
        command.arg("-C").arg(path);
    }
    command
        .args(args)
        .output()
        .map_err(|error| AppError::Other(format!("could not run git: {error}")))
}

fn apply_auth_env(command: &mut std::process::Command, ctx: &CommandContext) {
    if let Some(token) = &ctx.host.token {
        let existing = std::env::var("GIT_CONFIG_COUNT").ok();
        for (key, value) in crate::git::bearer_header_env(token.expose(), existing.as_deref()) {
            command.env(key, value);
        }
    }
}

fn validate_remote_name(path: &Path, name: &str) -> Result<(), AppError> {
    let valid_name = !name.is_empty()
        && !name.starts_with('-')
        && !name.chars().any(char::is_control)
        && name.len() <= 1024;
    if valid_name {
        let refname = format!("refs/remotes/{name}/HEAD");
        let output = run_git(Some(path), &["check-ref-format", &refname])?;
        if output.status.success() {
            let remotes = run_git(Some(path), &["remote"])?;
            if remotes.status.success() {
                let existing = String::from_utf8_lossy(&remotes.stdout);
                if existing.lines().any(|line| line == name) {
                    return Err(AppError::Usage(format!(
                        "Git remote '{}' already exists in {}; choose another --remote name",
                        output::sanitize(name),
                        output::sanitize(&path.display().to_string())
                    )));
                }
                return Ok(());
            }
        }
    }
    Err(AppError::Usage(format!(
        "invalid Git remote name: {}",
        output::sanitize(name)
    )))
}

impl PublishRequest {
    /// Preflight the local repository, remote name and clone destination
    /// before any server request is sent.
    pub(crate) fn prepare(&self, repo_name: &str) -> Result<PublishPlan, AppError> {
        let clone_target = if self.clone {
            let target = PathBuf::from(repo_name);
            if target.exists() {
                return Err(AppError::Usage(format!(
                    "clone target directory already exists: {}; remove it or run without --clone",
                    output::sanitize(&target.display().to_string())
                )));
            }
            Some(target)
        } else {
            None
        };

        let source = match self.source.as_deref() {
            None => {
                if self.push || self.remote.is_some() {
                    return Err(AppError::Usage(
                        "--push and --remote require --source PATH".into(),
                    ));
                }
                None
            }
            Some(raw) => {
                if !self.push && self.remote.is_none() {
                    return Err(AppError::Usage(
                        "--source requires --push and/or --remote NAME".into(),
                    ));
                }
                if raw.is_empty() || raw.chars().any(char::is_control) {
                    return Err(AppError::Usage(
                        "source path must not be empty or contain control characters".into(),
                    ));
                }
                let path = PathBuf::from(raw);
                if !path.exists() {
                    return Err(AppError::Usage(format!(
                        "source path does not exist: {}",
                        output::sanitize(raw)
                    )));
                }
                if !path.is_dir() {
                    return Err(AppError::Usage(format!(
                        "source path is not a directory: {}",
                        output::sanitize(raw)
                    )));
                }
                let inside = run_git(Some(&path), &["rev-parse", "--is-inside-work-tree"])?;
                if !inside.status.success()
                    || String::from_utf8_lossy(&inside.stdout).trim() != "true"
                {
                    return Err(AppError::Usage(format!(
                        "source is not a Git work tree: {}",
                        output::sanitize(raw)
                    )));
                }
                let remote = match &self.remote {
                    Some(name) => {
                        validate_remote_name(&path, name)?;
                        Some(name.clone())
                    }
                    None => None,
                };
                let branch = if self.push {
                    let symbolic =
                        run_git(Some(&path), &["symbolic-ref", "--quiet", "--short", "HEAD"])?;
                    let branch = if symbolic.status.success() {
                        String::from_utf8_lossy(&symbolic.stdout).trim().to_string()
                    } else {
                        String::new()
                    };
                    if branch.is_empty() {
                        let head = run_git(
                            Some(&path),
                            &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
                        )?;
                        if head.status.success() {
                            return Err(AppError::Usage(
                                "source repository is in detached HEAD state; check out a branch before --push"
                                    .into(),
                            ));
                        }
                        return Err(AppError::Usage(
                            "source repository has no checked-out branch to push".into(),
                        ));
                    }
                    let head = run_git(
                        Some(&path),
                        &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
                    )?;
                    if !head.status.success() {
                        return Err(AppError::Usage(
                            "source repository has no commits yet; make a commit before --push"
                                .into(),
                        ));
                    }
                    Some(branch)
                } else {
                    None
                };
                Some(SourceCheck {
                    path,
                    branch,
                    remote,
                    push: self.push,
                })
            }
        };
        let source_branch = source.as_ref().and_then(|source| source.branch.clone());
        Ok(PublishPlan {
            source,
            clone_target,
            source_branch,
        })
    }
}

pub(crate) struct PublishOutcome {
    pub report: Value,
    pub human: Vec<String>,
    pub failed_step: Option<String>,
    pub failure_message: Option<String>,
}

pub(super) fn shell_quote(value: &str) -> String {
    let safe = !value.is_empty()
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "-_./:@%+=,".contains(ch));
    if safe {
        value.to_string()
    } else if cfg!(windows) {
        format!("\"{}\"", value.replace('"', "\\\""))
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

fn push_recovery(path: &Path, target: &str, branch: &str) -> String {
    format!(
        "git -C {} push --no-follow-tags -- {} refs/heads/{branch}:refs/heads/{branch}",
        shell_quote(&path.display().to_string()),
        shell_quote(target),
    )
}

fn clone_recovery(url: &str, target: &Path) -> String {
    format!(
        "git clone -- {} {}",
        shell_quote(url),
        shell_quote(&target.display().to_string())
    )
}

fn recovery_commands(
    plan: &PublishPlan,
    url: &str,
    failed: &str,
    remote_added: bool,
    push_target: Option<&str>,
) -> Vec<String> {
    let mut commands = Vec::new();
    if let Some(source) = &plan.source {
        let path_text = shell_quote(&source.path.display().to_string());
        if let Some(remote) = &source.remote {
            if failed == "remote" || !remote_added {
                commands.push(format!(
                    "git -C {path_text} remote add -- {} {}",
                    shell_quote(remote),
                    shell_quote(url)
                ));
            }
        }
        if source.push && failed != "clone" {
            if let Some(branch) = &source.branch {
                let target = push_target.unwrap_or(url);
                commands.push(push_recovery(&source.path, target, branch));
            }
        }
    }
    if let Some(target) = &plan.clone_target {
        commands.push(clone_recovery(url, target));
    }
    commands
}

pub(crate) fn execute(
    ctx: &CommandContext,
    plan: &PublishPlan,
    repository: Value,
    owner: &str,
    repo_name: &str,
) -> PublishOutcome {
    let name = repository["name"].as_str().unwrap_or(repo_name).to_string();
    let url = clone_url(&ctx.host.url, owner, &name);
    let mut steps = vec![json!({"step": "create", "ok": true})];
    let mut completed: Vec<String> = vec!["create".into()];
    let mut human = vec![format!(
        "Created {}/{} ({})",
        output::sanitize(owner),
        output::sanitize(&name),
        ctx.host.url
    )];
    let mut remote_added = false;
    let mut failed_step: Option<String> = None;
    let mut failed_detail: Option<String> = None;

    if let Some(source) = plan.source.as_ref().filter(|_| failed_step.is_none()) {
        if let Some(remote) = &source.remote {
            let output = run_git(Some(&source.path), &["remote", "add", "--", remote, &url]);
            match output {
                Ok(result) if result.status.success() => {
                    remote_added = true;
                    steps.push(json!({"step": "remote", "ok": true, "name": remote, "url": url}));
                    completed.push("remote".into());
                    human.push(format!(
                        "Added remote {} -> {}",
                        output::sanitize(remote),
                        url
                    ));
                }
                Ok(result) => {
                    failed_step = Some("remote".into());
                    let detail = output::sanitize(String::from_utf8_lossy(&result.stderr).trim());
                    steps.push(json!({"step": "remote", "ok": false, "error": detail}));
                    failed_detail = Some(detail);
                }
                Err(error) => {
                    failed_step = Some("remote".into());
                    let detail = output::sanitize(&error.to_string());
                    steps.push(json!({"step": "remote", "ok": false, "error": detail}));
                    failed_detail = Some(detail);
                }
            }
        }
    }

    let push_target = match plan
        .source
        .as_ref()
        .and_then(|source| source.remote.as_deref())
        .filter(|_| remote_added)
    {
        Some(remote) => remote.to_string(),
        None => url.clone(),
    };

    if failed_step.is_none() {
        if let Some(source) = plan.source.as_ref().filter(|source| source.push) {
            let branch = source.branch.clone().unwrap_or_default();
            let refspec = format!("refs/heads/{branch}:refs/heads/{branch}");
            let mut command = crate::git::command();
            command.arg("-C").arg(&source.path).args([
                "push",
                "--no-follow-tags",
                "--",
                &push_target,
                &refspec,
            ]);
            apply_auth_env(&mut command, ctx);
            let result = command.output();
            match result {
                Ok(result) if result.status.success() => {
                    steps.push(json!({"step": "push", "ok": true, "branch": branch, "branch_target": push_target}));
                    completed.push("push".into());
                    human.push(format!(
                        "Pushed branch {} to {}",
                        output::sanitize(&branch),
                        output::sanitize(&push_target)
                    ));
                    let default_branch = repository["default_branch"].as_str().unwrap_or("");
                    if !default_branch.is_empty() && default_branch != branch {
                        human.push(format!(
                            "Pushed branch {branch} only; repository default branch is {}",
                            output::sanitize(default_branch)
                        ));
                    }
                }
                Ok(result) => {
                    failed_step = Some("push".into());
                    let detail = output::sanitize(String::from_utf8_lossy(&result.stderr).trim());
                    steps.push(
                        json!({"step": "push", "ok": false, "branch": branch, "error": detail}),
                    );
                    failed_detail = Some(detail);
                }
                Err(error) => {
                    failed_step = Some("push".into());
                    let detail = output::sanitize(&error.to_string());
                    steps.push(
                        json!({"step": "push", "ok": false, "branch": branch, "error": detail}),
                    );
                    failed_detail = Some(detail);
                }
            }
        }
    }

    if failed_step.is_none() {
        if let Some(target) = &plan.clone_target {
            let existed_before = target.exists();
            let mut command = crate::git::command();
            command.args(["clone", "--", &url]).arg(target);
            apply_auth_env(&mut command, ctx);
            let result = command.output();
            match result {
                Ok(result) if result.status.success() => {
                    steps.push(
                        json!({"step": "clone", "ok": true, "path": target.display().to_string()}),
                    );
                    completed.push("clone".into());
                    human.push(format!(
                        "Cloned into {}",
                        output::sanitize(&target.display().to_string())
                    ));
                }
                Ok(result) => {
                    failed_step = Some("clone".into());
                    let detail = output::sanitize(String::from_utf8_lossy(&result.stderr).trim());
                    if !existed_before && target.exists() {
                        let _ = std::fs::remove_dir_all(target);
                    }
                    steps.push(json!({"step": "clone", "ok": false, "path": target.display().to_string(), "error": detail}));
                    failed_detail = Some(detail);
                }
                Err(error) => {
                    failed_step = Some("clone".into());
                    let detail = output::sanitize(&error.to_string());
                    if !existed_before && target.exists() {
                        let _ = std::fs::remove_dir_all(target);
                    }
                    steps.push(json!({"step": "clone", "ok": false, "path": target.display().to_string(), "error": detail}));
                    failed_detail = Some(detail);
                }
            }
        }
    }

    let recovery = if let Some(failed) = &failed_step {
        recovery_commands(plan, &url, failed, remote_added, Some(&push_target))
    } else {
        Vec::new()
    };

    let failure_message = failed_step.as_ref().map(|step| match &failed_detail {
        Some(detail) if !detail.is_empty() => {
            format!("repository {owner}/{name} was created, but {step} failed: {detail}")
        }
        _ => format!("repository {owner}/{name} was created, but {step} failed"),
    });
    if failed_step.is_some() {
        human.push(format!(
            "Failed: {}",
            failed_step.as_deref().unwrap_or("step")
        ));
        human.push(format!("Completed: {}", completed.join(", ")));
        human.push(format!("Remote URL: {url}"));
        human.push("Recovery commands:".into());
        for command in &recovery {
            human.push(format!("  {command}"));
        }
    }

    let report = json!({
        "ok": failed_step.is_none(),
        "repository": repository,
        "steps": steps,
        "completed": completed,
        "failed": failed_step,
        "branch": plan.source_branch,
        "remote": plan.source.as_ref().and_then(|source| source.remote.clone()),
        "remote_url": url,
        "clone_dir": plan.clone_target.as_ref().map(|path| path.display().to_string()),
        "recovery": recovery,
    });

    PublishOutcome {
        report,
        human,
        failed_step,
        failure_message,
    }
}
