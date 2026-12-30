use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::super::{Facts, Item, Relation, Repo, Worktree};
use super::issue;
use super::records::{full_oid, network_identity, Binding, Local};

const LOCAL_TIMEOUT: Duration = Duration::from_secs(2);
const REMOTE_TIMEOUT: Duration = Duration::from_secs(5);
const OUTPUT_LIMIT: u64 = 2 * 1024 * 1024;

pub(super) fn observe(
    repo: &Repo,
    items: &[&Item],
    local: &Local,
    selections: &BTreeMap<&str, Option<&Value>>,
    offline: bool,
    facts: &mut BTreeMap<String, Facts>,
) {
    if items.is_empty() {
        return;
    }
    let Some(binding) = local.repos.get(&repo.id) else {
        mark_unavailable(items, local, facts, "REPO_UNBOUND", offline);
        return;
    };
    let bound = match BoundRepo::open(repo, binding, offline) {
        Ok(bound) => bound,
        Err(code) => {
            mark_unavailable(items, local, facts, code, offline);
            return;
        }
    };
    let first = bound.read(items, local, offline);
    let second = bound.read(items, local, offline);
    let changed = items
        .iter()
        .copied()
        .filter(|item| first.get(&item.id) != second.get(&item.id))
        .collect::<Vec<_>>();
    let retry = bound.read(&changed, local, offline);
    for item in items {
        let Some(fact) = facts.get_mut(&item.id) else {
            continue;
        };
        let Some(reading) = second.get(&item.id) else {
            continue;
        };
        if !reading.identity_stable
            || (first.get(&item.id) != Some(reading) && retry.get(&item.id) != Some(reading))
        {
            fact.worktree = if local.worktrees.contains_key(&item.id) {
                Worktree::Unavailable
            } else {
                Worktree::Unbound
            };
            if offline {
                fact.relation = Relation::Offline;
            }
            issue(fact, "OBSERVATION_CHANGED");
            continue;
        }
        fact.worktree = reading.checkout.state;
        fact.local_oid.clone_from(&reading.checkout.oid);
        fact.remote_oid = reading.remote.oid().map(str::to_owned);
        fact.target_oid = reading.target.oid().map(str::to_owned);
        if fact.target_oid.is_none() && (!offline || item.delivery == "local") {
            issue(fact, "TARGET_UNAVAILABLE");
        }
        let candidate = selections
            .get(item.id.as_str())
            .copied()
            .flatten()
            .and_then(|selected| {
                selected
                    .get("candidate_oid")
                    .and_then(Value::as_str)
                    .filter(|oid| full_oid(oid))
            })
            .map(str::to_ascii_lowercase);
        fact.relation = bound.relation(candidate.as_deref(), &reading.remote);
        let comparison = if item.delivery == "local" {
            candidate.as_deref()
        } else {
            reading.remote.oid()
        };
        if let Some((head, reference)) = reading.checkout.oid.as_deref().zip(comparison) {
            let code = match bound.compare_commits(head, reference) {
                Relation::CandidateAhead => Some("LOCAL_HEAD_AHEAD"),
                Relation::RemoteAhead => Some("LOCAL_HEAD_BEHIND"),
                Relation::Diverged => Some("LOCAL_HEAD_DIVERGED"),
                Relation::Incomplete => Some("LOCAL_HEAD_HISTORY_INCOMPLETE"),
                _ => None,
            };
            if let Some(code) = code {
                issue(fact, code);
            }
        }
    }
}

fn mark_unavailable(
    items: &[&Item],
    local: &Local,
    facts: &mut BTreeMap<String, Facts>,
    code: &str,
    offline: bool,
) {
    for item in items {
        if let Some(fact) = facts.get_mut(&item.id) {
            if local.worktrees.contains_key(&item.id) {
                fact.worktree = Worktree::Unavailable;
            }
            if offline {
                fact.relation = Relation::Offline;
            }
            issue(fact, code);
        }
    }
}

struct BoundRepo<'a> {
    manifest: &'a Repo,
    binding: &'a Binding,
    root: PathBuf,
    common: PathBuf,
    remote_url: String,
    transport: &'static str,
}

impl<'a> BoundRepo<'a> {
    fn open(manifest: &'a Repo, binding: &'a Binding, offline: bool) -> Result<Self, &'static str> {
        let root = fs::canonicalize(&binding.root).map_err(|_| "REPO_UNAVAILABLE")?;
        let common = common_dir(&root).ok_or("REPO_UNAVAILABLE")?;
        let actual_root = git_path(&root, "--show-toplevel").or_else(|| {
            (git_text(&root, &["rev-parse", "--is-bare-repository"]).as_deref() == Some("true"))
                .then_some(common.clone())
        });
        if actual_root.as_ref() != Some(&root) {
            return Err("REPO_UNAVAILABLE");
        }
        let remote_url =
            git_text(&root, &["remote", "get-url", &binding.remote]).ok_or("REPO_UNAVAILABLE")?;
        let transport = authorized_transport(manifest, &remote_url, offline)?;
        Ok(Self {
            manifest,
            binding,
            root,
            common,
            remote_url,
            transport,
        })
    }

    fn read(&self, items: &[&Item], local: &Local, offline: bool) -> BTreeMap<String, Reading> {
        if items.is_empty() {
            return BTreeMap::new();
        }
        let identity_stable = self.identity_stable(offline);
        let refs = if offline || !identity_stable {
            None
        } else {
            self.advertised_refs(items)
        };
        let local_target =
            if offline && identity_stable && items.iter().any(|item| item.delivery == "local") {
                let revision = format!("{}^{{commit}}", self.manifest.target_ref);
                git_text(&self.root, &["rev-parse", "--verify", &revision])
                    .filter(|oid| full_oid(oid))
            } else {
                None
            };
        let identity_stable = identity_stable && (offline || self.identity_stable(offline));

        items
            .iter()
            .map(|item| {
                let branch = format!("refs/heads/{}", item.branch);
                let checkout = match local.worktrees.get(&item.id) {
                    Some(path) if identity_stable => self.checkout(path, &item.branch),
                    Some(_) => Checkout {
                        state: Worktree::Unavailable,
                        oid: None,
                    },
                    None => Checkout {
                        state: Worktree::Unbound,
                        oid: None,
                    },
                };
                let remote = if offline {
                    RefState::Offline
                } else {
                    ref_state(refs.as_ref(), &branch)
                };
                let target = if offline {
                    match &local_target {
                        Some(oid) if item.delivery == "local" => RefState::Found(oid.clone()),
                        _ => RefState::Offline,
                    }
                } else {
                    ref_state(refs.as_ref(), &self.manifest.target_ref)
                };
                (
                    item.id.clone(),
                    Reading {
                        identity_stable,
                        remote,
                        target,
                        checkout,
                    },
                )
            })
            .collect()
    }

    fn identity_stable(&self, offline: bool) -> bool {
        common_dir(&self.root).as_ref() == Some(&self.common)
            && git_text(&self.root, &["remote", "get-url", &self.binding.remote]).as_ref()
                == Some(&self.remote_url)
            && (self.transport != "file"
                || authorized_transport(self.manifest, &self.remote_url, offline) == Ok("file"))
    }

    fn advertised_refs(&self, items: &[&Item]) -> Option<BTreeMap<String, String>> {
        let mut wanted = BTreeSet::from([self.manifest.target_ref.clone()]);
        wanted.extend(
            items
                .iter()
                .map(|item| format!("refs/heads/{}", item.branch)),
        );
        let mut args = vec![
            "ls-remote",
            "--refs",
            "--upload-pack=git-upload-pack",
            "--",
            &self.binding.remote,
        ];
        args.extend(wanted.iter().map(String::as_str));
        let output = run(&self.root, &args, Some(self.transport))?;
        if !output.status.success() {
            return None;
        }
        let mut refs = BTreeMap::new();
        for line in std::str::from_utf8(&output.stdout).ok()?.lines() {
            let (oid, reference) = line.split_once('\t')?;
            if !full_oid(oid) {
                return None;
            }
            // ls-remote patterns may also match a ref-name suffix.
            if wanted.contains(reference)
                && refs.insert(reference.to_owned(), oid.to_owned()).is_some()
            {
                return None;
            }
        }
        Some(refs)
    }

    fn checkout(&self, path: &Path, branch: &str) -> Checkout {
        let unavailable = Checkout {
            state: Worktree::Unavailable,
            oid: None,
        };
        let Ok(root) = fs::canonicalize(path) else {
            return unavailable;
        };
        let Some(common) = common_dir(&root) else {
            return unavailable;
        };
        if common != self.common || git_path(&root, "--show-toplevel").as_ref() != Some(&root) {
            return Checkout {
                state: Worktree::Unrelated,
                oid: None,
            };
        }

        let Some(output) = run(
            &root,
            &[
                "status",
                "--porcelain=v2",
                "-z",
                "--branch",
                "--no-ahead-behind",
                "--untracked-files=normal",
                "--ignore-submodules=none",
            ],
            None,
        ) else {
            return unavailable;
        };
        if !output.status.success() {
            return unavailable;
        }
        let mut lines = output.stdout.split(|byte| *byte == 0);
        let Some(oid) = lines
            .next()
            .and_then(|line| line.strip_prefix(b"# branch.oid "))
            .and_then(|oid| std::str::from_utf8(oid).ok())
            .filter(|oid| full_oid(oid))
        else {
            return unavailable;
        };
        let Some(actual_branch) = lines
            .next()
            .and_then(|line| line.strip_prefix(b"# branch.head "))
        else {
            return unavailable;
        };
        if actual_branch != branch.as_bytes() {
            return Checkout {
                state: Worktree::WrongBranch,
                oid: None,
            };
        }
        let dirty = lines.any(|line| !line.is_empty() && !line.starts_with(b"# "));
        Checkout {
            state: if dirty {
                Worktree::Dirty
            } else {
                Worktree::Clean
            },
            oid: Some(oid.to_owned()),
        }
    }

    fn relation(&self, candidate: Option<&str>, remote: &RefState) -> Relation {
        let remote = match remote {
            RefState::Found(oid) => oid,
            RefState::Missing => return Relation::Missing,
            RefState::Unavailable => return Relation::Unavailable,
            RefState::Offline => return Relation::Offline,
        };
        let Some(candidate) = candidate else {
            return Relation::Unavailable;
        };
        self.compare_commits(candidate, remote)
    }

    fn compare_commits(&self, candidate: &str, remote: &str) -> Relation {
        if candidate == remote {
            return Relation::Equal;
        }
        let candidate_ahead = is_ancestor(&self.root, remote, candidate);
        if candidate_ahead == Some(true) {
            return Relation::CandidateAhead;
        }
        let remote_ahead = is_ancestor(&self.root, candidate, remote);
        if remote_ahead == Some(true) {
            return Relation::RemoteAhead;
        }
        // Two negative ancestry checks in a shallow repository cannot establish
        // divergence: the common history may be cut at a shallow boundary.
        if candidate_ahead == Some(false)
            && remote_ahead == Some(false)
            && git_text(&self.root, &["rev-parse", "--is-shallow-repository"]).as_deref()
                == Some("false")
        {
            return Relation::Diverged;
        }
        Relation::Incomplete
    }
}

#[derive(PartialEq, Eq)]
struct Reading {
    identity_stable: bool,
    remote: RefState,
    target: RefState,
    checkout: Checkout,
}

#[derive(PartialEq, Eq)]
struct Checkout {
    state: Worktree,
    oid: Option<String>,
}

#[derive(PartialEq, Eq)]
enum RefState {
    Found(String),
    Missing,
    Unavailable,
    Offline,
}

impl RefState {
    fn oid(&self) -> Option<&str> {
        match self {
            Self::Found(oid) => Some(oid),
            _ => None,
        }
    }
}

fn ref_state(map: Option<&BTreeMap<String, String>>, reference: &str) -> RefState {
    match map {
        Some(refs) => refs
            .get(reference)
            .cloned()
            .map_or(RefState::Missing, RefState::Found),
        None => RefState::Unavailable,
    }
}

fn common_dir(root: &Path) -> Option<PathBuf> {
    git_path(root, "--git-common-dir")
}

fn git_path(root: &Path, flag: &str) -> Option<PathBuf> {
    let path = git_text(root, &["rev-parse", "--path-format=absolute", flag])?;
    fs::canonicalize(path).ok()
}

fn is_ancestor(root: &Path, ancestor: &str, descendant: &str) -> Option<bool> {
    let output = run(
        root,
        &["merge-base", "--is-ancestor", ancestor, descendant],
        None,
    )?;
    match output.status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

pub(crate) fn authorized_transport(
    repo: &Repo,
    raw: &str,
    offline: bool,
) -> Result<&'static str, &'static str> {
    let identity = Path::new(&repo.identity);
    if !identity.is_absolute() {
        return network_transport(repo, raw).ok_or("REPO_IDENTITY_MISMATCH");
    }
    let configured = if raw.starts_with("file://") {
        url::Url::parse(raw)
            .ok()
            .and_then(|url| url.to_file_path().ok())
            .ok_or("REPO_IDENTITY_MISMATCH")?
    } else {
        PathBuf::from(raw)
    };
    if !configured.is_absolute() {
        return Err("REPO_IDENTITY_MISMATCH");
    }
    if offline {
        return (configured == identity)
            .then_some("file")
            .ok_or("REPO_IDENTITY_MISMATCH");
    }
    let remote = fs::canonicalize(configured).map_err(|_| "REPO_UNAVAILABLE")?;
    if remote != identity {
        return Err("REPO_IDENTITY_MISMATCH");
    }
    (git_text(&remote, &["rev-parse", "--is-bare-repository"]).as_deref() == Some("true")
        && common_dir(&remote).as_ref() == Some(&remote))
    .then_some("file")
    .ok_or("REPO_UNAVAILABLE")
}

fn network_transport(repo: &Repo, raw: &str) -> Option<&'static str> {
    let ironforge = repo.kind == "ironforge";
    let (expected_host, expected_path) = repo.identity.split_once('/')?;
    let explicit_url = raw.contains("://");
    let (transport, authority, mut path) = if explicit_url {
        let url = url::Url::parse(raw).ok()?;
        let transport = match url.scheme() {
            "http" => "http",
            "https" => "https",
            "ssh" => "ssh",
            _ => return None,
        };
        if url.query().is_some() || url.fragment().is_some() {
            return None;
        }
        let mut authority = url.host_str()?.to_ascii_lowercase();
        if let Some(port) = url.port() {
            authority.push(':');
            authority.push_str(&port.to_string());
        } else if let Some(port) = url.port_or_known_default() {
            let with_port = format!("{authority}:{port}");
            if expected_host.eq_ignore_ascii_case(&with_port) {
                authority = with_port;
            }
        }
        (
            transport,
            authority,
            url.path().trim_matches('/').to_owned(),
        )
    } else {
        let (authority, path) = match raw.split_once("]:") {
            Some((authority, path)) => (&raw[..authority.len() + 1], path),
            None => raw.split_once(':')?,
        };
        let host = authority.rsplit('@').next()?;
        (
            "ssh",
            host.to_ascii_lowercase(),
            path.trim_matches('/').to_owned(),
        )
    };
    // IronForge serves Smart HTTP at both PREFIX/OWNER/REPO and
    // PREFIX/git/OWNER/REPO. Only strip the transport segment at that boundary.
    let stripped = path.strip_suffix(".git").unwrap_or(&path);
    if ironforge && matches!(transport, "http" | "https") && stripped != expected_path {
        let mut parts = stripped.rsplitn(3, '/');
        let (repo, owner, prefix) = (parts.next()?, parts.next()?, parts.next()?);
        path = if prefix == "git" {
            format!("{owner}/{repo}")
        } else {
            format!("{}/{owner}/{repo}", prefix.strip_suffix("/git")?)
        };
    } else {
        path.truncate(stripped.len());
    }
    let observed = format!("{authority}/{path}");
    (network_identity(&observed, ironforge)
        && expected_host.eq_ignore_ascii_case(&authority)
        && expected_path == path)
        .then_some(transport)
}

fn git_text(root: &Path, args: &[&str]) -> Option<String> {
    let output = run(root, args, None)?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let text = text.strip_suffix('\n')?.trim_end_matches('\r');
    (!text.is_empty() && !text.chars().any(char::is_control)).then(|| text.to_owned())
}

struct GitOutput {
    status: ExitStatus,
    stdout: Vec<u8>,
}

fn run(root: &Path, args: &[&str], transport: Option<&str>) -> Option<GitOutput> {
    let timeout = if transport.is_some() {
        REMOTE_TIMEOUT
    } else {
        LOCAL_TIMEOUT
    };
    let deadline = Instant::now() + timeout;
    let mut command = Command::new("git");
    for (key, _) in std::env::vars_os() {
        // Repository-selection, object stores, commands and configuration
        // supplied through the environment must not override local.json.
        if key.to_str().is_some_and(|key| key.starts_with("GIT_")) {
            command.env_remove(key);
        }
    }
    command
        .current_dir(root)
        .env("LC_ALL", "C")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_GRAFT_FILE", if cfg!(windows) { "NUL" } else { "/dev/null" })
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS_REQUIRE", "never")
        .env("GCM_INTERACTIVE", "never")
        .env("GIT_ALLOW_PROTOCOL", transport.unwrap_or(""))
        .env("GIT_PROTOCOL_FROM_USER", "0")
        .env("GIT_SSH_COMMAND", "ssh -oBatchMode=yes -oStrictHostKeyChecking=yes -oUpdateHostKeys=no -oAddKeysToAgent=no -oControlMaster=no -oControlPath=none")
        .args([
            "--no-pager",
            "-c", "core.fsmonitor=false",
            "-c", "core.untrackedCache=false",
            "-c", "maintenance.auto=false",
            "-c", "gc.auto=0",
            "-c", "http.followRedirects=false",
            // Git may call the helper to store or erase credentials after a read.
            "-c", "credential.helper=",
            "-c", "credential.interactive=false",
        ])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn().ok()?;
    let Some(stdout) = child.stdout.take() else {
        stop(&mut child);
        return None;
    };
    let (send, received) = mpsc::sync_channel(1);
    if thread::Builder::new()
        .spawn(move || {
            let mut buffer = Vec::new();
            let result = stdout.take(OUTPUT_LIMIT + 1).read_to_end(&mut buffer);
            let _ = send.send(
                result
                    .ok()
                    .filter(|size| (*size as u64) <= OUTPUT_LIMIT)
                    .map(|_| buffer),
            );
        })
        .is_err()
    {
        stop(&mut child);
        return None;
    }
    let Ok(Some(stdout)) =
        received.recv_timeout(deadline.saturating_duration_since(Instant::now()))
    else {
        stop(&mut child);
        return None;
    };
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(status)) => return Some(GitOutput { status, stdout }),
            Ok(None) => thread::sleep(Duration::from_millis(5)),
            Err(_) => break,
        }
    }
    stop(&mut child);
    None
}

fn stop(child: &mut std::process::Child) {
    #[cfg(unix)]
    if let Some(pid) = rustix::process::Pid::from_raw(i32::try_from(child.id()).unwrap_or(0)) {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}
