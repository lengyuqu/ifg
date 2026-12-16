//! `ifg repo import …` — import tasks, full-migration flags and partial retries.

use std::time::Duration;

use ifg_client::{Client, Method};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use tokio::time::{sleep, timeout_at, Instant};

use crate::cli::{Cli, RepoImportCommand};
use crate::error::AppError;
use crate::output;

use super::{read_input, show, CommandContext};

pub(crate) async fn run(
    ctx: &CommandContext,
    command: &RepoImportCommand,
    cli: &Cli,
) -> Result<(), AppError> {
    let client = &ctx.client;
    match command {
        RepoImportCommand::Start {
            source_url,
            platform,
            owner,
            name,
            source_token_file,
            git_only,
            full,
            issues,
            no_issues,
            pull_requests,
            no_pull_requests,
            releases,
            no_releases,
            labels,
            no_labels,
            milestones,
            no_milestones,
            wiki,
            no_wiki,
            webhooks,
            no_webhooks,
            release_assets,
            no_release_assets,
            wait,
        } => {
            if has_url_credentials(source_url) {
                return Err(AppError::Usage(
                    "use --source-token-file for source credentials".into(),
                ));
            }
            let owner = match owner {
                Some(owner) => owner.clone(),
                None => super::repo::account_name(ctx).await?,
            };
            let mut body =
                json!({"platform": platform, "source_url": source_url, "target_owner": owner});
            if let Some(name) = name {
                body["target_name"] = json!(name);
            }
            if let Some(source) = source_token_file {
                let secret = read_input(source, "source token")?;
                if secret.trim().is_empty() {
                    return Err(AppError::Usage("source token is empty".into()));
                }
                body["auth_token"] = json!(secret.trim());
            }
            // A preset supplies the base value for every metadata family;
            // explicit per-family flags win over it. Without a preset, unset
            // families are omitted so the server's own defaults apply.
            let preset = if *git_only {
                Some(false)
            } else if *full {
                Some(true)
            } else {
                None
            };
            let mut family = |field: &str, on: bool, off: bool| {
                let value = if on {
                    Some(true)
                } else if off {
                    Some(false)
                } else {
                    preset
                };
                if let Some(value) = value {
                    body[field] = json!(value);
                }
            };
            family("import_issues", *issues, *no_issues);
            family("import_pull_requests", *pull_requests, *no_pull_requests);
            family("import_releases", *releases, *no_releases);
            family("import_labels", *labels, *no_labels);
            family("import_milestones", *milestones, *no_milestones);
            family("import_wiki", *wiki, *no_wiki);
            family("import_webhooks", *webhooks, *no_webhooks);
            family("import_release_assets", *release_assets, *no_release_assets);
            let task = task_request(client, Method::POST, "imports", Some(&body)).await?;
            if wait.wait {
                return wait_for_import(client, cli, task_id(&task)?, Some(task), wait.timeout)
                    .await;
            }
            show_task(cli, &task);
        }
        RepoImportCommand::List => {
            let mut tasks: Vec<Value> = request(client, Method::GET, "imports", None).await?;
            for task in &mut tasks {
                redact_task(task);
            }
            if cli.json || cli.template.is_some() {
                show(cli, &Value::Array(tasks));
            } else if tasks.is_empty() {
                output::line!("No import tasks.");
            } else {
                let rows = tasks
                    .iter()
                    .map(|task| {
                        let stats = task_stats(task);
                        vec![
                            task["id"].to_string(),
                            field(task, "platform"),
                            target(task),
                            field(task, "status"),
                            stats.as_ref().map(imported_counts).unwrap_or_default(),
                            stats.as_ref().map(skipped_counts).unwrap_or_default(),
                            stats
                                .as_ref()
                                .map(|stats| failure_count(stats).to_string())
                                .unwrap_or_default(),
                        ]
                    })
                    .collect::<Vec<_>>();
                output::print_table(
                    &[
                        "ID",
                        "PLATFORM",
                        "REPOSITORY",
                        "STATUS",
                        "IMPORTED",
                        "SKIPPED",
                        "FAILED",
                    ],
                    &rows,
                );
            }
        }
        RepoImportCommand::Status { id } => show_task(cli, &get_task(client, *id).await?),
        RepoImportCommand::Wait { id, timeout } => {
            return wait_for_import(client, cli, *id, None, *timeout).await;
        }
        RepoImportCommand::Retry { id, wait } => {
            let task =
                task_request(client, Method::POST, &format!("imports/{id}/retry"), None).await?;
            if wait.wait {
                return wait_for_import(client, cli, *id, Some(task), wait.timeout).await;
            }
            show_task(cli, &task);
        }
    }
    Ok(())
}

async fn get_task(client: &Client, id: i64) -> Result<Value, AppError> {
    let task = task_request(client, Method::GET, &format!("imports/{id}"), None).await?;
    if task_id(&task)? != id {
        return Err(AppError::Other(format!(
            "server returned a different import task than {id}"
        )));
    }
    Ok(task)
}

async fn task_request(
    client: &Client,
    method: Method,
    path: &str,
    body: Option<&Value>,
) -> Result<Value, AppError> {
    let mut task = request(client, method, path, body).await?;
    task_id(&task)?;
    redact_task(&mut task);
    Ok(task)
}

async fn request<T: DeserializeOwned>(
    client: &Client,
    method: Method,
    path: &str,
    body: Option<&Value>,
) -> Result<T, AppError> {
    let bytes = client.raw(method, path, body).await?;
    // Old servers can include the stored source token in task responses.
    serde_json::from_slice(&bytes)
        .map_err(|_| AppError::Other("server returned an invalid import response".into()))
}

fn task_id(task: &Value) -> Result<i64, AppError> {
    task["id"]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or_else(|| AppError::Other("server did not return an import task ID".into()))
}

fn has_url_credentials(source: &str) -> bool {
    url::Url::parse(source).is_ok_and(|url| {
        url.password().is_some()
            || (matches!(url.scheme(), "http" | "https") && !url.username().is_empty())
    })
}

fn redact_task(task: &mut Value) {
    if let Some(fields) = task.as_object_mut() {
        fields.remove("auth_token_encrypted");
        fields.remove("auth_token");
        if fields
            .get("source_url")
            .and_then(Value::as_str)
            .is_some_and(has_url_credentials)
        {
            fields.insert("source_url".into(), json!("[REDACTED]"));
        }
    }
}

async fn wait_for_import(
    client: &Client,
    cli: &Cli,
    id: i64,
    initial: Option<Value>,
    timeout: u64,
) -> Result<(), AppError> {
    let deadline = Instant::now()
        .checked_add(Duration::from_secs(timeout))
        .ok_or_else(|| AppError::Usage("import wait timeout is too large".into()))?;
    let task = timeout_at(deadline, async {
        let mut task = match initial {
            Some(task) if task_id(&task)? == id => task,
            Some(_) => {
                return Err(AppError::Other(format!(
                    "server returned a different import task than {id}"
                )))
            }
            None => get_task(client, id).await?,
        };
        while matches!(
            task["status"].as_str(),
            Some("pending" | "cloning" | "importing")
        ) {
            sleep(Duration::from_secs(1)).await;
            task = get_task(client, id).await?;
        }
        Ok(task)
    })
    .await
    .map_err(|_| AppError::Other(format!("timed out waiting for import {id}")))??;
    show_task(cli, &task);
    match task["status"].as_str() {
        Some("completed") => Ok(()),
        Some("partial" | "failed") => Err(AppError::Other(format!(
            "import {id} finished with status {}",
            field(&task, "status")
        ))),
        _ => Err(AppError::Other(format!(
            "import {id} has unknown status {}",
            field(&task, "status")
        ))),
    }
}

fn field(value: &Value, key: &str) -> String {
    output::sanitize(value[key].as_str().unwrap_or(""))
}

fn target(task: &Value) -> String {
    format!(
        "{}/{}",
        field(task, "target_owner"),
        field(task, "target_name")
    )
}

/// The task's `stats` is a JSON string on current servers and may already be
/// an object on older/newer shapes; both are accepted.
fn task_stats(task: &Value) -> Option<Value> {
    match &task["stats"] {
        Value::String(value) => serde_json::from_str(value).ok(),
        Value::Object(_) => Some(task["stats"].clone()),
        _ => None,
    }
}

fn stat(stats: &Value, key: &str) -> u64 {
    stats[key].as_u64().unwrap_or(0)
}

fn imported_counts(stats: &Value) -> String {
    format!(
        "labels={} milestones={} issues={} comments={} pull_requests={} reviews={} releases={} release_assets={} webhooks={} wiki_pages={}",
        stat(stats, "labels_imported"),
        stat(stats, "milestones_imported"),
        stat(stats, "issues_imported"),
        stat(stats, "issue_comments_imported"),
        stat(stats, "prs_imported"),
        stat(stats, "pr_reviews_imported"),
        stat(stats, "releases_imported"),
        stat(stats, "release_assets_imported"),
        stat(stats, "webhooks_imported"),
        stat(stats, "wiki_pages_imported"),
    )
}

fn skipped_counts(stats: &Value) -> String {
    format!(
        "pull_requests={} release_assets={}",
        stat(stats, "prs_skipped_unmapped_source"),
        stat(stats, "release_assets_skipped"),
    )
}

fn failure_count(stats: &Value) -> usize {
    stats["failures"]
        .as_array()
        .map_or(0, |failures| failures.len())
}

fn show_task(cli: &Cli, task: &Value) {
    if cli.json || cli.template.is_some() {
        show(cli, task);
        return;
    }
    output::line!(
        "Import {} for {} is {}.",
        task["id"],
        target(task),
        field(task, "status")
    );
    if let Some(progress) = task["progress"].as_u64() {
        output::line!("{progress}% {}", field(task, "stage"));
    }
    if let Some(error) = task["error"].as_str() {
        output::line!("{}", output::sanitize(error));
    }
    if let Some(stats) = task_stats(task) {
        output::line!("Imported: {}", imported_counts(&stats));
        output::line!("Skipped: {}", skipped_counts(&stats));
        output::line!("Failed: {}", failure_count(&stats));
        if stat(&stats, "repo_metadata_fields_applied") > 0 {
            output::line!(
                "Repository metadata fields applied: {}",
                stat(&stats, "repo_metadata_fields_applied")
            );
        }
        if stat(&stats, "webhooks_secret_reentry_required") > 0 {
            output::line!(
                "Webhook secrets to re-enter manually: {}",
                stat(&stats, "webhooks_secret_reentry_required")
            );
        }
        if let Some(failures) = stats["failures"].as_array() {
            let rows = failures
                .iter()
                .map(|failure| {
                    vec![
                        field(failure, "object"),
                        failure["source_number"]
                            .as_i64()
                            .map(|number| number.to_string())
                            .unwrap_or_default(),
                        field(failure, "reason"),
                    ]
                })
                .collect::<Vec<_>>();
            if !rows.is_empty() {
                output::print_table(&["OBJECT", "SOURCE NUMBER", "REASON"], &rows);
            }
        }
    }
}
