//! `ifg cache …`: list and delete repository CI caches.
//!
//! Both commands are repository-admin operations; the server refuses runner
//! tokens on these routes. Cache entries are shown by id and key hash, never
//! by the original key (only its SHA-256 is stored).

use serde_json::json;

use super::{bootstrap, confirm, map_ci_not_found, show};
use crate::cli::{CacheCommand, Cli};
use crate::context::resolve_repo;
use crate::error::AppError;
use crate::output;

pub async fn run(command: &CacheCommand, cli: &Cli) -> Result<(), AppError> {
    let ctx = bootstrap(cli)?;
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    let structured = cli.structured();
    let caches = ctx.client.caches(&repo.owner, &repo.name);
    match command {
        CacheCommand::List {
            name,
            branch,
            created,
            limit,
        } => {
            if name.is_some() {
                return Err(AppError::Other(
                    "cache entries are stored by SHA-256 key hash only; IronForge does not retain the cache key name, so --name/--key cannot be filtered. Omit the flag or filter by id/time."
                        .into(),
                ));
            }
            if branch.is_some() {
                return Err(AppError::Other(
                    "cache entries do not record the branch or ref that created them; --branch/--ref cannot be filtered. Omit the flag or filter by id/time."
                        .into(),
                ));
            }
            let range = match created {
                Some(raw) => Some(crate::time::parse_date_filter(raw).map_err(AppError::Usage)?),
                None => None,
            };
            let mut value = caches
                .list_raw()
                .await
                .map_err(|error| map_ci_not_found(error, "`ifg cache`", "CI caches"))?;
            let Some(items) = value.as_array_mut() else {
                return Err(AppError::Other(
                    "cache list response is not an array".into(),
                ));
            };
            if let Some((after, before)) = range {
                let mut kept = Vec::new();
                for item in items.drain(..) {
                    let Some(iso) = item.get("created_at").and_then(|value| value.as_str()) else {
                        return Err(AppError::Other(
                            "--created needs cache created_at metadata, but an entry has none; the server may predate timestamped cache entries"
                                .into(),
                        ));
                    };
                    match crate::time::in_range(iso, after, before) {
                        Some(true) => kept.push(item),
                        Some(false) => {}
                        None => {
                            return Err(AppError::Other(format!(
                                "--created could not parse cache created_at '{iso}'"
                            )))
                        }
                    }
                }
                *items = kept;
            }
            if let Some(limit) = limit {
                let limit = usize::try_from(*limit).unwrap_or(usize::MAX);
                items.truncate(limit);
            }
            if structured {
                show(cli, &value);
                return Ok(());
            }
            if items.is_empty() {
                if range.is_some() {
                    output::line!("No CI caches match that filter in {repo}.");
                } else {
                    output::line!("No CI caches in {repo}.");
                }
                return Ok(());
            }
            let rows: Vec<Vec<String>> = items
                .iter()
                .map(|entry| {
                    vec![
                        entry["id"].to_string(),
                        entry["size"].to_string(),
                        entry["key_hash"].as_str().unwrap_or("").to_string(),
                        short_date(entry["created_at"].as_str()),
                        short_date(entry["last_accessed_at"].as_str()),
                        short_date(entry["expires_at"].as_str()),
                    ]
                })
                .collect();
            output::print_table(
                &[
                    "ID",
                    "SIZE",
                    "KEY SHA-256",
                    "CREATED",
                    "LAST USED",
                    "EXPIRES",
                ],
                &rows,
            );
            Ok(())
        }
        CacheCommand::Delete {
            id,
            yes,
            all,
            reference,
            succeed_on_no_caches,
            dry_run,
        } => {
            if *all || reference.is_some() {
                return delete_all(
                    cli,
                    &ctx,
                    &repo,
                    *yes,
                    *succeed_on_no_caches,
                    *dry_run,
                    reference.as_deref(),
                )
                .await;
            }
            let id = id.ok_or_else(|| AppError::Usage("cache id or --all is required".into()))?;
            if !yes
                && !confirm(&format!(
                    "Delete CI cache {id} from {repo}? The next job needing it will rebuild it."
                ))?
            {
                output::line!("Aborted.");
                return Ok(());
            }
            caches
                .delete_raw(id)
                .await
                .map_err(|error| map_ci_not_found(error, "`ifg cache delete`", "CI cache entry"))?;
            if structured {
                show(cli, &json!({"deleted": true, "id": id}));
            } else {
                output::line!("Deleted CI cache {id}.");
            }
            Ok(())
        }
    }
}

fn short_date(iso: Option<&str>) -> String {
    crate::output::human_time(iso)
}

#[allow(clippy::too_many_arguments)]
async fn delete_all(
    cli: &Cli,
    ctx: &super::CommandContext,
    repo: &crate::context::RepoContext,
    yes: bool,
    succeed_on_no_caches: bool,
    dry_run: bool,
    reference: Option<&str>,
) -> Result<(), AppError> {
    let reference = reference.map(|value| {
        if value.starts_with("refs/") {
            value.to_owned()
        } else {
            format!("refs/heads/{value}")
        }
    });
    if reference.as_deref().is_some_and(|value| {
        value.len() > 255
            || !(value.starts_with("refs/heads/") || value.starts_with("refs/tags/"))
            || value.ends_with('/')
            || value.chars().any(char::is_control)
    }) {
        return Err(AppError::Usage(
            "--ref must be a branch or fully qualified branch/tag ref".into(),
        ));
    }
    let caches = ctx.client.caches(&repo.owner, &repo.name);
    let inventory = caches
        .inventory_raw()
        .await
        .map_err(|e| map_ci_not_found(e, "`ifg cache delete --all`", "CI cache inventory"))?;
    let version = inventory
        .get("inventory_version")
        .and_then(serde_json::Value::as_u64);
    if !matches!(version, Some(1 | 2)) || (reference.is_some() && version != Some(2)) {
        return Err(AppError::Other(
            "server does not support complete cache inventories; no deletion was attempted".into(),
        ));
    }
    let repo_id = inventory
        .get("repo_id")
        .and_then(serde_json::Value::as_i64)
        .filter(|id| *id > 0)
        .ok_or_else(|| AppError::Other("cache inventory has no repository id".into()))?;
    let entries = inventory
        .get("entries")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| AppError::Other("cache inventory has no entries array".into()))?;
    let mut ids = Vec::with_capacity(entries.len());
    let mut seen = std::collections::HashSet::new();
    let mut shared = Vec::new();
    let mut unknown = Vec::new();
    for entry in entries {
        let id = entry
            .get("id")
            .and_then(serde_json::Value::as_i64)
            .filter(|id| *id > 0)
            .ok_or_else(|| {
                AppError::Other(
                    "cache inventory contains an invalid id; no deletion was attempted".into(),
                )
            })?;
        if !seen.insert(id) {
            return Err(AppError::Other(
                "cache inventory contains duplicate ids; no deletion was attempted".into(),
            ));
        }
        if let Some(reference) = reference.as_deref() {
            match entry.get("refs") {
                Some(serde_json::Value::Null) => {
                    unknown.push(id);
                    continue;
                }
                Some(serde_json::Value::Array(refs))
                    if !refs.is_empty() && refs.iter().all(serde_json::Value::is_string) =>
                {
                    if refs.iter().any(|value| value.as_str() == Some(reference)) {
                        if refs.len() == 1 {
                            ids.push(id);
                        } else {
                            shared.push(id);
                        }
                    }
                }
                _ => {
                    return Err(AppError::Other(
                        "cache inventory has invalid ref provenance; no deletion was attempted"
                            .into(),
                    ))
                }
            }
        } else {
            ids.push(id);
        }
    }
    if dry_run {
        let result = json!({"repository_id":repo_id,"ref":reference,"planned":ids,"shared":shared,"unknown":unknown,"dry_run":true});
        if cli.structured() {
            show(cli, &result);
        } else {
            output::line!("{}", result);
        }
        return Ok(());
    }
    if ids.is_empty() {
        if reference.is_some() {
            let result = json!({"repository_id":repo_id,"ref":reference,"planned":[],"deleted":[],"shared":shared,"unknown":unknown,"failed":[],"unattempted":[]});
            if cli.structured() {
                show(cli, &result);
            } else {
                output::line!("{result}");
            }
            return if succeed_on_no_caches {
                Ok(())
            } else {
                Err(AppError::Exit(8))
            };
        }
        if succeed_on_no_caches {
            if cli.structured() {
                show(cli, &json!({"deleted":[],"failed":[],"unattempted":[]}));
            } else {
                output::line!("No CI caches in {repo}.");
            }
            return Ok(());
        }
        return Err(AppError::NotFound(
            "no CI caches; use --succeed-on-no-caches to treat this as success".into(),
        ));
    }
    if !cli.structured() {
        output::line!(
            "Planned cache IDs in {repo}: {}",
            ids.iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    if !yes && !confirm(&format!("Delete {} CI caches from {repo}?", ids.len()))? {
        return Err(AppError::Other(
            "cache deletion aborted; no entries were deleted".into(),
        ));
    }
    let mut deleted = Vec::new();
    let mut failed = Vec::new();
    let mut unattempted = Vec::new();
    let mut exit = None;
    let mut cancel = Box::pin(tokio::signal::ctrl_c());
    for (index, cache_id) in ids.iter().enumerate() {
        let request = async {
            let current = ctx.client.repos().get_raw(&repo.owner, &repo.name).await?;
            if current.get("id").and_then(serde_json::Value::as_i64) != Some(repo_id) {
                return Err(AppError::Other("repository identity changed".into()));
            }
            if let Some(reference) = reference.as_deref() {
                caches.delete_for_ref_raw(*cache_id, reference).await?;
            } else {
                caches.delete_raw(*cache_id).await?;
            }
            Ok::<(), AppError>(())
        };
        let result = tokio::select! { _ = &mut cancel => None, result = request => Some(result) };
        match result {
            Some(Ok(())) => deleted.push(*cache_id),
            other => {
                let (code, reason) = match other {
                    Some(Err(e)) => {
                        let reason = if reference.is_some()
                            && matches!(e.kind(), crate::error::ErrorKind::NotFound)
                        {
                            "cache or conditional-delete endpoint unavailable".to_string()
                        } else {
                            format!("{} error", e.kind().as_str())
                        };
                        (e.exit_code(), reason)
                    }
                    None => (
                        130,
                        "interrupted; outcome of current item may be unknown".into(),
                    ),
                    _ => unreachable!(),
                };
                failed.push(json!({"id":cache_id,"error":output::sanitize(&reason)}));
                unattempted.extend_from_slice(&ids[index + 1..]);
                exit = Some(code);
                break;
            }
        }
    }
    let result = json!({"repository_id":repo_id,"ref":reference,"planned":ids,"shared":shared,"unknown":unknown,"deleted":deleted,"failed":failed,"unattempted":unattempted});
    if cli.structured() {
        show(cli, &result);
    } else {
        output::line!("{}", result);
    }
    if let Some(code) = exit {
        return Err(AppError::Exit(code));
    }
    Ok(())
}
