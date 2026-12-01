//! `ifg doctor` — check the whole setup in one command.
//!
//! Answers the questions that usually take a debugging session: which host
//! am I talking to, is the token accepted, does it carry the scopes the
//! commands need, is the server new enough, and can logs be streamed.
//!
//! Exit code is 1 when any check **fails** (warnings do not fail the run), so
//! scripts can gate on it.

use std::path::Path;

use serde_json::{json, Value};

use crate::cli::Cli;
use crate::cmd::{bootstrap, CommandContext};
use crate::config;
use crate::context::{self, resolve_repo, ResolvedHost};
use crate::error::AppError;
use crate::output;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Ok,
    Warn,
    Fail,
}

impl Status {
    fn mark(self) -> &'static str {
        match self {
            Status::Ok => "ok  ",
            Status::Warn => "warn",
            Status::Fail => "FAIL",
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Warn => "warn",
            Status::Fail => "fail",
        }
    }
}

/// One line of a doctor-style report: shared with `ifg mcp doctor`.
pub(crate) struct Check {
    name: &'static str,
    status: Status,
    detail: String,
    hint: Option<String>,
}

impl Check {
    pub(crate) fn ok(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            status: Status::Ok,
            detail: detail.into(),
            hint: None,
        }
    }

    pub(crate) fn warn(
        name: &'static str,
        detail: impl Into<String>,
        hint: impl Into<String>,
    ) -> Self {
        Self {
            name,
            status: Status::Warn,
            detail: detail.into(),
            hint: Some(hint.into()),
        }
    }

    pub(crate) fn fail(
        name: &'static str,
        detail: impl Into<String>,
        hint: impl Into<String>,
    ) -> Self {
        Self {
            name,
            status: Status::Fail,
            detail: detail.into(),
            hint: Some(hint.into()),
        }
    }

    pub(crate) fn to_json(&self) -> Value {
        json!({
            "check": self.name,
            "status": self.status.as_str(),
            "detail": self.detail,
            "hint": self.hint,
        })
    }
}

pub async fn run(cli: &Cli) -> Result<(), AppError> {
    let mut checks = vec![config_dir_check()];

    let ctx = match bootstrap(cli) {
        Ok(ctx) => Some(ctx),
        Err(error) => {
            checks.push(Check::fail(
                "config",
                error.to_string(),
                "run `ifg auth login --host <url>` (or export IRONFORGE_URL/IRONFORGE_PAT)",
            ));
            None
        }
    };

    if let Some(ctx) = &ctx {
        checks.push(host_check(cli, &ctx.host));
        checks.push(token_check(&ctx.host));
        checks.push(server_check(ctx).await);

        if let Some(repo) = saved_validation_repo(ctx) {
            checks.push(scoped_repo_check(cli, ctx, repo).await);
        } else {
            if ctx.host.token.is_some() {
                let (account, username) = account_check(ctx).await;
                checks.push(account);
                // Without a known account the authenticated scope probe would
                // just repeat the account failure above.
                if let Some(username) = username {
                    checks.push(scope_check(ctx, &username).await);
                }
                checks.push(streaming_check(ctx).await);
            }
            checks.push(repo_check(cli, ctx).await);
        }
        checks.push(git_helper_check(&ctx.host));
    }

    let failed = failed_count(&checks);

    if cli.json || cli.template.is_some() {
        print_structured(cli, &checks);
    } else {
        output::line!(
            "ifg {} (min server {})",
            env!("CARGO_PKG_VERSION"),
            crate::version::MIN_SERVER_VERSION
        );
        print_rows(&checks);
    }

    if failed > 0 {
        return Err(AppError::Other(format!("{failed} doctor check(s) failed")));
    }
    Ok(())
}

pub(crate) fn failed_count(checks: &[Check]) -> usize {
    checks
        .iter()
        .filter(|check| check.status == Status::Fail)
        .count()
}

/// `--json` / `--template` output: one item per check, in order.
pub(crate) fn print_structured(cli: &Cli, checks: &[Check]) {
    let items: Vec<Value> = checks.iter().map(Check::to_json).collect();
    match &cli.template {
        Some(template) => output::print_template(&items, template),
        None => output::print_json(&Value::Array(items)),
    }
}

/// Human rows, then a blank line and the summary.
pub(crate) fn print_rows(checks: &[Check]) {
    let failed = failed_count(checks);
    let width = checks
        .iter()
        .map(|check| check.name.len())
        .max()
        .unwrap_or(0);
    for check in checks {
        output::line!(
            "  {:<width$}  {}  {}",
            check.name,
            check.status.mark(),
            output::sanitize(&check.detail),
            width = width
        );
        if let Some(hint) = &check.hint {
            output::line!(
                "  {:<width$}  {:<4}  → {}",
                "",
                "",
                output::sanitize(hint),
                width = width
            );
        }
    }
    output::line!();
    if failed == 0 {
        output::line!("all good.");
    } else {
        output::line!("{failed} check(s) failed.");
    }
}

/// `GET /health`: the server answers and is not older than the minimum.
pub(crate) async fn server_check(ctx: &crate::cmd::CommandContext) -> Check {
    match ctx.client.health().await {
        Ok(health) => version_check(&health),
        Err(error) => Check::fail(
            "server",
            format!("{} — {error}", ctx.host.url),
            "is IronForge running and reachable from here?",
        ),
    }
}

/// The directory `hosts.toml` lives in, and whether it accepts new entries.
/// Judged without creating anything: a probe file would be a write, and an
/// env-only run must not write. A read-only directory is a warning even then,
/// because the environment credentials do not need it.
fn config_dir_check() -> Check {
    let env_only = context::env_credentials_active();
    let Some(dir) = config::config_dir() else {
        return if env_only {
            Check::ok(
                "config-dir",
                "none (env credentials need no config directory)",
            )
        } else {
            Check::warn(
                "config-dir",
                "no config directory: HOME, XDG_CONFIG_HOME and IRONFORGE_CONFIG_DIR are unset",
                "set IRONFORGE_CONFIG_DIR to a writable directory",
            )
        };
    };
    let origin = if config::config_dir_override().is_some() {
        "IRONFORGE_CONFIG_DIR"
    } else if std::env::var_os("XDG_CONFIG_HOME").is_some_and(|value| !value.is_empty()) {
        "XDG_CONFIG_HOME"
    } else {
        "default"
    };
    let (exists, writable) = accepts_entries(&dir);
    let location = format!("{} ({origin})", dir.display());
    if writable && exists {
        Check::ok("config-dir", format!("{location}, writable"))
    } else if writable {
        Check::ok(
            "config-dir",
            format!("{location}, not created yet (created on first write)"),
        )
    } else {
        let hint = if env_only {
            "env credentials do not need it; `auth login` and `auth logout` do: set IRONFORGE_CONFIG_DIR to a writable directory"
        } else {
            "`auth login` and `auth logout` cannot save here: set IRONFORGE_CONFIG_DIR to a writable directory"
        };
        Check::warn("config-dir", format!("{location}, not writable"), hint)
    }
}

/// `(exists, writable)` for `dir`. A missing directory is judged by its
/// nearest existing ancestor, the one that would have to accept the new entry.
fn accepts_entries(dir: &Path) -> (bool, bool) {
    if dir.exists() {
        return (true, writable(dir));
    }
    let mut ancestor = dir.parent();
    while let Some(path) = ancestor {
        if path.exists() {
            return (false, writable(path));
        }
        ancestor = path.parent();
    }
    (false, false)
}

/// Whether the kernel lets this user add entries to `path`. On Unix that is
/// `test -w` (access(2)), which also sees read-only mounts; elsewhere only the
/// read-only attribute is available. Nothing is created either way.
#[cfg(unix)]
fn writable(path: &Path) -> bool {
    std::process::Command::new("sh")
        .args(["-c", "test -w \"$1\"", "ifg-doctor"])
        .arg(path)
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(not(unix))]
fn writable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| !meta.permissions().readonly())
}

pub(crate) fn host_check(cli: &Cli, host: &ResolvedHost) -> Check {
    let source = if cli.host.is_some() {
        "--host".to_string()
    } else if std::env::var("IRONFORGE_URL").is_ok_and(|value| !value.is_empty()) {
        "IRONFORGE_URL".to_string()
    } else if host.name.is_some() {
        "config".to_string()
    } else {
        "git remote".to_string()
    };
    Check::ok("host", format!("{} ({source})", host.url))
}

pub(crate) fn token_check(host: &ResolvedHost) -> Check {
    if host.token.is_some() {
        Check::ok("token", "present")
    } else {
        Check::fail(
            "token",
            "no token for this host",
            format!(
                "run `ifg auth login --host {}` or export IRONFORGE_PAT",
                host.url
            ),
        )
    }
}

fn version_check(health: &Value) -> Check {
    let version = health["version"].as_str().unwrap_or("unknown");
    let phase = health["phase"].as_u64();
    let detail = match phase {
        Some(phase) => format!("{version} (phase {phase})"),
        None => version.to_string(),
    };
    match crate::version::outdated(version) {
        None => Check::ok("server", detail),
        Some(message) => Check::fail("server", detail, message),
    }
}

pub(crate) async fn account_check(ctx: &crate::cmd::CommandContext) -> (Check, Option<String>) {
    match ctx.client.users().me().await {
        Ok(profile) => {
            let mut detail = profile.username.clone();
            if let Some(display) = &profile.display_name {
                detail.push_str(&format!(" ({display})"));
            }
            if profile.is_admin {
                detail.push_str(" [admin]");
            }
            (Check::ok("account", detail), Some(profile.username))
        }
        Err(error) => (
            Check::fail(
                "account",
                error.to_string(),
                "the token was rejected: create a new one in Settings → Tokens",
            ),
            None,
        ),
    }
}

/// `repo` scope is exercised by listing the caller's repositories: unlike
/// `/search` (which answers anonymously), `/repos/{owner}` demands the scope,
/// so a bad token or a `user`-only token actually fails here.
async fn scope_check(ctx: &crate::cmd::CommandContext, username: &str) -> Check {
    match ctx.client.repos().list(username).limit(1).collect().await {
        Ok(_) => Check::ok("scope", "repo scope works"),
        Err(error) => Check::fail(
            "scope",
            error.to_string(),
            "recreate the token with the `repo` scope",
        ),
    }
}

/// A PAT must authenticate the WebSocket handshake; a missing job then answers
/// 404. 401 means "the token works over HTTP but not here" — exactly what
/// `ci logs --follow` would report as "streaming unavailable".
async fn streaming_check(ctx: &crate::cmd::CommandContext) -> Check {
    match super::ci::connect_job_log(&ctx.host, 0, 0).await {
        Ok(mut socket) => {
            let _ = socket.close(None).await;
            Check::ok("streaming", "WebSocket available")
        }
        Err(error) => {
            let text = error.to_string();
            // Match the structured HTTP status, not substrings of the error
            // text (a proxy's HTML body could contain "404" with a 200).
            let status = match &error {
                tokio_tungstenite::tungstenite::Error::Http(response) => {
                    Some(response.status().as_u16())
                }
                _ => None,
            };
            if status == Some(404) {
                Check::ok("streaming", "WebSocket available")
            } else if matches!(status, Some(401 | 403)) {
                Check::fail(
                    "streaming",
                    text,
                    "token rejected on the WebSocket route: check the reverse proxy forwards `Authorization`",
                )
            } else {
                Check::warn(
                    "streaming",
                    text,
                    "`ci logs --follow` will fall back to polling (all other commands work)",
                )
            }
        }
    }
}

fn saved_validation_repo(ctx: &CommandContext) -> Option<&str> {
    ctx.host.token.as_ref()?;
    if context::env_pat().is_some() {
        return None;
    }
    let entry = ctx.config.hosts.get(ctx.host.name.as_deref()?)?;
    if config::same_base_url(&entry.url, &ctx.host.url) {
        entry.validated_repo.as_deref()
    } else {
        None
    }
}

async fn scoped_repo_check(cli: &Cli, ctx: &CommandContext, saved_repo: &str) -> Check {
    let target = cli.repo.as_deref().unwrap_or(saved_repo);
    let repo = match resolve_repo(Some(target), &ctx.host) {
        Ok(repo) => repo,
        Err(error) => return Check::fail("repo", error.to_string(), "pass `-R OWNER/NAME`"),
    };
    match ctx.client.repos().starred(&repo.owner, &repo.name).await {
        Ok(_) => Check::ok("repo", format!("authenticated read access to {repo}")),
        Err(error) => Check::fail(
            "repo",
            format!("{repo} — {error}"),
            "check that the PAT is active and has `repo:read` access to this repository",
        ),
    }
}

async fn repo_check(cli: &Cli, ctx: &CommandContext) -> Check {
    match resolve_repo(cli.repo.as_deref(), &ctx.host) {
        Ok(repo) => match ctx.client.repos().get(&repo.owner, &repo.name).await {
            Ok(_) => Check::ok("repo", format!("{repo}")),
            Err(error) => Check::fail(
                "repo",
                format!("{repo} — {error}"),
                "pass `-R OWNER/NAME`, or check the token's access to this repository",
            ),
        },
        Err(_) => Check::warn(
            "repo",
            "not inside a repository (and no -R)",
            "repository commands need `-R OWNER/NAME` or a checkout with an `origin` remote",
        ),
    }
}

/// The credential helper keeps `git clone`/`push` on the same token; a missing
/// helper is a warning, not an error (git may use its own store).
fn git_helper_check(host: &ResolvedHost) -> Check {
    let output = crate::git::command()
        .args(["config", "--get-urlmatch", "credential.helper", &host.url])
        .output();
    let Ok(output) = output else {
        return Check::warn("git", "git not found in PATH", "install git");
    };
    let configured = String::from_utf8_lossy(&output.stdout).to_lowercase();
    if configured.contains("ifg") {
        Check::ok("git", "credential helper → ifg")
    } else {
        let helper = if cfg!(windows) {
            "!ifg.exe auth git-credential"
        } else {
            "!ifg auth git-credential"
        };
        Check::warn(
            "git",
            "ifg is not the git credential helper for this host (optional)",
            format!(
                "git config --global {} {}",
                quote_arg(&format!(
                    "credential.{}.helper",
                    host.url.trim_end_matches('/')
                )),
                quote_arg(helper)
            ),
        )
    }
}

/// Hints are copyable shell commands; quote the URL as well as the helper.
fn quote_arg(value: &str) -> String {
    #[cfg(windows)]
    let escaped = value.replace('\'', "''");
    #[cfg(not(windows))]
    let escaped = value.replace('\'', "'\\''");
    format!("'{escaped}'")
}
