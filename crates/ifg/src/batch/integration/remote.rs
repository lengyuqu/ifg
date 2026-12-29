use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ifg_client::{collab_segment, Client, Method};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::batch::observe::records::full_oid;
use crate::batch::{Repo, Snapshot};
use crate::cli::Cli;
use crate::cmd::{bootstrap, CommandContext};

use super::candidate::Candidate;
use super::IntegrationArgs;

pub(super) type Observed<T> = Result<T, &'static str>;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Source {
    Github,
    Ironforge,
}

impl Source {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Github => "github",
            Self::Ironforge => "ironforge",
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PullBinding {
    pub candidate: String,
    pub number: i64,
    pub require_ci: bool,
    pub observation: Option<PullObservation>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PullObservation {
    pub source: Source,
    pub observed_at: String,
    pub head_oid: String,
    pub target_oid: String,
    pub merge_oid: Option<String>,
    pub state: PullState,
    pub ci: CiState,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum PullState {
    Open,
    Draft,
    Closed,
    Merged,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CiState {
    NotQueried,
    Unavailable,
    Pending,
    Failed,
    Passed,
}

pub(super) struct Remote<'a> {
    github: bool,
    ironforge_requested: bool,
    ironforge: Option<CommandContext>,
    cli: &'a Cli,
}

impl<'a> Remote<'a> {
    pub(super) fn new(cli: &'a Cli, args: &IntegrationArgs) -> Self {
        let ironforge = if args.ironforge && crate::context::env_url().is_some() {
            bootstrap(cli).ok()
        } else {
            None
        };
        Self {
            github: args.github,
            ironforge_requested: args.ironforge,
            ironforge,
            cli,
        }
    }

    pub(super) async fn platform(
        &self,
        snapshot: &mut Snapshot,
    ) -> Result<(), crate::error::AppError> {
        // The platform implementation binds each request to the selected host.
        crate::batch::platform::enrich(self.cli, snapshot, self.ironforge.is_none()).await
    }

    pub(super) fn client(&self) -> Observed<&CommandContext> {
        self.ironforge
            .as_ref()
            .ok_or("IRONFORGE_SOURCE_UNAVAILABLE")
    }

    pub(super) fn enabled(&self, repo: &Repo) -> bool {
        if repo.kind == "ironforge" {
            self.ironforge_requested
        } else {
            self.github && github_repo(repo).is_ok()
        }
    }

    pub(super) async fn target(&self, repo: &Repo) -> Observed<String> {
        let branch = branch(repo)?;
        if repo.kind == "ironforge" {
            let (client, owner, name) = self.forge_repo(repo).await?;
            forge_target(client, owner, name, branch).await
        } else if self.github {
            github_target(github_repo(repo)?, branch)
        } else {
            Err("REMOTE_SOURCE_NOT_AUTHORIZED")
        }
    }

    pub(super) async fn branch_head(&self, repo: &Repo, branch: &str) -> Observed<String> {
        if repo.kind == "ironforge" {
            let (client, owner, name) = self.forge_repo(repo).await?;
            forge_target(client, owner, name, branch).await
        } else if self.github {
            github_target(github_repo(repo)?, branch)
        } else {
            Err("REMOTE_SOURCE_NOT_AUTHORIZED")
        }
    }

    pub(super) async fn pull(
        &self,
        repo: &Repo,
        candidate: &Candidate,
        pr: &PullBinding,
        time: &str,
    ) -> Observed<PullObservation> {
        let branch = branch(repo)?;
        let read = async {
            if repo.kind == "ironforge" {
                let (client, owner, name) = self.forge_repo(repo).await?;
                let pull = client
                    .pulls(owner, name)
                    .get_raw(pr.number)
                    .await
                    .map_err(|_| "IRONFORGE_PR_UNAVAILABLE")?;
                let target = forge_target(client, owner, name, branch).await?;
                let again = client
                    .pulls(owner, name)
                    .get_raw(pr.number)
                    .await
                    .map_err(|_| "IRONFORGE_PR_UNAVAILABLE")?;
                let mut first = parse_forge(repo, branch, pr.number, target.clone(), time, &pull)?;
                if pr.require_ci && first.head_oid == candidate.oid {
                    first.ci = forge_ci(client, owner, name, &first.head_oid).await;
                }
                let mut current = parse_forge(
                    repo,
                    branch,
                    pr.number,
                    forge_target(client, owner, name, branch).await?,
                    time,
                    &again,
                )?;
                current.ci = first.ci;
                if first != current {
                    return Err("REMOTE_OBSERVATION_CHANGED");
                }
                Ok(first)
            } else if self.github {
                let name = github_repo(repo)?;
                let route = format!("repos/{name}/pulls/{}", pr.number);
                let pull = gh(&route)?;
                let target = github_target(name, branch)?;
                let mut first = parse_github(name, branch, pr.number, target.clone(), time, &pull)?;
                if pr.require_ci && first.head_oid == candidate.oid {
                    first.ci = github_ci(name, &first.head_oid);
                }
                let mut current = parse_github(
                    name,
                    branch,
                    pr.number,
                    github_target(name, branch)?,
                    time,
                    &gh(&route)?,
                )?;
                current.ci = first.ci;
                if first != current {
                    return Err("REMOTE_OBSERVATION_CHANGED");
                }
                Ok(first)
            } else {
                Err("REMOTE_SOURCE_NOT_AUTHORIZED")
            }
        };
        tokio::time::timeout(Duration::from_secs(20), read)
            .await
            .unwrap_or(Err("REMOTE_SOURCE_TIMEOUT"))
    }

    async fn forge_repo<'b>(&'b self, repo: &'b Repo) -> Observed<(&'b Client, &'b str, &'b str)> {
        let ctx = self.client()?;
        let (prefix, name) = repo
            .identity
            .rsplit_once('/')
            .ok_or("IRONFORGE_REPO_MISMATCH")?;
        let (origin, owner) = prefix.rsplit_once('/').ok_or("IRONFORGE_REPO_MISMATCH")?;
        let base = ctx.client.base_url();
        let key =
            crate::config::host_key_for_url(base.as_str()).ok_or("IRONFORGE_REPO_MISMATCH")?;
        if origin != format!("{key}{}", base.path().trim_end_matches('/')) {
            return Err("IRONFORGE_REPO_MISMATCH");
        }
        let id = repo.repo_id.ok_or("IRONFORGE_REPO_ID_REQUIRED")?;
        let value = ctx
            .client
            .repos()
            .get_raw(owner, name)
            .await
            .map_err(|_| "IRONFORGE_REPO_UNAVAILABLE")?;
        if value["id"] != id || value["name"] != name {
            return Err("IRONFORGE_REPO_MISMATCH");
        }
        Ok((&ctx.client, owner, name))
    }
}

fn branch(repo: &Repo) -> Observed<&str> {
    repo.target_ref
        .strip_prefix("refs/heads/")
        .ok_or("TARGET_REF_INVALID")
}

fn github_repo(repo: &Repo) -> Observed<&str> {
    repo.identity
        .strip_prefix("github.com/")
        .ok_or("GITHUB_REPO_MISMATCH")
}

fn github_target(name: &str, branch: &str) -> Observed<String> {
    let value = gh(&format!(
        "repos/{name}/git/ref/heads/{}",
        collab_segment(branch)
    ))?;
    if value["ref"] != format!("refs/heads/{branch}") || value["object"]["type"] != "commit" {
        return Err("TARGET_REF_MISMATCH");
    }
    sha(&value["object"]["sha"])
}

async fn forge_target(client: &Client, owner: &str, name: &str, branch: &str) -> Observed<String> {
    let reference = format!("refs/heads/{branch}");
    let value: Value = client
        .send(
            Method::GET,
            &format!(
                "repos/{}/{}/log?ref={}&limit=0",
                collab_segment(owner),
                collab_segment(name),
                collab_segment(&reference)
            ),
            None,
        )
        .await
        .map_err(|_| "IRONFORGE_TARGET_UNAVAILABLE")?;
    sha(&value["commit_sha"])
}

fn sha(value: &Value) -> Observed<String> {
    value
        .as_str()
        .filter(|text| full_oid(text))
        .map(str::to_ascii_lowercase)
        .ok_or("REMOTE_OID_UNAVAILABLE")
}

fn parse_github(
    name: &str,
    branch: &str,
    number: i64,
    target_oid: String,
    time: &str,
    value: &Value,
) -> Observed<PullObservation> {
    if value["number"] != number
        || value["base"]["ref"] != branch
        || !value["base"]["repo"]["full_name"]
            .as_str()
            .is_some_and(|actual| actual.eq_ignore_ascii_case(name))
    {
        return Err("PR_TARGET_MISMATCH");
    }
    let state = match (
        value["state"].as_str(),
        value["merged"].as_bool(),
        value["draft"].as_bool(),
    ) {
        (Some("closed"), Some(true), _) => PullState::Merged,
        (Some("closed"), Some(false), _) => PullState::Closed,
        (Some("open"), Some(false), Some(true)) => PullState::Draft,
        (Some("open"), Some(false), Some(false)) => PullState::Open,
        _ => return Err("PR_STATE_UNAVAILABLE"),
    };
    Ok(PullObservation {
        source: Source::Github,
        observed_at: time.into(),
        head_oid: sha(&value["head"]["sha"])?,
        target_oid,
        merge_oid: (state == PullState::Merged)
            .then(|| sha(&value["merge_commit_sha"]))
            .transpose()?,
        state,
        ci: CiState::NotQueried,
    })
}

fn parse_forge(
    repo: &Repo,
    branch: &str,
    number: i64,
    target_oid: String,
    time: &str,
    value: &Value,
) -> Observed<PullObservation> {
    if value["number"] != number
        || value["repo_id"].as_i64() != repo.repo_id
        || value["base_branch"] != branch
    {
        return Err("PR_TARGET_MISMATCH");
    }
    let state = match value["state"].as_str() {
        Some("merged") => PullState::Merged,
        Some("closed") => PullState::Closed,
        Some("open") if value["is_draft"] == true => PullState::Draft,
        Some("open") if value["is_draft"] == false => PullState::Open,
        _ => return Err("PR_STATE_UNAVAILABLE"),
    };
    Ok(PullObservation {
        source: Source::Ironforge,
        observed_at: time.into(),
        head_oid: sha(&value["head_sha"])?,
        target_oid,
        merge_oid: (state == PullState::Merged)
            .then(|| sha(&value["merge_commit_sha"]))
            .transpose()?,
        state,
        ci: CiState::NotQueried,
    })
}

fn github_ci(name: &str, oid: &str) -> CiState {
    let checks = gh(&format!(
        "repos/{name}/commits/{oid}/check-runs?per_page=100&filter=latest"
    ));
    let statuses = gh(&format!("repos/{name}/commits/{oid}/status?per_page=100"));
    let (Ok(checks), Ok(statuses)) = (checks, statuses) else {
        return CiState::Unavailable;
    };
    let Some(runs) = checks["check_runs"].as_array() else {
        return CiState::Unavailable;
    };
    let Some(rows) = statuses["statuses"].as_array() else {
        return CiState::Unavailable;
    };
    if checks["total_count"].as_u64() != Some(runs.len() as u64)
        || statuses["total_count"].as_u64() != Some(rows.len() as u64)
        || statuses["sha"] != oid
        || runs.iter().any(|run| run["head_sha"] != oid)
    {
        return CiState::Unavailable;
    }
    let results = runs
        .iter()
        .map(|run| {
            if run["status"] != "completed" {
                CiState::Pending
            } else {
                match run["conclusion"].as_str() {
                    Some("success" | "neutral" | "skipped") => CiState::Passed,
                    Some(
                        "failure" | "cancelled" | "timed_out" | "action_required" | "stale"
                        | "startup_failure",
                    ) => CiState::Failed,
                    _ => CiState::Unavailable,
                }
            }
        })
        .chain(rows.iter().map(|row| match row["state"].as_str() {
            Some("success") => CiState::Passed,
            Some("pending") => CiState::Pending,
            Some("error" | "failure") => CiState::Failed,
            _ => CiState::Unavailable,
        }));
    fold_ci(results)
}

async fn forge_ci(client: &Client, owner: &str, name: &str, oid: &str) -> CiState {
    let route = format!(
        "repos/{}/{}/commits/{oid}/status?include_ci=true",
        collab_segment(owner),
        collab_segment(name)
    );
    let Ok(value) = client.send::<Value>(Method::GET, &route, None).await else {
        return CiState::Unavailable;
    };
    if value["sha"] != oid {
        return CiState::Unavailable;
    }
    match value["state"].as_str() {
        Some("success") if value["total_count"].as_u64().is_some_and(|count| count > 0) => {
            CiState::Passed
        }
        Some("failure" | "error") => CiState::Failed,
        Some("pending") if value["total_count"].as_u64().is_some_and(|count| count > 0) => {
            CiState::Pending
        }
        _ => CiState::Unavailable,
    }
}

fn fold_ci(results: impl Iterator<Item = CiState>) -> CiState {
    use CiState::*;
    results
        .reduce(|a, b| match (a, b) {
            (Failed, _) | (_, Failed) => Failed,
            (Unavailable, _) | (_, Unavailable) => Unavailable,
            (Pending, _) | (_, Pending) => Pending,
            _ => Passed,
        })
        .unwrap_or(Unavailable)
}

fn gh(route: &str) -> Observed<Value> {
    let mut command = Command::new("gh");
    command
        .args([
            "api",
            "--hostname",
            "github.com",
            "--method",
            "GET",
            "--",
            route,
        ])
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GH_NO_EXTENSION_UPDATE_NOTIFIER", "1")
        .env_remove("GH_DEBUG")
        .env_remove("GH_REPO");
    command_json(command).map_err(|_| "GITHUB_SOURCE_UNAVAILABLE")
}

pub(super) fn command_json(mut command: Command) -> Observed<Value> {
    const LIMIT: u64 = 8 * 1024 * 1024;
    const TIMEOUT: Duration = Duration::from_secs(8);
    let mut output = tempfile::tempfile().map_err(|_| "SOURCE_IO")?;
    command.stdin(Stdio::null()).stderr(Stdio::null());
    command.stdout(output.try_clone().map_err(|_| "SOURCE_IO")?);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn().map_err(|_| "SOURCE_UNAVAILABLE")?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return Err("SOURCE_UNAVAILABLE"),
            Ok(None)
                if Instant::now() < deadline
                    && output.metadata().is_ok_and(|info| info.len() <= LIMIT) =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                #[cfg(unix)]
                if let Some(id) =
                    rustix::process::Pid::from_raw(i32::try_from(child.id()).unwrap_or(0))
                {
                    let _ = rustix::process::kill_process_group(id, rustix::process::Signal::KILL);
                }
                let _ = child.kill();
                let _ = child.wait();
                return Err("SOURCE_DEADLINE_OR_SIZE_LIMIT");
            }
        }
    }
    use std::io::Seek;
    output.rewind().map_err(|_| "SOURCE_IO")?;
    let mut bytes = Vec::new();
    output
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "SOURCE_IO")?;
    if bytes.len() as u64 > LIMIT {
        return Err("SOURCE_SIZE_LIMIT");
    }
    serde_json::from_slice(&bytes).map_err(|_| "SOURCE_JSON_INVALID")
}
