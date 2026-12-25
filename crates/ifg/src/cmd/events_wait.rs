//! `ifg events wait`: wait for a PR, pipeline run or release to reach a
//! terminal state using the repository event log as a wake-up signal.
//!
//! Ordering matters: the starting cursor is read *before* the first resource
//! check, so an event that happens between the two is after the cursor and
//! will be observed. Events never decide the outcome themselves: every wake-up
//! re-reads the resource and the result is always built from that current
//! state, which also makes duplicate events and a cursor expired by retention
//! harmless (the wait re-checks and re-anchors its cursor).
//!
//! Exit codes: 0 terminal success (PR merged, run success, release published),
//! 1 terminal failure or timeout, 2 usage, 4 auth/permission revoked,
//! 8 resource not found, 130 interrupted by Ctrl-C.

use std::collections::HashSet;
use std::time::Duration;

use tokio::time::Instant;

use serde_json::{json, Value};

use super::{bootstrap, map_unavailable, show, CommandContext};
use crate::cli::Cli;
use crate::context::{resolve_repo, RepoContext};
use crate::error::AppError;
use crate::output;

const LONG_POLL_SECONDS: u64 = 10;

#[derive(Debug, Clone)]
pub enum WaitTarget {
    Pr(i64),
    Run(i64),
    Release(String),
}

impl WaitTarget {
    fn resource(&self) -> Value {
        match self {
            WaitTarget::Pr(number) => json!({"kind": "pr", "number": number}),
            WaitTarget::Run(id) => json!({"kind": "run", "id": id}),
            WaitTarget::Release(tag) => json!({"kind": "release", "tag": tag}),
        }
    }

    fn default_types(&self) -> Vec<String> {
        let names: &[&str] = match self {
            WaitTarget::Pr(_) => &["pull_request.merged", "pull_request.closed"],
            WaitTarget::Run(_) => &["pipeline.completed"],
            WaitTarget::Release(_) => &["release.created", "release.published", "release.deleted"],
        };
        names.iter().map(|name| name.to_string()).collect()
    }
}

enum Verdict {
    Pending,
    Success { state: String, detail: Value },
    Failure { state: String, detail: Value },
}

pub async fn wait(
    pr: Option<i64>,
    run: Option<i64>,
    release: Option<&str>,
    types: &[String],
    timeout: u64,
    cli: &Cli,
) -> Result<(), AppError> {
    let target = match (pr, run, release) {
        (Some(number), None, None) => WaitTarget::Pr(number),
        (None, Some(id), None) => WaitTarget::Run(id),
        (None, None, Some(tag)) => {
            if tag.trim().is_empty() {
                return Err(AppError::Usage("--release requires a non-empty tag".into()));
            }
            WaitTarget::Release(tag.to_string())
        }
        _ => {
            return Err(AppError::Usage(
                "events wait needs exactly one of --pr, --run or --release".into(),
            ))
        }
    };
    if timeout == 0 {
        return Err(AppError::Usage("--timeout must be positive".into()));
    }
    let kinds = if types.is_empty() {
        target.default_types()
    } else {
        super::events::validate_kinds(types)?;
        types.to_vec()
    };
    let ctx = bootstrap(cli)?;
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    let events = ctx.client.events(&repo.owner, &repo.name);
    let started = Instant::now();
    let deadline = started
        .checked_add(Duration::from_secs(timeout))
        .ok_or_else(|| AppError::Usage("--timeout is too large".into()))?;
    let mut cancel = Box::pin(tokio::signal::ctrl_c());
    let mut cursor_expired = false;
    let mut last_event: Option<Value> = None;
    let mut release_seen = false;
    let mut backoff = Duration::from_millis(250);
    macro_rules! wait_retry {
        ($delay:expr, $cursor:expr) => {
            match sleep_until($delay, deadline, &mut cancel).await {
                Slept::Woke => {}
                Slept::Deadline => {
                    return timed_out(
                        cli,
                        &target,
                        &kinds,
                        $cursor,
                        cursor_expired,
                        started,
                        last_event.as_ref(),
                    )
                }
                Slept::Cancelled => {
                    return cancelled(
                        cli,
                        &target,
                        &kinds,
                        $cursor,
                        cursor_expired,
                        started,
                        last_event.as_ref(),
                        None,
                    )
                }
            }
        };
    }
    macro_rules! bounded {
        ($future:expr, $cursor:expr) => {
            tokio::select! {
                _ = &mut cancel => return cancelled(cli, &target, &kinds, $cursor, cursor_expired, started, last_event.as_ref(), None),
                result = tokio::time::timeout_at(deadline, $future) => match result {
                    Ok(result) => result,
                    Err(_) => return timed_out(cli, &target, &kinds, $cursor, cursor_expired, started, last_event.as_ref()),
                }
            }
        };
    }

    // 1. Starting cursor first. Without --since the server returns the current
    //    end of the log without historical events.
    let start_cursor = loop {
        let result = tokio::select! {
            _ = &mut cancel => return cancelled(cli, &target, &kinds, 0, cursor_expired, started, last_event.as_ref(), None),
            result = tokio::time::timeout_at(deadline, events.list(None, &kinds, None)) => match result {
                Ok(result) => result,
                Err(_) => return timed_out(cli, &target, &kinds, 0, cursor_expired, started, last_event.as_ref()),
            }
        };
        match result {
            Ok(response) => {
                let Some(cursor) = response.get("next_cursor").and_then(Value::as_i64) else {
                    return Err(AppError::Other(
                        "event log response has no numeric next_cursor; the server may predate cursor waits".into(),
                    ));
                };
                break cursor;
            }
            Err(error) if retryable(&error) => {
                eprintln!("ifg: could not read the event cursor ({error}); retrying");
                wait_retry!(backoff, 0);
                backoff = (backoff * 2).min(Duration::from_secs(5));
            }
            Err(error) => return Err(map_events_error(error, &repo)),
        }
    };
    let mut cursor = start_cursor;

    // 2. Current resource state, read after the cursor so nothing between the
    //    two is missed.
    loop {
        let checked = tokio::select! {
            _ = &mut cancel => return cancelled(cli, &target, &kinds, cursor, cursor_expired, started, last_event.as_ref(), None),
            checked = tokio::time::timeout_at(deadline, check_target(&ctx, &repo, &target, &mut release_seen)) => match checked {
                Ok(checked) => checked,
                Err(_) => return timed_out(cli, &target, &kinds, cursor, cursor_expired, started, last_event.as_ref()),
            }
        };
        match checked {
            Ok((verdict, _detail)) => match verdict {
                Verdict::Pending => break,
                Verdict::Success { state, detail } => {
                    return finish(
                        cli,
                        &target,
                        &kinds,
                        cursor,
                        cursor_expired,
                        started,
                        None,
                        &state,
                        &detail,
                        true,
                        Ok(()),
                    )
                }
                Verdict::Failure { state, detail } => {
                    let message = failure_message(&target, &state);
                    return finish(
                        cli,
                        &target,
                        &kinds,
                        cursor,
                        cursor_expired,
                        started,
                        None,
                        &state,
                        &detail,
                        true,
                        Err(AppError::Other(message)),
                    );
                }
            },
            Err(error) if retryable_client(&error) => {
                eprintln!("ifg: could not read the target state ({error}); retrying");
                wait_retry!(backoff, cursor);
                backoff = (backoff * 2).min(Duration::from_secs(5));
            }
            Err(error) => return Err(error),
        }
    }

    let mut seen: HashSet<String> = HashSet::new();
    loop {
        let now = Instant::now();
        if now >= deadline {
            return timed_out(
                cli,
                &target,
                &kinds,
                cursor,
                cursor_expired,
                started,
                last_event.as_ref(),
            );
        }
        let remaining = deadline.saturating_duration_since(now);
        let wait = remaining.min(Duration::from_secs(LONG_POLL_SECONDS));
        let server_timeout = wait.as_secs().clamp(1, 60);
        let polled = tokio::select! {
            _ = &mut cancel => return cancelled(cli, &target, &kinds, cursor, cursor_expired, started, last_event.as_ref(), None),
            result = tokio::time::timeout(wait, events.list_with_timeout(Some(cursor), &kinds, Some(100), Some(server_timeout))) => result,
        };
        let response = match polled {
            Ok(Ok(response)) => response,
            Ok(Err(error)) if retryable(&error) => {
                eprintln!("ifg: events poll failed ({error}); retrying from cursor {cursor}");
                wait_retry!(backoff, cursor);
                backoff = (backoff * 2).min(Duration::from_secs(5));
                continue;
            }
            Ok(Err(error)) => {
                if error.is_unauthorized() || error.is_forbidden() {
                    return Err(AppError::Client(error));
                }
                return Err(map_unavailable(
                    error,
                    "`ifg events wait`",
                    "repository events",
                ));
            }
            Err(_) => {
                // The long poll did not return in time (a server that ignores
                // `timeout`, or a stalled connection). Re-check the resource
                // so a missed event cannot make us wait forever.
                match bounded!(
                    check_target(&ctx, &repo, &target, &mut release_seen),
                    cursor
                ) {
                    Ok((verdict, detail)) => match verdict {
                        Verdict::Success { state, .. } => {
                            return finish(
                                cli,
                                &target,
                                &kinds,
                                cursor,
                                cursor_expired,
                                started,
                                last_event.as_ref(),
                                &state,
                                &detail,
                                false,
                                Ok(()),
                            )
                        }
                        Verdict::Failure { state, .. } => {
                            let message = failure_message(&target, &state);
                            return finish(
                                cli,
                                &target,
                                &kinds,
                                cursor,
                                cursor_expired,
                                started,
                                last_event.as_ref(),
                                &state,
                                &detail,
                                false,
                                Err(AppError::Other(message)),
                            );
                        }
                        Verdict::Pending => {
                            if Instant::now() >= deadline {
                                return timed_out(
                                    cli,
                                    &target,
                                    &kinds,
                                    cursor,
                                    cursor_expired,
                                    started,
                                    last_event.as_ref(),
                                );
                            }
                            continue;
                        }
                    },
                    Err(error) if retryable_client(&error) => {
                        eprintln!("ifg: state re-check failed ({error}); retrying");
                        wait_retry!(backoff, cursor);
                        backoff = (backoff * 2).min(Duration::from_secs(5));
                        continue;
                    }
                    Err(error) => return Err(error),
                }
            }
        };
        backoff = Duration::from_millis(250);

        if response.get("cursor_expired").and_then(Value::as_bool) == Some(true) {
            cursor_expired = true;
            eprintln!(
                "ifg: warning: event cursor {cursor} expired; re-checking the resource and starting from the current cursor"
            );
            match bounded!(
                check_target(&ctx, &repo, &target, &mut release_seen),
                cursor
            ) {
                Ok((verdict, detail)) => match verdict {
                    Verdict::Success { state, .. } => {
                        return finish(
                            cli,
                            &target,
                            &kinds,
                            cursor,
                            cursor_expired,
                            started,
                            last_event.as_ref(),
                            &state,
                            &detail,
                            false,
                            Ok(()),
                        )
                    }
                    Verdict::Failure { state, .. } => {
                        let message = failure_message(&target, &state);
                        return finish(
                            cli,
                            &target,
                            &kinds,
                            cursor,
                            cursor_expired,
                            started,
                            last_event.as_ref(),
                            &state,
                            &detail,
                            false,
                            Err(AppError::Other(message)),
                        );
                    }
                    Verdict::Pending => {}
                },
                Err(error) if retryable_client(&error) => {
                    wait_retry!(backoff, cursor);
                    continue;
                }
                Err(error) => return Err(error),
            }
            match bounded!(events.list(None, &kinds, None), cursor) {
                Ok(response) => {
                    if let Some(next) = response.get("next_cursor").and_then(Value::as_i64) {
                        cursor = next;
                        continue;
                    }
                    return Err(AppError::Other(
                        "event log response has no numeric next_cursor after cursor expiry".into(),
                    ));
                }
                Err(error) if retryable(&error) => {
                    wait_retry!(backoff, cursor);
                    continue;
                }
                Err(error) => return Err(map_events_error(error, &repo)),
            }
        }

        let batch = response
            .get("events")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut transient_failure = false;
        for event in &batch {
            let identity = event_identity(event);
            if let Some(identity) = &identity {
                if seen.contains(identity) {
                    continue;
                }
            }
            let outcome = tokio::select! {
                _ = &mut cancel => return cancelled(cli, &target, &kinds, cursor, cursor_expired, started, last_event.as_ref(), Some(event)),
                result = tokio::time::timeout_at(deadline, check_target(&ctx, &repo, &target, &mut release_seen)) => match result {
                    Ok(result) => result,
                    Err(_) => return timed_out(cli, &target, &kinds, cursor, cursor_expired, started, last_event.as_ref()),
                }
            };
            match outcome {
                Ok((verdict, detail)) => {
                    if let Some(identity) = identity {
                        seen.insert(identity);
                    }
                    last_event = Some(event.clone());
                    if let Some(id) = event.get("id").and_then(Value::as_i64) {
                        cursor = cursor.max(id);
                    }
                    match verdict {
                        Verdict::Pending => {}
                        Verdict::Success { state, .. } => {
                            return finish(
                                cli,
                                &target,
                                &kinds,
                                cursor,
                                cursor_expired,
                                started,
                                last_event.as_ref(),
                                &state,
                                &detail,
                                false,
                                Ok(()),
                            )
                        }
                        Verdict::Failure { state, .. } => {
                            let message = failure_message(&target, &state);
                            return finish(
                                cli,
                                &target,
                                &kinds,
                                cursor,
                                cursor_expired,
                                started,
                                last_event.as_ref(),
                                &state,
                                &detail,
                                false,
                                Err(AppError::Other(message)),
                            );
                        }
                    }
                }
                Err(error) if retryable_client(&error) => {
                    eprintln!("ifg: state re-check after event failed ({error}); retrying from cursor {cursor}");
                    transient_failure = true;
                    break;
                }
                Err(error) => return Err(error),
            }
        }
        if transient_failure {
            wait_retry!(backoff, cursor);
            backoff = (backoff * 2).min(Duration::from_secs(5));
            continue;
        }
        // Advance to the server's next cursor when every event was handled.
        if let Some(next) = response.get("next_cursor").and_then(Value::as_i64) {
            cursor = cursor.max(next);
        }
        if seen.len() > 10_000 {
            seen.clear();
        }
        if batch.is_empty() {
            // An older server may answer immediately instead of holding the
            // request for `timeout`; avoid a busy loop.
            let pause =
                Duration::from_millis(250).min(deadline.saturating_duration_since(Instant::now()));
            if !pause.is_zero() {
                wait_retry!(pause, cursor);
            }
        }
    }
}

fn event_identity(event: &Value) -> Option<String> {
    match event.get("id") {
        Some(Value::Number(id)) => Some(id.to_string()),
        Some(Value::String(id)) if !id.is_empty() => Some(id.clone()),
        _ => None,
    }
}

fn retryable(error: &ifg_client::Error) -> bool {
    if matches!(error, ifg_client::Error::Transport(_)) {
        return true;
    }
    matches!(error.status(), Some(429) | Some(500..=599))
}

fn retryable_client(error: &AppError) -> bool {
    match error {
        AppError::Client(client) => retryable(client),
        _ => false,
    }
}

fn map_events_error(error: ifg_client::Error, repo: &RepoContext) -> AppError {
    if error.is_unauthorized() || error.is_forbidden() {
        return AppError::Client(error);
    }
    map_unavailable(error, "`ifg events wait`", &format!("{repo} events"))
}

/// Check the resource's current state. `Err` is only for request/decode
/// failures; a terminal state is returned as a Verdict.
async fn check_target(
    ctx: &CommandContext,
    repo: &RepoContext,
    target: &WaitTarget,
    release_seen: &mut bool,
) -> Result<(Verdict, Value), AppError> {
    match target {
        WaitTarget::Pr(number) => {
            let detail = ctx
                .client
                .pulls(&repo.owner, &repo.name)
                .get_raw(*number)
                .await?;
            let state = detail
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let merged = state == "merged"
                || detail
                    .get("merged_at")
                    .is_some_and(|value| !value.is_null());
            let verdict = if merged {
                Verdict::Success {
                    state: "merged".into(),
                    detail: detail.clone(),
                }
            } else {
                match state.as_str() {
                    "open" => Verdict::Pending,
                    "closed" => Verdict::Failure {
                        state: "closed".into(),
                        detail: detail.clone(),
                    },
                    _ => Verdict::Pending,
                }
            };
            Ok((verdict, detail))
        }
        WaitTarget::Run(id) => {
            let detail = ctx.client.ci(&repo.owner, &repo.name).get_raw(*id).await?;
            let status = detail
                .pointer("/pipeline/status")
                .and_then(Value::as_str)
                .ok_or_else(|| AppError::Other(format!("pipeline {id} response lacks status")))?
                .to_string();
            let verdict = match status.as_str() {
                "success" | "succeeded" => Verdict::Success {
                    state: status.clone(),
                    detail: detail.clone(),
                },
                "failed" | "failure" | "error" | "canceled" | "cancelled" => Verdict::Failure {
                    state: status.clone(),
                    detail: detail.clone(),
                },
                "pending" | "running" | "manual" | "waiting_approval" => Verdict::Pending,
                other => {
                    return Err(AppError::Other(format!(
                        "pipeline {id} has unknown status '{other}'"
                    )))
                }
            };
            Ok((verdict, detail))
        }
        WaitTarget::Release(tag) => {
            let detail = ctx
                .client
                .releases(&repo.owner, &repo.name)
                .get_by_tag_raw(tag)
                .await?;
            match detail {
                Some(detail) => {
                    *release_seen = true;
                    let draft = detail
                        .get("is_draft")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let verdict = if draft {
                        Verdict::Pending
                    } else {
                        Verdict::Success {
                            state: "published".into(),
                            detail: detail.clone(),
                        }
                    };
                    Ok((verdict, detail))
                }
                None if *release_seen => Ok((
                    Verdict::Failure {
                        state: "deleted".into(),
                        detail: Value::Null,
                    },
                    Value::Null,
                )),
                None => Ok((Verdict::Pending, Value::Null)),
            }
        }
    }
}

fn failure_message(target: &WaitTarget, state: &str) -> String {
    match target {
        WaitTarget::Pr(number) => format!("pull request #{number} closed without being merged"),
        WaitTarget::Run(id) => format!("pipeline {id} finished with status {state}"),
        WaitTarget::Release(tag) => format!("release '{tag}' was deleted"),
    }
}

#[allow(clippy::too_many_arguments)]
fn build_result(
    target: &WaitTarget,
    kinds: &[String],
    cursor: i64,
    cursor_expired: bool,
    started: Instant,
    event: Option<&Value>,
    state: &str,
    resource_state: &Value,
    timed_out: bool,
    cancelled: bool,
    already_terminal: bool,
) -> Value {
    json!({
        "resource": target.resource(),
        "types": kinds,
        "state": state,
        "matched": !timed_out && !cancelled && state != "pending",
        "timed_out": timed_out,
        "cancelled": cancelled,
        "already_terminal": already_terminal,
        "cursor": cursor,
        "cursor_expired": cursor_expired,
        "event": event.cloned().unwrap_or(Value::Null),
        "resource_state": resource_state,
        "elapsed_seconds": started.elapsed().as_secs_f64(),
    })
}

#[allow(clippy::too_many_arguments)]
fn finish(
    cli: &Cli,
    target: &WaitTarget,
    kinds: &[String],
    cursor: i64,
    cursor_expired: bool,
    started: Instant,
    event: Option<&Value>,
    state: &str,
    resource_state: &Value,
    already_terminal: bool,
    outcome: Result<(), AppError>,
) -> Result<(), AppError> {
    let result = build_result(
        target,
        kinds,
        cursor,
        cursor_expired,
        started,
        event,
        state,
        resource_state,
        false,
        false,
        already_terminal,
    );
    if cli.structured() {
        show(cli, &result);
    } else if outcome.is_ok() {
        output::line!("{}", human_success(target, state));
    }
    outcome
}

fn human_success(target: &WaitTarget, state: &str) -> String {
    match target {
        WaitTarget::Pr(number) => format!("Pull request #{number} merged."),
        WaitTarget::Run(id) => format!("Pipeline {id} finished with status {state}."),
        WaitTarget::Release(tag) => format!("Release '{tag}' is published."),
    }
}

#[allow(clippy::too_many_arguments)]
fn timed_out(
    cli: &Cli,
    target: &WaitTarget,
    kinds: &[String],
    cursor: i64,
    cursor_expired: bool,
    started: Instant,
    event: Option<&Value>,
) -> Result<(), AppError> {
    let result = build_result(
        target,
        kinds,
        cursor,
        cursor_expired,
        started,
        event,
        "timeout",
        &Value::Null,
        true,
        false,
        false,
    );
    if cli.structured() {
        show(cli, &result);
    }
    Err(AppError::Other(format!(
        "events wait timed out after {}s at cursor {cursor}",
        started.elapsed().as_secs()
    )))
}

#[allow(clippy::too_many_arguments)]
fn cancelled(
    cli: &Cli,
    target: &WaitTarget,
    kinds: &[String],
    cursor: i64,
    cursor_expired: bool,
    started: Instant,
    event: Option<&Value>,
    resource_state: Option<&Value>,
) -> Result<(), AppError> {
    let result = build_result(
        target,
        kinds,
        cursor,
        cursor_expired,
        started,
        event,
        "cancelled",
        resource_state.unwrap_or(&Value::Null),
        false,
        true,
        false,
    );
    if cli.structured() {
        show(cli, &result);
    }
    eprintln!("events wait cancelled; last cursor {cursor}");
    Err(AppError::Exit(130))
}

enum Slept {
    Woke,
    Deadline,
    Cancelled,
}

/// Sleep for `duration` unless the deadline or Ctrl-C arrives first.
async fn sleep_until<F>(
    duration: Duration,
    deadline: Instant,
    cancel: &mut std::pin::Pin<Box<F>>,
) -> Slept
where
    F: std::future::Future<Output = Result<(), std::io::Error>> + Send,
{
    let now = Instant::now();
    let wake = (now + duration).min(deadline);
    if wake <= now {
        return if now >= deadline {
            Slept::Deadline
        } else {
            Slept::Woke
        };
    }
    tokio::select! {
        _ = &mut *cancel => Slept::Cancelled,
        _ = tokio::time::sleep_until(wake) => {
            if Instant::now() >= deadline {
                Slept::Deadline
            } else {
                Slept::Woke
            }
        }
    }
}
