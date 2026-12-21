//! Local settings, aliases and browser shortcuts. Never serialize the credential store.
use crate::{
    cli::{AliasCommand, Cli, ConfigCommand},
    config::{self, ConfigError},
    context,
    error::AppError,
    output, web,
};
use clap::CommandFactory;
use serde_json::json;
use std::ffi::OsString;

fn host_key(cli: &Cli, cfg: &config::Config) -> Result<String, AppError> {
    context::resolve_host(cli.host.as_deref(), None, None, cfg)?
        .name
        .filter(|k| cfg.hosts.contains_key(k))
        .ok_or_else(|| AppError::Usage("select a configured host with --host".into()))
}

pub fn settings(cli: &Cli, cmd: &ConfigCommand) -> Result<(), AppError> {
    let cfg = config::load_stored()?;
    if let ConfigCommand::Set { key, value } = cmd {
        let host = if key == "git_protocol" {
            Some(host_key(cli, &cfg)?)
        } else {
            None
        };
        config::update(|cfg| {
            match (key.as_str(), value.as_str()) {
                ("default_host", name) if cfg.hosts.contains_key(name) => {
                    cfg.default_host = Some(name.into())
                }
                ("token_store", "file" | "keyring") => {
                    if value == "file"
                        && cfg.uses_keyring()
                        && (!cfg.hosts.is_empty() || !cfg.accounts.is_empty())
                    {
                        return Err(ConfigError::Invalid("log out of keyring accounts first; credentials are never exported to a file".into()));
                    }
                    cfg.token_store = Some(value.clone());
                }
                ("git_protocol", "https" | "ssh") => {
                    let entry = host
                        .as_ref()
                        .and_then(|k| cfg.hosts.get_mut(k))
                        .ok_or_else(|| ConfigError::Invalid("unknown host".into()))?;
                    entry.git_protocol = Some(value.clone());
                }
                _ => {
                    return Err(ConfigError::Invalid(
                        "unsupported setting or value; see ifg config set --help".into(),
                    ))
                }
            }
            Ok(())
        })?;
        return Ok(());
    }
    let protocol = host_key(cli, &cfg)
        .ok()
        .and_then(|k| cfg.hosts[&k].git_protocol.as_deref())
        .unwrap_or("https");
    let mut values = json!({
        "default_host": cfg.default_host.as_deref().unwrap_or(""),
        "git_protocol": protocol,
        "token_store": cfg.token_store.as_deref().unwrap_or("file"),
    });
    if let ConfigCommand::Get { key } = cmd {
        let value = values
            .get(key)
            .ok_or_else(|| AppError::Usage("unknown setting".into()))?;
        if !cli.json && cli.template.is_none() {
            output::line!("{}", output::sanitize(value.as_str().unwrap_or_default()));
            return Ok(());
        }
        values = json!({key:value});
    }
    show(cli, &values);
    Ok(())
}

fn show(cli: &Cli, values: &serde_json::Value) {
    if cli.json || cli.template.is_some() {
        super::show(cli, values);
    } else if let Some(map) = values.as_object() {
        for (k, v) in map {
            output::line!(
                "{} = {}",
                output::sanitize(k),
                output::sanitize(v.as_str().unwrap_or_default())
            );
        }
    }
}

pub fn alias(cli: &Cli, cmd: &AliasCommand) -> Result<(), AppError> {
    match cmd {
        AliasCommand::List => show(cli, &json!(config::load_stored()?.aliases)),
        AliasCommand::Set { name, expansion } => {
            let root = Cli::command();
            let first = expansion.split_whitespace().next().unwrap_or_default();
            if name.is_empty()
                || name.starts_with('-')
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
                || name == "help"
                || root.find_subcommand(name).is_some()
                || root.find_subcommand(first).is_none()
            {
                return Err(AppError::Usage("choose a new alias and a built-in command, e.g. ifg alias set co 'pr checkout'".into()));
            }
            config::update(|cfg| {
                cfg.aliases.insert(name.clone(), expansion.clone());
                Ok(())
            })?;
        }
        AliasCommand::Delete { name } => config::update(|cfg| {
            cfg.aliases
                .remove(name)
                .ok_or_else(|| ConfigError::Invalid("alias not found".into()))?;
            Ok(())
        })?,
    }
    Ok(())
}

/// Only try expansion after clap rejects a top-level command. Never evaluate
/// shell syntax or replace argument values, and never recurse.
pub fn expand() -> Option<Vec<OsString>> {
    let mut args = std::env::args_os().collect::<Vec<_>>();
    let mut i = 1;
    while let Some(word) = args.get(i).and_then(|s| s.to_str()) {
        if !word.starts_with('-') {
            break;
        }
        i += if matches!(
            word,
            "-R" | "--repo" | "--host" | "-q" | "--template" | "--idempotency-key"
        ) {
            2
        } else {
            1
        };
    }
    let name = args.get(i)?.to_str()?;
    if Cli::command().find_subcommand(name).is_some() {
        return None;
    }
    let cfg = config::load().ok()?;
    let expansion = cfg.aliases.get(name)?;
    Cli::command().find_subcommand(expansion.split_whitespace().next()?)?;
    args.splice(i..=i, expansion.split_whitespace().map(OsString::from));
    Some(args)
}

/// Split the command line into the extension name and the arguments that
/// belong to it, when the first non-flag word is not a built-in command.
///
/// Global flags before the name are ifg's and are skipped, exactly as
/// [`expand`] does; everything from the name onward is the program's argv and
/// is never reinterpreted, so a value such as `--json` after the name reaches
/// the program instead of changing ifg's own output. Returns `None` when there
/// is no such word, or when the word names a built-in command.
pub fn extension_invocation() -> Option<(String, Vec<OsString>)> {
    let args = std::env::args_os().collect::<Vec<_>>();
    let mut i = 1;
    while let Some(word) = args.get(i).and_then(|s| s.to_str()) {
        if !word.starts_with('-') {
            break;
        }
        i += if matches!(
            word,
            "-R" | "--repo" | "--host" | "-q" | "--template" | "--idempotency-key"
        ) {
            2
        } else {
            1
        };
    }
    let name = args.get(i)?.to_str()?.to_string();
    if Cli::command().find_subcommand(&name).is_some() {
        return None;
    }
    Some((name, args[i + 1..].to_vec()))
}

pub fn browse(
    cli: &Cli,
    issue: Option<i64>,
    pr: Option<i64>,
    releases: bool,
    no_browser: bool,
) -> Result<(), AppError> {
    let ctx = super::bootstrap(cli)?;
    let repo = context::resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    let base = &ctx.host.url;
    let url = if let Some(n) = issue {
        web::issue_url(base, &repo, n)
    } else if let Some(n) = pr {
        web::pr_url(base, &repo, n)
    } else if releases {
        web::releases_url(base, &repo)
    } else {
        web::repo_url(base, &repo)
    };
    if no_browser {
        output::line!("{url}");
        Ok(())
    } else {
        web::open(&url)
    }
}
