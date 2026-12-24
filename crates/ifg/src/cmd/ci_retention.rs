//! `ifg ci retention …`: read, edit, preview and clean the repository CI
//! retention policy. All routes require repository admin.

use super::{map_unavailable, show, CommandContext};
use crate::cli::{CiRetentionCommand, Cli};
use crate::context::RepoContext;
use crate::error::AppError;
use crate::output;

pub async fn run(
    command: &CiRetentionCommand,
    cli: &Cli,
    ctx: &CommandContext,
    repo: &RepoContext,
) -> Result<(), AppError> {
    let retention = ctx.client.retention(&repo.owner, &repo.name);
    let feature = "`ifg ci retention`";
    match command {
        CiRetentionCommand::Show => {
            let value = retention
                .get_raw()
                .await
                .map_err(|error| map_unavailable(error, feature, "CI retention policy"))?;
            if cli.structured() {
                show(cli, &value);
                return Ok(());
            }
            let rows = vec![
                vec![
                    "artifact retention (days)".into(),
                    value["artifact_retention_days"].to_string(),
                ],
                vec![
                    "cache retention (days)".into(),
                    value["cache_retention_days"].to_string(),
                ],
            ];
            output::print_table(&["FIELD", "VALUE"], &rows);
            Ok(())
        }
        CiRetentionCommand::Set {
            artifact_days,
            cache_days,
        } => {
            if artifact_days.is_none() && cache_days.is_none() {
                return Err(AppError::Usage(
                    "ci retention set needs --artifact-days and/or --cache-days".into(),
                ));
            }
            if let Some(days) = artifact_days {
                if !(1..=3650).contains(days) {
                    return Err(AppError::Usage(
                        "retention days must be between 1 and 3650".into(),
                    ));
                }
            }
            if let Some(days) = cache_days {
                if !(1..=3650).contains(days) {
                    return Err(AppError::Usage(
                        "retention days must be between 1 and 3650".into(),
                    ));
                }
            }
            let current = retention
                .get_raw()
                .await
                .map_err(|error| map_unavailable(error, feature, "CI retention policy"))?;
            let artifact = artifact_days.unwrap_or_else(|| {
                current["artifact_retention_days"]
                    .as_i64()
                    .and_then(|value| i32::try_from(value).ok())
                    .unwrap_or(30)
            });
            let cache = cache_days.unwrap_or_else(|| {
                current["cache_retention_days"]
                    .as_i64()
                    .and_then(|value| i32::try_from(value).ok())
                    .unwrap_or(7)
            });
            let value = retention
                .put_raw(artifact, cache)
                .await
                .map_err(|error| map_unavailable(error, feature, "CI retention policy"))?;
            if cli.structured() {
                show(cli, &value);
            } else {
                output::line!(
                    "Updated retention for {repo}: artifacts {artifact} days, caches {cache} days."
                );
            }
            Ok(())
        }
        CiRetentionCommand::Preview => {
            let value = retention
                .preview_raw()
                .await
                .map_err(|error| map_unavailable(error, feature, "expired CI resources preview"))?;
            if cli.structured() {
                show(cli, &value);
                return Ok(());
            }
            let artifacts = value["artifacts"].as_array().cloned().unwrap_or_default();
            let caches = value["caches"].as_array().cloned().unwrap_or_default();
            output::line!(
                "Expired in {repo}: {} artifact(s) ({} bytes), {} cache(s) ({} bytes).",
                value["artifact_count"]
                    .as_u64()
                    .unwrap_or(artifacts.len() as u64),
                value["artifact_bytes"].as_i64().unwrap_or(0),
                value["cache_count"].as_u64().unwrap_or(caches.len() as u64),
                value["cache_bytes"].as_i64().unwrap_or(0)
            );
            if !artifacts.is_empty() {
                let rows: Vec<Vec<String>> = artifacts
                    .iter()
                    .map(|item| {
                        vec![
                            item["id"].to_string(),
                            item["job_id"].to_string(),
                            output::sanitize(item["name"].as_str().unwrap_or("")),
                            item["size"].to_string(),
                            item["expires_at"].as_str().unwrap_or("—").to_string(),
                        ]
                    })
                    .collect();
                output::print_table(&["ARTIFACT", "JOB", "NAME", "SIZE", "EXPIRES"], &rows);
            }
            if !caches.is_empty() {
                let rows: Vec<Vec<String>> = caches
                    .iter()
                    .map(|item| {
                        vec![
                            item["id"].to_string(),
                            item["key_hash"].as_str().unwrap_or("").to_string(),
                            item["size"].to_string(),
                            item["expires_at"].as_str().unwrap_or("—").to_string(),
                        ]
                    })
                    .collect();
                output::print_table(&["CACHE", "KEY SHA-256", "SIZE", "EXPIRES"], &rows);
            }
            Ok(())
        }
        CiRetentionCommand::Cleanup { yes } => {
            if !yes
                && !super::confirm(&format!(
                    "Delete all expired artifacts and caches in {repo}? Run `ifg ci retention preview` to inspect them first."
                ))?
            {
                output::line!("Aborted.");
                return Ok(());
            }
            let value = retention
                .cleanup_raw()
                .await
                .map_err(|error| map_unavailable(error, feature, "CI retention cleanup"))?;
            if cli.structured() {
                show(cli, &value);
            } else {
                output::line!(
                    "Removed {} artifact(s) and {} cache(s) from {repo} ({} failure(s)).",
                    value["artifacts_deleted"].as_u64().unwrap_or(0),
                    value["caches_deleted"].as_u64().unwrap_or(0),
                    value["failures"].as_u64().unwrap_or(0)
                );
            }
            Ok(())
        }
    }
}
