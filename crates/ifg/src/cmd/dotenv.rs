//! Shared dotenv input for CI variables and secrets. Never include values in errors.
use std::collections::HashSet;
use std::io::Read;

use super::validate_ci_name;
use crate::error::AppError;
use ifg_client::Secret;

const MAX_ENTRY_BYTES: usize = 65_536;
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum InputKind {
    Secret,
    Variable,
}
impl InputKind {
    fn label(self) -> &'static str {
        match self {
            Self::Secret => "secret",
            Self::Variable => "variable",
        }
    }
}
impl std::fmt::Display for InputKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

const MAX_IMPORT_BYTES: u64 = 16 * 1024 * 1024;

fn read_dotenv_source(source: &str, kind: InputKind) -> Result<String, AppError> {
    let bytes = if source == "-" {
        let mut bytes = Vec::new();
        std::io::stdin()
            .take(MAX_IMPORT_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| AppError::Io(format!("could not read stdin: {error}")))?;
        bytes
    } else {
        let metadata = std::fs::metadata(source)
            .map_err(|error| AppError::Io(format!("could not read {source}: {error}")))?;
        if metadata.len() > MAX_IMPORT_BYTES {
            return Err(AppError::Usage(format!(
                "{kind} import input is larger than {} MiB",
                MAX_IMPORT_BYTES / (1024 * 1024)
            )));
        }
        std::fs::read(source)
            .map_err(|error| AppError::Io(format!("could not read {source}: {error}")))?
    };
    if bytes.len() as u64 > MAX_IMPORT_BYTES {
        return Err(AppError::Usage(format!(
            "{kind} import input is larger than {} MiB",
            MAX_IMPORT_BYTES / (1024 * 1024)
        )));
    }
    String::from_utf8(bytes)
        .map_err(|_| AppError::Usage(format!("{kind} import input is not valid UTF-8")))
}

/// Parse a dotenv file completely before any request is sent. Every error
/// names only a line number and (when already validated) a secret name; the
/// raw line and value are never included.
fn parse_dotenv(text: &str, kind: InputKind) -> Result<Vec<(String, Secret)>, AppError> {
    let mut entries: Vec<(String, Secret)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for (index, raw_line) in text.lines().enumerate() {
        let line_no = index + 1;
        let line = if index == 0 {
            raw_line.strip_prefix('\u{FEFF}').unwrap_or(raw_line)
        } else {
            raw_line
        };
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let body = trimmed
            .strip_prefix("export ")
            .map(str::trim_start)
            .unwrap_or(trimmed);
        let Some((raw_name, raw_value)) = body.split_once('=') else {
            return Err(AppError::Usage(format!(
                "line {line_no}: expected NAME=VALUE"
            )));
        };
        let name = raw_name.trim();
        validate_ci_name(kind.label(), name).map_err(|_| {
            AppError::Usage(format!("line {line_no}: invalid or reserved {kind} name"))
        })?;
        let value = parse_dotenv_value(raw_value, line_no)?;
        if kind == InputKind::Secret && value.len() < 4 {
            return Err(AppError::Usage(format!(
                "line {line_no}: {kind} {name} value must contain at least 4 bytes (the server minimum)"
            )));
        }
        if value.len() > MAX_ENTRY_BYTES {
            return Err(AppError::Usage(format!(
                "line {line_no}: {kind} {name} value must be at most {MAX_ENTRY_BYTES} bytes"
            )));
        }
        if value.contains('\0') {
            return Err(AppError::Usage(format!(
                "line {line_no}: {kind} {name} value must not contain NUL bytes"
            )));
        }
        if !seen.insert(name.to_string()) {
            return Err(AppError::Usage(format!(
                "line {line_no}: {kind} {name} appears more than once"
            )));
        }
        entries.push((name.to_string(), Secret::new(value)));
    }
    Ok(entries)
}

fn parse_dotenv_value(raw: &str, line_no: usize) -> Result<String, AppError> {
    let trimmed = raw.trim();
    let (quote, rest) = match trimmed.chars().next() {
        Some(quote @ ('"' | '\'')) => (Some(quote), &trimmed[quote.len_utf8()..]),
        _ => (None, trimmed),
    };
    let Some(quote) = quote else {
        return Ok(trimmed.to_string());
    };
    let mut value = String::new();
    let mut chars = rest.chars();
    let mut closed = false;
    while let Some(ch) = chars.next() {
        if ch == quote {
            closed = true;
            break;
        }
        if quote == '"' && ch == '\\' {
            match chars.next() {
                Some('n') => value.push('\n'),
                Some('r') => value.push('\r'),
                Some('t') => value.push('\t'),
                Some('"') => value.push('"'),
                Some('\\') => value.push('\\'),
                Some(other) => {
                    value.push('\\');
                    value.push(other);
                }
                None => {
                    return Err(AppError::Usage(format!(
                        "line {line_no}: unterminated quoted value"
                    )))
                }
            }
        } else {
            value.push(ch);
        }
    }
    if !closed {
        return Err(AppError::Usage(format!(
            "line {line_no}: unterminated quoted value"
        )));
    }
    let trailing: String = chars.collect();
    let trailing = trailing.trim();
    if !trailing.is_empty() && !trailing.starts_with('#') {
        return Err(AppError::Usage(format!(
            "line {line_no}: unexpected text after closing quote"
        )));
    }
    Ok(value)
}

pub(super) fn batch_error_kind(error: &ifg_client::Error) -> &'static str {
    if matches!(error, ifg_client::Error::Transport(_)) {
        return "network";
    }
    if error.is_unauthorized() || error.is_forbidden() {
        return "auth";
    }
    match error.status() {
        Some(404) => "not_found",
        Some(409) => "conflict",
        Some(422) => "validation",
        Some(429) => "rate_limited",
        Some(500..=599) => "server",
        _ => "other",
    }
}

pub(super) fn import_entries(
    source: &str,
    kind: InputKind,
) -> Result<Vec<(String, Secret)>, AppError> {
    let text = read_dotenv_source(source, kind)?;
    let entries = parse_dotenv(&text, kind)?;
    if entries.is_empty() {
        return Err(AppError::Usage(format!(
            "{kind} import input contains no NAME=VALUE entries"
        )));
    }
    Ok(entries)
}
