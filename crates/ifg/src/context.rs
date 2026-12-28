//! Host context resolution (design doc §5.2).
//!
//! Priority: `--host` > `IRONFORGE_URL` + `IRONFORGE_PAT` > git remote
//! inference (must match a configured host) > `default_host`.
//! `IRONFORGE_PAT` without `IRONFORGE_URL` binds the token to whichever host
//! is resolved; `IRONFORGE_URL` without `IRONFORGE_PAT` takes the token from
//! the config entry of that host. With both set, nothing is read from the
//! stored config (env-only credentials).

use std::path::PathBuf;

use ifg_client::Secret;

use crate::config::{self, Config};
use crate::git;

/// The host a command talks to.
#[derive(Debug, Clone)]
pub struct ResolvedHost {
    /// Config key, when the host is (or became) a configured one.
    pub name: Option<String>,
    pub url: String,
    pub token: Option<Secret>,
}

pub fn env_url() -> Option<String> {
    std::env::var("IRONFORGE_URL")
        .ok()
        .filter(|value| !value.is_empty())
}

pub fn env_pat() -> Option<String> {
    std::env::var("IRONFORGE_PAT")
        .ok()
        .filter(|value| !value.is_empty())
}

/// Both `IRONFORGE_URL` and `IRONFORGE_PAT` are set. The credential then comes
/// from the environment alone: the stored config is not read (see
/// `config::load`).
pub fn env_credentials_active() -> bool {
    env_url().is_some() && env_pat().is_some()
}

/// Where the hosts `auth status` lists come from: the label (`env`,
/// `config-dir` or `default`) and the config directory when a file is read.
pub fn credential_source() -> (&'static str, Option<PathBuf>) {
    if env_credentials_active() {
        ("env", None)
    } else if let Some(dir) = crate::config::config_dir_override() {
        ("config-dir", Some(dir))
    } else {
        ("default", crate::config::config_dir())
    }
}

pub fn is_url(value: &str) -> bool {
    value.starts_with("http://") || value.starts_with("https://")
}

fn normalize_url(url: &str) -> String {
    url.trim().trim_end_matches('/').to_string()
}

/// Resolve the host for a command that needs one (everything but
/// `auth login`/`auth logout`, which manage the config directly).
///
/// A full remote URL given as the command's positional target (or via `-R`)
/// names the instance outright: when nothing configured matches it the call
/// fails instead of quietly talking to another host, and a conflicting
/// `--host`/`IRONFORGE_URL` is an error rather than a silent switch.
pub fn resolve_host(
    host_arg: Option<&str>,
    repo_arg: Option<&str>,
    target_arg: Option<&str>,
    config: &Config,
) -> Result<ResolvedHost, crate::error::AppError> {
    let pull = target_arg.and_then(crate::cmd::pr::resolve::parse_pull_url);
    resolve_host_with_link(
        host_arg,
        repo_arg,
        target_arg,
        pull.as_ref()
            .map(|pull| (pull.base_url.as_str(), "pull request")),
        config,
    )
}

/// An Issue URL is interpreted only by Issue commands. A Git remote can also
/// end in `/issues/NUMBER` when it has a numeric repository under owner issues.
pub(crate) fn resolve_issue_host(
    host_arg: Option<&str>,
    repo_arg: Option<&str>,
    issue_base: Option<&str>,
    config: &Config,
) -> Result<ResolvedHost, crate::error::AppError> {
    resolve_host_with_link(
        host_arg,
        repo_arg,
        None,
        issue_base.map(|base| (base, "issue")),
        config,
    )
}

fn resolve_host_with_link(
    host_arg: Option<&str>,
    repo_arg: Option<&str>,
    target_arg: Option<&str>,
    link: Option<(&str, &str)>,
    config: &Config,
) -> Result<ResolvedHost, crate::error::AppError> {
    let env_pat = env_pat().map(Secret::new);

    // The positional target wins over `-R`: `ifg repo view <URL> -R other`
    // is a contradiction the caller should not have to reason about.
    let explicit = target_arg
        .and_then(git::parse_remote_url)
        .or_else(|| repo_arg.and_then(git::parse_remote_url));

    // 1. --host: a name from the config or a raw URL.
    if let Some(host_arg) = host_arg {
        if is_url(host_arg) {
            let url = normalize_url(host_arg);
            reject_host_mismatch(explicit.as_ref(), &url)?;
            reject_link_mismatch(link, &url)?;
            let token = env_pat.or_else(|| token_from_url(config, &url));
            return Ok(ResolvedHost {
                name: config::host_key_for_url(&url),
                url,
                token,
            });
        }
        let entry = config.hosts.get(host_arg).ok_or_else(|| {
            if env_credentials_active() {
                return crate::error::AppError::Usage(format!(
                    "--host {host_arg}: IRONFORGE_URL and IRONFORGE_PAT are set, so the stored \
                     hosts are not read; pass --host <URL> or unset them"
                ));
            }
            crate::error::AppError::Other(format!(
                "unknown host '{host_arg}'; configured: {}. Use `ifg auth login --host <url>`.",
                configured_names(config)
            ))
        })?;
        reject_host_mismatch(explicit.as_ref(), &entry.url)?;
        reject_link_mismatch(link, &entry.url)?;
        let resolved = ResolvedHost {
            name: Some(host_arg.to_string()),
            url: entry.url.clone(),
            token: env_pat.or_else(|| entry.token.clone().map(Secret::new)),
        };
        return Ok(resolved);
    }

    // 1b. A full Issue or PR URL decides the instance the same way.
    if let Some((base, kind)) = link {
        if let Some(env_url) = env_url() {
            let url = normalize_url(&env_url);
            if !config::same_base_url(base, &url) {
                return Err(crate::error::AppError::Usage(format!(
                    "IRONFORGE_URL does not match the target {kind} URL at {base}; \
                     unset it or pass a matching --host"
                )));
            }
            let token = env_pat.or_else(|| token_from_url(config, &url));
            return Ok(ResolvedHost {
                name: config::host_key_for_url(&url),
                url,
                token,
            });
        }
        if let Some(resolved) = from_configured_link(config, base, kind, env_pat.clone())? {
            return Ok(resolved);
        }
        return Err(crate::error::AppError::Other(format!(
            "no configured host matches {base}; run `ifg auth login --host <API URL>` for this instance"
        )));
    }

    // 2. An explicit repository URL decides the instance. Nothing else may
    //    stand in for it: a URL on B must never be served by A's host or A's
    //    token.
    if let Some(remote) = &explicit {
        if let Some(env_url) = env_url() {
            let url = normalize_url(&env_url);
            reject_host_mismatch(Some(remote), &url).map_err(|_| {
                crate::error::AppError::Usage(format!(
                    "IRONFORGE_URL does not match the target repository at {}; \
                     unset it or pass a matching --host",
                    remote.server_address()
                ))
            })?;
            let token = env_pat.or_else(|| token_from_url(config, &url));
            return Ok(ResolvedHost {
                name: config::host_key_for_url(&url),
                url,
                token,
            });
        }
        if let Some(resolved) = from_configured_host(config, remote, env_pat.clone())? {
            return Ok(resolved);
        }
        return Err(crate::error::AppError::Other(format!(
            "no configured host matches {}; run `ifg auth login --host <API URL>` for this instance",
            remote.server_address()
        )));
    }

    // 3. IRONFORGE_URL (+ optional IRONFORGE_PAT).
    if let Some(env_url) = env_url() {
        let url = normalize_url(&env_url);
        let token = env_pat.or_else(|| token_from_url(config, &url));
        return Ok(ResolvedHost {
            name: config::host_key_for_url(&url),
            url,
            token,
        });
    }

    if let Some(default) = git::default_repo()
        .as_deref()
        .and_then(git::parse_remote_url)
    {
        if let Some(resolved) = from_configured_host(config, &default, env_pat.clone())? {
            return Ok(resolved);
        }
    }
    // 4. Git remote inference: the remote's host must be a configured one.
    for (_, remote) in git::git_remotes() {
        if let Some(resolved) = from_configured_host(config, &remote, env_pat.clone())? {
            return Ok(resolved);
        }
    }

    // 5. default_host.
    if let Some(default) = &config.default_host {
        if let Some(entry) = config.hosts.get(default) {
            return Ok(ResolvedHost {
                name: Some(default.clone()),
                url: entry.url.clone(),
                token: env_pat.or_else(|| entry.token.clone().map(Secret::new)),
            });
        }
    }

    Err(crate::error::AppError::Other(
        "no IronForge host configured. Set --host, IRONFORGE_URL, or run \
         `ifg auth login --host <url>`."
            .into(),
    ))
}

/// Reject a host selection that contradicts an explicit repository URL.
fn reject_host_mismatch(
    remote: Option<&git::Remote>,
    url: &str,
) -> Result<(), crate::error::AppError> {
    let Some(remote) = remote else {
        return Ok(());
    };
    if remote_matches_url(remote, url) {
        return Ok(());
    }
    Err(crate::error::AppError::Usage(format!(
        "the selected host does not match the target repository at {}; pass a matching --host",
        remote.server_address()
    )))
}

fn reject_link_mismatch(
    link: Option<(&str, &str)>,
    url: &str,
) -> Result<(), crate::error::AppError> {
    let Some((base, kind)) = link else {
        return Ok(());
    };
    if config::same_base_url(base, url) {
        return Ok(());
    }
    Err(crate::error::AppError::Usage(format!(
        "the selected host does not match the target {kind} URL at {base}; pass a matching --host"
    )))
}

fn from_configured_link(
    config: &Config,
    base: &str,
    kind: &str,
    env_pat: Option<Secret>,
) -> Result<Option<ResolvedHost>, crate::error::AppError> {
    let mut matches = config
        .hosts
        .iter()
        .filter(|(_, entry)| config::same_base_url(base, &entry.url));
    let Some((name, entry)) = matches.next() else {
        return Ok(None);
    };
    if matches.next().is_some() {
        return Err(crate::error::AppError::Other(format!(
            "multiple configured hosts match {kind} URL {base}; select one with --host"
        )));
    }
    Ok(Some(ResolvedHost {
        name: Some(name.clone()),
        url: entry.url.clone(),
        token: env_pat.or_else(|| entry.token.clone().map(Secret::new)),
    }))
}

fn from_configured_host(
    config: &Config,
    remote: &git::Remote,
    env_pat: Option<Secret>,
) -> Result<Option<ResolvedHost>, crate::error::AppError> {
    let mut matches = config
        .hosts
        .iter()
        .filter(|(_, entry)| remote_matches_url(remote, &entry.url));
    let Some((name, entry)) = matches.next() else {
        return Ok(None);
    };
    if matches.next().is_some() {
        return Err(crate::error::AppError::Other(format!(
            "multiple configured hosts match remote {}; select one with --host",
            remote.server_address()
        )));
    }
    Ok(Some(ResolvedHost {
        name: Some(name.clone()),
        url: entry.url.clone(),
        token: env_pat.or_else(|| entry.token.clone().map(Secret::new)),
    }))
}

pub(crate) fn remote_matches_url(remote: &git::Remote, entry_url: &str) -> bool {
    let authority = match &remote.server {
        git::RemoteServer::Http(base) => return config::same_base_url(base, entry_url),
        git::RemoteServer::Ssh(authority) => authority,
    };
    let Ok(ssh) = url::Url::parse(&format!("ssh://{authority}")) else {
        return false;
    };
    let Ok(api) = url::Url::parse(entry_url) else {
        return false;
    };
    match (ssh.host_str(), api.host_str()) {
        (Some(ssh), Some(api)) => ssh.eq_ignore_ascii_case(api),
        _ => false,
    }
}

fn token_from_url(config: &Config, url: &str) -> Option<Secret> {
    let key = config::host_key_for_url(url)?;
    config
        .hosts
        .get(&key)
        .filter(|entry| config::same_base_url(&entry.url, url))
        .and_then(|entry| entry.token.clone())
        .map(Secret::new)
}

fn configured_names(config: &Config) -> String {
    if config.hosts.is_empty() {
        "(none)".to_string()
    } else {
        config.hosts.keys().cloned().collect::<Vec<_>>().join(", ")
    }
}

/// The repository a command operates on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoContext {
    pub owner: String,
    pub name: String,
}

impl std::fmt::Display for RepoContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.owner, self.name)
    }
}

/// Resolve the repository context: `-R OWNER/NAME` (or a full remote URL),
/// else the first git remote (origin first) whose host matches the resolved
/// host (design doc §5.2).
pub fn resolve_repo(
    repo_arg: Option<&str>,
    resolved_host: &ResolvedHost,
) -> Result<RepoContext, crate::error::AppError> {
    if let Some(repo_arg) = repo_arg {
        if let Some(remote) = git::parse_remote_url(repo_arg) {
            reject_host_mismatch(Some(&remote), &resolved_host.url)?;
            validate_repo_component(&remote.owner, "owner")?;
            validate_repo_component(&remote.name, "repository name")?;
            return Ok(RepoContext {
                owner: remote.owner,
                name: remote.name,
            });
        }
        if repo_arg.contains("://") {
            return Err(crate::error::AppError::Usage(
                "invalid IronForge repository URL; expected https://host[/base]/git/OWNER/NAME \
                 or an SSH remote"
                    .into(),
            ));
        }
        let Some((owner, name)) = repo_arg.split_once('/') else {
            return Err(crate::error::AppError::Usage(format!(
                "expected OWNER/NAME, got '{repo_arg}'"
            )));
        };
        if owner.is_empty() || name.is_empty() {
            return Err(crate::error::AppError::Usage(format!(
                "expected OWNER/NAME, got '{repo_arg}'"
            )));
        }
        validate_repo_component(owner, "owner")?;
        validate_repo_component(name, "repository name")?;
        return Ok(RepoContext {
            owner: owner.to_string(),
            name: name.to_string(),
        });
    }

    if let Some(default) = crate::git::default_repo() {
        return resolve_repo(Some(&default), resolved_host);
    }

    for (_, remote) in crate::git::git_remotes() {
        if remote_matches_url(&remote, &resolved_host.url) {
            return Ok(RepoContext {
                owner: remote.owner,
                name: remote.name,
            });
        }
    }
    Err(crate::error::AppError::Usage(
        "no repository context: pass -R OWNER/NAME or run inside a git clone".into(),
    ))
}

/// A repository name that would change the request route is not a name: `/`,
/// `\`, `?` and `#` end or split the path, and `.`/`..` are normalized away by
/// the URL parser. Rejecting them here turns a silent route escape into a
/// usage error; `repo_path` still encodes the segments as a second layer.
fn validate_repo_component(value: &str, label: &str) -> Result<(), crate::error::AppError> {
    let invalid = value.is_empty()
        || matches!(value, "." | "..")
        || value.contains(['/', '\\', '?', '#', '\0']);
    if invalid {
        return Err(crate::error::AppError::Usage(format!(
            "invalid {label} '{value}': / \\ ? # and dot segments are not allowed"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_ports_match_api_hosts_but_http_ports_remain_distinct() {
        let ssh = git::parse_remote_url("ssh://git@forge.example.com:2222/alice/demo.git").unwrap();
        assert!(remote_matches_url(&ssh, "https://forge.example.com:8443"));
        let scp = git::parse_remote_url("git@forge.example.com:alice/demo.git").unwrap();
        assert!(remote_matches_url(&scp, "https://forge.example.com:8443"));
        let http =
            git::parse_remote_url("https://forge.example.com:8443/git/alice/demo.git").unwrap();
        assert!(!remote_matches_url(&http, "https://forge.example.com:9443"));
        assert!(remote_matches_url(&http, "https://forge.example.com:8443"));
    }

    #[test]
    fn ssh_host_inference_rejects_ambiguous_configurations() {
        let mut config = Config::default();
        config.hosts.insert(
            "one".into(),
            crate::config::HostEntry::new("https://forge.example.com:8443"),
        );
        let ssh = git::parse_remote_url("ssh://git@forge.example.com:2222/alice/demo.git").unwrap();
        assert_eq!(
            from_configured_host(&config, &ssh, None)
                .unwrap()
                .unwrap()
                .name
                .as_deref(),
            Some("one")
        );
        config.hosts.insert(
            "two".into(),
            crate::config::HostEntry::new("https://forge.example.com:9443"),
        );
        assert!(from_configured_host(&config, &ssh, None)
            .unwrap_err()
            .to_string()
            .contains("--host"));
    }

    #[test]
    fn explicit_ssh_and_scp_repository_urls_are_parsed() {
        let host = ResolvedHost {
            name: None,
            url: "https://forge.example.com".into(),
            token: None,
        };
        for input in [
            "ssh://git@forge.example.com:2222/alice/demo.git",
            "git@forge.example.com:alice/demo.git",
        ] {
            let repo = resolve_repo(Some(input), &host).unwrap();
            assert_eq!(repo.owner, "alice");
            assert_eq!(repo.name, "demo");
        }
    }

    fn config_with(entries: &[(&str, &str)]) -> Config {
        let mut config = Config::default();
        for (name, url) in entries {
            config.hosts.insert(
                (*name).into(),
                crate::config::HostEntry {
                    url: (*url).into(),
                    user: Some("alice".into()),
                    validated_repo: None,
                    token: Some(format!("ifp_{name}")),
                    git_protocol: None,
                    keyring_slot: None,
                    credential: None,
                },
            );
        }
        config
    }

    #[test]
    fn explicit_repository_url_decides_the_host() {
        let config = config_with(&[
            ("a", "https://a.example.com"),
            ("b", "https://b.example.com"),
        ]);
        let resolved = resolve_host(
            None,
            None,
            Some("https://b.example.com/git/alice/demo.git"),
            &config,
        )
        .unwrap();
        assert_eq!(resolved.url, "https://b.example.com");
        assert_eq!(resolved.name.as_deref(), Some("b"));
        // Never hand out another instance's credential.
        assert_eq!(
            resolved.token.as_ref().map(|token| token.expose()),
            Some("ifp_b")
        );
    }

    #[test]
    fn repo_flag_url_also_decides_the_host() {
        let config = config_with(&[
            ("a", "https://a.example.com"),
            ("b", "https://b.example.com"),
        ]);
        let resolved = resolve_host(
            None,
            Some("https://b.example.com/git/alice/demo.git"),
            None,
            &config,
        )
        .unwrap();
        assert_eq!(resolved.name.as_deref(), Some("b"));
    }

    #[test]
    fn unconfigured_target_host_fails_instead_of_falling_back() {
        let mut config = config_with(&[("a", "https://a.example.com")]);
        config.default_host = Some("a".into());
        // Old behaviour: silently resolved to `a` and operated on the wrong
        // instance.
        let error = resolve_host(
            None,
            None,
            Some("https://b.example.com/git/alice/demo.git"),
            &config,
        )
        .expect_err("must not fall back to another instance");
        assert!(error.to_string().contains("b.example.com"));
    }

    #[test]
    fn conflicting_host_selection_is_rejected() {
        let config = config_with(&[
            ("a", "https://a.example.com"),
            ("b", "https://b.example.com"),
        ]);
        // `--host a` while the target URL is on b: refuse rather than send b's
        // request to a.
        let error = resolve_host(
            Some("a"),
            None,
            Some("https://b.example.com/git/alice/demo.git"),
            &config,
        )
        .expect_err("a conflicting --host must not be used");
        assert!(error.to_string().contains("b.example.com"), "{error}");
    }

    #[test]
    fn ssh_target_matches_the_api_host_across_ports() {
        let config = config_with(&[("b", "https://b.example.com:8443")]);
        let resolved = resolve_host(
            None,
            None,
            Some("ssh://git@b.example.com:2222/alice/demo.git"),
            &config,
        )
        .unwrap();
        assert_eq!(resolved.name.as_deref(), Some("b"));
    }

    #[test]
    fn route_changing_repository_names_are_rejected() {
        let host = ResolvedHost {
            name: None,
            url: "https://forge.example.com".into(),
            token: None,
        };
        for input in [
            "../users",
            "a/../../users",
            "a/b?per_page=1",
            "a/b#frag",
            "a/..",
            "a/.",
            "a/b\\c",
        ] {
            let error =
                resolve_repo(Some(input), &host).expect_err(&format!("{input:?} must be rejected"));
            assert_eq!(error.exit_code(), crate::error::EXIT_USAGE, "{input:?}");
        }
        // Ordinary names, including dots and dashes, still resolve.
        for (input, owner, name) in [
            ("alice/demo", "alice", "demo"),
            ("a.b/c-d_e", "a.b", "c-d_e"),
        ] {
            let repo = resolve_repo(Some(input), &host).unwrap();
            assert_eq!((repo.owner.as_str(), repo.name.as_str()), (owner, name));
        }
    }
}
