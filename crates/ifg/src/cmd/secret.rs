//! `ifg secret …`: repository CI secrets.
//!
//! The value is only read from a hidden terminal prompt, `--file` or stdin. It
//! never appears in arguments, output, logs, JSON or error messages; the
//! server only returns names and timestamps.

use std::collections::HashSet;
use std::io::{IsTerminal, Read};
use std::path::Path;

use ifg_client::Secret;
use serde_json::json;

use super::{bootstrap, confirm, map_ci_not_found, show, validate_ci_name};
use crate::cli::{Cli, SecretCommand};
use crate::context::{resolve_repo, RepoContext};
use crate::error::AppError;
use crate::output;

const MAX_SECRET_BYTES: usize = 65_536;

pub async fn run(command: &SecretCommand, cli: &Cli) -> Result<(), AppError> {
    let ctx = bootstrap(cli)?;
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    let structured = cli.structured();
    match command {
        SecretCommand::List => {
            let secrets = ctx.client.secrets(&repo.owner, &repo.name);
            if structured {
                let value = secrets
                    .list_raw()
                    .await
                    .map_err(|error| map_ci_not_found(error, "`ifg secret`", "CI secrets"))?;
                show(cli, &value);
                return Ok(());
            }
            let items = secrets
                .list()
                .await
                .map_err(|error| map_ci_not_found(error, "`ifg secret`", "CI secrets"))?;
            if items.is_empty() {
                output::line!("No CI secrets in {repo}.");
                return Ok(());
            }
            let rows: Vec<Vec<String>> = items
                .iter()
                .map(|secret| {
                    vec![
                        secret.name.clone(),
                        short_date(secret.created_at.as_deref()),
                        short_date(secret.updated_at.as_deref()),
                    ]
                })
                .collect();
            output::print_table(&["NAME", "CREATED", "UPDATED"], &rows);
            Ok(())
        }
        SecretCommand::Set { name, file, stdin } => match name {
            Some(name) => {
                validate_ci_name("secret", name)?;
                let value = read_secret_value(file.as_deref(), *stdin)?;
                let secret = Secret::new(value);
                let result = ctx
                    .client
                    .secrets(&repo.owner, &repo.name)
                    .set_raw(name, &secret)
                    .await
                    .map_err(|error| map_ci_not_found(error, "`ifg secret set`", "CI secrets"))?;
                if structured {
                    show(cli, &result);
                } else {
                    output::line!("Set secret {name} in {repo}.");
                }
                Ok(())
            }
            None => {
                let source = match (file.as_deref(), *stdin) {
                    (Some(source), _) => source.to_string(),
                    (None, true) => "-".to_string(),
                    (None, false) => {
                        return Err(AppError::Usage(
                            "secret set needs a NAME for one value, or --file FILE/--stdin to import a dotenv file"
                                .into(),
                        ))
                    }
                };
                batch_import(&ctx, cli, &repo, &source).await
            }
        },
        SecretCommand::Import { file, path } => {
            let source = match (file.as_deref(), path.as_deref()) {
                (Some(source), _) => source.to_string(),
                (None, Some(path)) => path.to_string(),
                (None, None) => {
                    return Err(AppError::Usage(
                        "secret import needs a dotenv file: pass --file FILE or a positional FILE ('-' reads stdin)"
                            .into(),
                    ))
                }
            };
            batch_import(&ctx, cli, &repo, &source).await
        }
        SecretCommand::Delete { name, yes } => {
            validate_ci_name("secret", name)?;
            if !yes
                && !confirm(&format!(
                    "Delete secret {name} from {repo}? Jobs using it will no longer receive it."
                ))?
            {
                output::line!("Aborted.");
                return Ok(());
            }
            ctx.client
                .secrets(&repo.owner, &repo.name)
                .delete_raw(name)
                .await
                .map_err(|error| map_ci_not_found(error, "`ifg secret delete`", "CI secret"))?;
            if structured {
                show(cli, &json!({"deleted": true, "name": name}));
            } else {
                output::line!("Deleted secret {name}.");
            }
            Ok(())
        }
    }
}

fn short_date(iso: Option<&str>) -> String {
    crate::output::human_time(iso)
}

const MAX_IMPORT_BYTES: u64 = 16 * 1024 * 1024;

fn read_dotenv_source(source: &str) -> Result<String, AppError> {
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
                "secret import input is larger than {} MiB",
                MAX_IMPORT_BYTES / (1024 * 1024)
            )));
        }
        std::fs::read(source)
            .map_err(|error| AppError::Io(format!("could not read {source}: {error}")))?
    };
    if bytes.len() as u64 > MAX_IMPORT_BYTES {
        return Err(AppError::Usage(format!(
            "secret import input is larger than {} MiB",
            MAX_IMPORT_BYTES / (1024 * 1024)
        )));
    }
    String::from_utf8(bytes)
        .map_err(|_| AppError::Usage("secret import input is not valid UTF-8".into()))
}

/// Parse a dotenv file completely before any request is sent. Every error
/// names only a line number and (when already validated) a secret name; the
/// raw line and value are never included.
fn parse_dotenv(text: &str) -> Result<Vec<(String, Secret)>, AppError> {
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
        validate_ci_name("secret", name)
            .map_err(|error| AppError::Usage(format!("line {line_no}: {error}")))?;
        let value = parse_dotenv_value(raw_value, line_no)?;
        if value.len() < 4 {
            return Err(AppError::Usage(format!(
                "line {line_no}: secret {name} value must contain at least 4 bytes (the server minimum)"
            )));
        }
        if value.len() > MAX_SECRET_BYTES {
            return Err(AppError::Usage(format!(
                "line {line_no}: secret {name} value must be at most {MAX_SECRET_BYTES} bytes"
            )));
        }
        if value.contains('\0') {
            return Err(AppError::Usage(format!(
                "line {line_no}: secret {name} value must not contain NUL bytes"
            )));
        }
        if !seen.insert(name.to_string()) {
            return Err(AppError::Usage(format!(
                "line {line_no}: secret {name} appears more than once"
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

fn batch_error_kind(error: &ifg_client::Error) -> &'static str {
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

async fn batch_import(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    source: &str,
) -> Result<(), AppError> {
    // Validate the complete input before sending anything.
    let text = read_dotenv_source(source)?;
    let entries = parse_dotenv(&text)?;
    if entries.is_empty() {
        return Err(AppError::Usage(
            "secret import input contains no NAME=VALUE entries".into(),
        ));
    }
    let secrets = ctx.client.secrets(&repo.owner, &repo.name);
    let structured = cli.structured();
    let mut succeeded: Vec<serde_json::Value> = Vec::new();
    let mut failed: Vec<serde_json::Value> = Vec::new();
    for (name, secret) in &entries {
        match secrets.set_raw(name, secret).await {
            Ok(response) => {
                if !structured {
                    output::line!("Set secret {name} in {repo}.");
                }
                succeeded.push(json!({"name": name, "response": response}));
            }
            Err(error) => {
                let mut message = output::sanitize(&error.to_string());
                if error.is_not_found() || error.status() == Some(405) {
                    message.push_str(" (the server may predate `ifg secret` CI secret support)");
                }
                if !structured {
                    eprintln!("Failed to set secret {name}: {message}");
                }
                failed.push(json!({
                    "name": name,
                    "kind": batch_error_kind(&error),
                    "http_status": error.status(),
                    "message": message,
                }));
            }
        }
    }
    let complete = failed.is_empty();
    let partial = !succeeded.is_empty() && !failed.is_empty();
    if structured {
        let summary = json!({
            "requested": entries.len(),
            "succeeded": succeeded,
            "failed": failed,
            "complete": complete,
            "partial": partial,
        });
        show(cli, &summary);
    } else if !complete {
        eprintln!(
            "ifg: secret import incomplete: {} of {} secret(s) failed",
            failed.len(),
            entries.len()
        );
    }
    if complete {
        Ok(())
    } else {
        Err(AppError::Other(format!(
            "secret import incomplete: {} of {} secret(s) failed",
            failed.len(),
            entries.len()
        )))
    }
}

/// Read the secret value without ever putting it in an error message.
/// Sources, in order: `--file FILE` (`-` is stdin), `--stdin`, the terminal
/// hidden prompt (refused under `--no-input`), or redirected stdin.
fn read_secret_value(file: Option<&str>, stdin_flag: bool) -> Result<String, AppError> {
    let source = match (file, stdin_flag) {
        (Some(source), _) => Some(source),
        (None, true) => Some("-"),
        (None, false) => None,
    };
    if let Some(source) = source {
        let bytes = if source == "-" {
            read_limited(std::io::stdin(), "secret value from stdin")?
        } else {
            let path = Path::new(source);
            let handle = std::fs::File::open(path)
                .map_err(|error| AppError::Io(format!("could not read {source}: {error}")))?;
            read_limited(handle, "secret file")?
        };
        return clean_secret_bytes(bytes);
    }
    if crate::input::enabled() {
        return Err(AppError::Usage(
            "secret value must come from --file FILE (use - for stdin) or --stdin; \
             --no-input forbids the hidden prompt"
                .into(),
        ));
    }
    if std::io::stdin().is_terminal() {
        let raw = rpassword::prompt_password("Enter secret value (input hidden): ")
            .map_err(|error| AppError::Other(format!("could not read secret value: {error}")))?;
        return clean_secret_text(raw);
    }
    let bytes = read_limited(std::io::stdin(), "secret value from stdin")?;
    clean_secret_bytes(bytes)
}

/// Read at most the server maximum plus room for a trailing line break.
fn read_limited(mut reader: impl Read, what: &str) -> Result<Vec<u8>, AppError> {
    let mut bytes = Vec::new();
    reader
        .by_ref()
        .take((MAX_SECRET_BYTES + 2) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| AppError::Io(format!("could not read {what}: {error}")))?;
    Ok(bytes)
}

fn clean_secret_bytes(bytes: Vec<u8>) -> Result<String, AppError> {
    let text = String::from_utf8(bytes)
        .map_err(|_| AppError::Usage("secret input is not valid UTF-8".into()))?;
    clean_secret_text(text)
}

fn clean_secret_text(raw: String) -> Result<String, AppError> {
    let text = super::strip_bom(&raw).trim_end_matches(['\r', '\n']);
    if text.len() < 4 {
        return Err(AppError::Usage(
            "secret value must contain at least 4 bytes (the server minimum)".into(),
        ));
    }
    if text.len() > MAX_SECRET_BYTES {
        return Err(AppError::Usage(format!(
            "secret value must be at most {MAX_SECRET_BYTES} bytes"
        )));
    }
    Ok(text.to_string())
}
