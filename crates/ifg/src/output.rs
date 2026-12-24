//! Output rendering (design doc §5.4): tables for humans, server-raw JSON
//! for `--json`/pipes. Colors, the pager and relative timestamps only switch
//! on when stdout is a terminal, so piped output stays plain and scriptable.

use std::io::{self, IsTerminal, Write};
use std::sync::{Mutex, OnceLock};

use comfy_table::{presets::ASCII_FULL_CONDENSED, Cell, Color, Table as ComfyTable};
use serde_json::Value;

use crate::error::AppError;

/// Terminal capabilities, decided once per process.
#[derive(Debug, Clone, Copy)]
pub struct Capabilities {
    /// stdout is a terminal (colors, pager, relative timestamps).
    pub terminal: bool,
    /// Colors are on: terminal and neither `--no-color` nor `NO_COLOR`.
    pub color: bool,
    /// Row count from which the pager kicks in.
    pub pager_at_rows: u64,
}

static CAPS: OnceLock<Capabilities> = OnceLock::new();
static OUTPUT_ERROR: Mutex<Option<io::Error>> = Mutex::new(None);
static STRUCTURED_MODE: Mutex<StructuredMode> = Mutex::new(StructuredMode {
    fields: None,
    jq: None,
    jsonl: false,
    list_fields: false,
    strict_fields: false,
});
static TOOL_ERROR: Mutex<Option<AppError>> = Mutex::new(None);

#[derive(Debug, Clone, Default)]
struct StructuredMode {
    fields: Option<Vec<String>>,
    jq: Option<String>,
    jsonl: bool,
    list_fields: bool,
    strict_fields: bool,
}

/// Whether `--fields` asks for field discovery instead of projection.
pub fn fields_is_discovery(raw: &str) -> bool {
    raw.trim() == "?"
}

fn valid_path_segment(segment: &str) -> bool {
    !segment.is_empty()
        && !segment
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
}

fn parse_field_path(name: &str) -> Result<Vec<String>, String> {
    if !valid_path_segment(name) {
        return Err("--fields entry is empty or contains whitespace or control characters".into());
    }
    let segments: Vec<String> = name.split('.').map(str::to_string).collect();
    if segments.iter().any(|segment| !valid_path_segment(segment)) {
        return Err(format!(
            "--fields entry '{name}' has an empty or invalid nested segment"
        ));
    }
    Ok(segments)
}

/// Parse and validate the comma-separated `--fields` projection list.
/// Empty names and names containing whitespace
/// or control characters are rejected. Duplicates are removed in input order.
pub fn parse_fields(raw: &str) -> Result<Vec<String>, String> {
    let mut fields: Vec<String> = Vec::new();
    for part in raw.split(',') {
        let name = part.trim();
        if name.is_empty() {
            return Err("--fields must be a comma-separated list of non-empty field names".into());
        }
        parse_field_path(name)?;
        if !fields.iter().any(|existing| existing == name) {
            fields.push(name.to_string());
        }
    }
    if fields.is_empty() {
        return Err("--fields must name at least one field".into());
    }
    Ok(fields)
}

/// Install the process-wide structured output mode from the parsed CLI.
pub fn configure(cli: &crate::cli::Cli) {
    let discovery = cli.list_fields
        || cli
            .output_fields
            .as_deref()
            .is_some_and(fields_is_discovery);
    let fields = if discovery {
        None
    } else {
        match &cli.output_fields {
            Some(raw) => parse_fields(raw).ok(),
            None => None,
        }
    };
    let mode = StructuredMode {
        fields,
        jq: cli.jq.clone(),
        jsonl: cli.jsonl,
        list_fields: discovery,
        strict_fields: cli.strict_fields,
    };
    *STRUCTURED_MODE
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = mode;
}

fn structured_mode() -> StructuredMode {
    STRUCTURED_MODE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

fn record_tool_error(error: AppError) {
    let mut slot = TOOL_ERROR.lock().unwrap_or_else(|error| error.into_inner());
    if slot.is_none() {
        *slot = Some(error);
    }
}

/// Take the first deferred tool error (for example a failed jq process).
pub fn take_tool_error() -> Option<AppError> {
    TOOL_ERROR
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take()
}

fn resolve_field_path<'a>(value: &'a Value, segments: &[String]) -> Option<&'a Value> {
    let mut current = value;
    for segment in segments {
        current = match current {
            Value::Object(map) => map.get(segment)?,
            Value::Array(items) => items.get(segment.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(current)
}

fn set_nested_field(current: &mut Value, segments: &[String], value: Value) {
    let Some((first, rest)) = segments.split_first() else {
        return;
    };
    if rest.is_empty() {
        match current {
            Value::Object(map) => {
                map.insert(first.clone(), value);
            }
            Value::Array(items) => {
                if let Ok(index) = first.parse::<usize>() {
                    if items.len() <= index {
                        items.resize(index + 1, Value::Null);
                    }
                    items[index] = value;
                }
            }
            _ => {}
        }
        return;
    }
    let child_is_array = rest[0].parse::<usize>().is_ok();
    match current {
        Value::Object(map) => {
            let entry = map.entry(first.clone()).or_insert_with(|| {
                if child_is_array {
                    Value::Array(Vec::new())
                } else {
                    Value::Object(serde_json::Map::new())
                }
            });
            let expected = if child_is_array {
                Value::Array(Vec::new())
            } else {
                Value::Object(serde_json::Map::new())
            };
            if std::mem::discriminant(entry) != std::mem::discriminant(&expected) {
                *entry = expected;
            }
            set_nested_field(entry, rest, value);
        }
        Value::Array(items) => {
            if let Ok(index) = first.parse::<usize>() {
                if items.len() <= index {
                    items.resize(index + 1, Value::Null);
                }
                if items[index].is_null() {
                    items[index] = if child_is_array {
                        Value::Array(Vec::new())
                    } else {
                        Value::Object(serde_json::Map::new())
                    };
                }
                set_nested_field(&mut items[index], rest, value);
            }
        }
        _ => {}
    }
}

fn project_object_checked(
    map: &serde_json::Map<String, Value>,
    fields: &[String],
) -> (Value, Vec<String>) {
    let mut out = Value::Object(serde_json::Map::new());
    let mut missing = Vec::new();
    let root = Value::Object(map.clone());
    for name in fields {
        let segments = parse_field_path(name).unwrap_or_else(|_| vec![name.clone()]);
        match resolve_field_path(&root, &segments) {
            Some(found) => set_nested_field(&mut out, &segments, found.clone()),
            None => {
                set_nested_field(&mut out, &segments, Value::Null);
                if !missing.iter().any(|existing| existing == name) {
                    missing.push(name.clone());
                }
            }
        }
    }
    (out, missing)
}

/// Project with optional strict validation. In strict mode any missing path
/// fails before anything is written to stdout.
pub fn project_fields_result(
    value: &Value,
    fields: &[String],
    strict: bool,
) -> Result<Value, AppError> {
    let mut missing: Vec<String> = Vec::new();
    let projected = match value {
        Value::Object(map) => {
            let (item, item_missing) = project_object_checked(map, fields);
            missing.extend(item_missing);
            item
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| match item {
                    Value::Object(map) => {
                        let (projected, item_missing) = project_object_checked(map, fields);
                        for name in item_missing {
                            if !missing.contains(&name) {
                                missing.push(name);
                            }
                        }
                        projected
                    }
                    other => other.clone(),
                })
                .collect(),
        ),
        other => other.clone(),
    };
    if strict && !missing.is_empty() {
        return Err(AppError::Other(format!(
            "missing field(s) in response: {}; run with --list-fields to discover available paths",
            missing.join(", ")
        )));
    }
    Ok(projected)
}

/// Discover every available dot-separated field path of a structured value.
/// For an array response the paths are relative to each object item.
pub fn discover_fields(value: &Value) -> Vec<String> {
    use std::collections::BTreeSet;
    fn collect(value: &Value, prefix: &mut Vec<String>, out: &mut BTreeSet<String>) {
        match value {
            Value::Object(map) => {
                if map.is_empty() {
                    if !prefix.is_empty() {
                        out.insert(prefix.join("."));
                    }
                    return;
                }
                for (key, child) in map {
                    prefix.push(key.clone());
                    collect(child, prefix, out);
                    prefix.pop();
                }
            }
            Value::Array(items) => {
                if items.is_empty() {
                    if !prefix.is_empty() {
                        out.insert(prefix.join("."));
                    }
                    return;
                }
                for item in items {
                    match item {
                        Value::Object(_) | Value::Array(_) => collect(item, prefix, out),
                        _ => {
                            if !prefix.is_empty() {
                                out.insert(prefix.join("."));
                            }
                        }
                    }
                }
            }
            _ => {
                if !prefix.is_empty() {
                    out.insert(prefix.join("."));
                }
            }
        }
    }
    let mut out = BTreeSet::new();
    let mut prefix = Vec::new();
    collect(value, &mut prefix, &mut out);
    out.into_iter().collect()
}

/// Compile the filter with empty input, before performing a mutation.
/// A filter can still fail at runtime on a particular API response.
pub fn check_jq(expression: &str) -> Result<(), AppError> {
    use std::process::{Command, Stdio};
    let status = Command::new("jq")
        .args(["-M", "--", expression])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()
        .map_err(|error| {
            AppError::Other(format!(
                "could not start jq (install jq and add it to PATH): {error}"
            ))
        })?;
    if !status.success() {
        return Err(AppError::Usage(format!(
            "could not compile --jq filter ({status})"
        )));
    }
    Ok(())
}

/// Run the system jq executable over one JSON document, inheriting stdout
/// and stderr. Never builds a shell command: the expression is passed as one
/// argument after `--`.
pub fn run_jq(expression: &str, raw: bool, input: &[u8]) -> Result<(), AppError> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    serde_json::from_slice::<Value>(input)
        .map_err(|_| AppError::Other("--jq requires a JSON response".into()))?;
    let mut command = Command::new("jq");
    command.arg("-M");
    if raw {
        command.arg("-r");
    }
    let mut child = command
        .arg("--")
        .arg(expression)
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|error| {
            AppError::Other(format!(
                "could not start jq (install jq and add it to PATH): {error}"
            ))
        })?;
    let write_result = child.stdin.take().expect("piped stdin").write_all(input);
    let status = child
        .wait()
        .map_err(|error| AppError::Other(format!("could not wait for jq: {error}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        // The downstream consumer closed stdout and jq died on SIGPIPE: that
        // is the normal end of a pipeline, not a filter failure.
        if status.signal() == Some(13) {
            return Ok(());
        }
    }
    if !status.success() {
        return Err(AppError::Other(format!("jq failed ({status})")));
    }
    match write_result {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(error) => Err(AppError::Other(format!(
            "could not send JSON to jq: {error}"
        ))),
    }
}

/// Write text to stdout once and flush, treating BrokenPipe as a normal stop.
/// Returns `Ok(false)` when the consumer closed the pipe.
pub fn write_stream_text(text: &str) -> Result<bool, AppError> {
    write_stream(|writer| writer.write_all(text.as_bytes()))
}

/// Copy a staged download in bounded memory, after all checks have passed.
pub fn write_stream_file(mut file: &std::fs::File) -> Result<bool, AppError> {
    write_stream(|writer| io::copy(&mut file, writer).map(|_| ()))
}

fn write_stream(write: impl FnOnce(&mut dyn Write) -> io::Result<()>) -> Result<bool, AppError> {
    match with_stdout(|writer| {
        write(writer)?;
        writer.flush()
    }) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(false),
        Err(error) => Err(AppError::Io(format!("could not write stdout: {error}"))),
    }
}

/// Emit one JSON value as a JSONL line (after field projection), flushing it.
pub fn write_stream_jsonl(value: &Value, fields: Option<&[String]>) -> Result<bool, AppError> {
    let mode = structured_mode();
    let projected = match fields {
        Some(fields) => project_fields_result(value, fields, mode.strict_fields)?,
        None if mode.strict_fields => match &mode.fields {
            Some(fields) => project_fields_result(value, fields, true)?,
            None => value.clone(),
        },
        None => value.clone(),
    };
    let text = serde_json::to_string(&projected)
        .map_err(|error| AppError::Other(format!("could not encode JSON: {error}")))?;
    write_stream_text(&format!("{text}\n"))
}

// Renderers share one process-wide output result. This also covers scalar
// command messages, without letting an ignored write make the process succeed.
// BrokenPipe alone is normal when a consumer (or the pager) exits early.
fn record(result: io::Result<()>) {
    if let Err(error) = result {
        if error.kind() != io::ErrorKind::BrokenPipe {
            let mut first = OUTPUT_ERROR.lock().unwrap_or_else(|e| e.into_inner());
            if first.is_none() {
                *first = Some(error);
            }
        }
    }
}

fn emit(bytes: &[u8]) {
    record(with_stdout(|writer| writer.write_all(bytes)));
}

pub(crate) fn write_format(args: std::fmt::Arguments<'_>) {
    record(with_stdout(|writer| writer.write_fmt(args)));
}

fn with_stdout(write: impl FnOnce(&mut dyn Write) -> io::Result<()>) -> io::Result<()> {
    let stdout = std::io::stdout();
    #[cfg(unix)]
    {
        use std::os::fd::AsFd;
        let _guard = stdout.lock();
        // A read-only inherited stdout is still a valid descriptor. Use a
        // safely duplicated File so its write failure reaches the exit code.
        let mut file = std::fs::File::from(stdout.as_fd().try_clone_to_owned()?);
        write(&mut file)
    }
    #[cfg(not(unix))]
    {
        write(&mut stdout.lock())
    }
}

macro_rules! text {
    ($($arg:tt)*) => { $crate::output::write_format(format_args!($($arg)*)) };
}
pub(crate) use text;

macro_rules! line {
    () => { $crate::output::write_format(format_args!("\n")) };
    ($($arg:tt)*) => { $crate::output::write_format(format_args!("{}\n", format_args!($($arg)*))) };
}
pub(crate) use line;

pub(crate) fn flush() {
    record(with_stdout(|writer| writer.flush()));
}

/// Called once by main, including after commands that only print scalars.
pub(crate) fn finish() -> io::Result<()> {
    flush();
    OUTPUT_ERROR
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .map_or(Ok(()), Err)
}

/// Decide and cache the output capabilities from the global flags.
pub fn init(no_color: bool) {
    let terminal = std::io::stdout().is_terminal();
    let color = terminal && ansi_terminal() && !no_color && std::env::var_os("NO_COLOR").is_none();
    // `LINES` is advisory; 40 is a sane fallback for "one screenful".
    let rows = std::env::var("LINES")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|lines| *lines > 8)
        .unwrap_or(40);
    let _ = CAPS.set(Capabilities {
        terminal,
        color,
        pager_at_rows: rows,
    });
}

/// Whether the terminal interprets ANSI escapes. Windows consoles only do so
/// when virtual-terminal processing is enabled; enabling it needs
/// `SetConsoleMode` and thus `unsafe`, which the workspace forbids. Require a
/// known-good terminal instead (Windows Terminal sets `WT_SESSION`, VS Code
/// and mintty/Git Bash set `TERM_PROGRAM`/`TERM`): plain cmd.exe falls back to
/// plain output, equivalent to `--no-color`.
fn ansi_terminal() -> bool {
    #[cfg(windows)]
    {
        ["WT_SESSION", "TERM_PROGRAM", "TERM"]
            .iter()
            .any(|name| std::env::var_os(name).is_some())
    }
    #[cfg(not(windows))]
    {
        true
    }
}

fn caps() -> Capabilities {
    CAPS.get().copied().unwrap_or(Capabilities {
        terminal: false,
        color: false,
        pager_at_rows: 40,
    })
}

/// Colorize a cell when it is a known state word (cheap, centralized
/// prettification; unknown text passes through untouched).
fn colorize(text: &str, color_enabled: bool) -> Cell {
    let cell = Cell::new(text);
    if !color_enabled {
        return cell;
    }
    let color = match text {
        "open" | "merged" | "running" | "success" => Some(Color::Green),
        "closed" | "failed" | "failure" | "canceled" | "cancelled" => Some(Color::Red),
        "queued" | "pending" | "waiting" => Some(Color::Yellow),
        "draft" | "skipped" => Some(Color::DarkGrey),
        _ => None,
    };
    match color {
        Some(color) => cell.fg(color),
        None => cell,
    }
}

/// Strip terminal control characters from server-provided text. The
/// implementation lives in `ifg-client` so error messages and rendered output
/// share one rule set.
pub use ifg_client::sanitize;

/// A plain table. Cells that are exactly a known state word are colored when
/// the terminal supports it; long tables go through the pager.
pub fn print_table(headers: &[&str], rows: &[Vec<String>]) {
    let caps = caps();
    let mut table = ComfyTable::new();
    table.load_preset(ASCII_FULL_CONDENSED);
    table.set_header(headers.iter().map(Cell::new).collect::<Vec<_>>());
    for row in rows {
        table.add_row(
            row.iter()
                .map(|cell| colorize(&sanitize(cell), caps.color))
                .collect::<Vec<_>>(),
        );
    }
    let rendered = table.to_string();
    if caps.terminal && rows.len() as u64 >= caps.pager_at_rows {
        page(&rendered);
    } else {
        emit(rendered.as_bytes());
        emit(b"\n");
    }
}

/// Send large output through `$PAGER` (default `less -R`; no pager on Windows,
/// where `less` is usually absent and `more` mishandles ANSI escapes). Falls
/// back to a plain print when the pager cannot be spawned.
fn page(content: &str) {
    // A pager waits for someone to quit it; under --no-input the output is
    // printed straight through instead.
    let pager = if crate::input::enabled() {
        None
    } else {
        std::env::var("PAGER").ok().or_else(default_pager)
    };
    let Some(pager) = pager else {
        write_format(format_args!("{content}"));
        flush();
        return;
    };
    let mut parts = pager.split_whitespace();
    let (program, args) = match (parts.next(), parts.collect::<Vec<_>>()) {
        (Some(program), args) => (program, args),
        (None, _) => {
            write_format(format_args!("{content}"));
            return;
        }
    };
    let child = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::piped())
        .spawn();
    match child {
        Ok(mut child) => {
            if let Some(stdin) = child.stdin.as_mut() {
                record(stdin.write_all(content.as_bytes()));
                record(stdin.write_all(b"\n"));
            }
            record(child.wait().map(|_| ()));
        }
        Err(_) => {
            write_format(format_args!("{content}"));
            flush();
        }
    }
}

fn default_pager() -> Option<String> {
    #[cfg(windows)]
    {
        None
    }
    #[cfg(not(windows))]
    {
        Some("less -R".to_string())
    }
}

/// Print a unified diff: `+` green, `-` red, `@@` cyan on a terminal, and
/// paged when it is taller than the screen. Piped output stays plain.
pub fn print_diff(text: &str) {
    let caps = caps();
    let mut out = String::with_capacity(text.len() + 64);
    for raw_line in text.lines() {
        let line = sanitize(raw_line);
        let line = line.as_str();
        if caps.color {
            if line.starts_with("+++") || line.starts_with("---") {
                out.push_str(line);
            } else if line.starts_with('+') {
                out.push_str("\x1b[32m");
                out.push_str(line);
                out.push_str("\x1b[0m");
            } else if line.starts_with('-') {
                out.push_str("\x1b[31m");
                out.push_str(line);
                out.push_str("\x1b[0m");
            } else if line.starts_with("@@") {
                out.push_str("\x1b[36m");
                out.push_str(line);
                out.push_str("\x1b[0m");
            } else {
                out.push_str(line);
            }
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    let lines = text.lines().count() as u64;
    if caps.terminal && lines >= caps.pager_at_rows {
        page(&out);
    } else {
        emit(out.as_bytes());
    }
}

/// Render `items` through the `--template` subset, one line-group per item.
/// Server strings are sanitized first: a PR title carrying `ESC[2J` must not
/// reach the terminal through `-q` either.
pub fn print_template(items: &[serde_json::Value], template: &str) {
    let mut out = String::new();
    for item in items {
        out.push_str(&sanitize(&crate::template::render(template, item)));
        out.push('\n');
    }
    emit(out.as_bytes());
}

/// Print structured output according to the configured mode: field
/// projection, jq filtering, JSON Lines, or the default pretty JSON.
/// All commands funnel through here (directly or via `cmd::show`), so the
/// conversion rules live in one place.
pub fn print_json(value: &serde_json::Value) {
    let mode = structured_mode();
    let projected = if mode.list_fields {
        Value::Array(
            discover_fields(value)
                .into_iter()
                .map(Value::String)
                .collect(),
        )
    } else {
        match &mode.fields {
            Some(fields) => match project_fields_result(value, fields, mode.strict_fields) {
                Ok(projected) => projected,
                Err(error) => {
                    record_tool_error(error);
                    return;
                }
            },
            None => value.clone(),
        }
    };
    if let Some(expression) = &mode.jq {
        let bytes = match serde_json::to_vec(&projected) {
            Ok(bytes) => bytes,
            Err(error) => {
                record_tool_error(AppError::Other(format!("could not encode JSON: {error}")));
                return;
            }
        };
        if let Err(error) = run_jq(expression, false, &bytes) {
            record_tool_error(error);
        }
        return;
    }
    if mode.jsonl {
        let mut out = String::new();
        match &projected {
            Value::Array(items) => {
                for item in items {
                    match serde_json::to_string(item) {
                        Ok(line) => {
                            out.push_str(&line);
                            out.push('\n');
                        }
                        Err(error) => {
                            record_tool_error(AppError::Other(format!(
                                "could not encode JSON: {error}"
                            )));
                            return;
                        }
                    }
                }
            }
            other => match serde_json::to_string(other) {
                Ok(line) => {
                    out.push_str(&line);
                    out.push('\n');
                }
                Err(error) => {
                    record_tool_error(AppError::Other(format!("could not encode JSON: {error}")));
                    return;
                }
            },
        }
        emit(out.as_bytes());
        return;
    }
    let text = match serde_json::to_string_pretty(&projected) {
        Ok(text) => text,
        // A `Value` cannot hold NaN/Infinity, so this is unreachable today;
        // print `null` and a diagnostic rather than an empty document that a
        // script would read as "the server returned nothing".
        Err(error) => {
            eprintln!("ifg: could not encode JSON: {error}");
            "null".to_string()
        }
    };
    emit(text.as_bytes());
    emit(b"\n");
}

/// `ifg api` pass-through: the bytes matter, not the structure.
pub fn print_bytes(bytes: &[u8]) {
    emit(bytes);
    flush();
}

/// Print a server-provided document (wiki page, notes) with control
/// characters stripped. `ifg api` stays a raw pass-through; commands that
/// render text into a terminal sanitize first.
pub fn print_document(text: &str) {
    let clean = sanitize(text);
    emit(clean.as_bytes());
    if !clean.ends_with('\n') {
        emit(b"\n");
    }
    flush();
}

/// Timestamps for humans: relative on a terminal ("3m ago"), absolute
/// (YYYY-MM-DD) in pipes and scripts (design doc §5.4).
pub fn human_time(iso: Option<&str>) -> String {
    let Some(iso) = iso else {
        return "—".to_string();
    };
    if caps().terminal {
        crate::time::relative(iso).unwrap_or_else(|| date_part(iso))
    } else {
        date_part(iso)
    }
}

fn date_part(iso: &str) -> String {
    iso.chars().take(10).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_strips_terminal_and_bidi_controls() {
        // OSC 0 (title), BEL terminator, and CSI clear-screen.
        assert_eq!(
            sanitize("a\u{1b}]0;pwned\u{7}b\u{1b}[2Jc"),
            "a]0;pwnedb[2Jc"
        );
        assert_eq!(sanitize("line1\nline2\ttab"), "line1\nline2\ttab");
        assert_eq!(sanitize("rtl\u{202e}evil\u{202c}"), "rtlevil");
        assert_eq!(sanitize("nul\u{0}del\u{7f}c1\u{9b}"), "nuldelc1");
        // Ordinary text, including CJK and emoji, is untouched.
        assert_eq!(sanitize("中文 ✅ ok"), "中文 ✅ ok");
    }
}
