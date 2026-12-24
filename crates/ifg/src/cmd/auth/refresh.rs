//! `ifg auth refresh` — re-authorize an existing host/account without
//! breaking the old credential when anything fails.
//!
//! It is deliberately a re-authorization, not a token refresh: it never asks
//! the server to exchange a refresh token, never calls the SSO provider, and
//! never revokes the old token. The new token must prove the same account,
//! instance, scopes and repository/branch restriction before the local switch
//! is made atomically.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use ifg_client::{Client, CredentialInfo, Secret};

use crate::cli::Cli;
use crate::cmd::auth::credential::{self, MetadataProbe};
use crate::config::{self, Config, CredentialRecord, HostEntry};
use crate::context;
use crate::error::AppError;
use crate::output;

struct Target {
    config: Config,
    host_key: String,
    url: String,
    /// `None` = active host entry; `Some(name)` = that saved account entry.
    saved_account: Option<String>,
    entry: HostEntry,
    expected_username: String,
}

#[derive(Debug)]
struct Profile {
    user_id: i64,
    username: String,
    scopes: Vec<String>,
    repo_restricted: bool,
    repos: Vec<String>,
    ref_restricted: bool,
    refs: Vec<String>,
    validated_repo: Option<String>,
}

fn usage(message: impl ToString) -> AppError {
    AppError::Usage(message.to_string())
}

fn auth_error(message: impl ToString) -> AppError {
    AppError::Auth(message.to_string())
}

fn select_target(cli: &Cli, user_arg: Option<&str>) -> Result<Target, AppError> {
    if context::env_pat().is_some() {
        return Err(usage(
            "IRONFORGE_PAT is set; `auth refresh` will not write or override environment credentials. Unset it or update the environment value directly",
        ));
    }
    let config = config::load_stored()?;
    if config.hosts.is_empty() {
        return Err(auth_error(
            "no hosts configured; `auth refresh` re-authorizes an existing login (use `ifg auth login` to add a host)",
        ));
    }
    let host_key = if let Some(host_arg) = cli.host.as_deref() {
        if context::is_url(host_arg) {
            let normalized = host_arg.trim().trim_end_matches('/');
            let key = config::host_key_for_url(normalized)
                .ok_or_else(|| usage(format!("invalid host URL: {host_arg}")))?;
            match config.hosts.get(&key) {
                Some(entry) if config::same_base_url(&entry.url, normalized) => key,
                _ => {
                    return Err(auth_error(format!(
                        "no configured host matches {normalized}; `auth refresh` only refreshes existing credentials"
                    )));
                }
            }
        } else {
            if !config.hosts.contains_key(host_arg) {
                return Err(auth_error(format!(
                    "unknown host '{host_arg}'; configured: {}",
                    config.hosts.keys().cloned().collect::<Vec<_>>().join(", ")
                )));
            }
            host_arg.to_string()
        }
    } else if let Some(env_url) = context::env_url() {
        let matches: Vec<&String> = config
            .hosts
            .iter()
            .filter(|(_, entry)| config::same_base_url(&entry.url, &env_url))
            .map(|(name, _)| name)
            .collect();
        match matches.as_slice() {
            [one] => (*one).clone(),
            [] => {
                return Err(auth_error(format!(
                    "IRONFORGE_URL {} does not match a configured host; pass --host or unset IRONFORGE_URL",
                    env_url.trim()
                )));
            }
            _ => {
                return Err(usage(
                    "several configured hosts match IRONFORGE_URL; pass --host",
                ));
            }
        }
    } else if config.hosts.len() == 1 {
        config.hosts.keys().next().cloned().unwrap_or_default()
    } else if let Some(default) = config.default_host.as_deref() {
        if config.hosts.contains_key(default) {
            default.to_string()
        } else {
            return Err(usage(
                "several hosts configured and default_host is not configured; pass --host",
            ));
        }
    } else {
        return Err(usage(format!(
            "several hosts configured; pass --host. Configured: {}",
            config.hosts.keys().cloned().collect::<Vec<_>>().join(", ")
        )));
    };
    let url = config.hosts[&host_key].url.clone();
    let active = config.hosts[&host_key].clone();
    let active_username = active
        .user
        .clone()
        .or_else(|| active.credential.as_ref().and_then(|c| c.username.clone()));

    let (entry, saved_account, expected_username) = match user_arg {
        Some(requested) => {
            if active_username.as_deref() == Some(requested) {
                (
                    active.clone(),
                    None,
                    active_username.clone().unwrap_or_default(),
                )
            } else if let Some(saved) = config
                .accounts
                .get(&host_key)
                .and_then(|accounts| accounts.get(requested))
            {
                (
                    saved.clone(),
                    Some(requested.to_string()),
                    requested.to_string(),
                )
            } else {
                let mut known: Vec<String> = config
                    .accounts
                    .get(&host_key)
                    .map(|accounts| accounts.keys().cloned().collect())
                    .unwrap_or_default();
                if let Some(username) = &active_username {
                    known.insert(0, format!("{username} (active)"));
                }
                return Err(auth_error(format!(
                    "unknown saved account '{requested}' on host '{host_key}'; choose one of: {}",
                    if known.is_empty() {
                        "(none)".to_string()
                    } else {
                        known.join(", ")
                    }
                )));
            }
        }
        None => {
            let expected = active_username.clone().ok_or_else(|| {
                auth_error(format!(
                    "cannot verify which account the existing credential on '{host_key}' belongs to (legacy config without account metadata); use `ifg auth login --with-token` to replace it explicitly"
                ))
            })?;
            (active.clone(), None, expected)
        }
    };
    if entry.token.is_none() {
        return Err(auth_error(format!(
            "no token is stored for {}{}; run `ifg auth login` first",
            host_key,
            saved_account
                .as_deref()
                .map(|user| format!(" account '{user}'"))
                .unwrap_or_default()
        )));
    }
    Ok(Target {
        config,
        host_key,
        url,
        saved_account,
        entry,
        expected_username,
    })
}

fn profile_from_info(info: &CredentialInfo, expected: &str) -> Result<Profile, String> {
    if info.kind != "personal_access_token" {
        return Err(format!(
            "the existing credential on this host is a {} credential, not a personal access token with metadata; refresh cannot verify its constraints",
            info.kind
        ));
    }
    let token = info.token.as_ref().ok_or_else(|| {
        "the server returned no token metadata for the existing credential".to_string()
    })?;
    if info.username != expected {
        return Err(format!(
            "stored account '{expected}' disagrees with server metadata '{user}'; refusing to refresh",
            user = info.username
        ));
    }
    Ok(Profile {
        user_id: info.user_id,
        username: info.username.clone(),
        scopes: token.scopes.clone(),
        repo_restricted: token.repos.is_some(),
        repos: token.repos.clone().unwrap_or_default(),
        ref_restricted: token.refs.is_some(),
        refs: token.refs.clone().unwrap_or_default(),
        validated_repo: None,
    })
}

fn profile_from_record(record: &CredentialRecord, expected: &str) -> Result<Profile, String> {
    if record.kind != "personal_access_token" {
        return Err("the recorded credential is not a personal access token".into());
    }
    let username = record
        .username
        .clone()
        .unwrap_or_else(|| expected.to_string());
    if username != expected {
        return Err(format!(
            "stored account '{expected}' disagrees with recorded metadata '{username}'"
        ));
    }
    let scopes = record
        .scopes
        .clone()
        .ok_or_else(|| "recorded credential has no scopes".to_string())?;
    let repo_restricted = record
        .repo_restricted
        .ok_or_else(|| "recorded credential has no repository restriction".to_string())?;
    let ref_restricted = record
        .ref_restricted
        .ok_or_else(|| "recorded credential has no branch restriction".to_string())?;
    Ok(Profile {
        user_id: record.user_id.ok_or_else(|| "stored metadata lacks a stable account ID. Sign in again with ifg auth login --with-token".to_string())?,
        username,
        scopes,
        repo_restricted,
        repos: record.repos.clone().unwrap_or_default(),
        ref_restricted,
        refs: record.refs.clone().unwrap_or_default(),
        validated_repo: None,
    })
}

fn fingerprint_matches(record: &CredentialRecord, token: &str) -> bool {
    record
        .token_sha256
        .as_deref()
        .is_some_and(|expected| expected == credential::token_fingerprint(token))
}

async fn old_profile(target: &Target) -> Result<Profile, AppError> {
    let old_token = target
        .entry
        .token
        .as_deref()
        .ok_or_else(|| auth_error("no stored token to refresh"))?;
    let client = Client::builder(&target.url)
        .user_agent(crate::cmd::user_agent())
        .token(Secret::new(old_token.to_string()))
        .max_retries(0)
        .build()?;
    let probe = credential::fetch(&client).await;
    let mut profile = match probe {
        MetadataProbe::Ready(info) if info.state == "active" || info.state == "expired" => {
            // An expired token's metadata is still trustworthy for constraints.
            profile_from_info(&info, &target.expected_username).map_err(auth_error)?
        }
        MetadataProbe::Ready(info) => {
            return Err(auth_error(format!(
                "the existing credential is in state '{}'; cannot verify its constraints, use `ifg auth login --with-token` to replace it explicitly",
                info.state
            )));
        }
        _ => {
            // Live metadata is unavailable on old servers or after a 401.
            // Fall back to metadata the same token recorded earlier.
            match &target.entry.credential {
                Some(record) if fingerprint_matches(record, old_token) => {
                    profile_from_record(record, &target.expected_username).map_err(auth_error)?
                }
                _ => {
                    return Err(auth_error(
                        "cannot verify the existing credential's scopes and restrictions (old config, old server, or revoked token without recorded metadata); use `ifg auth login --with-token` to replace it explicitly (nothing was changed)",
                    ));
                }
            }
        }
    };
    profile.validated_repo = target.entry.validated_repo.clone();
    Ok(profile)
}

fn sorted(values: &[String]) -> Vec<String> {
    let mut values = values.to_vec();
    values.sort();
    values.dedup();
    values
}

fn scope_list(values: &[String]) -> String {
    sorted(values).join(", ")
}

struct NewInfo {
    username: String,
    scopes: Vec<String>,
    repos: Option<Vec<String>>,
    refs: Option<Vec<String>>,
    expires_at: Option<String>,
    record: CredentialRecord,
}

fn validation_error(error: ifg_client::Error) -> AppError {
    auth_error(format!(
        "the new credential could not be validated by the server: {error}"
    ))
}

async fn validate_new(url: &str, token: &str, profile: &Profile) -> Result<NewInfo, AppError> {
    let client = Client::builder(url)
        .user_agent(crate::cmd::user_agent())
        .token(Secret::new(token.to_string()))
        .max_retries(0)
        .build()?;
    let info = client
        .users()
        .credential()
        .await
        .map_err(validation_error)?;
    if info.state != "active" {
        return Err(auth_error(format!(
            "the new credential is in state '{}', not active",
            info.state
        )));
    }
    if info.kind != "personal_access_token" {
        return Err(auth_error(format!(
            "the new credential is a {} credential; refresh requires a personal access token with scope and restriction metadata",
            info.kind
        )));
    }
    let token_info = info.token.as_ref().ok_or_else(|| {
        auth_error("the server returned no token metadata for the new credential")
    })?;
    if token_info
        .expires_at
        .as_deref()
        .and_then(crate::time::parse_rfc3339)
        .is_some_and(|at| at <= SystemTime::now())
    {
        return Err(auth_error("the new credential is already expired"));
    }
    if info.username != profile.username {
        return Err(auth_error(format!(
            "refusing to switch accounts: existing credential belongs to '{}' but the new credential belongs to '{}'",
            profile.username, info.username
        )));
    }
    if info.user_id != profile.user_id {
        return Err(auth_error(
            "refusing to switch accounts: the username matches but the account ID changed",
        ));
    }
    if !credential::same_set(&token_info.scopes, &profile.scopes) {
        return Err(auth_error(format!(
            "the new credential's scopes [{}] do not match the existing credential's scopes [{}]; refresh keeps the same permission profile (use `ifg auth login --with-token` to replace the credential explicitly)",
            scope_list(&token_info.scopes),
            scope_list(&profile.scopes)
        )));
    }
    let new_repo_restricted = token_info.repos.is_some();
    if new_repo_restricted != profile.repo_restricted {
        if profile.repo_restricted {
            return Err(auth_error(format!(
                "refusing to replace a repository-restricted token (limited to [{}]) with an unrestricted credential (broader access)",
                profile.repos.join(", ")
            )));
        }
        return Err(auth_error(
            "the new credential is repository-restricted but the existing credential was not; refresh keeps the same access profile",
        ));
    }
    if profile.repo_restricted {
        let new_repos = token_info.repos.clone().unwrap_or_default();
        if !credential::same_set(&new_repos, &profile.repos) {
            return Err(auth_error(format!(
                "the new credential's repository limit [{}] does not match the existing limit [{}]",
                sorted(&new_repos).join(", "),
                sorted(&profile.repos).join(", ")
            )));
        }
    }
    let new_ref_restricted = token_info.refs.is_some();
    if new_ref_restricted != profile.ref_restricted {
        if profile.ref_restricted {
            return Err(auth_error(format!(
                "refusing to replace a branch-restricted token (limited to [{}]) with a credential that changes or removes that limit",
                profile.refs.join(", ")
            )));
        }
        return Err(auth_error(
            "the new credential is branch-restricted but the existing credential was not; refresh keeps the same access profile",
        ));
    }
    if profile.ref_restricted {
        let new_refs = token_info.refs.clone().unwrap_or_default();
        if !credential::same_set(&new_refs, &profile.refs) {
            return Err(auth_error(format!(
                "the new credential's branch limit [{}] does not match the existing limit [{}]",
                sorted(&new_refs).join(", "),
                sorted(&profile.refs).join(", ")
            )));
        }
    }
    if let Some(repo) = &profile.validated_repo {
        let (owner, name) = repo
            .split_once('/')
            .ok_or_else(|| auth_error(format!("invalid saved validated repository '{repo}'")))?;
        client.repos().starred(owner, name).await.map_err(|error| {
            auth_error(format!(
                "the new credential cannot access the originally validated repository {repo}: {error}"
            ))
        })?;
    }
    let record = credential::record_from_info(&info, token).ok_or_else(|| {
        auth_error("the server returned no token metadata for the new credential")
    })?;
    Ok(NewInfo {
        username: info.username,
        scopes: token_info.scopes.clone(),
        repos: token_info.repos.clone(),
        refs: token_info.refs.clone(),
        expires_at: token_info.expires_at.clone(),
        record,
    })
}

fn unique_nonce() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!(
        "{:x}-{:x}-{:x}",
        nanos as u64,
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

fn config_file_for_message() -> Option<PathBuf> {
    config::config_path()
}

pub async fn run(
    cli: &Cli,
    with_token: bool,
    web: bool,
    no_browser: bool,
    user_arg: Option<&str>,
) -> Result<(), AppError> {
    if web && crate::input::enabled() {
        return Err(usage(
            "--web needs browser approval, which --no-input forbids; use --with-token to pipe the new token or omit --no-input",
        ));
    }
    let target = select_target(cli, user_arg)?;
    let profile = old_profile(&target).await?;

    let new_token = if web {
        super::device_login(&target.url, no_browser).await?
    } else {
        super::read_token(with_token)?
    };
    if new_token.is_empty() {
        return Err(usage("empty token"));
    }
    // Validation performs only reads against the server; nothing local has
    // been written yet, so every failure here leaves the old credential as is.
    let new_info = validate_new(&target.url, &new_token, &profile).await?;

    let uses_keyring = target.config.uses_keyring();
    let new_slot = if uses_keyring {
        Some(format!(
            "{}#{}#refresh-{}",
            target.host_key,
            new_info.username,
            unique_nonce()
        ))
    } else {
        None
    };
    if let (Some(slot), true) = (&new_slot, uses_keyring) {
        if let Err(error) = crate::keyring::store(slot, &new_token) {
            return Err(AppError::Other(format!(
                "could not write the new credential to the system keychain ({error}); the previous credential was left unchanged and is still usable"
            )));
        }
    }

    let old_entry = target.entry.clone();
    let old_token = old_entry.token.clone();
    let old_slot = old_entry.keyring_slot.clone();
    let mut new_entry = old_entry.clone();
    new_entry.user = Some(new_info.username.clone());
    new_entry.credential = Some(new_info.record.clone());
    if let Some(slot) = &new_slot {
        new_entry.keyring_slot = Some(slot.clone());
        new_entry.token = None;
    } else {
        new_entry.token = Some(new_token.clone());
    }

    let update_result = config::update(|config| {
        match &target.saved_account {
            None => {
                let current = config
                    .hosts
                    .get(&target.host_key)
                    .ok_or_else(|| config::ConfigError::Invalid("host not found".into()))?;
                if current.token != old_token
                    || current.user != old_entry.user
                    || current.keyring_slot != old_entry.keyring_slot
                {
                    return Err(config::ConfigError::Invalid(
                        "credential changed while refreshing; rerun `ifg auth refresh`".into(),
                    ));
                }
                config
                    .hosts
                    .insert(target.host_key.clone(), new_entry.clone());
            }
            Some(account) => {
                let current = config
                    .accounts
                    .get(&target.host_key)
                    .and_then(|accounts| accounts.get(account))
                    .ok_or_else(|| {
                        config::ConfigError::Invalid("saved account not found".into())
                    })?;
                if current.token != old_token
                    || current.user != old_entry.user
                    || current.keyring_slot != old_entry.keyring_slot
                {
                    return Err(config::ConfigError::Invalid(
                        "saved credential changed while refreshing; rerun `ifg auth refresh`"
                            .into(),
                    ));
                }
                if let Some(accounts) = config.accounts.get_mut(&target.host_key) {
                    accounts.insert(account.clone(), new_entry.clone());
                }
            }
        }
        Ok(())
    });

    if let Err(error) = update_result {
        if let Some(slot) = &new_slot {
            let _ = crate::keyring::delete(slot);
        }
        return Err(AppError::Other(format!(
            "could not save the refreshed credential ({error}); the previous credential was left unchanged"
        )));
    }

    // The switch is committed. The old keychain entry is no longer referenced;
    // remove it best-effort (the old token itself stays valid server-side).
    if uses_keyring {
        if let Some(old_slot) = old_slot {
            if Some(&old_slot) != new_slot.as_ref() {
                if let Err(error) = crate::keyring::delete(&old_slot) {
                    eprintln!(
                        "ifg: warning: could not remove the previous keychain entry ({error})"
                    );
                }
            }
        }
    }

    output::line!(
        "Refreshed credential for {} on {}",
        output::sanitize(&new_info.username),
        target.url
    );
    if let Some(account) = &target.saved_account {
        output::line!(
            "Updated saved account '{}'; the active account on this host is unchanged.",
            output::sanitize(account)
        );
    }
    let mut summary = format!(
        "Credential: {} (scopes: {})",
        new_info.username,
        scope_list(&new_info.scopes)
    );
    match &new_info.repos {
        Some(repos) if !repos.is_empty() => summary.push_str(&format!(
            "; limited to repositories: {}",
            sorted(repos).join(", ")
        )),
        Some(_) => summary.push_str("; limited to repositories: (none)"),
        None => summary.push_str("; repositories unrestricted"),
    }
    if let Some(refs) = &new_info.refs {
        summary.push_str(&format!("; branch limit: {}", sorted(refs).join(", ")));
    }
    match &new_info.expires_at {
        Some(at) => summary.push_str(&format!("; expires at {at}")),
        None => summary.push_str("; no expiry"),
    }
    output::line!("{}", summary);
    if uses_keyring {
        output::line!("New token stored in the system keychain.");
    } else if let Some(dir) = config::config_dir_override() {
        output::line!(
            "New token stored in {} (IRONFORGE_CONFIG_DIR is set; the system keychain is not used).",
            dir.join("hosts.toml").display()
        );
    } else if let Some(path) = config_file_for_message() {
        output::line!("New token stored in {}", path.display());
    }
    output::line!(
        "The previous token was NOT revoked by this command. If still active, revoke it in the Web UI (Settings \u{2192} Tokens) after confirming the new credential works."
    );
    Ok(())
}
