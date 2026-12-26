//! Organization grants leave the host's configured credential in place.

use ifg_client::{Client, OrgGrantPermission};
use serde_json::Value;

use crate::cli::{Cli, OrgGrantBounds, OrgGrantCommand, OrgGrantPermission as CliPermission};
use crate::error::AppError;

impl From<&OrgGrantBounds> for ifg_client::OrgGrantBounds {
    fn from(bounds: &OrgGrantBounds) -> Self {
        Self {
            permission: match bounds.permission {
                CliPermission::None => OrgGrantPermission::None,
                CliPermission::Read => OrgGrantPermission::Read,
                CliPermission::Write => OrgGrantPermission::Write,
            },
            repository_ids: bounds.repository_ids.clone(),
            expires_at: bounds.expires_at.clone(),
        }
    }
}

async fn require_support(client: &Client) -> Result<(), AppError> {
    if client.supports_org_grants().await? {
        Ok(())
    } else {
        Err(AppError::Other(
            "the server does not advertise organization grant protocol version 1".into(),
        ))
    }
}

pub(in crate::cmd) async fn scoped_client(
    client: &Client,
    selector: &str,
) -> Result<Client, AppError> {
    let invalid = || AppError::Usage("--org-grant requires ORG/ID/VERSION".into());
    let segments: Vec<_> = selector.split('/').collect();
    let [org, id, version] = segments.as_slice() else {
        return Err(invalid());
    };
    let id = positive_id(id).ok_or_else(invalid)?;
    let version = positive_id(version).ok_or_else(invalid)?;
    if org.is_empty() || matches!(*org, "." | "..") {
        return Err(invalid());
    }
    require_support(client).await?;
    Ok(client.org_grants(org).scoped_client(id, version).await?)
}

fn positive_id(value: &str) -> Option<i64> {
    value.parse().ok().filter(|id| *id > 0)
}

fn approval_url(client: &Client, org: &str, request_id: &str) -> Result<String, AppError> {
    let url = client.base_url();
    let local = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain("localhost")) => true,
        _ => false,
    };
    if url.scheme() != "https" && !local {
        return Err(AppError::Usage(
            "organization grant approval requires HTTPS or loopback".into(),
        ));
    }
    let mut url = url.clone();
    let path = format!("{}/settings/org-grants", url.path().trim_end_matches('/'));
    url.set_path(&path);
    url.query_pairs_mut()
        .append_pair("org", org)
        .append_pair("request", request_id);
    Ok(url.into())
}

pub(super) async fn run(cli: &Cli, command: &OrgGrantCommand) -> Result<(), AppError> {
    let ctx = crate::cmd::bootstrap(cli)?;
    if ctx.host.token.is_none() {
        return Err(AppError::Auth(
            "organization grants require authentication".into(),
        ));
    }
    let client = &ctx.client;
    require_support(client).await?;
    let result = match command {
        OrgGrantCommand::Request {
            org,
            bounds,
            request_id,
        } => {
            approval_url(client, org, "")?;
            let mut request = client
                .org_grants(org)
                .request(&bounds.into(), request_id.as_deref())
                .await?;
            let id = request["id"].as_str().ok_or_else(|| {
                AppError::Other("server did not return an organization grant request ID".into())
            })?;
            request["approval_url"] = Value::String(approval_url(client, org, id)?);
            request
        }
        OrgGrantCommand::List { org, all } => client.org_grants(org).list(*all).await?,
        OrgGrantCommand::View { org, id, request } => {
            let grants = client.org_grants(org);
            if *request {
                let mut review = grants.request_view(id).await?;
                if review["state"] == "pending" {
                    // Recovery is read-only. Use the configured host just as
                    // when creating a request, never a URL from the response.
                    if let Ok(link) = approval_url(client, org, id) {
                        review["approval_url"] = Value::String(link);
                    }
                }
                review
            } else {
                let id = positive_id(id)
                    .ok_or_else(|| AppError::Usage("grant ID must be a positive integer".into()))?;
                grants.view(id).await?
            }
        }
        OrgGrantCommand::Narrow {
            org,
            id,
            version,
            bounds,
        } => {
            client
                .org_grants(org)
                .narrow(*id, *version, &bounds.into())
                .await?
        }
        OrgGrantCommand::Revoke {
            org,
            id,
            version,
            yes,
        } => {
            if !yes && !crate::cmd::confirm("Revoke this organization grant?")? {
                return Err(AppError::Usage(
                    "organization grant revocation cancelled".into(),
                ));
            }
            client.org_grants(org).revoke(*id, *version).await?
        }
    };
    crate::cmd::show(cli, &result);
    Ok(())
}
