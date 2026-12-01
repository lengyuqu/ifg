//! `ifg repo import …` — import tasks and partial CNB retries.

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
            wiki,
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
            if *git_only {
                for field in [
                    "import_issues",
                    "import_pull_requests",
                    "import_releases",
                    "import_labels",
                    "import_milestones",
                ] {
                    body[field] = json!(false);
                }
            }
            if *wiki {
                body["import_wiki"] = json!(true);
            }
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
                        vec![
                            task["id"].to_string(),
                            field(task, "platform"),
                            target(task),
                            field(task, "status"),
                        ]
                    })
                    .collect::<Vec<_>>();
                output::print_table(&["ID", "PLATFORM", "REPOSITORY", "STATUS"], &rows);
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
    let stats = match &task["stats"] {
        Value::String(value) => serde_json::from_str(value).ok(),
        Value::Object(_) => Some(task["stats"].clone()),
        _ => None,
    };
    if let Some(failures) = stats
        .as_ref()
        .and_then(|stats| stats["failures"].as_array())
    {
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
