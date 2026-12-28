//! Opt-in checks for gh arguments that are valid ifg syntax with a different
//! meaning, plus a migration hint for the already-invalid `--json FIELDS`.

use std::ffi::OsString;

use clap::{error::ErrorKind, parser::ValueSource, ArgAction, ArgMatches, CommandFactory};

use crate::cli::{Cli, Command, IssueCommand, PrCommand};
use crate::error::AppError;

/// Use a second clap parse only after a syntax error. This avoids taking a
/// legitimate positional away from commands like `ifg api --json users/me`.
/// The second tree is used only for diagnosis and can never run a command.
pub fn json_fields_error(args: &[OsString], error: &clap::Error) -> Option<AppError> {
    if !matches!(
        error.kind(),
        ErrorKind::UnknownArgument
            | ErrorKind::InvalidSubcommand
            | ErrorKind::TooManyValues
            | ErrorKind::ArgumentConflict
            | ErrorKind::InvalidValue
            | ErrorKind::ValueValidation
    ) || !args.iter().take_while(|arg| *arg != "--").any(|arg| {
        arg.to_str()
            .is_some_and(|arg| arg == "--json" || arg.starts_with("--json="))
    }) {
        return None;
    }

    let probe = Cli::command().mut_arg("json", |arg| {
        arg.action(ArgAction::Set)
            .value_parser(clap::value_parser!(String))
            .num_args(1)
            // gh accepts --json FIELDS and -q together.
            .conflicts_with(clap::builder::Resettable::Reset)
    });
    let matches = match probe.clone().try_get_matches_from(args) {
        Ok(matches) => matches,
        Err(error) if error.kind() == ErrorKind::InvalidSubcommand => {
            let expanded = crate::cmd::preferences::expand(args, &probe)?;
            probe.try_get_matches_from(expanded).ok()?
        }
        Err(_) => return None,
    };
    let fields = matches.get_one::<String>("json")?;
    let (path, _) = crate::cmd::leaf_of(&matches);
    if !crate::cmd::structured_output_supported(&path)
        || !fields.split(',').all(|field| {
            field.trim().split('.').all(|segment| {
                !segment.is_empty()
                    && segment
                        .chars()
                        .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-'))
            })
        })
    {
        return None;
    }
    let message = if matches
        .get_one::<String>("template")
        .is_some_and(|format| looks_like_jq(format))
    {
        "Use --fields FIELDS --jq EXPRESSION for field selection and jq filtering. In ifg --json is a switch and -q formats a template"
    } else {
        "--json is a switch in ifg. Select fields with --fields FIELDS, or use --json by itself for all fields"
    };
    Some(AppError::Usage(message.into()))
}

pub fn validate(cli: &Cli, matches: &ArgMatches) -> Result<(), AppError> {
    if !cli.strict_gh {
        return Ok(());
    }
    if cli.template.as_deref().is_some_and(looks_like_jq) {
        return Err(AppError::Usage(
            "-q/--template formats output in ifg. Use --jq EXPRESSION for jq, or use a template such as -q '{{.field}}'".into(),
        ));
    }
    match &cli.command {
        Command::Api { args } if !args.fields.is_empty() || !args.typed_fields.is_empty() => {
            let (_, leaf) = crate::cmd::leaf_of(matches);
            if leaf.value_source("method") != Some(ValueSource::CommandLine) {
                return Err(AppError::Usage(
                    "ifg api fields require an explicit method with --strict-gh. Use -X GET for query parameters or -X POST to send a body. Use -f/--raw-field for strings and -F/--typed-field for typed values".into(),
                ));
            }
        }
        Command::Issue {
            command:
                IssueCommand::List {
                    search: Some(search),
                    ..
                },
        } if has_query_qualifier(search, false) => {
            return Err(AppError::Usage(
                "Use ifg issue list --query QUERY for advanced search qualifiers. -S/--search performs a literal title or body search".into(),
            ));
        }
        Command::Pr {
            command: PrCommand::List { filters, .. },
        } if filters
            .search
            .as_deref()
            .is_some_and(|search| has_query_qualifier(search, true)) =>
        {
            return Err(AppError::Usage(
                "Use ifg pr list --query QUERY for advanced search qualifiers. -S/--search performs a literal title or body search".into(),
            ));
        }
        _ => {}
    }
    Ok(())
}

/// Recognize dot-rooted jq expressions without executing jq. Leave arbitrary
/// prose, paths and real templates alone.
fn looks_like_jq(format: &str) -> bool {
    let format = format.trim();
    if format.contains("{{") {
        return false;
    }
    let Some(path) = format.strip_prefix('.') else {
        return false;
    };
    if path.is_empty() || path == "." || path.starts_with(['[', '"']) {
        return true;
    }
    if !path.starts_with(|ch: char| ch.is_ascii_alphabetic() || ch == '_') {
        return false;
    }
    let suffix = path.trim_start_matches(|ch: char| ch.is_ascii_alphanumeric() || ch == '_');
    let suffix = suffix.trim_start();
    suffix.is_empty() || suffix.starts_with(['.', '[', '|', '?', ',']) || suffix.starts_with("//")
}

/// Search phrases can contain quoted text and punctuation. Only consider
/// whole qualifier tokens outside quoted phrases, with known keys.
fn has_query_qualifier(search: &str, pulls: bool) -> bool {
    let mut start = 0;
    let mut quote = None;
    let mut escaped = false;
    for (index, ch) in search.char_indices() {
        match (quote, ch) {
            (Some(_), _) if escaped => escaped = false,
            (Some(_), '\\') => escaped = true,
            (Some(open), ch) if open == ch => quote = None,
            // A single quote inside an ordinary word is an apostrophe.
            (None, '"') => quote = Some(ch),
            (None, '\'') if index == start || search[..index].ends_with(':') => quote = Some(ch),
            (None, ch) if ch.is_whitespace() => {
                if query_qualifier(&search[start..index], pulls) {
                    return true;
                }
                start = index + ch.len_utf8();
            }
            _ => {}
        }
    }
    quote.is_none() && query_qualifier(&search[start..], pulls)
}

fn query_qualifier(token: &str, pulls: bool) -> bool {
    let Some((key, value)) = token.split_once(':') else {
        return false;
    };
    let value = value.trim_matches(['"', '\'']).trim();
    if value.is_empty() || value.starts_with('/') {
        return false;
    }
    match key.to_ascii_lowercase().as_str() {
        "is" => {
            matches!(value.to_ascii_lowercase().as_str(), "open" | "closed")
                || (pulls && matches!(value.to_ascii_lowercase().as_str(), "merged" | "draft"))
        }
        "no" => matches!(
            value.to_ascii_lowercase().as_str(),
            "assignee" | "label" | "milestone" | "project"
        ),
        "state" | "author" | "assignee" | "label" | "milestone" | "mention" | "mentions"
        | "involves" | "participant" | "created" | "updated" | "closed" | "sort" => true,
        "base" | "head" | "review" | "review-requested" | "reviewed-by" | "checks" | "status"
        | "merged" | "merged-at" => pulls,
        _ => false,
    }
}
