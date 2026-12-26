use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use clap::CommandFactory;
use serde_json::{json, Value};

use super::valid_alias;
use crate::cli::Cli;
use crate::config::{self, ConfigError};
use crate::error::AppError;
use crate::output;

const MAX_IMPORT_BYTES: u64 = 1024 * 1024;

fn read(mut reader: impl Read) -> Result<String, AppError> {
    let mut bytes = Vec::new();
    reader
        .by_ref()
        .take(MAX_IMPORT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| AppError::Io(format!("could not read alias input: {error}")))?;
    if bytes.len() as u64 > MAX_IMPORT_BYTES {
        return Err(AppError::Usage("alias input exceeds 1 MiB".into()));
    }
    String::from_utf8(bytes).map_err(|_| AppError::Usage("alias input must be valid UTF-8".into()))
}

fn parse(input: &str) -> Result<BTreeMap<String, String>, AppError> {
    let mut options = serde_saphyr::Options::default();
    options.merge_keys = serde_saphyr::MergeKeyPolicy::Error;
    options.strict_booleans = true;
    options.reject_unsupported_tags = true;
    options.with_snippet = false;
    // JSON is a subset of YAML. Use the same duplicate-key checks for both.
    let values: BTreeMap<String, Value> = serde_saphyr::from_str_with_options(input, options)
        .map_err(|error| {
            let at = error.location().map_or_else(String::new, |loc| {
                format!(" at line {}, column {}", loc.line(), loc.column())
            });
            AppError::Usage(format!(
                "invalid alias map{at}; use one YAML or JSON mapping with unique names"
            ))
        })?;
    let root = Cli::command();
    values
        .into_iter()
        .map(|(name, value)| {
            let Value::String(expansion) = value else {
                return Err(AppError::Usage("alias expansions must be strings".into()));
            };
            if !valid_alias(&root, &name, &expansion)
                || expansion
                    .chars()
                    .any(|ch| ch.is_control() && !matches!(ch, '\t' | '\r' | '\n'))
            {
                return Err(AppError::Usage(
                    "choose an unused command name and an expansion beginning with an ifg command"
                        .into(),
                ));
            }
            Ok((name, expansion))
        })
        .collect()
}

pub(super) fn run(cli: &Cli, path: &Path, clobber: bool) -> Result<(), AppError> {
    let input = if path == Path::new("-") {
        read(io::stdin().lock())?
    } else {
        let file = File::open(path).map_err(|error| {
            AppError::Io(format!(
                "could not open alias file {}: {error}",
                output::sanitize(&path.to_string_lossy())
            ))
        })?;
        read(file)?
    };
    let aliases = parse(&input)?;
    let imported = aliases.len();
    let replaced = if aliases.is_empty() {
        0
    } else {
        config::update(|cfg| {
            let existing: Vec<_> = aliases
                .keys()
                .filter(|name| cfg.aliases.contains_key(*name))
                .map(String::as_str)
                .collect();
            if !clobber && !existing.is_empty() {
                return Err(ConfigError::Invalid(format!(
                    "aliases already exist ({}); pass --clobber to replace them",
                    existing.join(", ")
                )));
            }
            let replaced = existing.len();
            cfg.aliases.extend(aliases);
            Ok(replaced)
        })?
    };
    if cli.structured() {
        crate::cmd::show(cli, &json!({"imported": imported, "replaced": replaced}));
    } else {
        output::line!("Imported {imported} aliases ({replaced} replaced).");
    }
    Ok(())
}
