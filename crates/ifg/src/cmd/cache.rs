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
        CacheCommand::Delete { id, yes } => {
            if !yes
                && !confirm(&format!(
                    "Delete CI cache {id} from {repo}? The next job needing it will rebuild it."
                ))?
            {
                output::line!("Aborted.");
                return Ok(());
            }
            caches
                .delete_raw(*id)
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
