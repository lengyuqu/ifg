//! `ifg auth status` and `ifg auth status --org ORG`.

use ifg_client::{Client, Secret};
use serde_json::json;

use crate::cli::Cli;
use crate::cmd::auth::credential::{self, ProbeEvidence, Snapshot};
use crate::cmd::version::server_label;
use crate::config::{self, CredentialRecord};
use crate::context;
use crate::error::AppError;
use crate::output;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    Ok,
    Denied,
    Unreachable,
}

impl Scope {
    fn glyph(self) -> &'static str {
        match self {
            Scope::Ok => "✓",
            Scope::Denied => "✗",
            Scope::Unreachable => "?",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Scope::Ok => "ok",
            Scope::Denied => "denied",
            Scope::Unreachable => "unreachable",
        }
    }
}

/// One host row for `auth status`, from the environment or the stored config.
#[derive(Clone)]
pub(crate) struct ListedHost {
    pub inactive: Vec<String>,
    pub name: String,
    pub url: String,
    pub user: Option<String>,
    pub validated_repo: Option<String>,
    pub token: Option<String>,
    pub credential: Option<CredentialRecord>,
}

/// The hosts `auth status` lists. With env-only credentials that is the one
/// environment host; the stored config is not read.
pub(crate) fn listed_hosts() -> Result<Vec<ListedHost>, AppError> {
    if context::env_credentials_active() {
        let url = context::env_url()
            .unwrap_or_default()
            .trim()
            .trim_end_matches('/')
            .to_string();
        let name = config::host_key_for_url(&url).unwrap_or_else(|| url.clone());
        return Ok(vec![ListedHost {
            inactive: Vec::new(),
            name,
            url,
            user: None,
            validated_repo: None,
            token: context::env_pat(),
            credential: None,
        }]);
    }
    let config = config::load()?;
    Ok(config
        .hosts
        .iter()
        .map(|(name, entry)| ListedHost {
            inactive: config
                .accounts
                .get(name)
                .map(|a| a.keys().cloned().collect())
                .unwrap_or_default(),
            name: name.clone(),
            url: entry.url.clone(),
            user: entry.user.clone(),
            validated_repo: entry.validated_repo.clone(),
            token: entry.token.clone(),
            credential: entry.credential.clone(),
        })
        .collect())
}

fn probe_scope_error(error: &ifg_client::Error) -> Scope {
    if error.is_unauthorized() || error.is_forbidden() {
        Scope::Denied
    } else {
        Scope::Unreachable
    }
}

fn scope_from_result<T>(result: &Result<T, ifg_client::Error>) -> Scope {
    match result {
        Ok(_) => Scope::Ok,
        Err(error) => probe_scope_error(error),
    }
}

fn host_client(url: &str, token: Option<&str>) -> Result<Client, AppError> {
    let mut builder = Client::builder(url)
        .user_agent(crate::cmd::user_agent())
        .max_retries(0);
    if let Some(token) = token {
        builder = builder.token(Secret::new(token.to_string()));
    }
    Ok(builder.build()?)
}

pub async fn run(cli: &Cli, org: Option<&str>) -> Result<(), AppError> {
    if let Some(org) = org {
        return super::org_status::run(cli, org).await;
    }
    let hosts = listed_hosts()?;
    if hosts.is_empty() {
        if cli.structured() {
            crate::cmd::show(cli, &json!([]));
            return Ok(());
        }
        eprintln!("No hosts configured. Run `ifg auth login --host <url>`.");
        return Ok(());
    }
    let (source, dir) = context::credential_source();
    let dir_text = dir.as_ref().map(|dir| dir.display().to_string());

    let mut rows = Vec::new();
    let mut json_rows = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    for host in &hosts {
        let client = host_client(&host.url, host.token.as_deref())?;

        let mut evidence = ProbeEvidence::default();
        // Recheck scoped credentials on their saved repository. The general
        // probe relies on the scope middleware on /repos/explore.
        let repo_result: Result<(), ifg_client::Error> = if let Some(repo) = &host.validated_repo {
            let resolved = context::ResolvedHost {
                name: Some(host.name.clone()),
                url: host.url.clone(),
                token: None,
            };
            match context::resolve_repo(Some(repo), &resolved) {
                Ok(repo) => {
                    let result = client
                        .repos()
                        .starred(&repo.owner, &repo.name)
                        .await
                        .map(|_| ());
                    if result.is_ok() || result.as_ref().is_err_and(|error| !error.is_not_found()) {
                        evidence.observe(&result);
                    }
                    result
                }
                Err(_) => Err(ifg_client::Error::Config(
                    "invalid validated repository".into(),
                )),
            }
        } else {
            let result = client
                .raw(ifg_client::Method::GET, "repos/explore?per_page=1", None)
                .await
                .map(|_| ());
            evidence.observe(&result);
            result
        };
        let repo_scope = if host.validated_repo.is_some() {
            match &repo_result {
                Err(error) if error.is_not_found() => Scope::Denied,
                result => scope_from_result(result),
            }
        } else {
            scope_from_result(&repo_result)
        };

        let user_probe = client.users().me().await;
        evidence.observe(&user_probe);
        let user_scope = match &user_probe {
            Ok(_) => Scope::Ok,
            Err(error) if error.is_unauthorized() || error.is_forbidden() => Scope::Denied,
            Err(_) => Scope::Unreachable,
        };

        let probe = credential::fetch(&client).await;
        let fingerprint = host.token.as_deref().map(credential::token_fingerprint);
        let snapshot: Snapshot = credential::snapshot(
            &probe,
            host.token.is_some(),
            host.credential.as_ref(),
            fingerprint.as_deref(),
            evidence,
        );

        let live_username = user_probe.ok().map(|me| me.username);
        let username = live_username
            .or_else(|| snapshot.username.clone())
            .or_else(|| host.user.clone())
            .unwrap_or_else(|| "?".into());
        let token_display = host
            .token
            .as_ref()
            .map(|token| Secret::new(token.clone()).redacted())
            .unwrap_or_else(|| "—".into());

        let server = server_label(&client).await;
        rows.push(vec![
            host.name.clone(),
            host.url.clone(),
            username.clone(),
            token_display.clone(),
            match &host.validated_repo {
                Some(repo) => format!("{} {repo}", repo_scope.glyph()),
                None => repo_scope.glyph().to_string(),
            },
            user_scope.glyph().to_string(),
            server.clone(),
            source.to_string(),
        ]);
        let mut row = json!({
            "host": host.name,
            "url": host.url,
            "user": username,
            "token": if host.token.is_some() { Some(token_display) } else { None },
            "repo_scope": repo_scope.label(),
            "user_scope": user_scope.label(),
            "server_version": server,
            "source": source,
            "config_dir": dir_text,
            "credential_source": source,
            "credential_kind": snapshot.kind,
            "credential_state": snapshot.state,
            "scopes": snapshot.scopes,
            "scope_status": if snapshot.scope_known() { "known" } else { "unknown" },
            "repo_restricted": snapshot.repo_restricted,
            "repos": snapshot.repos,
            "ref_restricted": snapshot.ref_restricted,
            "refs": snapshot.refs,
            "expires_at": snapshot.expires_at,
            "expiry_known": snapshot.expiry_known,
            "expired": snapshot.expired,
            "expiring_soon": snapshot.expiring_soon,
            "expires_in_seconds": snapshot.expires_in_seconds,
            "diagnosis": snapshot.to_json()["diagnosis"],
        });
        if !host.inactive.is_empty() {
            row["inactive_users"] = json!(host.inactive);
            if !cli.structured() {
                output::line!(
                    "{} inactive accounts: {}",
                    host.name,
                    output::sanitize(&host.inactive.join(", "))
                );
            }
        }
        if let Some(repo) = &host.validated_repo {
            row["validated_repo"] = json!(repo);
        }
        if !cli.structured() {
            notes.push(format!(
                "{}: {}",
                output::sanitize(&host.name),
                snapshot.summary_line()
            ));
            if snapshot.expired {
                notes.push(format!(
                    "ifg: warning: credential for {} expired; run `ifg auth refresh --host {}` to re-authorize",
                    output::sanitize(&host.name),
                    host.name
                ));
            } else if snapshot.expiring_soon {
                notes.push(format!(
                    "ifg: warning: credential for {} expires soon ({}); run `ifg auth refresh --host {}` to re-authorize",
                    output::sanitize(&host.name),
                    snapshot
                        .expires_at
                        .as_deref()
                        .unwrap_or("unknown time"),
                    host.name
                ));
            } else if matches!(snapshot.state.as_str(), "revoked" | "rejected") {
                notes.push(format!(
                    "ifg: warning: credential for {} is not accepted ({}); run `ifg auth login` or `ifg auth refresh`",
                    output::sanitize(&host.name),
                    snapshot.state
                ));
            }
        }
        json_rows.push(row);
    }

    if cli.structured() {
        crate::cmd::show(cli, &serde_json::Value::Array(json_rows));
    } else {
        output::print_table(
            &[
                "HOST",
                "URL",
                "USER",
                "TOKEN",
                "REPO",
                "USER-SCOPE",
                "SERVER",
                "SOURCE",
            ],
            &rows,
        );
        eprintln!("(✓ scope works, ✗ scope denied, ? host unreachable)");
        match &dir {
            Some(dir) => eprintln!("credentials: {source} ({})", dir.display()),
            None => eprintln!("credentials: {source}"),
        }
        for note in notes {
            eprintln!("{note}");
        }
    }
    Ok(())
}
