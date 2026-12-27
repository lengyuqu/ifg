//! `ifg cache …`: list and delete repository CI caches.
//!
//! Both commands are repository-admin operations; the server refuses runner
//! tokens on these routes. Cache entries are shown by id and key hash, never
//! by the original key (only its SHA-256 is stored).

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{bootstrap, confirm, map_ci_not_found, show};
use crate::cli::{CacheCommand, CacheSort, Cli, ListOrder};
use crate::context::resolve_repo;
use crate::error::AppError;
use crate::output;

fn valid_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn key_filter(key: Option<&str>, digest: Option<&str>) -> Result<Option<String>, AppError> {
    if let Some(key) = key {
        // Match IronForge runner's cache_spec after job environment expansion.
        if !(1..=512).contains(&key.len()) {
            return Err(AppError::Usage("--key requires 1-512 UTF-8 bytes".into()));
        }
        return Ok(Some(format!("{:x}", Sha256::digest(key.as_bytes()))));
    }
    if digest.is_some_and(|value| !valid_digest(value)) {
        return Err(AppError::Usage(
            "--key-hash requires a full SHA-256 digest (64 hex digits)".into(),
        ));
    }
    Ok(digest.map(str::to_ascii_lowercase))
}

pub async fn run(command: &CacheCommand, cli: &Cli) -> Result<(), AppError> {
    let ctx = bootstrap(cli)?;
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    let structured = cli.structured();
    let caches = ctx.client.caches(&repo.owner, &repo.name);
    match command {
        CacheCommand::List {
            key,
            key_hash,
            branch,
            created,
            last_accessed,
            min_size,
            max_size,
            sort,
            order,
            limit,
        } => {
            let digest = key_filter(key.as_deref(), key_hash.as_deref())?;
            let reference = branch.as_deref().map(normalize_ref).transpose()?;
            if matches!((min_size,max_size),(Some(min),Some(max)) if min>max) {
                return Err(AppError::Usage(
                    "--min-size cannot exceed --max-size".into(),
                ));
            }
            let range = created
                .as_deref()
                .map(crate::time::parse_date_filter)
                .transpose()
                .map_err(AppError::Usage)?;
            let access = last_accessed
                .as_deref()
                .map(crate::time::parse_date_filter)
                .transpose()
                .map_err(AppError::Usage)?;
            let size_filter = min_size.is_some() || max_size.is_some();
            let mut value = if let Some(reference) = reference.as_deref() {
                let inventory = caches.inventory_raw().await.map_err(|e| {
                    map_ci_not_found(e, "`ifg cache list --ref`", "CI cache inventory")
                })?;
                let (_, entries) = classify(inventory, Some(reference))?;
                let mut rows = Vec::new();
                let mut unknown = 0;
                for (_, mut row, scope) in entries {
                    let label = match scope {
                        Scope::Exclusive => "exclusive",
                        Scope::Shared => "shared",
                        Scope::Unknown => {
                            unknown += 1;
                            continue;
                        }
                        Scope::Other => continue,
                    };
                    row["ref_scope"] = json!(label);
                    rows.push(row);
                }
                if unknown > 0 {
                    eprintln!("ifg: skipped {unknown} cache entries with unknown ref history");
                }
                Value::Array(rows)
            } else {
                caches
                    .list_raw()
                    .await
                    .map_err(|error| map_ci_not_found(error, "`ifg cache`", "CI caches"))?
            };
            let Some(items) = value.as_array_mut() else {
                return Err(AppError::Other(
                    "cache list response is not an array".into(),
                ));
            };
            if let Some(expected) = &digest {
                if items
                    .iter()
                    .any(|row| !row["key_hash"].as_str().is_some_and(valid_digest))
                {
                    return Err(AppError::Other("missing or invalid cache key_hash".into()));
                }
                items.retain(|row| {
                    row["key_hash"]
                        .as_str()
                        .is_some_and(|hash| hash.eq_ignore_ascii_case(expected))
                });
            }
            for (range, key, flag) in [
                (range, "created_at", "--created"),
                (access, "last_accessed_at", "--last-accessed"),
            ] {
                if let Some((after, before)) = range {
                    let mut kept = Vec::new();
                    for item in items.drain(..) {
                        let matched = item[key]
                            .as_str()
                            .and_then(|s| crate::time::in_range(s, after, before))
                            .ok_or_else(|| {
                                AppError::Other(format!("{flag} needs valid cache {key} metadata"))
                            })?;
                        if matched {
                            kept.push(item);
                        }
                    }
                    *items = kept;
                }
            }
            if size_filter {
                let mut kept = Vec::new();
                for item in items.drain(..) {
                    let size = item["size"]
                        .as_u64()
                        .ok_or_else(|| AppError::Other("missing or invalid cache size".into()))?;
                    if size >= min_size.unwrap_or(0) && size <= max_size.unwrap_or(u64::MAX) {
                        kept.push(item);
                    }
                }
                *items = kept;
            }
            if sort.is_some() || order.is_some() {
                let sort = sort.unwrap_or(CacheSort::LastAccessedAt);
                let order = order.unwrap_or(ListOrder::Desc);
                match sort {
                    CacheSort::CreatedAt => super::list_sort::by_time(items, "created_at", order)?,
                    CacheSort::LastAccessedAt => {
                        super::list_sort::by_time(items, "last_accessed_at", order)?
                    }
                    CacheSort::SizeInBytes => {
                        super::list_sort::by_field(items, "size", order, Value::as_u64)?
                    }
                }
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
                if range.is_some()
                    || access.is_some()
                    || size_filter
                    || digest.is_some()
                    || reference.is_some()
                {
                    output::line!("No CI caches match that filter in {repo}.");
                } else {
                    output::line!("No CI caches in {repo}.");
                }
                return Ok(());
            }
            let rows: Vec<Vec<String>> = items
                .iter()
                .map(|entry| {
                    let mut row = vec![
                        entry["id"].to_string(),
                        entry["size"].to_string(),
                        entry["key_hash"].as_str().unwrap_or("").to_string(),
                        short_date(entry["created_at"].as_str()),
                        short_date(entry["last_accessed_at"].as_str()),
                        short_date(entry["expires_at"].as_str()),
                    ];
                    if reference.is_some() {
                        row.push(entry["ref_scope"].as_str().unwrap_or_default().to_owned());
                    }
                    row
                })
                .collect();
            let mut columns = vec![
                "ID",
                "SIZE",
                "KEY SHA-256",
                "CREATED",
                "LAST USED",
                "EXPIRES",
            ];
            if reference.is_some() {
                columns.push("REF SCOPE");
            }
            output::print_table(&columns, &rows);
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

fn normalize_ref(value: &str) -> Result<String, AppError> {
    let reference = if value.starts_with("refs/") {
        value.to_owned()
    } else {
        format!("refs/heads/{value}")
    };
    if reference.len() > 255
        || !(reference.starts_with("refs/heads/") || reference.starts_with("refs/tags/"))
        || reference.ends_with('/')
        || reference.contains("//")
        || reference.chars().any(|ch| ch.is_control() || ch == ' ')
    {
        return Err(AppError::Usage(
            "--ref must be a branch or fully qualified branch/tag ref".into(),
        ));
    }
    Ok(reference)
}

enum Scope {
    Exclusive,
    Shared,
    Unknown,
    Other,
}

type InventoryRow = (i64, Value, Scope);

/// Validate the entire response before producing output or deleting anything.
/// No ref filter means all entries are eligible, including v1 inventories.
fn classify(
    mut inventory: Value,
    reference: Option<&str>,
) -> Result<(i64, Vec<InventoryRow>), AppError> {
    let version = inventory["inventory_version"].as_u64();
    if !matches!(version, Some(1 | 2)) || (reference.is_some() && version != Some(2)) {
        return Err(AppError::Other("server does not support complete cache inventories for this operation; upgrade IronForge".into()));
    }
    let repo_id = inventory["repo_id"]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or_else(|| AppError::Other("cache inventory has no repository id".into()))?;
    let entries = inventory
        .get_mut("entries")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| AppError::Other("cache inventory has no entries array".into()))?;
    let mut seen = std::collections::HashSet::new();
    let mut result = Vec::with_capacity(entries.len());
    for entry in entries.drain(..) {
        let id = entry["id"]
            .as_i64()
            .filter(|id| *id > 0)
            .ok_or_else(|| AppError::Other("cache inventory contains an invalid id".into()))?;
        if !seen.insert(id) {
            return Err(AppError::Other(
                "cache inventory contains duplicate ids".into(),
            ));
        }
        let scope = match (reference, entry.get("refs")) {
            (None, _) => Scope::Exclusive,
            (Some(_), Some(Value::Null)) => Scope::Unknown,
            (Some(target), Some(Value::Array(refs)))
                if !refs.is_empty()
                    && refs
                        .iter()
                        .all(|r| r.as_str().is_some_and(|s| !s.is_empty())) =>
            {
                if !refs.iter().any(|r| r.as_str() == Some(target)) {
                    Scope::Other
                } else if refs.len() == 1 {
                    Scope::Exclusive
                } else {
                    Scope::Shared
                }
            }
            _ => {
                return Err(AppError::Other(
                    "cache inventory has invalid ref provenance".into(),
                ))
            }
        };
        result.push((id, entry, scope));
    }
    Ok((repo_id, result))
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
    let reference = reference.map(normalize_ref).transpose()?;
    let caches = ctx.client.caches(&repo.owner, &repo.name);
    let inventory = caches
        .inventory_raw()
        .await
        .map_err(|e| map_ci_not_found(e, "`ifg cache delete --all`", "CI cache inventory"))?;
    let (repo_id, entries) = classify(inventory, reference.as_deref())?;
    let mut ids = Vec::with_capacity(entries.len());
    let mut shared = Vec::new();
    let mut unknown = Vec::new();
    for (id, _, scope) in entries {
        match scope {
            Scope::Exclusive => ids.push(id),
            Scope::Shared => shared.push(id),
            Scope::Unknown => unknown.push(id),
            Scope::Other => {}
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
