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
    let structured = cli.json || cli.template.is_some();
    let caches = ctx.client.caches(&repo.owner, &repo.name);
    match command {
        CacheCommand::List { limit } => {
            if structured {
                let mut value = caches
                    .list_raw()
                    .await
                    .map_err(|error| map_ci_not_found(error, "`ifg cache`", "CI caches"))?;
                if let (Some(limit), Some(items)) = (limit, value.as_array_mut()) {
                    let limit = usize::try_from(*limit).unwrap_or(usize::MAX);
                    items.truncate(limit);
                }
                show(cli, &value);
                return Ok(());
            }
            let mut items = caches
                .list()
                .await
                .map_err(|error| map_ci_not_found(error, "`ifg cache`", "CI caches"))?;
            if let Some(limit) = limit {
                let limit = usize::try_from(*limit).unwrap_or(usize::MAX);
                items.truncate(limit);
            }
            if items.is_empty() {
                output::line!("No CI caches in {repo}.");
                return Ok(());
            }
            let rows: Vec<Vec<String>> = items
                .iter()
                .map(|entry| {
                    vec![
                        entry.id.to_string(),
                        entry.size.to_string(),
                        entry.key_hash.clone(),
                        short_date(entry.created_at.as_deref()),
                        short_date(entry.last_accessed_at.as_deref()),
                        short_date(entry.expires_at.as_deref()),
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
