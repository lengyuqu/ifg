//! Subcommand implementations (M1: `auth`, `api`; M2: `repo`, `issue`, `pr`;
//! M3: `ci`, `release`; M5: `label`, `milestone`, `status`).

pub mod agent;
pub mod ai_context;
pub mod api;
pub mod api_cache;
pub mod api_ext;
pub mod api_fields;
pub mod attachment;
pub mod auth;
pub mod board;
pub mod branch;
pub mod cache;
pub mod capabilities;
pub mod ci;
pub mod ci_environments;
pub mod ci_retention;
mod ci_scopes;
pub mod collab;
mod collab_batch;
pub mod collab_registry;
pub mod commit;
pub mod dashboard;
pub mod deploy_key;
mod discussion;
pub mod distribution;
pub mod doctor;
mod dotenv;
pub mod draft;
pub mod events;
mod events_subscription;
pub mod events_wait;
pub mod extension;
pub mod extension_asset;
pub mod extension_exec;
pub mod imports;
pub mod issue;
mod issue_checkout;
mod issue_relation;
pub mod label;
mod list_query;
mod list_sort;
mod local_checkout;
pub mod mcp;
pub mod mcp_registry;
pub mod milestone;
pub mod notifications;
pub mod org;
pub mod pr;
pub mod preferences;
mod project_links;
pub mod projects;
mod recovery;
pub mod release;
pub mod release_attestation;
pub mod release_download;
pub mod release_manifest;
mod release_provenance;
mod release_refs;
pub mod release_verify;
pub mod repo;
pub mod repo_content;
pub mod repo_ops;
pub mod repo_publish;
pub mod ruleset;
mod saved_filters;
pub mod schema;
pub mod search;
pub mod secret;
pub mod skill;
pub mod ssh_key;
pub mod status;
pub mod team;
pub mod variable;
pub mod version;
pub mod webhook;
pub mod wiki;
pub mod workflow;

use clap::ArgMatches;
use ifg_client::{Client, IdempotencyKey};

use crate::cli::Cli;
use crate::config::Config;
use crate::context::{self, ResolvedHost};
use crate::error::AppError;

/// Strip a leading UTF-8 BOM (U+FEFF) from input text. Windows PowerShell 5.1
/// prepends one to piped stdin and Windows editors often save UTF-8 files with
/// it; `trim` keeps U+FEFF (it is not Unicode whitespace) and `serde_json`
/// rejects it, so every stdin/file body reader normalizes it away first.
pub(crate) fn strip_bom(s: &str) -> &str {
    s.strip_prefix('\u{FEFF}').unwrap_or(s)
}

/// Maximum size of a text body read from stdin or `--file` (16 MiB). Bounded
/// so a runaway pipe cannot exhaust memory; mirrors `commit`'s long-standing
/// limit. `what` names the input in the error message.
const MAX_INPUT_BYTES: u64 = 16 * 1024 * 1024;

pub(crate) fn read_input(source: &str, what: &str) -> Result<String, AppError> {
    use std::io::Read;
    let mut text = String::new();
    if source == "-" {
        std::io::stdin()
            .take(MAX_INPUT_BYTES + 1)
            .read_to_string(&mut text)
            .map_err(|e| AppError::Io(format!("cannot read stdin: {e}")))?;
    } else {
        std::fs::File::open(source)
            .and_then(|file| file.take(MAX_INPUT_BYTES + 1).read_to_string(&mut text))
            .map_err(|e| AppError::Io(format!("cannot read {source}: {e}")))?;
    }
    if text.len() as u64 > MAX_INPUT_BYTES {
        return Err(AppError::Usage(format!(
            "the {what} input is larger than {} MiB",
            MAX_INPUT_BYTES / (1024 * 1024)
        )));
    }
    Ok(text)
}

/// Leaf commands that accept `--json` / `--template`, by clap command path.
/// A group path covers every leaf under it. `view` commands also accept the
/// flags, except with `--web`, which `validate_output` checks on its own.
///
/// This table is the one place that decides structured-output support:
/// `validate_output` enforces it and `ifg schema` reports it.
pub(crate) const STRUCTURED_OUTPUT: &[&str] = &[
    "api",
    "mcp config",
    "mcp doctor",
    "mcp registry",
    "status",
    "search",
    "context",
    "doctor",
    "capabilities",
    "collab",
    "wiki",
    "org",
    "notifications",
    "agent",
    "draft",
    "auth status",
    "auth grant",
    "ssh-key",
    "webhook",
    "repo collaborators",
    "repo list",
    "repo view",
    "repo edit",
    "repo create",
    "repo fork",
    "repo rename",
    "repo archive",
    "repo unarchive",
    "repo sync",
    "repo template",
    "repo read-dir",
    "repo read-file",
    "repo gitignore",
    "repo license",
    "repo import",
    "repo deploy-key",
    "repo star",
    "repo unstar",
    "repo watch",
    "repo unwatch",
    "repo stargazers",
    "repo watchers",
    "repo transfer",
    "repo mirror",
    "repo push-mirror",
    "repo autolink",
    "ruleset",
    "issue list",
    "issue deleted",
    "issue delete",
    "issue restore",
    "issue status",
    "issue template list",
    "issue relation",
    "issue view",
    "issue create",
    "issue comment",
    "issue close",
    "issue reopen",
    "issue edit",
    "issue pin",
    "issue unpin",
    "issue lock",
    "issue unlock",
    "issue transfer",
    "issue develop",
    "issue attachment",
    "issue artifact",
    "pr list",
    "pr status",
    "pr timeline",
    "pr commits",
    "pr revert",
    "config list",
    "config get",
    "alias import",
    "alias list",
    "extension list",
    "extension search",
    "extension browse",
    "extension upgrade",
    "skill search",
    "skill list",
    "skill preview",
    "skill install",
    "skill update",
    "skill remove",
    "skill publish",
    "pr view",
    "pr create",
    "pr merge",
    "pr review",
    "pr edit",
    "pr ready",
    "pr dismiss-review",
    "pr close",
    "pr reopen",
    "pr lock",
    "pr unlock",
    "pr comment",
    "pr reviews",
    "pr reviewers",
    "pr resolve",
    "pr suggestion",
    "pr queue",
    "pr checks",
    "pr readiness",
    "pr update-branch",
    "pr attachment",
    "commit",
    "branch",
    "tag",
    "ci run",
    "ci wait",
    "run list",
    "run view",
    "run watch",
    "run rerun",
    "run cancel",
    "run delete",
    "run download",
    "ci runs",
    "ci view",
    "ci watch",
    "ci cancel",
    "ci delete",
    "ci environment",
    "ci retention",
    "ci retry",
    "ci play",
    "ci approve",
    "ci artifacts",
    "ci download",
    "ci artifact",
    "secret",
    "variable",
    "cache",
    "workflow list",
    "workflow view",
    "workflow run",
    "workflow enable",
    "workflow disable",
    "events list",
    "events watch",
    "events wait",
    "events subscription",
    "release list",
    "release view",
    "release create",
    "release edit",
    "release delete",
    "release delete-asset",
    "release verify",
    "release verify-asset",
    "release manifest",
    "release attest",
    "release attestations",
    "release provenance",
    "release bind-provenance",
    "label list",
    "label create",
    "label edit",
    "label clone",
    "milestone list",
    "milestone create",
    "milestone edit",
    "board",
    "project",
    "projects",
];

/// Whether the leaf or group at `path` (clap names, outermost first) accepts
/// structured output. Does not consider `--web`; see `STRUCTURED_OUTPUT`.
pub(crate) fn structured_output_supported(path: &[&str]) -> bool {
    STRUCTURED_OUTPUT.iter().any(|entry| {
        let entry: Vec<&str> = entry.split(' ').collect();
        path.starts_with(&entry)
    })
}

/// Environment variable that supplies the idempotency key when the flag is
/// absent. An empty value counts as unset.
pub(crate) const IDEMPOTENCY_ENV: &str = "IRONFORGE_IDEMPOTENCY_KEY";

/// Leaf commands that accept `--idempotency-key`, by clap path. Each one makes
/// exactly one write request, on a route the server lists as supporting keys.
/// Every other command refuses the key before it sends anything (exit 2), so
/// `ifg schema` reports `accepts_idempotency_key` from this table alone.
///
/// Deliberately absent: `release create` and `release upload`, which send one
/// request per asset under the same key (the server would answer the second
/// one with `IDEMPOTENCY_KEY_REUSED`), and every route the server does not
/// list: `repo edit`, `repo delete`, collaborators, `ci`, `collab`,
/// `notifications`, `org`, `auth`, `api` and the rest.
pub(crate) const IDEMPOTENT_WRITES: &[&str] = &[
    "repo create",
    "issue create",
    "issue comment",
    "issue close",
    "issue reopen",
    "issue edit",
    "issue pin",
    "issue unpin",
    "issue lock",
    "issue unlock",
    "issue develop",
    "issue attachment upload",
    "issue artifact create",
    "issue artifact edit",
    "issue artifact delete",
    "issue artifact restore",
    "issue relation set-parent",
    "issue relation clear-parent",
    "issue relation add-dependency",
    "issue relation remove-dependency",
    "pr create",
    "pr edit",
    "pr ready",
    "pr close",
    "pr reopen",
    "pr lock",
    "pr unlock",
    "pr comment",
    "pr review",
    "pr dismiss-review",
    "pr merge",
    "pr update-branch",
    "pr reviewers add",
    "pr reviewers remove",
    "pr resolve",
    "pr queue add",
    "pr queue remove",
    "pr suggestion apply",
    "pr attachment upload",
    "label create",
    "label edit",
    "label delete",
    "milestone create",
    "milestone edit",
    "milestone delete",
    "wiki create",
    "wiki edit",
    "wiki delete",
    "release edit",
    "release delete",
    "release delete-asset",
    "commit create",
    "commit apply-patch",
    "commit cherry-pick",
    "commit revert",
    "branch delete",
];

/// Whether the leaf command at `path` (clap names) accepts an idempotency key.
pub(crate) fn accepts_idempotency_key(path: &[&str]) -> bool {
    IDEMPOTENT_WRITES.contains(&path.join(" ").as_str())
}

/// Clap names from the top command down to the leaf, and the leaf's matches.
pub(crate) fn leaf_of(matches: &ArgMatches) -> (Vec<&str>, &ArgMatches) {
    let mut path = Vec::new();
    let mut leaf = matches;
    while let Some((name, sub)) = leaf.subcommand() {
        path.push(name);
        leaf = sub;
    }
    (path, leaf)
}

/// Decide the idempotency key for this invocation: the flag, else the
/// environment variable. A malformed key, or a key given to a command that does
/// not accept one, is a usage error raised before any request. Nothing is ever
/// generated here.
pub(crate) fn validate_idempotency(
    cli: &Cli,
    matches: &ArgMatches,
) -> Result<Option<IdempotencyKey>, AppError> {
    let (raw, source) = match cli.idempotency_key.as_deref() {
        Some(flag) => (flag.to_owned(), "--idempotency-key"),
        None => match std::env::var(IDEMPOTENCY_ENV) {
            Ok(value) if !value.is_empty() => (value, IDEMPOTENCY_ENV),
            _ => return Ok(None),
        },
    };
    let key = IdempotencyKey::parse(&raw)
        .map_err(|error| AppError::Usage(format!("{source} {error}")))?;
    let (path, _) = leaf_of(matches);
    if matches!(
        cli.command,
        crate::cli::Command::Pr {
            command: crate::cli::PrCommand::Merge {
                delete_branch: true,
                ..
            }
        }
    ) {
        return Err(AppError::Usage(
            "merge with --delete-branch performs two writes; omit the idempotency key".into(),
        ));
    }
    if let crate::cli::Command::Pr {
        command:
            crate::cli::PrCommand::Create {
                reviewer,
                label,
                assignee,
                projects,
                recover,
                attachments,
                ..
            },
    } = &cli.command
    {
        if recover.is_some()
            || !attachments.is_empty()
            || !reviewer.is_empty()
            || !label.is_empty()
            || !assignee.is_empty()
            || !projects.is_empty()
        {
            return Err(AppError::Usage(
                "pr create with --recover/--attach/--reviewer/--label/--assignee/--project can perform recovery or follow-up writes; omit the idempotency key"
                    .into(),
            ));
        }
    }
    if let crate::cli::Command::Pr {
        command:
            crate::cli::PrCommand::Edit {
                attachments,
                add_reviewer,
                remove_reviewer,
                add_label,
                remove_label,
                add_assignee,
                remove_assignee,
                add_project,
                remove_project,
                ..
            },
    } = &cli.command
    {
        if !attachments.is_empty()
            || !add_reviewer.is_empty()
            || !remove_reviewer.is_empty()
            || !add_label.is_empty()
            || !remove_label.is_empty()
            || !add_assignee.is_empty()
            || !remove_assignee.is_empty()
            || !add_project.is_empty()
            || !remove_project.is_empty()
        {
            return Err(AppError::Usage(
                "pr edit with reviewer, label, assignee, project or attachment changes performs several writes; omit the idempotency key"
                    .into(),
            ));
        }
    }
    if matches!(
        &cli.command,
        crate::cli::Command::Pr {
            command: crate::cli::PrCommand::Close {
                delete_branch: true,
                ..
            }
        }
    ) {
        return Err(AppError::Usage(
            "pr close --delete-branch performs multiple writes; omit the idempotency key".into(),
        ));
    }
    if let crate::cli::Command::Pr {
        command:
            crate::cli::PrCommand::Comment {
                attachments,
                edit_last,
                delete_last,
                create_if_none,
                ..
            },
    } = &cli.command
    {
        if !attachments.is_empty() || *edit_last || *delete_last || *create_if_none {
            return Err(AppError::Usage(
                "pr comment --edit-last/--delete-last/--create-if-none performs several requests; omit the idempotency key"
                    .into(),
            ));
        }
    }
    if let crate::cli::Command::Pr {
        command:
            crate::cli::PrCommand::Queue {
                command:
                    crate::cli::PrQueueCommand::Add {
                        expected_head: Some(_),
                        ..
                    },
            },
    } = &cli.command
    {
        return Err(AppError::Usage(
            "pr queue add with --expected-head may need a cleanup request; omit the idempotency key"
                .into(),
        ));
    }
    if let crate::cli::Command::Pr {
        command:
            crate::cli::PrCommand::Merge {
                auto: true,
                expected_head: Some(_),
                ..
            },
    } = &cli.command
    {
        return Err(AppError::Usage(
            "pr merge --auto with --expected-head may need a cleanup request; omit the idempotency key"
                .into(),
        ));
    }
    if let crate::cli::Command::Issue {
        command:
            crate::cli::IssueCommand::Create {
                attachments,
                projects,
                recover,
                ..
            },
    } = &cli.command
    {
        if recover.is_some() || !attachments.is_empty() || !projects.is_empty() {
            return Err(AppError::Usage(
                "issue create with --recover/--attach/--project can perform recovery or follow-up writes; omit the idempotency key"
                    .into(),
            ));
        }
    }
    if let crate::cli::Command::Issue {
        command: crate::cli::IssueCommand::Comment { attachments, .. },
    } = &cli.command
    {
        if !attachments.is_empty() {
            return Err(AppError::Usage(
                "issue comment with --attach performs follow-up attachment uploads; omit the idempotency key"
                    .into(),
            ));
        }
    }
    if let crate::cli::Command::Issue {
        command:
            crate::cli::IssueCommand::Edit {
                numbers,
                attachments,
                add_project,
                remove_project,
                ..
            },
    } = &cli.command
    {
        if !attachments.is_empty()
            || numbers.len() > 1
            || !add_project.is_empty()
            || !remove_project.is_empty()
        {
            return Err(AppError::Usage(
                "editing multiple issues or project links performs multiple writes; omit the idempotency key"
                    .into(),
            ));
        }
    }
    if matches!(
        cli.command,
        crate::cli::Command::Pr {
            command: crate::cli::PrCommand::Suggestion {
                command: crate::cli::PrSuggestionCommand::Apply { dry_run: true, .. }
            }
        }
    ) {
        return Err(AppError::Usage(
            "a --dry-run suggestion preview does not accept an idempotency key".into(),
        ));
    }
    if let crate::cli::Command::Pr {
        command: crate::cli::PrCommand::Review { attachments, .. },
    } = &cli.command
    {
        if !attachments.is_empty() {
            return Err(AppError::Usage(
                "pr review --attach performs several writes; omit the idempotency key".into(),
            ));
        }
    }
    if accepts_idempotency_key(&path) {
        return Ok(Some(key));
    }
    Err(AppError::Usage(format!(
        "`ifg {}` does not accept an idempotency key, but {source} is set: run it without {source}. \
         `ifg schema` lists the commands that accept one (accepts_idempotency_key)",
        path.join(" ")
    )))
}

/// On creation a literal --template could be a file or an Issue template
/// name, not an output format. Refuse that ambiguity before any writes.
pub(crate) fn resolve_create_template(cli: &mut Cli) -> Result<(), AppError> {
    use crate::cli::{Command, IssueCommand, PrCommand};
    let (explicit, input_help) = match &mut cli.command {
        Command::Issue {
            command: IssueCommand::Create {
                output_template, ..
            },
        } => (output_template, "-T/--issue-template NAME"),
        Command::Pr {
            command: PrCommand::Create {
                output_template, ..
            },
        } => (output_template, "-T/--pr-template FILE or --repo-template"),
        _ => return Ok(()),
    };
    if let Some(format) = cli.template.as_deref() {
        if explicit.is_some()
            || !format
                .split_once("{{")
                .is_some_and(|(_, rest)| rest.contains("}}"))
        {
            return Err(AppError::Usage(format!(
                "--template/-q formats output only. Use {input_help} for input, or --output-template FORMAT for literal output"
            )));
        }
    } else {
        cli.template = explicit.take();
    }
    Ok(())
}

/// Commands that produce documents, invoke git, or open a browser cannot
/// silently accept structured-output flags. Validate before any side effect.
/// `matches` is the parse result behind `cli`; it gives the leaf command path.
pub(crate) fn validate_output(cli: &Cli, matches: &ArgMatches) -> Result<(), AppError> {
    if let Some(summary) = cli.batch_collab_summary() {
        if cli.template.is_some()
            || cli.output_fields.is_some()
            || cli.jq.is_some()
            || cli.jsonl
            || cli.items
            || cli.list_fields
            || cli.strict_fields
        {
            return Err(AppError::Usage(
                "collab resume and verify support a single JSON report or --summary; output filters and templates are unavailable".into(),
            ));
        }
        if summary && cli.json {
            return Err(AppError::Usage(
                "--summary and --json are mutually exclusive".into(),
            ));
        }
        return Ok(());
    }
    if !cli.structured() {
        return Ok(());
    }
    // Combination rules are checked before any request or local side effect.
    if cli.json && cli.jsonl {
        return Err(AppError::Usage(
            "--json and --jsonl are mutually exclusive".into(),
        ));
    }
    if cli.template.is_some()
        && (cli.json
            || cli.output_fields.is_some()
            || cli.jq.is_some()
            || cli.jsonl
            || cli.items
            || cli.list_fields
            || cli.strict_fields)
    {
        return Err(AppError::Usage(
            "--template cannot be combined with --json, --jsonl, --fields, --jq, --items, --list-fields or --strict-fields".into(),
        ));
    }
    if cli.jq.is_some() && cli.jsonl {
        return Err(AppError::Usage(
            "--jq and --jsonl are mutually exclusive".into(),
        ));
    }
    let fields_discovery = cli
        .output_fields
        .as_deref()
        .is_some_and(crate::output::fields_is_discovery);
    if cli.list_fields && cli.output_fields.is_some() {
        return Err(AppError::Usage(
            "--list-fields and --fields cannot be combined (use one of them)".into(),
        ));
    }
    if cli.strict_fields && (cli.list_fields || fields_discovery) {
        return Err(AppError::Usage(
            "--strict-fields applies to --fields projection, not field discovery".into(),
        ));
    }
    if cli.strict_fields && cli.output_fields.is_none() {
        return Err(AppError::Usage("--strict-fields requires --fields".into()));
    }
    if let Some(raw) = &cli.output_fields {
        if !crate::output::fields_is_discovery(raw) {
            crate::output::parse_fields(raw).map_err(AppError::Usage)?;
        }
    }
    if cli
        .jq
        .as_deref()
        .is_some_and(|value| value.trim().is_empty())
    {
        return Err(AppError::Usage(
            "--jq requires a non-empty expression".into(),
        ));
    }
    let (path, leaf) = leaf_of(matches);
    if cli.items {
        let search_listing = path.as_slice() == ["search"]
            || matches!(
                path.as_slice(),
                ["search", "issues"] | ["search", "prs"] | ["search", "repos"] | ["search", "wiki"]
            )
            || (matches!(path.as_slice(), ["search", "code"] | ["search", "commits"])
                && (leaf.get_one::<String>("owner").is_some()
                    || leaf
                        .get_many::<String>("repos")
                        .is_some_and(|mut values| values.next().is_some())));
        if !search_listing {
            return Err(AppError::Usage(
                "--items is only valid for search result listings (search, search issues/repos/prs/wiki)"
                    .into(),
            ));
        }
    }
    // `--web` opens a browser page instead of printing a result.
    let web = leaf
        .try_get_one::<bool>("web")
        .ok()
        .flatten()
        .copied()
        .unwrap_or(false);
    if web && path == ["pr", "checks"] {
        return Err(AppError::Usage(
            "pr checks --web cannot be combined with structured output (--json, --jsonl, --template, --fields or --jq)".into(),
        ));
    }
    // `mcp config` prints a snippet that is already JSON; a template would
    // only reshape it, so `--json` is accepted and `--template` is not.
    // `mcp doctor` prints check items like `doctor`, so it takes both.
    let template_refused = path.starts_with(&["mcp", "config"]) && cli.template.is_some();
    // `events watch` streams; only line-oriented output makes sense.
    if path == ["events", "watch"] || path == ["events", "subscription", "run"] {
        if cli.json || cli.template.is_some() || cli.jq.is_some() {
            return Err(AppError::Usage(
                "events watch supports --jsonl (and --fields), not --json, --template or --jq"
                    .into(),
            ));
        }
        if cli.output_fields.is_some() && !cli.jsonl {
            return Err(AppError::Usage(
                "--fields requires --jsonl with events watch".into(),
            ));
        }
        if cli.list_fields || fields_discovery {
            return Err(AppError::Usage(
                "--list-fields and --fields ? are not supported with the events watch stream"
                    .into(),
            ));
        }
        if cli.jsonl {
            return Ok(());
        }
    }
    if path == ["release", "delete"] && !leaf.get_flag("cleanup_tag") {
        return Err(AppError::Usage(
            "release delete does not support --json or --template (nor --fields, --jq, --jsonl) without --cleanup-tag"
                .into(),
        ));
    }
    if !web && !template_refused && structured_output_supported(&path) {
        // A missing executable or malformed filter must not turn a successful
        // write into a failed command that the caller might retry.
        if path != ["api"] && schema::effect_of(&path) != "read" {
            if let Some(expression) = cli.jq.as_deref() {
                crate::output::check_jq(expression)?;
            }
        }
        Ok(())
    } else {
        Err(AppError::Usage(
            "this command does not support --json or --template (nor --fields, --jq, --jsonl)"
                .into(),
        ))
    }
}

/// Reserved environment names the runner owns; secrets and variables may not
/// use them.
const RESERVED_CI_NAMES: &[&str] = &[
    "CI",
    "IRONFORGE",
    "CI_PIPELINE_ID",
    "CI_COMMIT_SHA",
    "CI_SHA",
    "CI_REF",
    "CI_EVENT",
    "CI_JOB_TOKEN",
    "CI_OIDC_TOKEN_URL",
    "HOME",
    "PATH",
];

/// Validate a CI secret/variable name before any request is made.
pub(crate) fn validate_ci_name(what: &str, name: &str) -> Result<(), AppError> {
    let mut chars = name.chars();
    let valid = matches!(chars.next(), Some('_' | 'A'..='Z'))
        && chars.all(|ch| matches!(ch, '_' | 'A'..='Z' | '0'..='9'))
        && name.len() <= 100
        && !name.starts_with("IRONFORGE_CI_OUTPUT_")
        && !RESERVED_CI_NAMES.contains(&name);
    if valid {
        Ok(())
    } else {
        Err(AppError::Usage(format!(
            "{what} name '{name}' is invalid: use [A-Z_][A-Z0-9_]*, at most 100 characters, \
             and avoid reserved CI names ({}) and the IRONFORGE_CI_OUTPUT_ prefix",
            RESERVED_CI_NAMES.join(", ")
        )))
    }
}

/// Normalize an `--environment` argument. Absent stays `None` (repository
/// scope for variable commands); an explicit value must be 1-255 printable
/// characters with no control characters.
pub(crate) fn normalize_environment(value: Option<&str>) -> Result<Option<String>, AppError> {
    let Some(raw) = value else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 255 || trimmed.chars().any(char::is_control) {
        return Err(AppError::Usage(format!(
            "environment '{raw}' is invalid: use 1-255 printable characters with no control characters"
        )));
    }
    Ok(Some(trimmed.to_string()))
}

/// Validate a CI variable value locally before sending it.
pub(crate) fn validate_variable_value(value: &str) -> Result<(), AppError> {
    if value.len() > 65_536 {
        return Err(AppError::Usage(
            "variable value must be at most 65536 bytes".into(),
        ));
    }
    if value.contains('\0') {
        return Err(AppError::Usage(
            "variable value must not contain NUL bytes".into(),
        ));
    }
    Ok(())
}

/// Map a failure from a route a command depends on into a clear message when
/// the server may be older than the command: 404/405 names the missing route,
/// and an HTML page where JSON was expected is reported instead of a decode
/// error. Everything else stays a normal client error.
pub(crate) fn map_unavailable(error: ifg_client::Error, feature: &str, what: &str) -> AppError {
    if error.is_not_found() || error.status() == Some(405) {
        return AppError::NotFound(format!(
            "{what} was not found: the server may predate {feature} (the API answered {}); {error}",
            error.status().unwrap_or(404)
        ));
    }
    if let ifg_client::Error::Decode { body_snippet, .. } = &error {
        let lower = body_snippet.to_ascii_lowercase();
        if lower.contains("<!doctype html") || lower.contains("<html") {
            return AppError::Other(format!(
                "{what}: the server returned an HTML page instead of JSON; the instance may be older than {feature} or a proxy intercepted the request"
            ));
        }
    }
    AppError::Client(error)
}

/// Map a 404 (or 405) from a recently added CI resource route to a message
/// that names both possibilities: the resource is missing, or the server is
/// older than this command.
pub(crate) fn map_ci_not_found(error: ifg_client::Error, feature: &str, what: &str) -> AppError {
    if error.is_not_found() || error.status() == Some(405) {
        AppError::NotFound(format!(
            "{what} was not found: the resource may not exist, or the server may predate {feature}              (the API answered {}); {error}",
            error.status().unwrap_or(404)
        ))
    } else {
        AppError::Client(error)
    }
}

pub(crate) fn show(cli: &Cli, value: &serde_json::Value) {
    match &cli.template {
        Some(template) => match value.as_array() {
            Some(items) => crate::output::print_template(items, template),
            None => crate::output::print_template(std::slice::from_ref(value), template),
        },
        None => crate::output::print_json(value),
    }
}

/// Everything a command needs after flag parsing: the config, the resolved
/// host and a client bound to it.
pub(crate) struct CommandContext {
    pub config: Config,
    pub host: ResolvedHost,
    pub client: Client,
    /// Cached `GET /users/me`: every `@me` in one invocation resolves through
    /// this cell, so the identity endpoint is queried at most once.
    me: tokio::sync::OnceCell<ifg_client::UserProfile>,
}

impl CommandContext {
    /// Resolve the authenticated user, at most once per command invocation.
    ///
    /// A missing local credential, an anonymous caller and a token that is not
    /// allowed to read `/users/me` (for example a repository-restricted PAT
    /// without the `user` scope) are reported explicitly; callers never drop
    /// or widen the filter that needed `@me`.
    pub(crate) async fn current_user(&self) -> Result<&ifg_client::UserProfile, AppError> {
        self.me
            .get_or_try_init(|| async {
                if self.host.token.is_none() {
                    return Err(AppError::Auth(
                        "cannot resolve @me: not authenticated; run `ifg auth login` or set IRONFORGE_PAT"
                            .into(),
                    ));
                }
                match self.client.users().me().await {
                    Ok(user) => Ok(user),
                    Err(error) if error.is_unauthorized() => Err(AppError::Auth(format!(
                        "cannot resolve @me: authentication required ({error})"
                    ))),
                    Err(error) if error.is_forbidden() => Err(AppError::Auth(format!(
                        "cannot resolve @me: this token cannot read /users/me (a repository-restricted token lacks the `user` scope); pass an explicit username or use a token with the `user` scope ({error})"
                    ))),
                    Err(error) if error.is_not_found() => Err(AppError::NotFound(format!(
                        "cannot resolve @me: current user not found ({error})"
                    ))),
                    Err(error) => Err(AppError::Client(error)),
                }
            })
            .await
    }
}

/// Resolve one username argument; `@me` is expanded through the cached
/// current-user lookup and every other value is trimmed and returned as is.
pub(crate) async fn resolve_username(ctx: &CommandContext, raw: &str) -> Result<String, AppError> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(AppError::Usage("username cannot be empty".into()));
    }
    if name == "@me" {
        return Ok(ctx.current_user().await?.username.clone());
    }
    Ok(name.to_string())
}

pub(crate) fn user_agent() -> String {
    concat!("ifg/", env!("CARGO_PKG_VERSION")).to_string()
}

/// Load the config, resolve the host (§5.2) and build the client.
pub(crate) fn bootstrap(cli: &Cli) -> Result<CommandContext, AppError> {
    let config = crate::config::load()?;
    let host = context::resolve_host(
        cli.host.as_deref(),
        cli.repo.as_deref(),
        cli.target_hint.as_deref(),
        &config,
    )?;
    build_context(cli, config, host)
}

fn build_context(
    cli: &Cli,
    config: Config,
    host: ResolvedHost,
) -> Result<CommandContext, AppError> {
    let mut builder = Client::builder(&host.url).user_agent(user_agent());
    if let Some(token) = &host.token {
        builder = builder.token(token.clone());
    }
    if let Some(key) = &cli.idempotency {
        builder = builder.idempotency_key(key.clone());
    }
    let client = builder.build()?;
    Ok(CommandContext {
        config,
        host,
        client,
        me: tokio::sync::OnceCell::new(),
    })
}

/// Yes/no prompt on a terminal; `--yes` skips it and non-interactive runs
/// refuse rather than assume.
pub(crate) fn confirm(question: &str) -> Result<bool, AppError> {
    use std::io::{IsTerminal, Write};
    // --no-input refuses outright, even on a terminal: it never answers "yes"
    // for the user, so only the command's own --yes can proceed.
    if crate::input::enabled() {
        return Err(AppError::Usage(format!(
            "{question} (--no-input forbids prompting; pass --yes to confirm)"
        )));
    }
    if !std::io::stdin().is_terminal() {
        return Err(AppError::Usage(format!(
            "{question} — rerun with --yes to confirm non-interactively"
        )));
    }
    eprint!("{question} [y/N] ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|e| AppError::Other(format!("could not read the answer: {e}")))?;
    Ok(matches!(
        line.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

pub(super) fn validate_editor() -> Result<(), AppError> {
    if crate::input::enabled() {
        return Err(AppError::Usage(
            "--editor opens $EDITOR, which --no-input forbids; pass -t/--title and -b/--body instead"
                .into(),
        ));
    }
    Ok(())
}

/// Compose a title and body in `$EDITOR` (design doc §5.4). The first
/// non-empty, non-comment line is the title; everything after it is the body.
/// Lines starting with `#` are instructions and are dropped.
pub(crate) fn compose_in_editor(
    initial_title: &str,
    initial_body: &str,
) -> Result<(String, String), AppError> {
    validate_editor()?;
    let editor = editor_command()?;
    compose_with_editor(&editor, initial_title, initial_body)
}

fn editor_command() -> Result<String, AppError> {
    std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .map_err(|_| AppError::Usage("--editor needs $EDITOR (or $VISUAL) to be set".into()))
}

pub(super) fn validate_comment_editor() -> Result<(), AppError> {
    if crate::input::enabled() {
        return Err(AppError::Usage(
            "--no-input forbids --editor; pass -b/--body or --body-file instead".into(),
        ));
    }
    Ok(())
}

pub(super) fn edit_comment_body() -> Result<String, AppError> {
    validate_comment_editor()?;
    let text = edit_text(&editor_command()?, "", std::io::stderr().into())?;
    let text = strip_bom(&text);
    if text.trim().is_empty() {
        return Err(AppError::Usage("comment body must not be empty".into()));
    }
    Ok(text.to_owned())
}

/// The editor invocation without the environment lookup, so it can be tested
/// with a fake editor script.
fn compose_with_editor(
    editor: &str,
    initial_title: &str,
    initial_body: &str,
) -> Result<(String, String), AppError> {
    let template = format!(
        "{initial_title}\n\n{initial_body}\n\n# First line above is the title; the rest is the body.\n# Lines starting with '#' are dropped. Save an empty file to abort.\n"
    );
    let text = edit_text(editor, &template, std::process::Stdio::inherit())?;
    let mut lines = text
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .skip_while(|line| line.trim().is_empty());
    let title = lines.next().unwrap_or("").trim().to_string();
    let body = lines.collect::<Vec<_>>().join("\n").trim().to_string();
    if title.is_empty() {
        return Err(AppError::Usage("empty title; nothing created".into()));
    }
    Ok((title, body))
}

fn edit_text(editor: &str, initial: &str, stdout: std::process::Stdio) -> Result<String, AppError> {
    let parts = parse_editor(editor)?;
    let file = tempfile::Builder::new()
        .prefix("ifg-edit-")
        .suffix(".md")
        .tempfile()
        .map_err(|e| AppError::Io(format!("could not create editor file: {e}")))?;
    // External editors may request sharing modes incompatible with an open
    // writable handle on Windows. Keep cleanup ownership, not the handle.
    let temp_path = file.into_temp_path();
    let path = &*temp_path;
    std::fs::write(path, initial)
        .map_err(|e| AppError::Other(format!("could not write {}: {e}", path.display())))?;
    let status = std::process::Command::new(&parts[0])
        .args(&parts[1..])
        .arg(path)
        .stdout(stdout)
        .status()
        .map_err(|e| AppError::Other(format!("could not run editor {}: {e}", parts[0])))?;
    if !status.success() {
        return Err(AppError::Other(format!(
            "editor {} exited with {status}",
            parts[0]
        )));
    }
    std::fs::read_to_string(path)
        .map_err(|e| AppError::Other(format!("could not read {}: {e}", path.display())))
}

/// Split an editor command into an executable and arguments without invoking a
/// shell. Quotes group spaces; backslashes in Windows paths are preserved.
fn parse_editor(input: &str) -> Result<Vec<String>, AppError> {
    // Preserve the previous ability to pass a bare executable path with spaces.
    if std::path::Path::new(input).is_file() {
        return Ok(vec![input.to_owned()]);
    }
    let mut parts = Vec::new();
    let mut token = String::new();
    let mut chars = input.chars().peekable();
    let mut quote = None;
    let mut started = false;
    while let Some(ch) = chars.next() {
        match (quote, ch) {
            (None, '\'' | '"') => {
                quote = Some(ch);
                started = true;
            }
            (Some(q), ch) if q == ch => quote = None,
            (None, ch) if ch.is_whitespace() => {
                if started {
                    parts.push(std::mem::take(&mut token));
                    started = false;
                }
            }
            (None, '\\')
                if chars
                    .peek()
                    .is_some_and(|c| c.is_whitespace() || *c == '\'' || *c == '"') =>
            {
                token.push(chars.next().expect("peeked"));
                started = true;
            }
            (Some('"'), '\\') if chars.peek() == Some(&'"') => {
                token.push(chars.next().expect("peeked"));
                started = true;
            }
            (_, ch) => {
                token.push(ch);
                started = true;
            }
        }
    }
    if quote.is_some() {
        return Err(AppError::Usage("unclosed quote in editor command".into()));
    }
    if started {
        parts.push(token);
    }
    if parts.first().is_none_or(String::is_empty) {
        return Err(AppError::Usage("editor command is empty".into()));
    }
    Ok(parts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::EXIT_USAGE;
    use clap::{CommandFactory, FromArgMatches};

    #[test]
    fn strip_bom_removes_only_a_leading_utf8_bom() {
        assert_eq!(strip_bom("\u{FEFF}ifp_abc\r\n"), "ifp_abc\r\n");
        assert_eq!(strip_bom("\u{FEFF}{\"a\":1}"), "{\"a\":1}");
        assert_eq!(strip_bom("ifp_abc"), "ifp_abc");
        assert_eq!(strip_bom(""), "");
        // A BOM that is not at the very start is left untouched.
        assert_eq!(strip_bom("x\u{FEFF}y"), "x\u{FEFF}y");
    }

    fn parsed(args: &[&str]) -> (Cli, ArgMatches) {
        crate::on_cli_stack(|| {
            let matches = Cli::command().try_get_matches_from(args).unwrap();
            let cli = Cli::from_arg_matches(&matches).unwrap();
            (cli, matches)
        })
    }

    #[test]
    fn flag_key_is_accepted_only_on_commands_in_the_table() {
        let (cli, matches) = parsed(&["ifg", "--idempotency-key", "k-1", "pr", "merge", "7"]);
        let key = validate_idempotency(&cli, &matches).unwrap().unwrap();
        assert_eq!(key.as_str(), "k-1");

        for args in [
            &["ifg", "--idempotency-key", "k-1", "issue", "list"][..],
            &["ifg", "--idempotency-key", "k-1", "release", "create", "v1"][..],
            &["ifg", "--idempotency-key", "k-1", "ci", "cancel", "7"][..],
        ] {
            let (cli, matches) = parsed(args);
            let err = validate_idempotency(&cli, &matches).unwrap_err();
            assert_eq!(err.exit_code(), EXIT_USAGE, "{args:?}");
            assert!(
                err.to_string()
                    .contains("does not accept an idempotency key"),
                "{err}"
            );
        }
    }

    #[test]
    fn multi_write_pr_edits_reject_one_shared_key() {
        for (flag, value) in [
            ("--attach", "note.txt"),
            ("--add-reviewer", "bob"),
            ("--remove-reviewer", "bob"),
        ] {
            let (cli, matches) = parsed(&[
                "ifg",
                "--idempotency-key",
                "k-1",
                "pr",
                "edit",
                "7",
                flag,
                value,
            ]);
            let error = validate_idempotency(&cli, &matches).unwrap_err();
            assert_eq!(error.exit_code(), EXIT_USAGE);
            assert!(error.to_string().contains("idempotency key"));
        }
    }

    #[test]
    fn malformed_key_is_a_usage_error_and_never_echoes_the_value() {
        let (cli, matches) = parsed(&["ifg", "--idempotency-key", "bad key!", "pr", "merge", "7"]);
        let err = validate_idempotency(&cli, &matches).unwrap_err();
        assert_eq!(err.exit_code(), EXIT_USAGE);
        let message = err.to_string();
        assert!(message.starts_with("--idempotency-key "), "{message}");
        assert!(!message.contains("bad key"), "{message}");
    }

    #[test]
    fn accepts_idempotency_key_reads_the_table() {
        assert!(accepts_idempotency_key(&["issue", "create"]));
        assert!(!accepts_idempotency_key(&["issue"]));
        assert!(!accepts_idempotency_key(&["release", "upload"]));
    }

    #[test]
    fn editor_arguments_handle_quotes_escapes_and_windows_paths() {
        assert_eq!(parse_editor("code --wait").unwrap(), ["code", "--wait"]);
        assert_eq!(
            parse_editor(r#""C:\Program Files\Editor\edit.exe" --wait "two words""#).unwrap(),
            [r"C:\Program Files\Editor\edit.exe", "--wait", "two words"]
        );
        assert_eq!(
            parse_editor(r"editor\ with\ spaces --wait").unwrap(),
            ["editor with spaces", "--wait"]
        );
        assert_eq!(
            parse_editor("editor '$HOME; echo danger'").unwrap(),
            ["editor", "$HOME; echo danger"]
        );
        assert!(parse_editor("editor 'broken").is_err());
        assert!(parse_editor("   ").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn editor_executes_quoted_path_with_arguments_and_cleans_up() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::Builder::new()
            .prefix("ifg editor ")
            .tempdir()
            .unwrap();
        let script = dir.path().join("fake editor.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\n[ \"$1\" = --wait ] || exit 3\nprintf 'Title\\n\\nBody\\n' > \"$2\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let editor = format!("\"{}\" --wait", script.display());
        assert_eq!(
            compose_with_editor(&editor, "", "").unwrap(),
            ("Title".into(), "Body".into())
        );
        assert_eq!(
            parse_editor(script.to_str().unwrap()).unwrap(),
            [script.to_str().unwrap()]
        );
        let record = dir.path().join("record");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s' \"$1\" > '{}'\nexit 1\n",
                record.display()
            ),
        )
        .unwrap();
        assert!(compose_with_editor(script.to_str().unwrap(), "", "").is_err());
        let path = std::fs::read_to_string(record).unwrap();
        assert!(
            !std::path::Path::new(&path).exists(),
            "temporary file must be removed after failure"
        );
    }

    /// `--editor`: first non-comment line is the title, the rest the body.
    #[cfg(unix)]
    #[test]
    fn editor_composition_splits_title_and_body() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("ifg-editor-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let script = dir.join("fake-editor.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\nprintf 'Fix the parser\\n\\nLonger explanation.\\n# a comment line\\n' > \"$1\"\n",
        )
        .expect("script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");

        let result = compose_with_editor(script.to_str().expect("utf8 path"), "", "");
        let _ = std::fs::remove_dir_all(&dir);

        let (title, body) = result.expect("composed");
        assert_eq!(title, "Fix the parser");
        assert_eq!(body, "Longer explanation.");
    }

    /// Same flow with a batch-file fake editor: `Command` runs `.cmd` through
    /// `cmd.exe` on Windows, mirroring how a real editor path is spawned.
    #[cfg(windows)]
    #[test]
    fn editor_composition_splits_title_and_body_windows() {
        let dir = std::env::temp_dir().join(format!("ifg-editor-test-win-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let script = dir.join("fake-editor.cmd");
        std::fs::write(
            &script,
            "@echo off\r\n\
             >\"%~1\" echo Fix the parser\r\n\
             >>\"%~1\" echo.\r\n\
             >>\"%~1\" echo Longer explanation.\r\n\
             >>\"%~1\" echo # a comment line\r\n",
        )
        .expect("script");

        let result = compose_with_editor(script.to_str().expect("utf8 path"), "", "");
        let _ = std::fs::remove_dir_all(&dir);

        let (title, body) = result.expect("composed");
        assert_eq!(title, "Fix the parser");
        assert_eq!(body, "Longer explanation.");
    }
}
