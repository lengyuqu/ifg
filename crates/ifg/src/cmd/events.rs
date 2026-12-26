//! `ifg events list`: cursor reader of the repository event log.
//!
//! One read per run. `--since` is the exclusive cursor and `next_cursor` (in
//! the server object) is what the next call passes back. `timeout` is never
//! sent, so the server answers at once and the command never waits.

use std::collections::HashSet;
use std::time::Duration;

use serde_json::Value;

use super::bootstrap;
use crate::cli::{Cli, EventsCommand};
use crate::context::resolve_repo;
use crate::error::AppError;
use crate::output;

/// Longest summary shown in a table row; longer text is cut with an ellipsis.
const SUMMARY_CHARS: usize = 120;

pub async fn run(command: &EventsCommand, cli: &Cli) -> Result<(), AppError> {
    match command {
        EventsCommand::Subscription { command } => {
            super::events_subscription::run(command, cli).await
        }
        EventsCommand::List {
            since,
            kinds,
            limit,
        } => list(*since, kinds, *limit, cli).await,
        EventsCommand::Watch {
            since,
            kinds,
            interval,
            limit,
            max_events,
        } => watch(*since, kinds, *interval, *limit, *max_events, cli).await,
        EventsCommand::Wait {
            pr,
            run,
            release,
            types,
            timeout,
        } => super::events_wait::wait(*pr, *run, release.as_deref(), types, *timeout, cli).await,
    }
}

async fn list(
    since: Option<i64>,
    kinds: &[String],
    limit: Option<u64>,
    cli: &Cli,
) -> Result<(), AppError> {
    validate_kinds(kinds)?;
    let ctx = bootstrap(cli)?;
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    let response = ctx
        .client
        .events(&repo.owner, &repo.name)
        .list(since, kinds, limit)
        .await?;

    let cursor = response
        .get("next_cursor")
        .filter(|value| !value.is_null())
        .map(|value| output::sanitize(&cursor_text(value)));
    let events = response.get("events").and_then(Value::as_array);
    let structured = cli.structured();

    match &since {
        Some(_) if events.is_none() => {
            eprintln!("ifg: warning: the response has no events array; use --json to see it");
        }
        Some(_) => {}
        None => {
            // Without a cursor the server only reports where to start reading.
            // Printing nothing would read as "nothing happened".
            match &cursor {
                Some(cursor) => eprintln!(
                    "note: no --since given, so {cursor} is the starting position, not an \
                     empty result; pass --since {cursor} to read the events after it"
                ),
                None => eprintln!(
                    "note: no --since given, so this is the starting position, not an empty result"
                ),
            }
        }
    }

    if structured {
        super::show(cli, &response);
        return Ok(());
    }

    match &cursor {
        Some(cursor) => eprintln!("next cursor: {cursor}"),
        None => eprintln!("ifg: warning: the response has no next_cursor"),
    }
    let events = events.map_or(&[][..], Vec::as_slice);
    if events.is_empty() {
        if let Some(since) = since {
            output::line!("No events after cursor {since}.");
        }
        return Ok(());
    }
    let rows: Vec<Vec<String>> = events.iter().map(event_row).collect();
    output::print_table(&["ID", "TIME", "TYPE", "PAYLOAD"], &rows);
    Ok(())
}

fn parse_cursor(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.parse::<i64>().ok(),
        _ => None,
    }
}

fn event_identity(event: &Value) -> Option<String> {
    match event.get("id") {
        Some(Value::Number(id)) => Some(id.to_string()),
        Some(Value::String(id)) if !id.is_empty() => Some(id.clone()),
        _ => None,
    }
}

fn render_watch_event(event: &Value) -> String {
    let id = event_identity(event).unwrap_or_else(|| "-".into());
    let created = text_field(event, &["created_at"]).unwrap_or_else(|| "-".into());
    let kind = text_field(event, &["type"]).unwrap_or_else(|| "-".into());
    let payload = match event.get("payload") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) | None => event.to_string(),
        Some(other) => other.to_string(),
    };
    format!(
        "{id}\t{created}\t{kind}\t{}",
        clip(&flatten(&payload), SUMMARY_CHARS)
    )
}

/// Follow the event log from a cursor. Each event is written and flushed
/// immediately. Transient request failures retry from the same cursor with
/// backoff; already printed event ids are skipped; Ctrl-C and a closed stdout
/// stop cleanly.
async fn watch(
    since: Option<i64>,
    kinds: &[String],
    interval: f64,
    limit: Option<u64>,
    max_events: Option<u64>,
    cli: &Cli,
) -> Result<(), AppError> {
    validate_kinds(kinds)?;
    if !interval.is_finite() || interval < 0.01 {
        return Err(AppError::Usage(
            "--interval must be a finite number of seconds of at least 0.01".into(),
        ));
    }
    let delay = Duration::from_secs_f64(interval);
    let fields = match cli.output_fields.as_deref() {
        Some(raw) => Some(output::parse_fields(raw).map_err(AppError::Usage)?),
        None => None,
    };
    let jsonl = cli.jsonl || fields.is_some();
    let ctx = bootstrap(cli)?;
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    let events = ctx.client.events(&repo.owner, &repo.name);

    let mut cursor = match since {
        Some(cursor) => cursor,
        None => {
            let response = events.list(None, kinds, None).await?;
            let start = response
                .get("next_cursor")
                .and_then(parse_cursor)
                .ok_or_else(|| {
                    AppError::Other(
                        "event log response has no numeric next_cursor; pass --since".into(),
                    )
                })?;
            eprintln!("starting after cursor {start}; pass --since {start} to skip this step");
            start
        }
    };
    let mut seen: HashSet<String> = HashSet::new();
    let mut printed: u64 = 0;
    let mut backoff = delay;
    let mut cancel = Box::pin(tokio::signal::ctrl_c());

    loop {
        let polled = tokio::select! {
            _ = &mut cancel => {
                eprintln!("watch cancelled; last cursor {cursor}");
                return Ok(());
            }
            result = events.list(Some(cursor), kinds, limit) => result,
        };
        match polled {
            Ok(response) => {
                backoff = delay;
                if response.get("cursor_expired").and_then(Value::as_bool) == Some(true) {
                    return Err(AppError::Other(format!(
                        "event cursor {cursor} may have expired; events may have been lost. Recheck repository state before starting a new watch"
                    )));
                }
                let batch = response
                    .get("events")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                for event in &batch {
                    if let Some(identity) = event_identity(event) {
                        if seen.contains(&identity) {
                            continue;
                        }
                        seen.insert(identity);
                    }
                    let keep_going = if jsonl {
                        output::write_stream_jsonl(event, fields.as_deref())?
                    } else {
                        output::write_stream_text(&format!(
                            "{}\n",
                            output::sanitize(&render_watch_event(event))
                        ))?
                    };
                    if !keep_going {
                        return Ok(());
                    }
                    printed += 1;
                    if max_events.is_some_and(|max| printed >= max) {
                        return Ok(());
                    }
                }
                // Advance the cursor: prefer next_cursor, else the highest
                // numeric event id, else keep the old cursor.
                let next = response
                    .get("next_cursor")
                    .and_then(parse_cursor)
                    .or_else(|| {
                        batch
                            .iter()
                            .filter_map(|event| event.get("id").and_then(parse_cursor))
                            .max()
                    });
                if let Some(next) = next {
                    cursor = next;
                }
                // Bound the dedupe set so a long watch does not grow without
                // limit; ids are numeric cursors in practice.
                if seen.len() > 10_000 {
                    seen.clear();
                }
                if batch.is_empty() {
                    tokio::select! {
                        _ = &mut cancel => {
                            eprintln!("watch cancelled; last cursor {cursor}");
                            return Ok(());
                        }
                        _ = tokio::time::sleep(delay) => {}
                    }
                }
            }
            Err(error)
                if error.is_forbidden()
                    || error.is_unauthorized()
                    || matches!(error.status(), Some(400) | Some(404) | Some(405)) =>
            {
                return Err(error.into());
            }
            Err(error) => {
                eprintln!("ifg: watch request failed ({error}); retrying from cursor {cursor}");
                tokio::select! {
                    _ = &mut cancel => {
                        eprintln!("watch cancelled; last cursor {cursor}");
                        return Ok(());
                    }
                    _ = tokio::time::sleep(backoff) => {}
                }
                backoff = (backoff * 2).min(Duration::from_secs(30));
            }
        }
    }
}

/// Each `--kind` becomes one entry of the server's comma-separated `types`,
/// so an entry containing a comma (or an empty one) would change the filter.
pub(crate) fn validate_kinds(kinds: &[String]) -> Result<(), AppError> {
    for kind in kinds {
        if kind.is_empty() || kind.contains(',') {
            return Err(AppError::Usage(format!(
                "invalid --kind '{kind}': give one event name, without commas"
            )));
        }
    }
    Ok(())
}

/// Render a cursor for humans and for the stderr line; numbers print bare.
fn cursor_text(cursor: &Value) -> String {
    match cursor {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// One table row: id, time, type and the payload on one line.
fn event_row(event: &Value) -> Vec<String> {
    // The server's event is `{id, type, created_at, payload, payload_origin}`;
    // the payload is whatever the event carried, so it is shown as compact
    // JSON rather than guessed at field by field.
    let id = match event.get("id") {
        Some(Value::Number(id)) => id.to_string(),
        Some(Value::String(id)) if !id.is_empty() => id.clone(),
        _ => "-".into(),
    };
    let payload = match event.get("payload") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) | None => event.to_string(),
        Some(other) => other.to_string(),
    };
    vec![
        id,
        output::human_time(text_field(event, &["created_at"]).as_deref()),
        text_field(event, &["type"]).unwrap_or_else(|| "-".into()),
        clip(&flatten(&payload), SUMMARY_CHARS),
    ]
}

/// First non-empty string among `names`.
fn text_field(value: &Value, names: &[&str]) -> Option<String> {
    names.iter().find_map(|name| match value.get(name)? {
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        _ => None,
    })
}

/// Keep one line per event: newlines and tabs become spaces.
fn flatten(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if matches!(ch, '\n' | '\r' | '\t') {
                ' '
            } else {
                ch
            }
        })
        .collect()
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(max.saturating_sub(1)).collect();
    clipped.push('…');
    clipped
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn kinds_reject_commas_and_empty_names() {
        assert!(validate_kinds(&["issue".into(), "pr".into()]).is_ok());
        assert!(validate_kinds(&["issue,pr".into()]).is_err());
        assert!(validate_kinds(&["".into()]).is_err());
    }

    #[test]
    fn row_shows_server_fields_and_falls_back() {
        let row = event_row(&json!({
            "id": 41,
            "type": "pull_request",
            "created_at": "2026-11-09T10:00:00Z",
            "payload": {"action": "opened", "number": 3},
            "payload_origin": "user_content"
        }));
        assert_eq!(row[0], "41");
        assert_eq!(row[2], "pull_request");
        assert_eq!(row[3], r#"{"action":"opened","number":3}"#);

        let unknown = event_row(&json!({"other": 9}));
        assert_eq!(unknown[0], "-");
        assert_eq!(unknown[2], "-");
        assert_eq!(unknown[3], r#"{"other":9}"#);
    }

    #[test]
    fn summary_stays_on_one_line() {
        assert_eq!(flatten("a\nb\tc"), "a b c");
        assert_eq!(clip("abcdef", 4), "abc…");
        assert_eq!(clip("abc", 4), "abc");
    }
}
