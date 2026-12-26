//! `ifg auth status --org ORG`: read-only organization access diagnostic.
//!
//! It never claims an organization-wide write permission: the request's
//! credential scope, organization membership and per-repository access are
//! reported separately, and only repositories the caller can read are listed.

use ifg_client::{Client, Error, Secret};
use serde_json::{json, Value};

use crate::cli::Cli;
use crate::cmd::auth::credential::{self, MetadataProbe, ProbeEvidence};
use crate::cmd::auth::status::listed_hosts;
use crate::config;
use crate::context;
use crate::error::AppError;
use crate::output;

struct SelectedHost {
    name: String,
    url: String,
    token: Option<String>,
    recorded: Option<config::CredentialRecord>,
}

fn select_host(cli: &Cli) -> Result<SelectedHost, AppError> {
    let hosts = listed_hosts()?;
    if hosts.is_empty() {
        return Err(AppError::Auth(
            "no host configured; run `ifg auth login --host <url>` first".into(),
        ));
    }
    let matching = |candidate: &crate::cmd::auth::status::ListedHost| {
        cli.host.as_deref().is_some_and(|host| {
            if context::is_url(host) {
                config::same_base_url(host, &candidate.url)
            } else {
                host == candidate.name
            }
        })
    };
    let selected = if let Some(host) = cli.host.as_deref() {
        let found: Vec<_> = hosts.iter().filter(|h| matching(h)).collect();
        match found.as_slice() {
            [one] => (*one).clone(),
            [] => {
                if context::is_url(host) {
                    return Err(AppError::Auth(format!(
                        "no configured host matches {host}; add it with `ifg auth login --host <url>`"
                    )));
                }
                return Err(AppError::Auth(format!(
                    "unknown host '{host}'; configured: {}",
                    hosts
                        .iter()
                        .map(|h| h.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )));
            }
            _ => {
                return Err(AppError::Usage(
                    "more than one configured host matches; pass an exact --host name".into(),
                ));
            }
        }
    } else if context::env_credentials_active() || hosts.len() == 1 {
        hosts[0].clone()
    } else if let Some(env_url) = context::env_url() {
        hosts
            .iter()
            .find(|h| config::same_base_url(&env_url, &h.url))
            .cloned()
            .ok_or_else(|| {
                AppError::Auth(format!(
                    "IRONFORGE_URL {} does not match a configured host; pass --host",
                    env_url.trim()
                ))
            })?
    } else {
        let default = config::load()?.default_host.clone();
        let found = default
            .as_deref()
            .and_then(|name| hosts.iter().find(|h| h.name == name))
            .cloned();
        match found {
            Some(host) => host,
            None => {
                return Err(AppError::Usage(format!(
                    "several hosts configured; pass --host. Configured: {}",
                    hosts
                        .iter()
                        .map(|h| h.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )));
            }
        }
    };
    Ok(SelectedHost {
        name: selected.name,
        url: selected.url,
        token: selected.token,
        recorded: selected.credential,
    })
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

fn empty_result(host: &SelectedHost, org: &str, snapshot: &credential::Snapshot) -> Value {
    json!({
        "host": host.name,
        "url": host.url,
        "org": org,
        "status": "unknown",
        "request_authorized": null,
        "credential": snapshot.to_json(),
        "organization": null,
        "request": null,
        "membership": null,
        "access": null,
        "repositories": null,
        "diagnosis": [],
    })
}

fn transport(error: &Error) -> bool {
    matches!(error, Error::Transport(_))
}

fn credential_denial_diagnosis(
    snapshot: &credential::Snapshot,
    status: u16,
    diagnosis: &mut Vec<String>,
) {
    if let Some(scopes) = &snapshot.scopes {
        if !credential::grants_scope(scopes, "repo:read") {
            diagnosis.push(format!(
                "credential scopes [{}] do not grant repo:read, which organization diagnostics require",
                scopes.join(", ")
            ));
        } else if snapshot.repo_restricted == Some(true) {
            diagnosis.push(format!(
                "credential is limited to repositories [{}]; organization-level routes are outside its repository allow-list",
                snapshot.repos.as_deref().unwrap_or(&[]).join(", ")
            ));
        } else {
            diagnosis.push(format!(
                "the server refused the request with HTTP {status} although the token metadata grants repo:read and has no repository limit; an account-level rule (for example an agent account) may apply"
            ));
        }
    } else {
        diagnosis.push(format!(
            "the server refused the request with HTTP {status}; credential scope metadata is unavailable, so scope, repository limit and account rules cannot be told apart"
        ));
    }
}

pub async fn run(cli: &Cli, org: &str) -> Result<(), AppError> {
    let host = select_host(cli)?;
    let Some(token) = host.token.as_deref() else {
        return Err(AppError::Auth(format!(
            "no token for host '{}'; run `ifg auth login` first",
            host.name
        )));
    };
    let client = host_client(&host.url, Some(token))?;

    // Collect metadata first: it explains a following 403/401 and gives the
    // diagnostic its credential section. It is a best-effort probe.
    let probe = credential::fetch(&client).await;
    let new_server = matches!(probe, MetadataProbe::Ready(_));
    let fingerprint = credential::token_fingerprint(token);
    let snapshot = credential::snapshot(
        &probe,
        true,
        host.recorded.as_ref(),
        Some(&fingerprint),
        ProbeEvidence::default(),
    );

    let mut out = empty_result(&host, org, &snapshot);
    let mut diagnosis: Vec<String> = Vec::new();
    match client.orgs().access(org).await {
        Ok(access) => {
            out["status"] = json!("ok");
            out["request_authorized"] = json!(true);
            out["organization"] = serde_json::to_value(&access.organization).unwrap_or(Value::Null);
            out["request"] = serde_json::to_value(&access.request).unwrap_or(Value::Null);
            out["membership"] = serde_json::to_value(&access.membership).unwrap_or(Value::Null);
            out["access"] = serde_json::to_value(&access.access).unwrap_or(Value::Null);
            out["repositories"] = serde_json::to_value(&access.repositories).unwrap_or(Value::Null);
            diagnosis.push(format!(
                "request authorized as {} (required scope {}); organization is {}",
                access.request.credential,
                access.request.required_scope,
                access.organization.visibility
            ));
            match &access.membership.role {
                Some(role) => diagnosis.push(format!(
                    "account is a member of the organization with role {role}"
                )),
                None if access.membership.is_member => {
                    diagnosis.push("account is an effective member of the organization".into())
                }
                None => diagnosis.push("account is not a member of the organization".into()),
            }
            diagnosis.push(
                "repository access is per repository for this account; membership alone does not imply organization-wide write access"
                    .into(),
            );
            if access.repositories.is_empty() {
                diagnosis
                    .push("no readable repositories in this organization for this account".into());
            }
        }
        Err(error) if error.status() == Some(403) => {
            out["status"] = json!("denied");
            out["request_authorized"] = json!(false);
            credential_denial_diagnosis(&snapshot, 403, &mut diagnosis);
        }
        Err(error) if error.is_unauthorized() => {
            out["status"] = json!("rejected");
            out["request_authorized"] = json!(false);
            diagnosis.push(format!(
                "server rejected the credential (state: {}); the organization could not be checked",
                snapshot.state
            ));
            diagnosis.extend(snapshot.reasons.clone());
        }
        Err(error) if error.is_not_found() => {
            if new_server {
                out["status"] = json!("not_found");
                out["request_authorized"] = json!(true);
                diagnosis.push(
                    "organization does not exist or is private and not visible to this account; no membership or repository information is disclosed"
                        .into(),
                );
            } else {
                // Older server: the access route is absent. Fall back to the
                // organization profile read and report the missing dimensions.
                match client.orgs().get_raw(org).await {
                    Ok(profile) => {
                        out["status"] = json!("unsupported");
                        out["request_authorized"] = json!(true);
                        out["organization"] = json!({
                            "name": profile.get("name").cloned().unwrap_or(Value::String(org.to_string())),
                            "visibility": profile.get("visibility").cloned().unwrap_or(Value::Null),
                        });
                        diagnosis.push(
                            "this server does not expose GET /orgs/{name}/access (older IronForge); only the public organization profile was read"
                                .into(),
                        );
                        diagnosis.push(
                            "organization membership and repository access are unknown; upgrade the server for the full diagnostic"
                                .into(),
                        );
                    }
                    Err(error) if error.status() == Some(403) => {
                        out["status"] = json!("denied");
                        out["request_authorized"] = json!(false);
                        credential_denial_diagnosis(&snapshot, 403, &mut diagnosis);
                    }
                    Err(error) if error.is_unauthorized() => {
                        out["status"] = json!("rejected");
                        out["request_authorized"] = json!(false);
                        diagnosis.push(format!(
                            "server rejected the credential (state: {}); the organization could not be checked",
                            snapshot.state
                        ));
                    }
                    Err(error) if error.is_not_found() => {
                        out["status"] = json!("not_found");
                        out["request_authorized"] = json!(true);
                        diagnosis.push(
                            "organization is missing or private and not visible, or this older server does not expose organization access diagnostics"
                                .into(),
                        );
                    }
                    Err(error) if transport(&error) => {
                        out["status"] = json!("unreachable");
                        diagnosis.push("server unreachable while reading the organization".into());
                    }
                    Err(error) => {
                        out["status"] = json!("error");
                        diagnosis.push(format!(
                            "organization profile request failed (HTTP {})",
                            error.status().unwrap_or(0)
                        ));
                    }
                }
            }
        }
        Err(error) if transport(&error) => {
            out["status"] = json!("unreachable");
            diagnosis.push(format!(
                "server unreachable at {}; credential state could not be probed",
                host.url
            ));
        }
        Err(error) => {
            out["status"] = json!("error");
            out["request_authorized"] = json!(false);
            diagnosis.push(match error.status() {
                Some(status) => format!("organization access diagnostic failed (HTTP {status})"),
                None => "organization access diagnostic failed".into(),
            });
        }
    }
    if matches!(out["status"].as_str(), Some("ok" | "denied"))
        && matches!(client.supports_org_grants().await, Ok(true))
    {
        match client.org_grants(org).list(false).await {
            Ok(grants) => out["organization_grants"] = grants,
            Err(error) if error.is_not_found() => {}
            Err(error) => diagnosis.push(format!(
                "organization grant status unavailable (HTTP {})",
                error.status().unwrap_or(0)
            )),
        }
    }
    out["diagnosis"] = json!(diagnosis);

    if cli.structured() {
        crate::cmd::show(cli, &out);
    } else {
        output::line!("org {} on {} ({})", org, host.name, host.url);
        output::line!("status: {}", out["status"].as_str().unwrap_or("unknown"));
        output::line!(
            "request: {}",
            match out["request_authorized"].as_bool() {
                Some(true) => "authorized",
                Some(false) => "not authorized",
                None => "unknown",
            }
        );
        output::line!("credential: {}", snapshot.summary_line());
        if let Some(org_value) = out["organization"].as_object() {
            output::line!(
                "organization: {} ({})",
                org_value.get("name").and_then(Value::as_str).unwrap_or(org),
                org_value
                    .get("visibility")
                    .and_then(Value::as_str)
                    .unwrap_or("visibility unknown")
            );
        }
        if let Some(membership) = out["membership"].as_object() {
            let role = membership.get("role").and_then(Value::as_str);
            output::line!(
                "membership: {}",
                match (membership.get("is_member").and_then(Value::as_bool), role) {
                    (Some(true), Some(role)) => format!("member ({role})"),
                    (Some(true), None) => "member".into(),
                    _ => "not a member".into(),
                }
            );
        }
        if let Some(can_admin) = out["access"].get("can_admin_org").and_then(Value::as_bool) {
            output::line!(
                "organization admin: {}",
                if can_admin { "yes" } else { "no" }
            );
        }
        if let Some(repositories) = out["repositories"].as_array() {
            if repositories.is_empty() {
                output::line!("repositories: none readable");
            } else {
                output::line!("repositories:");
                for repo in repositories {
                    let perms = [
                        repo["can_read"]
                            .as_bool()
                            .unwrap_or(false)
                            .then_some("read"),
                        repo["can_write"]
                            .as_bool()
                            .unwrap_or(false)
                            .then_some("write"),
                        repo["can_admin"]
                            .as_bool()
                            .unwrap_or(false)
                            .then_some("admin"),
                    ]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join("/");
                    let archived = if repo["archived"].as_bool() == Some(true) {
                        ", archived"
                    } else {
                        ""
                    };
                    output::line!(
                        "  {} [{perms}] ({}{archived})",
                        repo["full_name"].as_str().unwrap_or("?"),
                        repo["visibility"].as_str().unwrap_or("?"),
                    );
                }
            }
        }
        if let Some(grants) = out["organization_grants"].as_array() {
            if grants.is_empty() {
                output::line!("organization grants: none");
            }
            for grant in grants {
                if let (Some(id), Some(version), Some(state)) = (
                    grant["id"].as_i64(),
                    grant["version"].as_i64(),
                    grant["state"].as_str(),
                ) {
                    let expiration = grant["bounds"]["expires_at"].as_str().unwrap_or("—");
                    output::line!(
                        "organization grant {id} version {version}: {} (expires {})",
                        output::sanitize(state),
                        output::sanitize(expiration)
                    );
                }
            }
        }
        for reason in &diagnosis {
            output::line!("diagnosis: {reason}");
        }
    }
    Ok(())
}
