//! `ifg mcp registry …`: read and publish MCP server manifests.
//!
//! Discovery (`search`) reads the cross-repository catalog; `list`, `view`,
//! `resolve`, `version` and `publish` use the target repository's registry.
//! Every response is data only: nothing here executes, installs or contacts a
//! server named in a manifest, and nothing writes MCP client configuration.

use serde_json::Value;

use crate::cli::{Cli, McpRegistryCommand};
use crate::context::resolve_repo;
use crate::error::AppError;

fn request_error(error: ifg_client::Error, what: &str) -> AppError {
    if error.status() == Some(405) || (error.status() == Some(404) && error.code().is_none()) {
        return AppError::NotFound(format!(
            "{what} was not found: the server may predate the MCP server registry (the API answered {}); {error}",
            error.status().unwrap_or(404)
        ));
    }
    if let ifg_client::Error::Decode { body_snippet, .. } = &error {
        let lower = body_snippet.to_ascii_lowercase();
        if lower.contains("<!doctype html") || lower.contains("<html") {
            return AppError::Other(format!(
                "{what}: the server returned an HTML page instead of JSON; the instance may be older than the MCP server registry or a proxy intercepted the request"
            ));
        }
    }
    AppError::Client(error)
}

/// Validate a `NAMESPACE/SERVER` argument and return both parts.
fn split_name(name: &str) -> Result<(&str, &str), AppError> {
    ifg_client::split_server_name(name).map_err(|error| AppError::Usage(error.to_string()))
}

fn read_manifest(source: &str) -> Result<Value, AppError> {
    let text = super::read_input(source, "MCP server manifest")?;
    let value: Value = serde_json::from_str(super::strip_bom(&text))
        .map_err(|e| AppError::Usage(format!("MCP server manifest is not valid JSON: {e}")))?;
    if !value.is_object() {
        return Err(AppError::Usage(
            "MCP server manifest must be a JSON object".into(),
        ));
    }
    Ok(value)
}

pub async fn run(command: &McpRegistryCommand, cli: &Cli) -> Result<(), AppError> {
    match command {
        McpRegistryCommand::Search {
            query,
            owner,
            repo_name,
            limit,
            cursor,
        } => {
            search(
                cli,
                query.as_deref(),
                owner.as_deref(),
                repo_name.as_deref(),
                *limit,
                cursor.as_deref(),
            )
            .await
        }
        McpRegistryCommand::List => list(cli).await,
        McpRegistryCommand::View { name } => {
            let (namespace, server) = split_name(name)?;
            let ctx = super::bootstrap(cli)?;
            let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
            let value = ctx
                .client
                .mcp_registry()
                .get(&repo.owner, &repo.name, &format!("{namespace}/{server}"))
                .await
                .map_err(|e| request_error(e, "MCP server view"))?;
            super::show(cli, &value);
            Ok(())
        }
        McpRegistryCommand::Resolve { name, constraint } => {
            let (namespace, server) = split_name(name)?;
            let ctx = super::bootstrap(cli)?;
            let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
            let value = ctx
                .client
                .mcp_registry()
                .resolve(
                    &repo.owner,
                    &repo.name,
                    &format!("{namespace}/{server}"),
                    constraint.as_deref(),
                )
                .await
                .map_err(|e| request_error(e, "MCP server resolve"))?;
            super::show(cli, &value);
            Ok(())
        }
        McpRegistryCommand::Version { name, version } => {
            let (namespace, server) = split_name(name)?;
            if version.trim().is_empty() {
                return Err(AppError::Usage("version must not be empty".into()));
            }
            let ctx = super::bootstrap(cli)?;
            let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
            let value = ctx
                .client
                .mcp_registry()
                .version(
                    &repo.owner,
                    &repo.name,
                    &format!("{namespace}/{server}"),
                    version,
                )
                .await
                .map_err(|e| request_error(e, "MCP server version"))?;
            super::show(cli, &value);
            Ok(())
        }
        McpRegistryCommand::Publish { source } => {
            let manifest = read_manifest(source)?;
            let ctx = super::bootstrap(cli)?;
            let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
            let value = ctx
                .client
                .mcp_registry()
                .publish(&repo.owner, &repo.name, &manifest)
                .await
                .map_err(|e| request_error(e, "MCP server publish"))?;
            super::show(cli, &value);
            Ok(())
        }
    }
}

async fn list(cli: &Cli) -> Result<(), AppError> {
    let ctx = super::bootstrap(cli)?;
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    let value = ctx
        .client
        .mcp_registry()
        .list(&repo.owner, &repo.name)
        .await
        .map_err(|e| request_error(e, "MCP server registry list"))?;
    super::show(cli, &value);
    Ok(())
}

async fn search(
    cli: &Cli,
    query: Option<&str>,
    owner: Option<&str>,
    repo: Option<&str>,
    limit: Option<usize>,
    cursor: Option<&str>,
) -> Result<(), AppError> {
    let limit = limit.unwrap_or(20);
    if limit == 0 || limit > 100 {
        return Err(AppError::Usage("--limit must be between 1 and 100".into()));
    }
    let owner = owner.map(str::trim).filter(|value| !value.is_empty());
    let repo = repo.map(str::trim).filter(|value| !value.is_empty());
    let ctx = super::bootstrap(cli)?;
    let discovery = ifg_client::McpDiscoveryQuery {
        q: query.map(str::trim).filter(|value| !value.is_empty()),
        owner,
        repo,
        limit: Some(limit),
        cursor: cursor.map(str::trim).filter(|value| !value.is_empty()),
    };
    let page = ctx
        .client
        .mcp_registry()
        .discover(&discovery)
        .await
        .map_err(|e| request_error(e, "MCP server catalog search"))?;

    // A server that predates owner/repo filtering ignores unknown query
    // parameters. Do not present an unfiltered page as filtered: list the
    // applied keys and filter the returned page locally, with a warning.
    let filters_requested = owner.is_some() || repo.is_some();
    let mut page = page;
    if filters_requested {
        let applied = page["applied_filters"].as_array().map(|keys| {
            let keys: Vec<&str> = keys.iter().filter_map(Value::as_str).collect();
            (owner.is_none() || keys.contains(&"owner"))
                && (repo.is_none() || keys.contains(&"repo"))
        });
        if applied != Some(true) {
            eprintln!(
                "ifg: warning: the server did not confirm the owner/repo filter (it may be older); filtering this page locally"
            );
            if let Some(entries) = page["entries"].as_array_mut() {
                entries.retain(|entry| {
                    let owner_ok = owner.is_none_or(|wanted| {
                        entry["owner"]
                            .as_str()
                            .is_some_and(|value| value.eq_ignore_ascii_case(wanted))
                    });
                    let repo_ok = repo.is_none_or(|wanted| {
                        entry["repo"]
                            .as_str()
                            .is_some_and(|value| value.eq_ignore_ascii_case(wanted))
                    });
                    owner_ok && repo_ok
                });
            }
        }
    }
    super::show(cli, &page);
    Ok(())
}
