//! `ifg secret …`: repository CI secrets.
//!
//! The value is only read from a hidden terminal prompt, `--file` or stdin. It
//! never appears in arguments, output, logs, JSON or error messages; the
//! server only returns names and timestamps.

use std::io::{IsTerminal, Read};
use std::path::Path;

use ifg_client::Secret;
use serde_json::json;

use super::{bootstrap, confirm, map_ci_not_found, show, validate_ci_name};
use crate::cli::{Cli, SecretCommand};
use crate::context::resolve_repo;
use crate::error::AppError;
use crate::output;

const MAX_SECRET_BYTES: usize = 65_536;

pub async fn run(command: &SecretCommand, cli: &Cli) -> Result<(), AppError> {
    let ctx = bootstrap(cli)?;
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    let structured = cli.json || cli.template.is_some();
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
        SecretCommand::Set { name, file, stdin } => {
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
