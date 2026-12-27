//! `ifg workflow …` — the repository's workflow *definitions*.
//!
//! A workflow is a file the repository declares; a pipeline is one run of it.
//! `ci runs` lists runs, this lists definitions, and the two are deliberately
//! different commands: a repository whose workflows never ran still has
//! workflows, and a run whose file was since deleted is still a run.
//!
//! The stable identifier is the repository-relative path, because that is the
//! one thing a display name is not: unique. A selector that matches several
//! definitions is refused with the paths to choose between, rather than
//! picking one.

mod inputs;

use std::collections::BTreeMap;
use std::io::IsTerminal;

use ifg_client::Workflow;
use serde_json::Value;

use crate::cli::{Cli, WorkflowCommand};
use crate::context::{resolve_repo, RepoContext};
use crate::error::AppError;
use crate::output;

use super::{bootstrap, confirm, show, CommandContext};

pub async fn run(command: &WorkflowCommand, cli: &Cli) -> Result<(), AppError> {
    if let WorkflowCommand::Run {
        selector,
        ref_name,
        inputs,
        fields,
        inputs_json,
        wait,
        timeout,
    } = command
    {
        // Diagnose local usage errors before reading host configuration or
        // building an HTTP client, including when a pipe has not reached EOF.
        if *wait && *timeout == 0 {
            return Err(AppError::Usage("--timeout must be positive".into()));
        }
        let values = inputs::collect(inputs, fields, inputs_json.as_deref())?;
        let ctx = bootstrap(cli)?;
        let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
        return run_workflow(
            &ctx,
            cli,
            &repo,
            selector,
            ref_name.as_deref(),
            &values,
            *wait,
            *timeout,
        )
        .await;
    }
    let ctx = bootstrap(cli)?;
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    match command {
        WorkflowCommand::List {
            ref_name,
            enabled,
            all: _,
            limit,
        } => list(&ctx, cli, &repo, ref_name.as_deref(), *enabled, *limit).await,
        WorkflowCommand::View {
            selector,
            ref_name,
            yaml,
            web,
        } => {
            if *web {
                view_web(&ctx, cli, &repo, selector, ref_name.as_deref()).await
            } else {
                view(&ctx, cli, &repo, selector, ref_name.as_deref(), *yaml).await
            }
        }
        WorkflowCommand::Run { .. } => unreachable!(),
        WorkflowCommand::Enable {
            selector,
            if_changed,
        } => set_enabled(&ctx, cli, &repo, selector, true, *if_changed).await,
        WorkflowCommand::Disable {
            selector,
            if_changed,
            yes,
        } => {
            // Disabling changes whether pushes run CI, which is not a read.
            if !*yes {
                let resolved = resolve_selector(&ctx, &repo, selector, None).await?;
                if !confirm(&format!(
                    "Disable workflow '{}' in {repo}? Pushes and pull requests will stop running it.",
                    resolved.id
                ))? {
                    eprintln!("Aborted.");
                    return Ok(());
                }
            }
            set_enabled(&ctx, cli, &repo, selector, false, *if_changed).await
        }
    }
}

/// The server's 404 on these routes means either "no such workflow" or "this
/// server has no workflow API at all". The second is worth saying out loud,
/// because the first makes it look like a typo.
fn workflow_not_found(error: ifg_client::Error, repo: &RepoContext) -> AppError {
    if error.is_not_found() {
        AppError::NotFound(format!(
            "{repo}: no workflow matches that selector, or the server predates `ifg workflow` \
             (GET /repos/{{owner}}/{{name}}/workflows returned 404). Run `ifg workflow list` to see \
             the workflow ids this repository declares."
        ))
    } else {
        AppError::Client(error)
    }
}

async fn list(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    git_ref: Option<&str>,
    enabled_filter: Option<bool>,
    limit: Option<usize>,
) -> Result<(), AppError> {
    let workflows = ctx.client.workflows(&repo.owner, &repo.name);
    if cli.structured() {
        let mut value = workflows
            .list_raw(git_ref)
            .await
            .map_err(|error| workflow_not_found(error, repo))?;
        // `--enabled` filters locally on the raw document too, so the JSON
        // shape is identical whether or not the flag is used.
        if enabled_filter.is_some() || limit.is_some() {
            let items = value["workflows"].as_array_mut().ok_or_else(|| {
                AppError::Other("invalid workflow list: workflows must be an array".into())
            })?;
            if let Some(want) = enabled_filter {
                items.retain(|item| item["enabled"].as_bool() == Some(want));
            }
            if let Some(limit) = limit {
                items.truncate(limit);
            }
        }
        show(cli, &value);
        return Ok(());
    }

    let listed = workflows
        .list(git_ref)
        .await
        .map_err(|error| workflow_not_found(error, repo))?;
    let selected: Vec<&Workflow> = listed
        .workflows
        .iter()
        .filter(|workflow| enabled_filter.is_none_or(|want| workflow.enabled == want))
        .take(limit.unwrap_or(usize::MAX))
        .collect();
    if selected.is_empty() {
        if listed.workflows.is_empty() {
            output::line!(
                "No workflow definitions in {repo} at {} (looked for .gitea/workflows/*.yml and .ironforge-ci.yml).",
                short_sha(&listed.commit_sha)
            );
        } else {
            output::line!("No workflows match that filter in {repo}.");
        }
        return Ok(());
    }
    let rows: Vec<Vec<String>> = selected
        .iter()
        .map(|workflow| {
            vec![
                workflow.id.clone(),
                workflow.name.clone(),
                workflow.format.clone(),
                triggers_summary(workflow),
                manual_summary(workflow),
                if workflow.enabled { "yes" } else { "no" }.to_string(),
                workflow
                    .error
                    .as_deref()
                    .map_or_else(|| "—".to_string(), |_| "invalid".to_string()),
            ]
        })
        .collect();
    output::print_table(
        &[
            "ID", "NAME", "FORMAT", "TRIGGERS", "MANUAL", "ENABLED", "STATE",
        ],
        &rows,
    );
    eprintln!(
        "{} workflow(s) at {}.",
        selected.len(),
        short_sha(&listed.commit_sha)
    );
    Ok(())
}

fn triggers_summary(workflow: &Workflow) -> String {
    let mut parts = workflow.triggers.events.clone();
    if !workflow.triggers.schedules.is_empty() {
        parts.push(format!("({} cron)", workflow.triggers.schedules.len()));
    }
    if parts.is_empty() {
        "—".to_string()
    } else {
        parts.join(",")
    }
}

fn manual_summary(workflow: &Workflow) -> String {
    match workflow.manual.as_str() {
        "dispatch" => "run".to_string(),
        "job" => "job gate".to_string(),
        _ => "no".to_string(),
    }
}

async fn view(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    selector: &str,
    git_ref: Option<&str>,
    yaml: bool,
) -> Result<(), AppError> {
    if yaml {
        return view_yaml(ctx, cli, repo, selector, git_ref).await;
    }
    let workflow = resolve_selector(ctx, repo, selector, git_ref).await?;
    if cli.structured() {
        let value = ctx
            .client
            .workflows(&repo.owner, &repo.name)
            .get_raw(&workflow.id, git_ref)
            .await
            .map_err(|error| workflow_not_found(error, repo))?;
        show(cli, &value);
        return Ok(());
    }
    let rows = vec![
        vec!["id".into(), workflow.id.clone()],
        vec!["name".into(), workflow.name.clone()],
        vec!["path".into(), workflow.path.clone()],
        vec!["format".into(), workflow.format.clone()],
        vec!["triggers".into(), triggers_summary(&workflow)],
        vec!["manual".into(), manual_summary(&workflow)],
        vec![
            "enabled".into(),
            if workflow.enabled { "yes" } else { "no" }.into(),
        ],
        vec!["version".into(), workflow.version.to_string()],
        vec![
            "can run".into(),
            if workflow.can_run { "yes" } else { "no" }.into(),
        ],
        vec!["jobs".into(), workflow.jobs.join(", ")],
    ];
    output::print_table(&["FIELD", "VALUE"], &rows);
    if !workflow.inputs.is_empty() {
        output::line!();
        let inputs: Vec<Vec<String>> = workflow
            .inputs
            .iter()
            .map(|input| {
                vec![
                    input.name.clone(),
                    input.kind.clone(),
                    input
                        .required
                        .map(|required| if required { "yes" } else { "no" })
                        .unwrap_or("no")
                        .to_string(),
                    input.default.clone().unwrap_or_else(|| "—".into()),
                    if input.options.is_empty() {
                        "—".to_string()
                    } else {
                        input.options.join("|")
                    },
                ]
            })
            .collect();
        output::print_table(
            &["INPUT", "TYPE", "REQUIRED", "DEFAULT", "OPTIONS"],
            &inputs,
        );
    }
    if let Some(error) = workflow.error.as_deref() {
        output::line!();
        eprintln!("This workflow cannot run: {error}");
    }
    Ok(())
}

async fn view_web(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    selector: &str,
    git_ref: Option<&str>,
) -> Result<(), AppError> {
    if cli.structured() {
        return Err(AppError::Usage(
            "workflow view --web cannot be combined with structured output".into(),
        ));
    }
    let (workflow, commit) = resolve_selector_with_commit(ctx, repo, selector, git_ref).await?;
    let path = workflow
        .path
        .trim_start_matches("./")
        .trim_start_matches('/');
    validate_workflow_path(path)?;
    if commit.is_empty() {
        return Err(AppError::Other(
            "workflow list has no commit SHA for the browser link".into(),
        ));
    }
    crate::web::open(&crate::web::repo_blob_url(
        &ctx.host.url,
        repo,
        path,
        &commit,
    ))
}

/// Print the workflow source bytes from the exact commit the selector was
/// resolved against. The list call returns both the definitions and the
/// commit they were parsed from; reading the blob at that commit keeps a
/// branch that moves between the two requests from changing the answer.
async fn view_yaml(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    selector: &str,
    git_ref: Option<&str>,
) -> Result<(), AppError> {
    if cli.structured() {
        return Err(AppError::Usage(
            "workflow view --yaml prints the raw source bytes and cannot be combined with --json, --jsonl, --fields, --jq or --template".into(),
        ));
    }
    let (workflow, commit) = resolve_selector_with_commit(ctx, repo, selector, git_ref).await?;
    let commit = commit.trim();
    if commit.is_empty() {
        return Err(AppError::Other(format!(
            "server response for workflow '{}' lacks the parsed commit SHA; cannot pin the source file",
            workflow.id
        )));
    }
    let path = workflow
        .path
        .trim_start_matches("./")
        .trim_start_matches('/');
    validate_workflow_path(path)?;
    let blob = ctx
        .client
        .repos()
        .blob_raw(&repo.owner, &repo.name, path, Some(commit))
        .await
        .map_err(|error| {
            if error.is_not_found() || error.status() == Some(405) {
                AppError::NotFound(format!(
                    "{repo}: workflow source '{path}' is unavailable at commit {commit}; it may have been deleted, or the server predates repository file reading"
                ))
            } else {
                AppError::Client(error)
            }
        })?;
    let decoded = ifg_client::decode_repo_blob(&blob).map_err(|message| {
        AppError::Other(format!("cannot read workflow source '{path}': {message}"))
    })?;
    if decoded
        .commit_sha
        .as_deref()
        .is_some_and(|returned| returned != commit)
    {
        return Err(AppError::Other(format!(
            "server returned workflow source from commit {}, expected pinned commit {commit}",
            decoded.commit_sha.as_deref().unwrap_or("?")
        )));
    }
    if decoded.is_binary {
        return Err(AppError::Other(format!(
            "workflow source '{path}' is not text ({} bytes, binary); refusing to print it",
            decoded.size
        )));
    }
    if std::io::stdout().is_terminal() {
        let text = String::from_utf8(decoded.bytes).map_err(|_| {
            AppError::Other(format!(
                "workflow source '{path}' was reported as text but is not valid UTF-8"
            ))
        })?;
        let clean = output::sanitize(&text);
        output::print_bytes(clean.as_bytes());
    } else {
        output::print_bytes(&decoded.bytes);
    }
    Ok(())
}

fn validate_workflow_path(path: &str) -> Result<(), AppError> {
    if path.is_empty()
        || path
            .split('/')
            .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err(AppError::Other(format!(
            "workflow path '{path}' is not a safe repository-relative path"
        )));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn run_workflow(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    selector: &str,
    git_ref: Option<&str>,
    inputs: &BTreeMap<String, String>,
    wait: bool,
    timeout: u64,
) -> Result<(), AppError> {
    let workflow = resolve_selector(ctx, repo, selector, git_ref).await?;
    if let Some(error) = workflow.error.as_deref() {
        return Err(AppError::Usage(format!(
            "workflow '{}' cannot run: {error}",
            workflow.id
        )));
    }
    if !workflow.enabled {
        return Err(AppError::Usage(format!(
            "workflow '{}' is disabled; run `ifg workflow enable {}` first",
            workflow.id, workflow.id
        )));
    }
    if workflow.manual == "job" {
        return Err(AppError::Usage(format!(
            "workflow '{}' has a manual job, not a manual trigger: push to its branch and release the job with `ifg ci approve`",
            workflow.id
        )));
    }
    if workflow.manual != "dispatch" {
        return Err(AppError::Usage(format!(
            "workflow '{}' does not declare workflow_dispatch, so it cannot be run by hand; triggers: {}",
            workflow.id,
            triggers_summary(&workflow)
        )));
    }

    // Check the inputs against the declaration here as well as on the server:
    // a typo should not cost a round trip, and the error can name what the
    // workflow does declare.
    let mut body = serde_json::Map::new();
    let declared: BTreeMap<&str, &ifg_client::WorkflowInput> = workflow
        .inputs
        .iter()
        .map(|input| (input.name.as_str(), input))
        .collect();
    for (name, value) in inputs {
        let Some(input) = declared.get(name.as_str()) else {
            let names: Vec<&str> = declared.keys().copied().collect();
            return Err(AppError::Usage(if names.is_empty() {
                format!(
                    "workflow '{}' declares no inputs, so --input {name} cannot be set",
                    workflow.id
                )
            } else {
                format!(
                    "workflow '{}' does not declare input '{name}'; declared: {}",
                    workflow.id,
                    names.join(", ")
                )
            }));
        };
        check_input_value(&workflow.id, input, value)?;
        body.insert(name.clone(), Value::String(value.clone()));
    }
    // A required input with no default must be supplied; the server would say
    // so too, but this names the flag.
    for input in &workflow.inputs {
        if input.required == Some(true)
            && input.default.is_none()
            && !body.contains_key(&input.name)
        {
            return Err(AppError::Usage(format!(
                "workflow '{}' requires --input {}=VALUE",
                workflow.id, input.name
            )));
        }
    }

    let workflows = ctx.client.workflows(&repo.owner, &repo.name);
    let dispatched = workflows
        .dispatch_raw(&workflow.id, git_ref, &body)
        .await
        .map_err(|error| match error.status() {
            // A 400 here is the server refusing the ref or an input; both are
            // the caller's to fix and the message already says which.
            Some(400) => AppError::Usage(error.to_string()),
            Some(409) => AppError::Other(format!("conflict: {error}")),
            _ => AppError::Client(error),
        })?;
    let id = dispatched["id"]
        .as_i64()
        .ok_or_else(|| AppError::Other("dispatch response lacks a pipeline id".into()))?;

    // With `--wait` the terminal pipeline is the result, exactly like
    // `ci run --wait`: printing the dispatch document first would put two JSON
    // documents on stdout.
    if wait {
        eprintln!(
            "Triggered workflow {} as pipeline {id}; waiting",
            workflow.id
        );
        return super::ci::wait_for_pipeline(ctx, cli, repo, id, timeout).await;
    }
    if cli.structured() {
        show(cli, &dispatched);
    } else {
        output::line!(
            "Triggered workflow {} as pipeline {id} on {}.",
            workflow.id,
            dispatched["ref_name"]
                .as_str()
                .unwrap_or("the default branch")
        );
    }
    Ok(())
}

/// Refuse a value the declared type cannot hold, before the request.
fn check_input_value(
    workflow_id: &str,
    input: &ifg_client::WorkflowInput,
    value: &str,
) -> Result<(), AppError> {
    if value.contains('\0') {
        return Err(AppError::Usage(format!(
            "input '{}' contains a NUL byte",
            input.name
        )));
    }
    match input.kind.as_str() {
        "boolean" if value != "true" && value != "false" => Err(AppError::Usage(format!(
            "input '{}' of workflow '{workflow_id}' expects true or false",
            input.name
        ))),
        "choice" if !input.options.iter().any(|option| option == value) => {
            Err(AppError::Usage(format!(
                "input '{}' of workflow '{workflow_id}' must be one of [{}]",
                input.name,
                input.options.join(", ")
            )))
        }
        "string" | "boolean" | "choice" => Ok(()),
        _ => Err(AppError::Usage(format!(
            "unsupported type for workflow input '{}'",
            input.name
        ))),
    }
}

async fn set_enabled(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    selector: &str,
    enabled: bool,
    if_changed: bool,
) -> Result<(), AppError> {
    // Read first: the write needs the current version, and the confirmation
    // prompt (already answered above) should name the resolved id.
    let workflow = resolve_selector(ctx, repo, selector, None).await?;
    if workflow.enabled == enabled {
        let word = if enabled { "enabled" } else { "disabled" };
        if if_changed {
            if cli.structured() {
                show(
                    cli,
                    &serde_json::json!({
                        "id": workflow.id,
                        "enabled": workflow.enabled,
                        "version": workflow.version,
                        "changed": false,
                    }),
                );
            } else {
                output::line!("Workflow {} is already {word}.", workflow.id);
            }
            return Ok(());
        }
        return Err(AppError::Other(format!(
            "workflow '{}' is already {word}; pass --if-changed to make this a no-op",
            workflow.id
        )));
    }

    let workflows = ctx.client.workflows(&repo.owner, &repo.name);
    let version = Some(workflow.version);
    let state = if enabled {
        workflows.enable(&workflow.id, version).await
    } else {
        workflows.disable(&workflow.id, version).await
    }
    .map_err(|error| match error.status() {
        // The state moved under us: the caller must re-read rather than
        // assume their intent won.
        Some(409) => AppError::Other(format!(
            "workflow '{}' changed while updating; run the command again",
            workflow.id
        )),
        _ => AppError::Client(error),
    })?;

    if cli.structured() {
        show(
            cli,
            &serde_json::json!({
                "id": state.id,
                "enabled": state.enabled,
                "version": state.version,
                "changed": state.changed,
            }),
        );
    } else {
        let word = if state.enabled { "enabled" } else { "disabled" };
        output::line!("Workflow {} is now {word}.", state.id);
    }
    Ok(())
}

/// Resolve a selector to one definition, refusing an ambiguous name.
pub(crate) async fn resolve_selector(
    ctx: &CommandContext,
    repo: &RepoContext,
    selector: &str,
    git_ref: Option<&str>,
) -> Result<Workflow, AppError> {
    resolve_selector_with_commit(ctx, repo, selector, git_ref)
        .await
        .map(|(workflow, _)| workflow)
}

/// Resolve a selector and return the commit SHA the definitions were read
/// from, so callers that also read a blob can pin it to the same commit.
pub(crate) async fn resolve_selector_with_commit(
    ctx: &CommandContext,
    repo: &RepoContext,
    selector: &str,
    git_ref: Option<&str>,
) -> Result<(Workflow, String), AppError> {
    let workflows = ctx.client.workflows(&repo.owner, &repo.name);
    let listed = workflows
        .list(git_ref)
        .await
        .map_err(|error| workflow_not_found(error, repo))?;

    // An exact id wins outright: it is unique by construction.
    if let Some(found) = listed.workflows.iter().find(|item| item.id == selector) {
        return Ok((found.clone(), listed.commit_sha));
    }
    let normalised = selector.trim_start_matches("./").trim_end_matches('/');
    let by_path: Vec<&Workflow> = listed
        .workflows
        .iter()
        .filter(|item| item.path.trim_start_matches("./").trim_end_matches('/') == normalised)
        .collect();
    if by_path.len() == 1 {
        return Ok((by_path[0].clone(), listed.commit_sha));
    }
    let by_name: Vec<&Workflow> = listed
        .workflows
        .iter()
        .filter(|item| item.name == selector)
        .collect();
    match by_name.len() {
        1 => Ok((by_name[0].clone(), listed.commit_sha)),
        0 => {
            let ids: Vec<&str> = listed
                .workflows
                .iter()
                .map(|item| item.id.as_str())
                .collect();
            Err(AppError::NotFound(if ids.is_empty() {
                format!(
                    "{repo} declares no workflows (looked for .gitea/workflows/*.yml and .ironforge-ci.yml)"
                )
            } else {
                format!(
                    "no workflow '{selector}' in {repo}; declared: {}",
                    ids.join(", ")
                )
            }))
        }
        _ => {
            // Never pick one: the caller must say which.
            let ids: Vec<&str> = by_name.iter().map(|item| item.id.as_str()).collect();
            Err(AppError::Usage(format!(
                "workflow name '{selector}' is ambiguous in {repo}; pass the id instead: {}",
                ids.join(", ")
            )))
        }
    }
}

fn short_sha(sha: &str) -> String {
    sha.chars().take(8).collect()
}
