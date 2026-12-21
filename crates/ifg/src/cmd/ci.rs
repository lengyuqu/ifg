//! `ifg ci …` (design doc §4.5). Follow job logs over WebSocket, with HTTP
//! polling as a fallback.

use std::io;
use std::time::Duration;

use serde_json::Value;
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Error as WebSocketError};

use super::{bootstrap, confirm, map_ci_not_found, show};
use crate::cli::{CiArtifactCommand, CiCommand, Cli};
use crate::context::{resolve_repo, RepoContext};
use crate::error::AppError;
use crate::output;

const DEFAULT_LIMIT: u64 = 30;
const POLL_INTERVAL: Duration = Duration::from_secs(2);
const WS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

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
        CiCommand::Runs {
            branch,
            status,
            limit,
        } => runs(&ctx, cli, &repo, branch, status, *limit).await,
        CiCommand::View { id } => view(&ctx, cli, &repo, *id).await,
        CiCommand::Logs { id, job, follow } => logs(&ctx, &repo, *id, job, *follow).await,
        CiCommand::Cancel { id } => act(&ctx, cli, &repo, *id, "cancel").await,
        CiCommand::Retry { id } => act(&ctx, cli, &repo, *id, "retry").await,
        CiCommand::Approve { id, job } => approve(&ctx, cli, &repo, *id, job).await,
        CiCommand::Artifacts { id } => artifacts(&ctx, cli, &repo, *id).await,
        CiCommand::Download {
            id,
            artifact,
            dir,
            clobber,
        } => download_artifact(&ctx, cli, &repo, *id, artifact, dir, *clobber).await,
        CiCommand::Artifact { command } => match command {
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

async fn runs(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    branch: &Option<String>,
    status: &Option<String>,
    limit: Option<u64>,
) -> Result<(), AppError> {
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    let mut paginator = ctx.client.ci(&repo.owner, &repo.name).list_raw();
    let mut filtered = Vec::new();
    while (filtered.len() as u64) < limit {
        let Some(page) = paginator.next_page().await? else {
            break;
        };
        for item in page.data {
            if matches_filter(&item, branch, status) {
                filtered.push(item);
                if filtered.len() as u64 == limit {
                    break;
                }
            }
        }
    }
    if cli.json || cli.template.is_some() {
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
                short_date(pipeline.created_at.as_deref()),
            ]
        })
        .collect();
    if rows.is_empty() {
        output::line!("No pipelines in {repo}.");
        return Ok(());
    }
    output::print_table(
        &["ID", "STATUS", "REF", "COMMIT", "TRIGGER", "CREATED"],
        &rows,
    );
    Ok(())
}

fn matches_filter(item: &Value, branch: &Option<String>, status: &Option<String>) -> bool {
    branch.as_deref().is_none_or(|b| {
        item["ref_name"]
            .as_str()
            .is_some_and(|r| crate::git::matches_ref(r, b))
    }) && status
        .as_deref()
        .is_none_or(|s| item["status"].as_str() == Some(s))
}

async fn view(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    id: i64,
) -> Result<(), AppError> {
    let ci = ctx.client.ci(&repo.owner, &repo.name);
    if cli.json || cli.template.is_some() {
        let value = ci.get_raw(id).await?;
        match &cli.template {
            Some(template) => output::print_template(std::slice::from_ref(&value), template),
            None => output::print_json(&value),
        }
        return Ok(());
    }
    let detail = ci.get(id).await?;
    let pipeline = &detail.pipeline;
    let summary = vec![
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
                pipeline.triggered_by.clone().unwrap_or_else(|| "—".into())
            ),
        ],
        vec!["created".into(), short_date(pipeline.created_at.as_deref())],
    ];
    output::print_table(&["FIELD", "VALUE"], &summary);

    let rows: Vec<Vec<String>> = detail
        .stages
        .iter()
        .flat_map(|stage| {
            stage.jobs.iter().map(move |job| {
                vec![
                    stage.stage.name.clone(),
                    job.name.clone(),
                    job.status.clone(),
                    job.exit_code
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "—".into()),
                    job.environment_name.clone().unwrap_or_else(|| "—".into()),
                ]
            })
        })
        .collect();
    if !rows.is_empty() {
        output::line!();
        output::print_table(&["STAGE", "JOB", "STATUS", "EXIT", "ENV"], &rows);
    }
    Ok(())
}

async fn logs(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    id: i64,
    job: &Option<String>,
    follow: bool,
) -> Result<(), AppError> {
    let ci = ctx.client.ci(&repo.owner, &repo.name);
    let detail = ci.get(id).await?;
    let selected: ifg_client::Job = match job {
        Some(selector) => detail.find_job(selector).cloned().ok_or_else(|| {
            let names: Vec<String> = detail.jobs().iter().map(|j| j.name.clone()).collect();
            AppError::Usage(format!(
                "no job '{selector}' in pipeline {id}; jobs: {}",
                names.join(", ")
            ))
        })?,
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
    eprintln!(
        "==> job {} ({}): {}",
        selected.id, selected.name, selected.status
    );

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
            eprintln!("==> job finished: {}", job.status);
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
fn blocked_hint(repo: &RepoContext, pipeline: i64, job: &ifg_client::Job) -> String {
    let action = if job.status == "waiting_approval" {
        format!("approve it with `ifg ci approve {pipeline} {}`", job.id)
    } else {
        format!(
            "start it with `ifg api -X POST repos/{}/{}/pipelines/{pipeline}/jobs/{}/play`",
            repo.owner, repo.name, job.id
        )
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
    if !cli.json && cli.template.is_none() {
        output::line!("{action} requested for pipeline {id}.");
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
    let selected = detail
        .find_job(job)
        .ok_or_else(|| AppError::Usage(format!("no job '{job}' in pipeline {id}")))?;
    let value = ci.approve_job(id, selected.id).await?;
    if !cli.json && cli.template.is_none() {
        output::line!("Approved job {} in pipeline {id}.", selected.name);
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
    if cli.json || cli.template.is_some() {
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
    let matches: Vec<&ifg_client::Artifact> = items
        .iter()
        .filter(|artifact| artifact.name == selector)
        .collect();
    match matches.as_slice() {
        [] => Err(AppError::NotFound(format!(
            "no artifact '{selector}' (by id or name) in pipeline {pipeline_id}"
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

async fn download_artifact(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    pipeline_id: i64,
    selector: &str,
    dir: &std::path::Path,
    clobber: bool,
) -> Result<(), AppError> {
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;

    let ci = ctx.client.ci(&repo.owner, &repo.name);
    let items = ci
        .artifacts(pipeline_id)
        .await
        .map_err(|error| map_ci_not_found(error, "`ifg ci download`", "pipeline artifacts"))?;
    let artifact = select_artifact(&items, selector, pipeline_id)?;
    let filename = safe_artifact_filename(&artifact.name)?;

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
    let final_path = dir.join(&filename);
    if !clobber && final_path.exists() {
        return Err(AppError::Other(format!(
            "{} already exists; pass --clobber to overwrite",
            final_path.display()
        )));
    }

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
            artifact.name, artifact.size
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

    if cli.json || cli.template.is_some() {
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
        show(cli, &value);
    } else {
        output::line!("Downloaded {} ({written} bytes)", final_path.display());
    }
    Ok(())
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
    if cli.json || cli.template.is_some() {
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
        advance_lines, drain_frames, increment, job_log_chunk, job_log_ws_url, reconnect_delay,
    };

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
