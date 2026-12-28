//! `ifg ci …` (design doc §4.5). Follow job logs over WebSocket, with HTTP
//! polling as a fallback.

use std::io;
use std::time::Duration;

use serde_json::Value;
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Error as WebSocketError};

use ifg_client::{FailureSummary, Job, PipelineDetail, PipelineFilters};

use super::{bootstrap, confirm, map_ci_not_found, show};
use crate::cli::{CiArtifactCommand, CiCommand, Cli};
use crate::context::{resolve_repo, RepoContext};
use crate::error::AppError;
use crate::output;

const DEFAULT_LIMIT: u64 = 30;
const POLL_INTERVAL: Duration = Duration::from_secs(2);
const WS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

pub async fn run_history(command: &crate::cli::RunCommand, cli: &Cli) -> Result<(), AppError> {
    use crate::cli::RunCommand;
    let history = match command {
        RunCommand::View(args) => {
            let ctx = bootstrap(cli)?;
            let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
            return view(&ctx, cli, &repo, args, cli.verbose > 0).await;
        }
        RunCommand::Watch {
            options,
            interval,
            exit_status,
        } => {
            let ctx = bootstrap(cli)?;
            let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
            return watch(
                &ctx,
                cli,
                &repo,
                options,
                Duration::from_secs(*interval),
                *exit_status,
            )
            .await;
        }
        RunCommand::List(args) => CiCommand::Runs(args.clone()),
        RunCommand::Cancel { id } => CiCommand::Cancel { id: *id },
        RunCommand::Rerun(args) => CiCommand::Retry(args.clone()),
        RunCommand::Delete(args) => CiCommand::Delete(args.clone()),
        RunCommand::Download(args) => CiCommand::Download(args.clone()),
    };
    run(&history, cli).await
}

pub async fn run(command: &CiCommand, cli: &Cli) -> Result<(), AppError> {
    let ctx = bootstrap(cli)?;
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    match command {
        CiCommand::Run {
            ref_name,
            wait,
            timeout,
        } => {
            if *wait && *timeout == 0 {
                return Err(AppError::Usage("--timeout must be positive".into()));
            }
            let ci = ctx.client.ci(&repo.owner, &repo.name);
            let created = ci.trigger(ref_name.as_deref()).await?;
            let id = created["id"]
                .as_i64()
                .ok_or_else(|| AppError::Other("trigger response lacks pipeline id".into()))?;
            if *wait {
                eprintln!("Triggered pipeline {id}; waiting for completion");
                wait_pipeline(&ctx, cli, &repo, id, *timeout).await
            } else {
                print_result(cli, &created);
                Ok(())
            }
        }
        CiCommand::Wait { id, timeout } => wait_pipeline(&ctx, cli, &repo, *id, *timeout).await,
        CiCommand::Runs(crate::cli::CiRunsArgs {
            branch,
            status,
            commit,
            workflow,
            event,
            user,
            created,
            limit,
        }) => {
            runs(
                &ctx,
                cli,
                &repo,
                branch,
                status,
                commit.as_deref(),
                workflow.as_deref(),
                event.as_deref(),
                user.as_deref(),
                created.as_deref(),
                *limit,
            )
            .await
        }
        CiCommand::View(args) => view(&ctx, cli, &repo, args, false).await,
        CiCommand::Delete(crate::cli::CiDeleteArgs { id, yes }) => {
            delete(&ctx, cli, &repo, *id, *yes).await
        }
        CiCommand::Environment { command } => {
            super::ci_environments::run(command, cli, &ctx, &repo).await
        }
        CiCommand::Retention { command } => {
            super::ci_retention::run(command, cli, &ctx, &repo).await
        }
        CiCommand::Logs {
            id,
            job,
            follow,
            failed,
        } => logs(&ctx, cli, &repo, *id, job, *follow, *failed).await,
        CiCommand::Watch(options) => watch(&ctx, cli, &repo, options, POLL_INTERVAL, true).await,
        CiCommand::Cancel { id } => act(&ctx, cli, &repo, *id, "cancel").await,
        CiCommand::Retry(crate::cli::CiRetryArgs {
            id,
            job,
            failed,
            debug,
        }) => retry(&ctx, cli, &repo, *id, job.as_deref(), *failed, *debug).await,
        CiCommand::Play { id, job } => play(&ctx, cli, &repo, *id, job).await,
        CiCommand::Approve { id, job } => approve(&ctx, cli, &repo, *id, job).await,
        CiCommand::Artifacts { id } => artifacts(&ctx, cli, &repo, *id).await,
        CiCommand::Download(crate::cli::CiDownloadArgs {
            id,
            name,
            artifact,
            pattern,
            dir,
            clobber,
        }) => {
            download_artifact(
                &ctx,
                cli,
                &repo,
                *id,
                artifact.as_deref(),
                name.as_deref(),
                pattern.as_deref(),
                dir,
                *clobber,
            )
            .await
        }
        CiCommand::Artifact { command } => match command {
            CiArtifactCommand::Provenance { artifact_id } => {
                super::release_provenance::show_artifact(&ctx, cli, &repo, *artifact_id).await
            }
            CiArtifactCommand::Delete { id, artifact, yes } => {
                delete_artifact(&ctx, cli, &repo, *id, artifact, *yes).await
            }
        },
    }
}

fn print_result(cli: &Cli, value: &Value) {
    if let Some(template) = &cli.template {
        output::print_template(std::slice::from_ref(value), template);
    } else {
        output::print_json(value);
    }
}

/// Public entry point for `workflow run --wait`: the same polling and exit
/// codes `ci wait` uses, so a dispatched pipeline behaves like any other.
pub(crate) async fn wait_for_pipeline(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    id: i64,
    timeout: u64,
) -> Result<(), AppError> {
    wait_pipeline(ctx, cli, repo, id, timeout).await
}

async fn wait_pipeline(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    id: i64,
    timeout: u64,
) -> Result<(), AppError> {
    if timeout == 0 {
        return Err(AppError::Usage("--timeout must be positive".into()));
    }
    let deadline = tokio::time::Instant::now()
        .checked_add(std::time::Duration::from_secs(timeout))
        .ok_or_else(|| AppError::Usage("--timeout is too large".into()))?;
    let ci = ctx.client.ci(&repo.owner, &repo.name);
    loop {
        let result = tokio::time::timeout_at(deadline, ci.get_raw(id))
            .await
            .map_err(|_| {
                AppError::Other(format!("pipeline {id} did not finish within {timeout}s"))
            })??;
        let status = result["pipeline"]["status"]
            .as_str()
            .ok_or_else(|| AppError::Other(format!("pipeline {id} response lacks status")))?;
        match status {
            "success" | "succeeded" => {
                print_result(cli, &result);
                return Ok(());
            }
            "failed" | "failure" | "error" | "canceled" | "cancelled" => {
                print_result(cli, &result);
                return Err(AppError::Other(format!(
                    "pipeline {id} finished with status {status}"
                )));
            }
            "manual" | "waiting_approval" => {
                print_result(cli, &result);
                return Err(AppError::Other(format!(
                    "pipeline {id} is blocked ({status}); inspect jobs with ifg ci view {id}"
                )));
            }
            "pending" | "running" => {}
            _ => {
                return Err(AppError::Other(format!(
                    "pipeline {id} has unknown status {status}"
                )))
            }
        }
        tokio::time::timeout_at(deadline, tokio::time::sleep(POLL_INTERVAL))
            .await
            .map_err(|_| {
                AppError::Other(format!("pipeline {id} did not finish within {timeout}s"))
            })?;
    }
}

async fn watch(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    options: &crate::cli::CiWatchArgs,
    interval: Duration,
    exit_status: bool,
) -> Result<(), AppError> {
    let crate::cli::CiWatchArgs {
        id,
        compact,
        timeout,
    } = *options;
    if timeout == 0 {
        return Err(AppError::Usage("--timeout must be positive".into()));
    }
    let deadline = tokio::time::Instant::now()
        .checked_add(std::time::Duration::from_secs(timeout))
        .ok_or_else(|| AppError::Usage("--timeout is too large".into()))?;
    let ci = ctx.client.ci(&repo.owner, &repo.name);
    let mut last_signature: Option<String> = None;
    loop {
        let result = tokio::time::timeout_at(deadline, ci.get_raw(id))
            .await
            .map_err(|_| {
                AppError::Other(format!("pipeline {id} did not finish within {timeout}s"))
            })??;
        let status = result["pipeline"]["status"]
            .as_str()
            .ok_or_else(|| AppError::Other(format!("pipeline {id} response lacks status")))?;
        let signature = watch_signature(&result);
        if last_signature.as_deref() != Some(signature.as_str()) {
            render_watch_progress(id, &result, compact);
            last_signature = Some(signature);
        }
        match status {
            "success" | "succeeded" => {
                print_result(cli, &result);
                return Ok(());
            }
            "failed" | "failure" | "error" | "canceled" | "cancelled" => {
                print_result(cli, &result);
                if !exit_status {
                    return Ok(());
                }
                return Err(AppError::Other(format!(
                    "pipeline {id} finished with status {status}"
                )));
            }
            "manual" | "waiting_approval" => {
                print_result(cli, &result);
                return Err(AppError::Other(format!(
                    "pipeline {id} is blocked ({status}); inspect jobs with `ifg ci view {id}`"
                )));
            }
            "pending" | "running" => {}
            _ => {
                return Err(AppError::Other(format!(
                    "pipeline {id} has unknown status {status}"
                )))
            }
        }
        let now = tokio::time::Instant::now();
        tokio::time::sleep_until(now + interval.min(deadline.saturating_duration_since(now))).await;
        if tokio::time::Instant::now() >= deadline {
            return Err(AppError::Other(format!(
                "pipeline {id} did not finish within {timeout}s"
            )));
        }
    }
}

fn watch_signature(result: &Value) -> String {
    let mut signature = result["pipeline"]["status"]
        .as_str()
        .unwrap_or("")
        .to_string();
    for stage in result["stages"].as_array().into_iter().flatten() {
        if let Some(name) = stage["stage"]["name"].as_str() {
            signature.push_str(&format!("|s:{name}:{}", stage["stage"]["status"]));
        }
        for job in stage["jobs"].as_array().into_iter().flatten() {
            signature.push_str(&format!(
                "|j:{}:{}:{}",
                job["id"], job["status"], job["exit_code"]
            ));
        }
    }
    signature
}

/// Plain-text progress snapshot on stderr (never stdout: the final pipeline
/// JSON on stdout stays line-for-line compatible with `ci wait`). `--compact`
/// drops successful and skipped jobs; blocked jobs carry the command that
/// releases them. No ANSI or carriage-return animation, so non-TTY runs are
/// clean.
fn render_watch_progress(id: i64, result: &Value, compact: bool) {
    let pipeline = &result["pipeline"];
    let status = pipeline["status"].as_str().unwrap_or("unknown");
    let mut total = 0usize;
    let mut succeeded = 0usize;
    for stage in result["stages"].as_array().into_iter().flatten() {
        for job in stage["jobs"].as_array().into_iter().flatten() {
            total += 1;
            if matches!(job["status"].as_str(), Some("success" | "succeeded")) {
                succeeded += 1;
            }
        }
    }
    eprintln!(
        "pipeline {id}: {} ({succeeded}/{total} jobs ok)",
        output::sanitize(status)
    );
    for stage in result["stages"].as_array().into_iter().flatten() {
        let stage_name = stage["stage"]["name"].as_str().unwrap_or("—");
        for job in stage["jobs"].as_array().into_iter().flatten() {
            let job_status = job["status"].as_str().unwrap_or("unknown");
            if compact && matches!(job_status, "success" | "succeeded" | "skipped") {
                continue;
            }
            let job_id = job["id"].as_i64().unwrap_or(0);
            let job_name = job["name"].as_str().unwrap_or("—");
            let exit = match job["exit_code"].as_i64() {
                Some(code) => format!(", exit {code}"),
                None => String::new(),
            };
            eprintln!(
                "  [{}] job {job_id} ({}): {}{exit}",
                output::sanitize(stage_name),
                output::sanitize(job_name),
                output::sanitize(job_status)
            );
            match job_status {
                "manual" => eprintln!("    -> start with `ifg ci play {id} {job_id}`"),
                "waiting_approval" => {
                    eprintln!("    -> approve with `ifg ci approve {id} {job_id}`")
                }
                _ => {}
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn runs(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    branch: &Option<String>,
    status: &Option<String>,
    commit: Option<&str>,
    workflow: Option<&str>,
    event: Option<&str>,
    user: Option<&str>,
    created: Option<&str>,
    limit: Option<u64>,
) -> Result<(), AppError> {
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    let workflow_id = match workflow {
        Some(selector) => Some(resolve_workflow_filter(ctx, repo, selector).await?),
        None => None,
    };
    if let Some(raw) = user {
        if raw.trim().is_empty() {
            return Err(AppError::Usage("--user must not be empty".into()));
        }
    }
    let (created_after, created_before) = match created {
        Some(raw) => {
            let (after, before) = crate::time::parse_date_filter(raw).map_err(AppError::Usage)?;
            let after = after
                .map(|time| {
                    crate::time::format_rfc3339(time)
                        .ok_or_else(|| AppError::Usage("created date is out of range".into()))
                })
                .transpose()?;
            let before = before
                .map(|time| {
                    crate::time::format_rfc3339(time)
                        .ok_or_else(|| AppError::Usage("created date is out of range".into()))
                })
                .transpose()?;
            (after, before)
        }
        None => (None, None),
    };
    let filters = PipelineFilters {
        reference: branch.clone(),
        status: status.clone(),
        trigger: event.map(str::to_string),
        commit: commit.map(str::to_string),
        workflow: workflow_id,
        user: user.map(str::to_string),
        created_after,
        created_before,
    };
    let parsed_created = match created {
        Some(raw) => Some(crate::time::parse_date_filter(raw).map_err(AppError::Usage)?),
        None => None,
    };
    let mut paginator = ctx
        .client
        .ci(&repo.owner, &repo.name)
        .list_filtered(&filters);
    let mut filtered = Vec::new();
    let mut commit_filter_local = false;
    let mut created_filter_local = false;
    while (filtered.len() as u64) < limit {
        let Some(page) = paginator.next_page().await? else {
            break;
        };
        for item in page.data {
            // New servers filter before pagination. The same predicates run
            // again locally so an older server that ignores a query parameter
            // can never leak unfiltered rows into the result (pagination
            // continues until enough matching rows are collected or the
            // server has no more pages).
            match matches_filtered_pipeline(&item, &filters, parsed_created) {
                Ok(true) => {}
                Ok(false) => {
                    if filters.commit.is_some() {
                        commit_filter_local = true;
                    }
                    if parsed_created.is_some() {
                        created_filter_local = true;
                    }
                    continue;
                }
                Err(reason) => {
                    return Err(AppError::NotFound(format!(
                        "server did not apply the requested pipeline filter: {reason}; \
                         the server may predate `ci runs` filter support, upgrade IronForge"
                    )));
                }
            }
            filtered.push(item);
            if filtered.len() as u64 == limit {
                break;
            }
        }
    }
    if commit_filter_local {
        eprintln!("ifg: note: server did not apply --commit before pagination; filtered locally");
    }
    if created_filter_local {
        eprintln!("ifg: note: server did not apply --created before pagination; filtered locally");
    }
    if cli.structured() {
        match &cli.template {
            Some(template) => output::print_template(&filtered, template),
            None => output::print_json(&Value::Array(filtered)),
        }
        return Ok(());
    }

    let pipelines: Vec<ifg_client::Pipeline> = filtered
        .into_iter()
        .map(serde_json::from_value)
        .collect::<Result<_, _>>()
        .map_err(|e| AppError::Other(format!("could not decode pipeline: {e}")))?;
    let rows: Vec<Vec<String>> = pipelines
        .iter()
        .map(|pipeline| {
            vec![
                pipeline.id.to_string(),
                pipeline.status.clone(),
                pipeline.ref_name.clone(),
                short_sha(pipeline.commit_sha.as_deref()),
                pipeline.trigger_type.clone(),
                pipeline
                    .triggered_by_username
                    .clone()
                    .or_else(|| pipeline.triggered_by.clone())
                    .unwrap_or_else(|| "—".into()),
                short_date(pipeline.created_at.as_deref()),
            ]
        })
        .collect();
    if rows.is_empty() {
        output::line!("No pipelines in {repo}.");
        return Ok(());
    }
    output::print_table(
        &[
            "ID", "STATUS", "REF", "COMMIT", "TRIGGER", "USER", "CREATED",
        ],
        &rows,
    );
    Ok(())
}

/// A selector that is clearly a workflow id (stable path) can be passed to
/// the server directly; otherwise resolve a display name against the declared
/// workflows so ambiguous names are refused instead of guessing.
async fn resolve_workflow_filter(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    selector: &str,
) -> Result<String, AppError> {
    let trimmed = selector.trim();
    if trimmed.is_empty() {
        return Err(AppError::Usage("--workflow must not be empty".into()));
    }
    if trimmed.starts_with('.')
        || trimmed.contains('/')
        || trimmed.ends_with(".yml")
        || trimmed.ends_with(".yaml")
    {
        return Ok(trimmed
            .trim_start_matches("./")
            .trim_end_matches('/')
            .to_string());
    }
    let workflow = super::workflow::resolve_selector(ctx, repo, selector, None).await?;
    Ok(workflow.id)
}

/// Check one returned pipeline against every requested filter. `Ok(false)`
/// means the row does not match and must be dropped locally; `Err` means the
/// server response cannot be checked at all (it predates `workflow_id`).
fn matches_filtered_pipeline(
    item: &Value,
    filters: &PipelineFilters,
    created: Option<(Option<std::time::SystemTime>, Option<std::time::SystemTime>)>,
) -> Result<bool, String> {
    let id = item["id"]
        .as_i64()
        .map(|id| id.to_string())
        .unwrap_or_else(|| "?".into());
    if let Some(want) = &filters.status {
        let actual = item["status"].as_str().unwrap_or("");
        let matches = match want.as_str() {
            "failed" | "failure" | "error" => matches!(actual, "failed" | "failure" | "error"),
            other => actual == other,
        };
        if !matches {
            return Ok(false);
        }
    }
    if let Some(want) = &filters.trigger {
        if item["trigger_type"].as_str().unwrap_or("") != want {
            return Ok(false);
        }
    }
    if let Some(want) = &filters.reference {
        let actual = item["ref_name"].as_str().unwrap_or("");
        if !crate::git::matches_ref(actual, want) {
            return Ok(false);
        }
    }
    if let Some(want) = &filters.commit {
        if item["commit_sha"].as_str().unwrap_or("") != want {
            return Ok(false);
        }
    }
    if let Some(want) = &filters.workflow {
        // New servers always serialize `workflow_id` (null or a string).
        // A missing field means the response predates workflow-filter support
        // and cannot be filtered locally at all.
        let Some(field) = item.get("workflow_id") else {
            return Err(format!(
                "--workflow {want} returned pipeline {id} without workflow_id metadata"
            ));
        };
        if field.as_str() != Some(want.as_str()) {
            return Ok(false);
        }
    }
    if let Some(want) = &filters.user {
        // An old server does not return the login; refusing is safer than
        // leaking rows that may belong to another user.
        let Some(field) = item.get("triggered_by_username") else {
            return Err(format!(
                "--user {want} returned pipeline {id} without triggered_by_username metadata"
            ));
        };
        let actual = field.as_str().unwrap_or("");
        if !actual.eq_ignore_ascii_case(want) {
            return Ok(false);
        }
    }
    if let Some((after, before)) = created {
        let Some(raw) = item.get("created_at").and_then(Value::as_str) else {
            return Err(format!(
                "--created returned pipeline {id} without created_at metadata"
            ));
        };
        match crate::time::in_range(raw, after, before) {
            Some(true) => {}
            Some(false) => return Ok(false),
            None => {
                return Err(format!(
                    "--created could not parse created_at '{raw}' on pipeline {id}"
                ))
            }
        }
    }
    Ok(true)
}

fn view_outcome(enabled: bool, status: &str) -> Result<(), AppError> {
    if !enabled {
        return Ok(());
    }
    match status {
        "pending" | "running" | "success" | "succeeded" | "skipped" => Ok(()),
        "failed" | "failure" | "error" | "canceled" | "cancelled" | "manual"
        | "waiting_approval" => Err(AppError::Exit(1)),
        _ => Err(AppError::Other(
            "unknown CI status in server response".into(),
        )),
    }
}

async fn view(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    args: &crate::cli::CiViewArgs,
    verbose: bool,
) -> Result<(), AppError> {
    let crate::cli::CiViewArgs {
        id,
        exit_status,
        log_failed,
        ref job,
        log,
        web,
        attempt,
    } = *args;
    let job_selector = job.as_deref();
    if web {
        let url = format!(
            "{}/pipelines?run={id}",
            crate::web::repo_url(&ctx.host.url, repo)
        );
        return crate::web::open(&url);
    }
    if log && cli.structured() {
        return Err(AppError::Usage(
            "ci view --log prints the sanitized job log and cannot be combined with --json, --jsonl, --fields, --jq or --template".into(),
        ));
    }
    let ci = ctx.client.ci(&repo.owner, &repo.name);
    let raw_attempt = match attempt {
        Some(wanted) => {
            let value = ci.get_raw_attempt(id, Some(wanted)).await?;
            let returned = value.pointer("/pipeline/attempt").and_then(Value::as_i64);
            if returned != Some(wanted) {
                return Err(AppError::NotFound(format!(
                    "server did not return attempt {wanted} for pipeline {id} (pipeline.attempt field is missing or different); the server may predate attempt history"
                )));
            }
            Some(value)
        }
        None => None,
    };
    if cli.structured() {
        let value = match raw_attempt {
            Some(value) => value,
            None => ci.get_raw(id).await?,
        };
        // Preserve the raw JSON, including unknown fields and attempt metadata.
        // A job selector affects only the status for structured output.
        let outcome = if exit_status {
            if let Some(selector) = job_selector {
                let detail: PipelineDetail = serde_json::from_value(value.clone())
                    .map_err(|e| AppError::Other(format!("could not decode pipeline: {e}")))?;
                let job = detail.select_job(selector).map_err(AppError::Usage)?;
                view_outcome(true, &job.status)
            } else {
                view_outcome(
                    true,
                    value["pipeline"]["status"].as_str().unwrap_or_default(),
                )
            }
        } else {
            Ok(())
        };
        match &cli.template {
            Some(template) => output::print_template(std::slice::from_ref(&value), template),
            None => output::print_json(&value),
        }
        return outcome;
    }
    let historical = raw_attempt
        .as_ref()
        .and_then(|value| value.get("historical"))
        .and_then(Value::as_bool);
    let detail: PipelineDetail = match raw_attempt {
        Some(value) => serde_json::from_value(value)
            .map_err(|error| AppError::Other(format!("could not decode pipeline: {error}")))?,
        None => ci.get(id).await?,
    };
    if log {
        let selected = match job_selector {
            Some(selector) => detail.select_job(selector).map_err(AppError::Usage)?,
            None => {
                let jobs = detail.jobs();
                if jobs.len() == 1 {
                    jobs[0]
                } else {
                    let names: Vec<String> = jobs.iter().map(|job| job.name.clone()).collect();
                    return Err(AppError::Usage(format!(
                        "pipeline {id} has several jobs; pass --job: {}",
                        names.join(", ")
                    )));
                }
            }
        };
        eprintln!("{}", job_header(selected));
        print_log(&selected.log);
        return view_outcome(exit_status, &selected.status);
    }
    let selected_job = job_selector
        .map(|selector| detail.select_job(selector).map_err(AppError::Usage))
        .transpose()?;
    let pipeline = &detail.pipeline;
    let mut summary = vec![
        vec!["id".into(), pipeline.id.to_string()],
        vec!["status".into(), pipeline.status.clone()],
        vec!["ref".into(), pipeline.ref_name.clone()],
        vec![
            "commit".into(),
            pipeline.commit_sha.clone().unwrap_or_else(|| "—".into()),
        ],
        vec![
            "trigger".into(),
            format!(
                "{} ({})",
                pipeline.trigger_type,
                pipeline
                    .triggered_by_username
                    .clone()
                    .or_else(|| pipeline.triggered_by.clone())
                    .unwrap_or_else(|| "—".into())
            ),
        ],
        vec!["created".into(), short_date(pipeline.created_at.as_deref())],
    ];
    if let Some(attempt_no) = pipeline.attempt {
        summary.push(vec![
            "attempt".into(),
            format!(
                "{attempt_no} of {}",
                pipeline.attempt_count.unwrap_or(attempt_no)
            ),
        ]);
        if historical == Some(true) {
            summary.push(vec!["history".into(), "frozen snapshot".into()]);
        }
    }
    if let Some(source) = pipeline.attempt_source.as_ref() {
        summary.push(vec!["source".into(), source_label(source)]);
    } else if pipeline.attempt.is_some() {
        summary.push(vec!["source".into(), "unknown".into()]);
    }
    output::print_table(&["FIELD", "VALUE"], &summary);

    if let Some(selected) = selected_job {
        let stage_name = stage_for_job(&detail, selected.id);
        let mut rows = vec![
            vec!["id".into(), selected.id.to_string()],
            vec!["stage".into(), stage_name],
            vec!["name".into(), selected.name.clone()],
            vec!["status".into(), selected.status.clone()],
            vec![
                "exit".into(),
                selected
                    .exit_code
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "—".into()),
            ],
            vec![
                "environment".into(),
                selected
                    .environment_name
                    .clone()
                    .unwrap_or_else(|| "—".into()),
            ],
            vec![
                "started".into(),
                view_timestamp(selected.started_at.as_deref(), verbose),
            ],
            vec![
                "finished".into(),
                view_timestamp(selected.finished_at.as_deref(), verbose),
            ],
        ];
        if verbose {
            rows.push(vec![
                "allowed failure".into(),
                format_allowed_failure(selected),
            ]);
        }
        output::line!();
        output::print_table(&["FIELD", "VALUE"], &rows);
        if log_failed || selected.is_failed() {
            output::line!();
            render_job_failure_summary(selected);
        }
        return view_outcome(exit_status, &selected.status);
    }

    let mut headers = vec!["STAGE", "JOB", "STATUS", "EXIT", "ENV"];
    if verbose {
        headers.extend(["JOB ID", "STARTED", "FINISHED", "ALLOW FAILURE"]);
    }
    let rows: Vec<Vec<String>> = detail
        .stages
        .iter()
        .flat_map(|stage| {
            stage.jobs.iter().map(move |job| {
                let mut row = vec![
                    stage.stage.name.clone(),
                    job.name.clone(),
                    job.status.clone(),
                    job.exit_code
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "—".into()),
                    job.environment_name.clone().unwrap_or_else(|| "—".into()),
                ];
                if verbose {
                    row.extend([
                        job.id.to_string(),
                        view_timestamp(job.started_at.as_deref(), true),
                        view_timestamp(job.finished_at.as_deref(), true),
                        format_allowed_failure(job),
                    ]);
                }
                row
            })
        })
        .collect();
    if !rows.is_empty() {
        output::line!();
        output::print_table(&headers, &rows);
    }
    if log_failed {
        render_failure_summaries(id, &detail);
    }
    view_outcome(exit_status, &pipeline.status)
}

fn view_timestamp(iso: Option<&str>, verbose: bool) -> String {
    if verbose {
        iso.unwrap_or("—").into()
    } else {
        short_date(iso)
    }
}

fn format_allowed_failure(job: &Job) -> String {
    match job.allow_failure {
        Some(true) => "yes",
        Some(false) => "no",
        None => "—",
    }
    .into()
}

fn stage_for_job(detail: &PipelineDetail, job_id: i64) -> String {
    detail
        .stages
        .iter()
        .find(|stage| stage.jobs.iter().any(|job| job.id == job_id))
        .map(|stage| stage.stage.name.clone())
        .unwrap_or_else(|| "—".into())
}

fn source_label(source: &Value) -> String {
    let label = match source.get("kind").and_then(Value::as_str) {
        Some("initial") => "initial".into(),
        Some("pipeline_retry") => format!(
            "pipeline retry of pipeline {} (attempt {})",
            source
                .get("from_pipeline_id")
                .and_then(Value::as_i64)
                .unwrap_or(0),
            source
                .get("from_attempt")
                .and_then(Value::as_i64)
                .unwrap_or(0)
        ),
        Some("job_rerun") => format!(
            "job rerun of job {} ({}) in pipeline {}",
            source.get("job_id").and_then(Value::as_i64).unwrap_or(0),
            output::sanitize(
                source
                    .get("job_name")
                    .and_then(Value::as_str)
                    .unwrap_or("?")
            ),
            source
                .get("pipeline_id")
                .and_then(Value::as_i64)
                .unwrap_or(0)
        ),
        Some(other) => output::sanitize(other),
        None => "unknown".into(),
    };
    if source.get("debug").and_then(Value::as_bool) == Some(true) {
        format!("debug {label}")
    } else {
        label
    }
}

/// Print one section per failed job using the bounded `failure_summary`
/// (server-provided when present, derived from the log otherwise). Full logs
/// belong to `ci logs --failed`; this view stays bounded for triage.
fn render_job_failure_summary(job: &Job) {
    let summary: FailureSummary = job.summary();
    let exit = summary.exit_code.or(job.exit_code);
    output::line!(
        "==> job {} ({}): {} ({})",
        job.id,
        output::sanitize(&job.name),
        output::sanitize(&job.status),
        exit.map(|code| format!("exit {code}"))
            .unwrap_or_else(|| "exit unknown".into())
    );
    if summary.is_empty() {
        output::line!("  no log recorded");
        return;
    }
    if !summary.error_lines.is_empty() {
        output::line!("  failure reason:");
        for line in &summary.error_lines {
            output::line!("    {}", output::sanitize(line));
        }
    }
    if !summary.tail.is_empty() {
        if summary.truncated {
            output::line!("  ... last {} lines:", summary.tail.len());
        } else {
            output::line!("  log tail:");
        }
        for line in &summary.tail {
            output::line!("    {}", output::sanitize(line));
        }
    }
}

fn render_failure_summaries(pipeline_id: i64, detail: &PipelineDetail) {
    let failed = detail.failed_jobs();
    if failed.is_empty() {
        output::line!();
        output::line!("No failed jobs in pipeline {pipeline_id}.");
        return;
    }
    for job in failed {
        output::line!();
        render_job_failure_summary(job);
    }
}

fn job_header(job: &Job) -> String {
    let exit = job
        .exit_code
        .map(|code| format!(", exit {code}"))
        .unwrap_or_default();
    format!(
        "==> job {} ({}): {}{}",
        job.id,
        output::sanitize(&job.name),
        output::sanitize(&job.status),
        exit
    )
}

async fn logs(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    id: i64,
    job: &Option<String>,
    follow: bool,
    failed: bool,
) -> Result<(), AppError> {
    let _ = cli;
    let ci = ctx.client.ci(&repo.owner, &repo.name);
    let detail = ci.get(id).await?;
    if failed {
        let failed_jobs: Vec<Job> = detail.failed_jobs().into_iter().cloned().collect();
        if failed_jobs.is_empty() {
            return Err(AppError::Other(format!("pipeline {id} has no failed jobs")));
        }
        for (index, selected) in failed_jobs.iter().enumerate() {
            if index > 0 {
                eprintln!();
            }
            eprintln!("{}", job_header(selected));
            let has_log = selected.log.as_deref().is_some_and(|log| !log.is_empty());
            if !has_log {
                eprintln!("==> job {} has no log recorded", selected.id);
                continue;
            }
            print_log(&selected.log);
            if selected
                .log
                .as_deref()
                .is_some_and(|log| !log.ends_with('\n'))
            {
                output::line!();
            }
        }
        return Ok(());
    }
    let selected: Job = match job {
        Some(selector) => detail
            .select_job(selector)
            .map_err(AppError::Usage)?
            .clone(),
        None => {
            let jobs = detail.jobs();
            if jobs.len() == 1 {
                jobs[0].clone()
            } else {
                let names: Vec<String> = jobs.iter().map(|j| j.name.clone()).collect();
                return Err(AppError::Usage(format!(
                    "pipeline {id} has several jobs; pass --job: {}",
                    names.join(", ")
                )));
            }
        }
    };
    eprintln!("{}", job_header(&selected));

    // Initial print, then incremental polling (§7.1-A).
    let mut printed = print_log(&selected.log);
    if !follow || selected.is_terminal() {
        return Ok(());
    }
    if selected.is_blocked() {
        eprintln!("{}", blocked_hint(repo, id, &selected));
        return Ok(());
    }

    // Prefer the WebSocket stream (design doc §7.1-B): chunks arrive as they
    // are produced instead of re-fetching the whole log every 2s.
    let printed_lines = selected
        .log
        .as_deref()
        .filter(|log| !log.is_empty())
        .map(|log| log.split('\n').count())
        .unwrap_or(0);
    match follow_websocket(
        ctx,
        repo,
        id,
        selected.id,
        printed_lines,
        selected.log.as_deref().unwrap_or_default(),
    )
    .await?
    {
        FollowOutcome::Finished => {
            eprintln!("==> stream closed (job finished)");
            return Ok(());
        }
        FollowOutcome::Unavailable => {
            eprintln!("ifg: note: WebSocket streaming unavailable; falling back to polling");
        }
        FollowOutcome::Interrupted(chars_seen) => {
            // Never report a lost stream as "finished": resume from the last
            // printed character so the tail is not silently missing (the
            // poller counts characters, not lines).
            eprintln!(
                "ifg: note: log stream lost; resuming by polling from character {chars_seen}"
            );
            printed = chars_seen;
        }
    }

    loop {
        tokio::time::sleep(POLL_INTERVAL).await;
        let job = ci.job(id, selected.id).await?;
        printed += print_increment(&job.log, printed);
        if job.is_terminal() {
            eprintln!("==> job finished: {}", output::sanitize(&job.status));
            return Ok(());
        }
        if job.is_blocked() {
            eprintln!("{}", blocked_hint(repo, id, &job));
            return Ok(());
        }
    }
}

/// One WS frame → the log chunk it carries, if any. The server sends
/// `{"event_type":"job_log","data":{"job_id":N,"log":"…"}}` and a `connected`
/// welcome frame that carries no log.
fn job_log_chunk(frame: &str) -> Option<String> {
    let value: Value = serde_json::from_str(frame).ok()?;
    if value["event_type"] != "job_log" {
        return None;
    }
    let chunk = value["data"]["log"].as_str()?;
    (!chunk.is_empty()).then(|| chunk.to_string())
}

/// `ws(s)://…/api/v1/ws/job/{id}?since=<lines>` — the server replays only the
/// log suffix the caller has not printed yet.
fn job_log_ws_url(host_url: &str, job_id: i64, since_lines: usize) -> String {
    let base = host_url
        .replacen("https://", "wss://", 1)
        .replacen("http://", "ws://", 1);
    format!("{base}/api/v1/ws/job/{job_id}?since={since_lines}")
}

type JobLogSocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Open the job-log socket at `since_lines`, with a deadline covering the
/// connection and handshake so a stalled upgrade can fall back to polling.
pub(super) async fn connect_job_log(
    host: &crate::context::ResolvedHost,
    job_id: i64,
    since_lines: usize,
) -> Result<JobLogSocket, WebSocketError> {
    let url = job_log_ws_url(&host.url, job_id, since_lines);
    let mut request = url.as_str().into_client_request()?;
    if let Some(token) = &host.token {
        let header = format!("Bearer {}", token.expose());
        let value = tokio_tungstenite::tungstenite::http::HeaderValue::from_str(&header)?;
        request.headers_mut().insert("authorization", value);
    }
    let (socket, _) = tokio::time::timeout(
        WS_HANDSHAKE_TIMEOUT,
        tokio_tungstenite::connect_async(request),
    )
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "WebSocket handshake timed out"))??;
    Ok(socket)
}

/// Advance the line cursor after a chunk: the server appends each chunk as
/// `"\n" + chunk`, so one line plus whatever newlines the chunk carries.
fn advance_lines(lines_seen: usize, chunk: &str) -> usize {
    lines_seen + 1 + chunk.matches('\n').count()
}

/// Backoff for reconnects: 250ms, 500ms, 1s, 2s, capped at 2s.
fn reconnect_delay(failures: u32) -> std::time::Duration {
    let millis = 250u64.saturating_mul(1u64 << failures.min(3));
    std::time::Duration::from_millis(millis.min(2_000))
}

/// How a WebSocket follow ended.
enum FollowOutcome {
    /// The job reached a terminal state; the log is complete.
    Finished,
    /// The first handshake failed: streaming is unsupported here, poll instead.
    Unavailable,
    /// Streaming started but could not be kept alive; the caller resumes by
    /// polling from this **character** count — the unit `print_log` and
    /// `print_increment` use. Returning a line count here made the poller skip
    /// or repeat text.
    Interrupted(usize),
}

/// How long the socket may stay quiet after the job turns terminal before the
/// follow stops waiting for the tail.
const DRAIN_QUIET: std::time::Duration = std::time::Duration::from_millis(750);

/// Read log frames until the socket closes or nothing arrives for `quiet`.
///
/// The job status can turn terminal one poll before the final log frame is
/// delivered. Waiting a fixed 300 ms and closing dropped that frame, so
/// `alpha, omega` came out as `alpha`.
async fn drain_frames(socket: &mut JobLogSocket, quiet: std::time::Duration) -> Vec<String> {
    use futures_util::StreamExt;

    let mut chunks = Vec::new();
    let idle = tokio::time::sleep(quiet);
    tokio::pin!(idle);
    loop {
        tokio::select! {
            message = socket.next() => match message {
                Some(Ok(tokio_tungstenite::tungstenite::Message::Text(text))) => {
                    if let Some(chunk) = job_log_chunk(&text) {
                        chunks.push(chunk);
                        idle.as_mut().reset(tokio::time::Instant::now() + quiet);
                    }
                }
                Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_))) | None => break,
                Some(Err(_)) => break,
                Some(Ok(_)) => {}
            },
            _ = &mut idle => break,
        }
    }
    chunks
}

/// Stream a job log over `/api/v1/ws/job/{id}` until the job is terminal.
///
/// The first handshake decides availability: [`FollowOutcome::Unavailable`]
/// means the caller should poll instead. Once streaming, an interrupted
/// connection is **resumed** (`?since=<lines printed>`) rather than falling
/// back — the server replays only the missing suffix, so nothing is printed
/// twice. If reconnects keep failing the outcome is
/// [`FollowOutcome::Interrupted`] so the caller can finish the tail by
/// polling; treating that as "finished" used to hide the rest of the log.
async fn follow_websocket(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    pipeline_id: i64,
    job_id: i64,
    printed_lines: usize,
    printed_prefix: &str,
) -> Result<FollowOutcome, AppError> {
    use futures_util::StreamExt;

    let Ok(mut socket) = connect_job_log(&ctx.host, job_id, printed_lines).await else {
        return Ok(FollowOutcome::Unavailable);
    };

    let ci = ctx.client.ci(&repo.owner, &repo.name);
    // Two cursors: the server resumes by line, the poller continues by
    // character. Keeping both avoids mixing the units on a hand-over.
    let mut lines_seen = printed_lines;
    let mut printed_prefix = printed_prefix.to_string();
    let mut chars_seen = printed_prefix.chars().count();
    let mut failures: u32 = 0;
    loop {
        let mut finished = false;
        let mut ticker = tokio::time::interval(POLL_INTERVAL);
        loop {
            tokio::select! {
                message = socket.next() => match message {
                    Some(Ok(tokio_tungstenite::tungstenite::Message::Text(text))) => {
                        if let Some(chunk) = job_log_chunk(&text) {
                            chars_seen += print_chunk(&chunk, &mut printed_prefix);
                            lines_seen = advance_lines(lines_seen, &chunk);
                            failures = 0;
                        }
                    }
                    Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                },
                _ = ticker.tick() => {
                    match ci.job(pipeline_id, job_id).await {
                        Ok(job) if job.is_terminal() => {
                            finished = true;
                            break;
                        }
                        Ok(_) => {}
                        Err(_) => break,
                    }
                }
            }
        }
        if finished {
            // The terminal status usually arrives before the last frame: drain
            // what is in flight, then reconcile against the server's final log.
            // A quiet socket alone is not proof that the log is complete.
            for chunk in drain_frames(&mut socket, DRAIN_QUIET).await {
                print_chunk(&chunk, &mut printed_prefix);
            }
            let _ = socket.close(None).await;
            reconcile_tail(&ci, pipeline_id, job_id, &printed_prefix).await?;
            return Ok(FollowOutcome::Finished);
        }
        let _ = socket.close(None).await;

        // Interrupted while the job is still running: resume where we left off.
        failures += 1;
        if failures > 10 {
            eprintln!(
                "ifg: note: log stream lost after 10 reconnect attempts; finishing the tail by polling"
            );
            return Ok(FollowOutcome::Interrupted(chars_seen));
        }
        let delay = reconnect_delay(failures);
        eprintln!(
            "ifg: note: log stream interrupted; reconnecting in {}ms (resume at line {lines_seen})",
            delay.as_millis()
        );
        tokio::time::sleep(delay).await;
        match connect_job_log(&ctx.host, job_id, lines_seen).await {
            Ok(resumed) => socket = resumed,
            Err(WebSocketError::Io(error)) if error.kind() == io::ErrorKind::TimedOut => {
                return Ok(FollowOutcome::Interrupted(chars_seen));
            }
            Err(_) => continue,
        }
    }
}

/// Why `--follow` stops on a job that cannot progress by itself, and how to
/// unblock it.
fn blocked_hint(_repo: &RepoContext, pipeline: i64, job: &ifg_client::Job) -> String {
    let action = if job.status == "waiting_approval" {
        format!("approve it with `ifg ci approve {pipeline} {}`", job.id)
    } else {
        format!("start it with `ifg ci play {pipeline} {}`", job.id)
    };
    format!(
        "==> job is {}; it will not progress on its own: {action}",
        job.status
    )
}

/// Log offsets count the server's original characters, including any controls
/// stripped at the point of display.
fn print_log(log: &Option<String>) -> usize {
    let log = log.as_deref().unwrap_or_default();
    print_log_text(log);
    log.chars().count()
}

fn print_log_text(text: &str) {
    if !text.is_empty() {
        output::text!("{}", output::sanitize(text));
        output::flush();
    }
}

/// Print one appended chunk exactly as the server accumulates the log:
/// `existing_log + "\n" + chunk`. Returns the number of original characters.
///
/// The separator matters: the server inserts a newline before every chunk once
/// the log is non-empty, so the cursor has to count it. Skipping it shifted the
/// cursor one character left and the next poll repeated text.
fn print_chunk(chunk: &str, printed_prefix: &mut String) -> usize {
    let mut written = 0;
    if !printed_prefix.is_empty() {
        output::line!();
        printed_prefix.push('\n');
        written += 1;
    }
    print_log_text(chunk);
    printed_prefix.push_str(chunk);
    written + chunk.chars().count()
}

/// Compare the printed prefix with the server's final log and print whatever
/// is missing.
///
/// A quiet WebSocket is not proof that the log is complete: the last frame can
/// arrive later than any fixed grace period. The cumulative `job.log` is the
/// authority, so one final read reconciles the tail. A network failure is an
/// error, never "the log is complete".
async fn reconcile_tail(
    ci: &ifg_client::Ci<'_>,
    pipeline_id: i64,
    job_id: i64,
    printed_prefix: &str,
) -> Result<(), AppError> {
    let job = ci.job(pipeline_id, job_id).await?;
    let final_log = job.log.unwrap_or_default();
    let chars_seen = printed_prefix.chars().count();
    let final_chars = final_log.chars().count();
    if final_chars < chars_seen {
        return Err(AppError::Other(format!(
            "server log shrank while following ({final_chars} < {chars_seen} characters); \
             the tail cannot be verified"
        )));
    }
    let rest = final_log.strip_prefix(printed_prefix).ok_or_else(|| {
        AppError::Other(
            "server log does not match the printed prefix; the tail cannot be verified".into(),
        )
    })?;
    print_log_text(rest);
    Ok(())
}

/// The part of `log` beyond `printed` **characters**. Character-based on
/// purpose: the polling cursor and the stream cursor must share one unit.
fn increment(log: &str, printed_chars: usize) -> String {
    log.chars().skip(printed_chars).collect()
}

/// Print the part of `log` beyond `printed` original chars; returns that length.
fn print_increment(log: &Option<String>, printed: usize) -> usize {
    let Some(log) = log else { return 0 };
    let rest = increment(log, printed);
    print_log_text(&rest);
    rest.chars().count()
}

async fn delete(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    id: i64,
    yes: bool,
) -> Result<(), AppError> {
    if !yes
        && !confirm(&format!(
            "Delete pipeline {id} from {repo}? It removes the run, its job history and every artifact it produced (ci artifact delete removes only one artifact)."
        ))?
    {
        output::line!("Aborted.");
        return Ok(());
    }
    let ci = ctx.client.ci(&repo.owner, &repo.name);
    let value = ci.delete_raw(id).await.map_err(|error| {
        if error.status() == Some(409) {
            AppError::Other(format!(
                "pipeline {id} is still active; cancel it before deleting ({error})"
            ))
        } else {
            map_ci_not_found(error, "`ifg ci delete`", "pipeline")
        }
    })?;
    if cli.structured() {
        show(cli, &value);
    } else {
        let artifacts = value
            .get("artifacts_deleted")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        output::line!("Deleted pipeline {id} ({artifacts} artifact(s) removed).");
    }
    Ok(())
}

async fn act(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    id: i64,
    action: &str,
) -> Result<(), AppError> {
    let ci = ctx.client.ci(&repo.owner, &repo.name);
    let value = match action {
        "cancel" => ci.cancel(id).await?,
        "retry" => ci.retry(id).await?,
        _ => unreachable!("action routing is exhaustive"),
    };
    if !cli.structured() {
        output::line!("{action} requested for pipeline {id}.");
    }
    super::show(cli, &value);
    Ok(())
}

fn retry_failure_kind(error: &ifg_client::Error) -> &'static str {
    let message = error.to_string();
    match error.status() {
        Some(400)
            if message.contains("earlier stage")
                || message.contains("could not be scheduled")
                || message.contains("depends on") =>
        {
            "dependency"
        }
        Some(400)
            if message.contains("already reset")
                || message.contains("not in a failed")
                || message.contains("current:") =>
        {
            "state_changed"
        }
        Some(400) => "rejected",
        Some(404) => "not_found",
        Some(409) => "state_changed",
        None => {
            if matches!(error, ifg_client::Error::Transport(_)) {
                "network"
            } else {
                "error"
            }
        }
        Some(500..=599) => "server",
        _ => "error",
    }
}

fn retry_failure_label(kind: &str) -> &'static str {
    match kind {
        "dependency" => "blocked by an earlier stage dependency",
        "state_changed" => "job state changed concurrently",
        _ => "rerun refused",
    }
}

async fn retry(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    id: i64,
    job: Option<&str>,
    failed: bool,
    debug: bool,
) -> Result<(), AppError> {
    if job.is_none() && !failed && !debug {
        return act(ctx, cli, repo, id, "retry").await;
    }
    let ci = ctx.client.ci(&repo.owner, &repo.name);
    let detail: PipelineDetail = if debug {
        let value = ci.get_raw(id).await?;
        if value
            .pointer("/capabilities/retry_debug_v1")
            .and_then(Value::as_bool)
            != Some(true)
        {
            return Err(AppError::Usage(
                "debug retries are not supported by this IronForge server; no retry was requested"
                    .into(),
            ));
        }
        if job.is_none() && !failed {
            let created = ci.retry_debug(id).await?;
            if cli.structured() {
                show(cli, &created);
            } else {
                let retry_id = created["id"].as_i64().ok_or_else(|| {
                    AppError::Other("debug retry response lacks pipeline id".into())
                })?;
                output::line!("Debug retry requested for pipeline {id} as pipeline {retry_id}.");
            }
            return Ok(());
        }
        serde_json::from_value(value).map_err(|_| {
            AppError::Other("invalid pipeline detail in debug capability response".into())
        })?
    } else {
        ci.get(id).await?
    };
    let rerun = |job_id| {
        let ci = &ci;
        async move {
            if debug {
                ci.rerun_job_debug(id, job_id).await
            } else {
                ci.rerun_job(id, job_id).await
            }
        }
    };
    let rerun_label = if debug { "Debug rerun" } else { "Rerun" };
    if let Some(selector) = job {
        let selected = detail.select_job(selector).map_err(AppError::Usage)?;
        let (job_id, name, status) = (selected.id, selected.name.clone(), selected.status.clone());
        if status == "waiting_approval" {
            return Err(AppError::Other(format!(
                "job {job_id} ({}) is waiting for environment approval; use `ifg ci approve {id} {job_id}` (retry does not approve)",
                output::sanitize(&name)
            )));
        }
        if status == "manual" {
            return Err(AppError::Other(format!(
                "job {job_id} ({}) is a manual job; start it with `ifg ci play {id} {job_id}` (retry does not start manual jobs)",
                output::sanitize(&name)
            )));
        }
        if !selected.is_rerunnable() {
            return Err(AppError::Other(format!(
                "job {job_id} ({}) is not in a failed/error/canceled state (current: {})",
                output::sanitize(&name),
                output::sanitize(&status)
            )));
        }
        let value = rerun(job_id).await.map_err(|error| {
            let kind = retry_failure_kind(&error);
            if matches!(kind, "dependency" | "state_changed") {
                AppError::Other(format!(
                    "cannot rerun job {job_id} ({}): {error} ({})",
                    output::sanitize(&name),
                    retry_failure_label(kind)
                ))
            } else {
                AppError::Client(error)
            }
        })?;
        if !cli.structured() {
            output::line!(
                "{rerun_label} requested for job {job_id} ({}) in pipeline {id}.",
                output::sanitize(&name)
            );
        }
        super::show(cli, &value);
        return Ok(());
    }

    let failed_jobs: Vec<Job> = detail.failed_jobs().into_iter().cloned().collect();
    if failed_jobs.is_empty() {
        return Err(AppError::Other(format!(
            "pipeline {id} has no failed jobs to rerun"
        )));
    }
    let requested = failed_jobs.len();
    let mut succeeded: Vec<(i64, String, Value)> = Vec::new();
    let mut failures: Vec<(i64, String, &'static str, Option<u16>, String)> = Vec::new();
    for selected in failed_jobs {
        match rerun(selected.id).await {
            Ok(response) => succeeded.push((selected.id, selected.name, response)),
            Err(error) => {
                let kind = retry_failure_kind(&error);
                failures.push((
                    selected.id,
                    selected.name,
                    kind,
                    error.status(),
                    error.to_string(),
                ));
            }
        }
    }
    let partial = !failures.is_empty() && !succeeded.is_empty();
    if cli.structured() {
        let succeeded_json: Vec<Value> = succeeded
            .iter()
            .map(|(job_id, name, response)| {
                serde_json::json!({
                    "job_id": job_id,
                    "name": name,
                    "response": response,
                })
            })
            .collect();
        let failed_json: Vec<Value> = failures
            .iter()
            .map(|(job_id, name, kind, status, message)| {
                serde_json::json!({
                    "job_id": job_id,
                    "name": name,
                    "kind": kind,
                    "http_status": status,
                    "message": message,
                })
            })
            .collect();
        let summary = serde_json::json!({
            "pipeline_id": id,
            "requested": requested,
            "succeeded": succeeded_json,
            "failed": failed_json,
            "complete": failures.is_empty(),
            "partial": partial,
        });
        show(cli, &summary);
    } else {
        for (job_id, name, _) in &succeeded {
            output::line!(
                "{rerun_label} requested for job {job_id} ({}) in pipeline {id}.",
                output::sanitize(name)
            );
        }
        for (job_id, name, kind, status, message) in &failures {
            let status = status
                .map(|code| format!("HTTP {code}"))
                .unwrap_or_else(|| "no HTTP status".into());
            eprintln!(
                "Failed to rerun job {job_id} ({}): {} [{kind}, {status}]: {}",
                output::sanitize(name),
                retry_failure_label(kind),
                output::sanitize(message)
            );
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        let summary: Vec<String> = failures
            .iter()
            .map(|(job_id, name, kind, _, _)| {
                format!(
                    "job {job_id} ({}) [{}]",
                    output::sanitize(name),
                    retry_failure_label(kind)
                )
            })
            .collect();
        Err(AppError::Other(format!(
            "rerun incomplete ({}{} of {requested} failed jobs): {}",
            if partial { "partial: " } else { "" },
            failures.len(),
            summary.join("; ")
        )))
    }
}

async fn play(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    id: i64,
    job: &str,
) -> Result<(), AppError> {
    let ci = ctx.client.ci(&repo.owner, &repo.name);
    let detail = ci.get(id).await?;
    let selected = detail.select_job(job).map_err(AppError::Usage)?;
    let (job_id, name, status) = (selected.id, selected.name.clone(), selected.status.clone());
    if status == "waiting_approval" {
        return Err(AppError::Other(format!(
            "job {job_id} ({}) is waiting for environment approval; use `ifg ci approve {id} {job_id}` — play only starts manual jobs and is not an approval",
            output::sanitize(&name)
        )));
    }
    let value = ci.play_job(id, job_id).await?;
    if !cli.structured() {
        output::line!(
            "Started manual job {job_id} ({}) in pipeline {id}.",
            output::sanitize(&name)
        );
    }
    super::show(cli, &value);
    Ok(())
}

async fn approve(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    id: i64,
    job: &str,
) -> Result<(), AppError> {
    let ci = ctx.client.ci(&repo.owner, &repo.name);
    let detail = ci.get(id).await?;
    let selected = detail.select_job(job).map_err(AppError::Usage)?;
    let (job_id, name) = (selected.id, selected.name.clone());
    let value = ci.approve_job(id, job_id).await?;
    if !cli.structured() {
        output::line!("Approved job {} in pipeline {id}.", output::sanitize(&name));
    }
    super::show(cli, &value);
    Ok(())
}

async fn artifacts(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    pipeline_id: i64,
) -> Result<(), AppError> {
    let ci = ctx.client.ci(&repo.owner, &repo.name);
    if cli.structured() {
        let value = ci
            .artifacts_raw(pipeline_id)
            .await
            .map_err(|error| map_ci_not_found(error, "`ifg ci artifacts`", "pipeline artifacts"))?;
        show(cli, &value);
        return Ok(());
    }
    let items = ci
        .artifacts(pipeline_id)
        .await
        .map_err(|error| map_ci_not_found(error, "`ifg ci artifacts`", "pipeline artifacts"))?;
    if items.is_empty() {
        output::line!("No artifacts in pipeline {pipeline_id}.");
        return Ok(());
    }
    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|artifact| {
            vec![
                artifact.id.to_string(),
                artifact.name.clone(),
                artifact.size.to_string(),
                artifact.job_id.to_string(),
                short_date(artifact.created_at.as_deref()),
                short_date(artifact.expires_at.as_deref()),
            ]
        })
        .collect();
    output::print_table(&["ID", "NAME", "SIZE", "JOB", "CREATED", "EXPIRES"], &rows);
    Ok(())
}

/// Resolve an artifact selector (numeric id or exact name) inside the
/// pipeline's own artifact list, so an id from another pipeline or repository
/// can never be addressed.
fn select_artifact(
    items: &[ifg_client::Artifact],
    selector: &str,
    pipeline_id: i64,
) -> Result<ifg_client::Artifact, AppError> {
    if let Ok(id) = selector.parse::<i64>() {
        if let Some(artifact) = items.iter().find(|artifact| artifact.id == id) {
            return Ok(artifact.clone());
        }
    }
    artifact_by_name(items, selector, pipeline_id)
}

fn artifact_by_name(
    items: &[ifg_client::Artifact],
    selector: &str,
    pipeline_id: i64,
) -> Result<ifg_client::Artifact, AppError> {
    let matches: Vec<&ifg_client::Artifact> = items
        .iter()
        .filter(|artifact| artifact.name == selector)
        .collect();
    match matches.as_slice() {
        [] => Err(AppError::NotFound(format!(
            "no artifact '{selector}' in pipeline {pipeline_id}"
        ))),
        [artifact] => Ok((*artifact).clone()),
        many => {
            let ids: Vec<String> = many
                .iter()
                .map(|artifact| artifact.id.to_string())
                .collect();
            Err(AppError::Usage(format!(
                "artifact name '{selector}' matches several artifacts in pipeline {pipeline_id} \
                 (ids {}); pass the artifact id instead",
                ids.join(", ")
            )))
        }
    }
}

struct DownloadOutcome {
    value: Value,
    path: String,
    written: u64,
}

#[allow(clippy::too_many_arguments)]
async fn download_artifact(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    pipeline_id: i64,
    selector: Option<&str>,
    name: Option<&str>,
    pattern: Option<&str>,
    dir: &std::path::Path,
    clobber: bool,
) -> Result<(), AppError> {
    let ci = ctx.client.ci(&repo.owner, &repo.name);
    let items = ci
        .artifacts(pipeline_id)
        .await
        .map_err(|error| map_ci_not_found(error, "`ifg ci download`", "pipeline artifacts"))?;
    let batch = pattern.is_some();
    let selected: Vec<ifg_client::Artifact> = if let Some(selector) = selector {
        vec![select_artifact(&items, selector, pipeline_id)?]
    } else if let Some(name) = name {
        vec![artifact_by_name(&items, name, pipeline_id)?]
    } else {
        let pattern = pattern.unwrap_or_default();
        if pattern.is_empty() {
            return Err(AppError::Usage("--pattern must not be empty".into()));
        }
        let matched: Vec<ifg_client::Artifact> = items
            .into_iter()
            .filter(|artifact| glob_match(pattern, &artifact.name))
            .collect();
        if matched.is_empty() {
            return Err(AppError::NotFound(format!(
                "no artifacts match pattern '{pattern}' in pipeline {pipeline_id}"
            )));
        }
        // Several artifacts with one name cannot share one destination file:
        // refuse the whole selection before anything is written.
        let mut by_name: std::collections::BTreeMap<&str, Vec<i64>> =
            std::collections::BTreeMap::new();
        for artifact in &matched {
            by_name
                .entry(artifact.name.as_str())
                .or_default()
                .push(artifact.id);
        }
        if let Some((name, ids)) = by_name.iter().find(|(_, ids)| ids.len() > 1) {
            let ids: Vec<String> = ids.iter().map(i64::to_string).collect();
            return Err(AppError::Usage(format!(
                "pattern '{pattern}' matches several artifacts sharing name '{name}' in pipeline {pipeline_id} \
                 (ids {}); pass an artifact id instead",
                ids.join(", ")
            )));
        }
        matched
    };
    let resolved: Vec<(ifg_client::Artifact, String)> = selected
        .into_iter()
        .map(|artifact| {
            let filename = safe_artifact_filename(&artifact.name)?;
            Ok((artifact, filename))
        })
        .collect::<Result<_, AppError>>()?;

    if !dir.exists() {
        std::fs::create_dir_all(dir).map_err(|error| {
            AppError::Io(format!(
                "could not create directory {}: {error}",
                dir.display()
            ))
        })?;
    }
    if !dir.is_dir() {
        return Err(AppError::Usage(format!(
            "{} is not a directory",
            dir.display()
        )));
    }
    // Preflight every destination before the first transfer: a refused
    // overwrite must not leave earlier artifacts already written.
    for (_, filename) in &resolved {
        let final_path = dir.join(filename);
        if !clobber && final_path.exists() {
            return Err(AppError::Other(format!(
                "{} already exists; pass --clobber to overwrite",
                final_path.display()
            )));
        }
    }

    if !batch {
        let (artifact, filename) = resolved.into_iter().next().expect("one artifact");
        let outcome =
            download_one_artifact(&ci, &artifact, &filename, dir, clobber, pipeline_id).await?;
        if cli.structured() {
            show(cli, &outcome.value);
        } else {
            output::line!("Downloaded {} ({} bytes)", outcome.path, outcome.written);
        }
        return Ok(());
    }

    let total = resolved.len();
    let mut values = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    for (artifact, filename) in &resolved {
        match download_one_artifact(&ci, artifact, filename, dir, clobber, pipeline_id).await {
            Ok(outcome) => {
                if !cli.structured() {
                    output::line!("Downloaded {} ({} bytes)", outcome.path, outcome.written);
                }
                values.push(outcome.value);
            }
            Err(error) => {
                failures.push(format!(
                    "artifact {} ({}): {error}",
                    artifact.id,
                    output::sanitize(&artifact.name)
                ));
            }
        }
    }
    if !failures.is_empty() {
        return Err(AppError::Other(format!(
            "{} of {total} artifacts failed to download: {}",
            failures.len(),
            failures.join("; ")
        )));
    }
    if cli.structured() {
        show(cli, &Value::Array(values));
    }
    Ok(())
}

async fn download_one_artifact(
    ci: &ifg_client::Ci<'_>,
    artifact: &ifg_client::Artifact,
    filename: &str,
    dir: &std::path::Path,
    clobber: bool,
    pipeline_id: i64,
) -> Result<DownloadOutcome, AppError> {
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;

    let final_path = dir.join(filename);
    let response = ci
        .download_artifact(artifact.id)
        .await
        .map_err(|error| map_ci_not_found(error, "`ifg ci download`", "artifact content"))?;
    let content_length = response
        .headers()
        .get("content-length")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());

    let temp = tempfile::Builder::new()
        .prefix(".ifg-artifact-")
        .suffix(".part")
        .tempfile_in(dir)
        .map_err(|error| {
            AppError::Io(format!(
                "could not create a temporary file in {}: {error}",
                dir.display()
            ))
        })?;
    let mut file =
        tokio::fs::File::from_std(temp.reopen().map_err(|error| {
            AppError::Io(format!("could not reopen the temporary file: {error}"))
        })?);
    let mut stream = response.bytes_stream();
    let mut written: u64 = 0;
    let mut failure: Option<AppError> = None;
    while let Some(chunk) = stream.next().await {
        match chunk {
            Ok(chunk) => {
                written += chunk.len() as u64;
                if let Err(error) = file.write_all(&chunk).await {
                    failure = Some(AppError::Io(format!("write failed: {error}")));
                    break;
                }
            }
            Err(error) => {
                failure = Some(AppError::Other(format!("download interrupted: {error}")));
                break;
            }
        }
    }
    let flush_error = file.flush().await.err();
    drop(file);
    if let Some(error) = failure {
        return Err(error);
    }
    if let Some(error) = flush_error {
        return Err(AppError::Io(format!("write failed: {error}")));
    }
    if let Some(expected) = content_length {
        if written != expected {
            return Err(AppError::Other(format!(
                "artifact download is incomplete ({written} of {expected} bytes); the partial file was deleted"
            )));
        }
    }
    if artifact.size > 0 && written != artifact.size as u64 {
        return Err(AppError::Other(format!(
            "artifact download size mismatch for {}: expected {} bytes, got {written}; the partial file was deleted",
            output::sanitize(&artifact.name),
            artifact.size
        )));
    }

    let persisted = if clobber {
        temp.persist(&final_path)
    } else {
        temp.persist_noclobber(&final_path)
    };
    persisted.map_err(|error| {
        if error.error.kind() == std::io::ErrorKind::AlreadyExists {
            AppError::Other(format!(
                "{} already exists; pass --clobber to overwrite",
                final_path.display()
            ))
        } else {
            AppError::Io(format!(
                "could not finalize {}: {}",
                final_path.display(),
                error.error
            ))
        }
    })?;

    let value = serde_json::json!({
        "id": artifact.id,
        "job_id": artifact.job_id,
        "name": artifact.name,
        "size": written,
        "pipeline_id": pipeline_id,
        "path": final_path.display().to_string(),
        "created_at": artifact.created_at,
        "expires_at": artifact.expires_at,
    });
    Ok(DownloadOutcome {
        value,
        path: final_path.display().to_string(),
        written,
    })
}

/// Shell-style glob over a flat artifact name: `*` any run (including empty),
/// `?` one character, `[abc]` / `[a-z]` / `[!a-z]` one of a set, `\\` escapes
/// the next character. An unclosed `[` is a literal.
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let mut memo = std::collections::HashMap::new();
    glob_match_at(&p, &t, 0, 0, &mut memo)
}

fn glob_match_at(
    p: &[char],
    t: &[char],
    pi: usize,
    ti: usize,
    memo: &mut std::collections::HashMap<(usize, usize), bool>,
) -> bool {
    if let Some(&cached) = memo.get(&(pi, ti)) {
        return cached;
    }
    let result = if pi == p.len() {
        ti == t.len()
    } else {
        match p[pi] {
            '*' => {
                let mut next = pi + 1;
                while next < p.len() && p[next] == '*' {
                    next += 1;
                }
                (ti..=t.len()).any(|start| glob_match_at(p, t, next, start, memo))
            }
            '?' => ti < t.len() && glob_match_at(p, t, pi + 1, ti + 1, memo),
            '[' => match glob_class(p, pi, t.get(ti).copied()) {
                Some((matches, next)) => {
                    ti < t.len() && matches && glob_match_at(p, t, next, ti + 1, memo)
                }
                None => ti < t.len() && t[ti] == '[' && glob_match_at(p, t, pi + 1, ti + 1, memo),
            },
            '\\' if pi + 1 < p.len() => {
                ti < t.len() && t[ti] == p[pi + 1] && glob_match_at(p, t, pi + 2, ti + 1, memo)
            }
            literal => {
                ti < t.len() && t[ti] == literal && glob_match_at(p, t, pi + 1, ti + 1, memo)
            }
        }
    };
    memo.insert((pi, ti), result);
    result
}

/// Parse a character class starting at `p[start] == '['`.
/// Returns `(matched, index after ']')`, or `None` when unclosed.
fn glob_class(p: &[char], start: usize, ch: Option<char>) -> Option<(bool, usize)> {
    let mut index = start + 1;
    let mut negate = false;
    if matches!(p.get(index), Some('!' | '^')) {
        negate = true;
        index += 1;
    }
    let mut matched = false;
    let mut first = true;
    let mut close = None;
    while index < p.len() {
        if p[index] == ']' && !first {
            close = Some(index);
            break;
        }
        first = false;
        let Some(ch) = ch else {
            index += 1;
            continue;
        };
        if index + 2 < p.len() && p[index + 1] == '-' && p[index + 2] != ']' {
            let (low, high) = (p[index], p[index + 2]);
            if low <= ch && ch <= high {
                matched = true;
            }
            index += 3;
        } else {
            if p[index] == ch {
                matched = true;
            }
            index += 1;
        }
    }
    let close = close?;
    Some((matched != negate, close + 1))
}

/// A server-supplied artifact name becomes a plain file name in the target
/// directory only: no separators, no parent/current components.
fn safe_artifact_filename(server_name: &str) -> Result<String, AppError> {
    let reject = || {
        AppError::Other(format!(
            "refusing to download artifact with unsafe filename {server_name:?}"
        ))
    };
    if server_name.is_empty() || server_name.contains(['/', '\\', '\0']) {
        return Err(reject());
    }
    let mut components = std::path::Path::new(server_name).components();
    match (components.next(), components.next()) {
        (Some(std::path::Component::Normal(name)), None) => {
            name.to_str().map(str::to_string).ok_or_else(reject)
        }
        _ => Err(reject()),
    }
}

async fn delete_artifact(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    pipeline_id: i64,
    selector: &str,
    yes: bool,
) -> Result<(), AppError> {
    let ci = ctx.client.ci(&repo.owner, &repo.name);
    let items = ci.artifacts(pipeline_id).await.map_err(|error| {
        map_ci_not_found(error, "`ifg ci artifact delete`", "pipeline artifacts")
    })?;
    let artifact = select_artifact(&items, selector, pipeline_id)?;
    if !yes
        && !confirm(&format!(
            "Delete artifact {} ({}) from pipeline {pipeline_id} in {repo}?",
            artifact.name, artifact.id
        ))?
    {
        output::line!("Aborted.");
        return Ok(());
    }
    ci.delete_artifact_raw(artifact.id)
        .await
        .map_err(|error| map_ci_not_found(error, "`ifg ci artifact delete`", "artifact"))?;
    if cli.structured() {
        show(
            cli,
            &serde_json::json!({
                "deleted": true,
                "id": artifact.id,
                "name": artifact.name,
                "pipeline_id": pipeline_id,
            }),
        );
    } else {
        output::line!("Deleted artifact {} ({}).", artifact.name, artifact.id);
    }
    Ok(())
}

fn short_sha(sha: Option<&str>) -> String {
    match sha {
        Some(sha) => sha.chars().take(12).collect(),
        None => "—".to_string(),
    }
}

fn short_date(iso: Option<&str>) -> String {
    crate::output::human_time(iso)
}

#[cfg(test)]
mod tests {
    use super::{
        advance_lines, drain_frames, glob_match, increment, job_log_chunk, job_log_ws_url,
        reconnect_delay,
    };

    #[test]
    fn globs_match_names_with_wildcards_and_classes() {
        assert!(glob_match("*.txt", "report.txt"));
        assert!(!glob_match("*.txt", "report.log"));
        assert!(glob_match("report-?.txt", "report-1.txt"));
        assert!(!glob_match("report-?.txt", "report-12.txt"));
        assert!(glob_match("report-[0-9].txt", "report-4.txt"));
        assert!(!glob_match("report-[!0-9].txt", "report-4.txt"));
        assert!(glob_match("report-[!0-9].txt", "report-a.txt"));
        assert!(glob_match("*", ""));
        assert!(glob_match("a**b", "ab"));
        assert!(glob_match("literal[", "literal["));
        // `*` also covers `/`; path traversal is blocked by filename
        // validation before any destination is built, never by the pattern.
        assert!(glob_match("*.txt", "../report.txt"));
    }

    /// The stream cursor and the polling cursor are characters, so a chunk of
    /// CJK text must not be treated as one "line" of progress.
    #[test]
    fn increment_continues_by_characters_across_multiline_cjk_logs() {
        let log = "第一行\n第二行\n第三行";
        let printed = "第一行\n".chars().count();
        assert_eq!(increment(log, printed), "第二行\n第三行");
        assert_eq!(increment(log, 0), log);
        assert_eq!(increment(log, log.chars().count()), "");
        // Using the line count (3) instead would resume in the wrong place.
        assert_ne!(increment(log, 3), "第二行\n第三行");
    }

    /// A terminal status can arrive one poll before the last frame: draining
    /// must wait for it instead of closing the socket after a fixed sleep.
    #[tokio::test]
    async fn drain_reads_a_frame_that_arrives_after_the_terminal_status() {
        use futures_util::SinkExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            ws.send(log_frame("alpha")).await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            ws.send(log_frame("omega")).await.unwrap();
            ws.close(None).await.unwrap();
        });

        let (mut socket, _) = tokio_tungstenite::connect_async(format!("ws://{addr}"))
            .await
            .unwrap();
        let chunks = drain_frames(&mut socket, std::time::Duration::from_millis(600)).await;
        server.await.unwrap();
        assert_eq!(chunks, ["alpha", "omega"]);
    }

    /// Without a close frame the drain stops after the quiet period, so the
    /// follow never hangs on a silent socket.
    #[tokio::test]
    async fn drain_stops_after_the_quiet_period() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            futures_util::SinkExt::send(&mut ws, log_frame("alpha"))
                .await
                .unwrap();
            // Stay open and silent: the drain must give up on its own.
            tokio::time::sleep(std::time::Duration::from_millis(2_000)).await;
        });

        let (mut socket, _) = tokio_tungstenite::connect_async(format!("ws://{addr}"))
            .await
            .unwrap();
        let chunks = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            drain_frames(&mut socket, std::time::Duration::from_millis(100)),
        )
        .await
        .expect("drain must not wait for a close frame");
        assert_eq!(chunks, ["alpha"]);
        server.abort();
    }

    fn log_frame(log: &str) -> tokio_tungstenite::tungstenite::Message {
        tokio_tungstenite::tungstenite::Message::Text(
            format!(r#"{{"event_type":"job_log","data":{{"log":"{log}"}}}}"#).into(),
        )
    }

    #[test]
    fn line_cursor_advances_with_chunks() {
        // "\n" + chunk with no inner newlines → one new line.
        assert_eq!(advance_lines(0, "step 1"), 1);
        // A chunk with two inner newlines adds three lines total.
        assert_eq!(advance_lines(1, "a\nb\nc"), 4);
        assert_eq!(advance_lines(4, ""), 5);
    }

    #[test]
    fn reconnect_backoff_grows_then_caps() {
        assert_eq!(reconnect_delay(1).as_millis(), 500);
        assert_eq!(reconnect_delay(2).as_millis(), 1_000);
        assert_eq!(reconnect_delay(3).as_millis(), 2_000);
        assert_eq!(reconnect_delay(9).as_millis(), 2_000);
    }

    #[test]
    fn job_log_frames_are_parsed_and_filtered() {
        assert_eq!(
            job_log_chunk(r#"{"event_type":"job_log","data":{"job_id":3,"log":"step 1\n"}}"#)
                .as_deref(),
            Some("step 1\n")
        );
        // The welcome frame carries no log.
        assert_eq!(job_log_chunk(r#"{"type":"connected","job_id":3}"#), None);
        // Empty chunks are dropped, malformed frames are ignored.
        assert_eq!(
            job_log_chunk(r#"{"event_type":"job_log","data":{"log":""}}"#),
            None
        );
        assert_eq!(job_log_chunk("not json"), None);
    }

    #[test]
    fn job_log_ws_url_maps_schemes() {
        assert_eq!(
            job_log_ws_url("http://127.0.0.1:8080", 7, 3),
            "ws://127.0.0.1:8080/api/v1/ws/job/7?since=3"
        );
        assert_eq!(
            job_log_ws_url("https://forge.example.com", 1, 0),
            "wss://forge.example.com/api/v1/ws/job/1?since=0"
        );
    }
}
