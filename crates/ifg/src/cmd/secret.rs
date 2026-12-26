//! `ifg secret …`: organization, repository and environment CI secrets.
//!
//! The value is only read from a hidden terminal prompt, `--file` or stdin. It
//! never appears in arguments, output, logs, JSON or error messages; the
//! server only returns names and timestamps.

use std::collections::HashSet;
use std::io::{IsTerminal, Read};
use std::path::Path;

use ifg_client::{CiRepositoryScope, Secret, Secrets};
use serde_json::json;

use super::ci_scopes::{repository_scope, require_support, validate_target};
use super::{bootstrap, confirm, normalize_environment, show, validate_ci_name};
use crate::cli::{Cli, SecretCommand};
use crate::context::resolve_repo;
use crate::error::AppError;
use crate::output;

const MAX_SECRET_BYTES: usize = 65_536;

pub async fn run(
    command: &SecretCommand,
    org: Option<&str>,
    environment: Option<&str>,
    cli: &Cli,
) -> Result<(), AppError> {
    validate_target(org, cli.repo.as_deref(), environment)?;
    let environment = normalize_environment(environment)?;
    let scope = match command {
        SecretCommand::Set { scope, .. } | SecretCommand::Import { scope, .. } => {
            repository_scope(org, scope)?
        }
        _ => None,
    };
    let ctx = bootstrap(cli)?;
    let repo = if org.is_none() {
        Some(resolve_repo(cli.repo.as_deref(), &ctx.host)?)
    } else {
        None
    };
    let (secrets, target) = if let Some(org) = org {
        (ctx.client.org_secrets(org), format!("organization {org}"))
    } else {
        let repo = repo.as_ref().expect("repository target");
        match &environment {
            Some(env) => (
                ctx.client.environment_secrets(&repo.owner, &repo.name, env),
                format!("{repo} (environment {env})"),
            ),
            None => (
                ctx.client.secrets(&repo.owner, &repo.name),
                repo.to_string(),
            ),
        }
    };
    let check_support = || async {
        if org.is_some() || environment.is_some() {
            require_support(&ctx.client, org, repo.as_ref()).await?;
        }
        Ok::<_, AppError>(())
    };
    match command {
        SecretCommand::List => {
            check_support().await?;
            let items = secrets.list_raw().await.map_err(safe_error)?;
            let entries = items
                .as_array()
                .ok_or_else(|| AppError::Other("invalid CI Secret metadata response".into()))?;
            if cli.structured() {
                let entries: Vec<_> = entries.iter().cloned().map(safe_metadata).collect();
                show(cli, &json!(entries));
            } else if entries.is_empty() {
                output::line!("No CI secrets in {target}.");
            } else {
                let rows: Vec<_> = entries
                    .iter()
                    .map(|secret| {
                        let mut row = vec![secret["name"].as_str().unwrap_or_default().to_owned()];
                        if org.is_some() {
                            row.push(
                                secret["scope"]["visibility"]
                                    .as_str()
                                    .unwrap_or_default()
                                    .to_owned(),
                            );
                        }
                        row.push(short_date(secret["created_at"].as_str()));
                        row.push(short_date(secret["updated_at"].as_str()));
                        row
                    })
                    .collect();
                let columns: &[&str] = if org.is_some() {
                    &["NAME", "VISIBILITY", "CREATED", "UPDATED"]
                } else {
                    &["NAME", "CREATED", "UPDATED"]
                };
                output::print_table(columns, &rows);
            }
        }
        SecretCommand::Set {
            name: Some(name),
            file,
            stdin,
            ..
        } => {
            validate_ci_name("secret", name)?;
            let value = read_secret_value(file.as_deref(), *stdin)?;
            check_support().await?;
            let result = secrets
                .set_with_scope(name, &Secret::new(value), scope.as_ref())
                .await
                .map_err(safe_error)?;
            if cli.structured() {
                show(cli, &safe_metadata(result));
            } else {
                output::line!("Set secret {name} in {target}.");
            }
        }
        SecretCommand::Set {
            name: None,
            file,
            stdin,
            ..
        } => {
            let source = file.as_deref().or(stdin.then_some("-")).ok_or_else(|| {
                AppError::Usage(
                    "secret set needs a NAME for one value, or --file FILE/--stdin to import a dotenv file".into(),
                )
            })?;
            let entries = import_entries(source)?;
            check_support().await?;
            batch_import(cli, &secrets, &target, scope.as_ref(), entries).await?;
        }
        SecretCommand::Import { file, path, .. } => {
            let source = file.as_deref().or(path.as_deref()).ok_or_else(|| {
                AppError::Usage(
                    "secret import needs a dotenv file: pass --file FILE or a positional FILE ('-' reads stdin)".into(),
                )
            })?;
            let entries = import_entries(source)?;
            check_support().await?;
            batch_import(cli, &secrets, &target, scope.as_ref(), entries).await?;
        }
        SecretCommand::Delete { name, yes } => {
            validate_ci_name("secret", name)?;
            if !yes
                && !confirm(&format!(
                    "Delete secret {name} from {target}? Jobs using it will no longer receive it."
                ))?
            {
                output::line!("Aborted.");
                return Ok(());
            }
            check_support().await?;
            secrets.delete_raw(name).await.map_err(safe_error)?;
            if cli.structured() {
                show(cli, &json!({"deleted": true, "name": name}));
            } else {
                output::line!("Deleted secret {name}.");
            }
        }
    }
    Ok(())
}

fn safe_error(error: ifg_client::Error) -> AppError {
    let message = safe_error_message(&error);
    if error.is_not_found() || error.status() == Some(405) {
        AppError::NotFound(format!(
            "{message}; the server may predate this CI Secret operation"
        ))
    } else if let Some(status) = error.status() {
        AppError::Client(ifg_client::Error::Api {
            status,
            code: None,
            message: "CI Secret request failed".into(),
            request_id: None,
            reason: None,
            hint: None,
            details: None,
        })
    } else if matches!(error, ifg_client::Error::Transport(_)) {
        AppError::Network(message)
    } else {
        AppError::Other(message)
    }
}

fn safe_error_message(error: &ifg_client::Error) -> String {
    let reason = error.status().map_or_else(
        || batch_error_kind(error).into(),
        |status| format!("HTTP {status}"),
    );
    format!("CI Secret request failed ({reason})")
}

fn safe_metadata(mut entry: serde_json::Value) -> serde_json::Value {
    if let Some(fields) = entry.as_object_mut() {
        fields.retain(|key, _| {
            matches!(
                key.as_str(),
                "name" | "created_at" | "updated_at" | "environment" | "scope"
            )
        });
        if let Some(scope) = fields
            .get_mut("scope")
            .and_then(serde_json::Value::as_object_mut)
        {
            scope.retain(|key, _| matches!(key.as_str(), "visibility" | "repository_ids"));
        }
        entry
    } else {
        serde_json::Value::Null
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
        validate_ci_name("secret", name).map_err(|_| {
            AppError::Usage(format!("line {line_no}: invalid or reserved secret name"))
        })?;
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

fn import_entries(source: &str) -> Result<Vec<(String, Secret)>, AppError> {
    let text = read_dotenv_source(source)?;
    let entries = parse_dotenv(&text)?;
    if entries.is_empty() {
        return Err(AppError::Usage(
            "secret import input contains no NAME=VALUE entries".into(),
        ));
    }
    Ok(entries)
}

async fn batch_import(
    cli: &Cli,
    secrets: &Secrets<'_>,
    target: &str,
    scope: Option<&CiRepositoryScope>,
    entries: Vec<(String, Secret)>,
) -> Result<(), AppError> {
    let structured = cli.structured();
    let mut succeeded: Vec<serde_json::Value> = Vec::new();
    let mut failed: Vec<serde_json::Value> = Vec::new();
    for (name, secret) in &entries {
        match secrets.set_with_scope(name, secret, scope).await {
            Ok(response) => {
                if !structured {
                    output::line!("Set secret {name} in {target}.");
                }
                succeeded.push(json!({"name": name, "response": safe_metadata(response)}));
            }
            Err(error) => {
                let message = safe_error_message(&error);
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
            "retry": (!complete).then_some("retry failed names with the same target and repository scope"),
        });
        show(cli, &summary);
    } else if !complete {
        eprintln!(
            "ifg: secret import incomplete: {} of {} secret(s) failed; retry failed names with the same target and repository scope",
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
