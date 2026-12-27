//! `ifg issue …` (design doc §4.3).

mod artifact;
mod close;
mod lifecycle;

use ifg_client::{
    CreateIssueOptions, DevelopIssueOptions, IssueListFilter, TransferIssueOptions,
    UpdateIssueOptions,
};
use serde_json::{json, Map, Value};

use super::{bootstrap, discussion, recovery};
use crate::cli::{Cli, IssueCommand, IssueTemplateCommand};
use crate::context::{resolve_repo, RepoContext};
use crate::error::AppError;
use crate::output;

const DEFAULT_LIMIT: u64 = 30;

pub async fn run(command: &IssueCommand, cli: &Cli) -> Result<(), AppError> {
    let ctx = bootstrap(cli)?;
    if let IssueCommand::Status { org } = command {
        return crate::cmd::dashboard::run_sections(
            &ctx,
            cli,
            crate::cmd::dashboard::ISSUE_SECTIONS,
            org.clone(),
            true,
        )
        .await;
    }
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    match command {
        IssueCommand::Artifact { command } => artifact::run(&ctx, cli, &repo, command).await,
        IssueCommand::Template { command } => template_command(&ctx, cli, &repo, command).await,
        IssueCommand::Relation { number, command } => {
            super::issue_relation::run(&ctx, cli, &repo, *number, command.as_ref()).await
        }
        IssueCommand::Status { .. } => unreachable!("handled before repository resolution"),
        IssueCommand::Deleted { limit } => lifecycle::list(&ctx, cli, &repo, *limit).await,
        IssueCommand::Delete { number, yes } => {
            lifecycle::set(&ctx, cli, &repo, *number, *yes, true).await
        }
        IssueCommand::Restore { number, yes } => {
            lifecycle::set(&ctx, cli, &repo, *number, *yes, false).await
        }
        IssueCommand::List {
            issue_type,
            state,
            label,
            assignee,
            author,
            milestone,
            search,
            query,
            mention,
            limit,
        } => {
            if query.is_some() || mention.is_some() {
                let state = state
                    .as_deref()
                    .or_else(|| query.is_none().then_some("open"));
                let filters: Vec<_> = [
                    ("query", query.as_deref()),
                    ("mention", mention.as_deref()),
                    ("state", state),
                    ("labels", label.as_deref()),
                    ("assignee", assignee.as_deref()),
                    ("author", author.as_deref()),
                    ("milestone", milestone.as_deref()),
                    ("issue_type", issue_type.as_deref()),
                ]
                .into_iter()
                .filter_map(|(key, value)| value.map(|value| (key, value)))
                .collect();
                let items = super::list_query::collect(
                    &ctx,
                    &repo,
                    false,
                    limit.unwrap_or(DEFAULT_LIMIT),
                    &filters,
                )
                .await?;
                if cli.structured() {
                    match &cli.template {
                        Some(template) => output::print_template(&items, template),
                        None => output::print_json(&Value::Array(items)),
                    }
                    return Ok(());
                }
                let issues: Vec<ifg_client::Issue> = items
                    .into_iter()
                    .map(serde_json::from_value)
                    .collect::<Result<_, _>>()
                    .map_err(|error| AppError::Other(format!("could not decode issue: {error}")))?;
                return print_list(&repo, state.unwrap_or("matching"), &issues);
            }
            list(
                &ctx,
                cli,
                &repo,
                state.clone().unwrap_or_else(|| "open".into()),
                label.clone(),
                assignee.clone(),
                author.clone(),
                milestone.clone(),
                search.clone(),
                issue_type.clone(),
                *limit,
            )
            .await
        }
        IssueCommand::View {
            number,
            comments,
            web,
            projects,
        } => {
            if *web {
                return crate::web::open(&crate::web::issue_url(&ctx.host.url, &repo, *number));
            }
            view(&ctx, cli, &repo, *number, *comments, *projects).await
        }
        IssueCommand::Create {
            output_template: _,
            issue_type,
            recover,
            title,
            body,
            body_file,
            label,
            assignee,
            milestone,
            editor,
            issue_template,
            attachments,
            parent,
            child,
            blocked_by,
            blocks,
            projects,
        } => {
            if let Some(selection) = recover {
                return recovery::recover_create(
                    &ctx,
                    cli,
                    &repo,
                    recovery::Operation::IssueCreate,
                    selection,
                    recovery::CreateInput {
                        title: title.as_deref(),
                        body: body.as_deref(),
                        body_file: body_file.as_deref(),
                        ..Default::default()
                    },
                )
                .await;
            }
            create(
                &ctx,
                cli,
                &repo,
                CreateArgs {
                    issue_type: issue_type.clone(),
                    title: title.clone(),
                    body: body.clone(),
                    body_file: body_file.clone(),
                    labels: label.clone(),
                    assignees: assignee.clone(),
                    milestone: milestone.clone(),
                    editor: *editor,
                    issue_template: issue_template.clone(),
                    attachments: attachments.clone(),
                    parent: *parent,
                    children: child.clone(),
                    blocked_by: blocked_by.clone(),
                    blocks: blocks.clone(),
                    projects: projects.clone(),
                },
            )
            .await
        }
        IssueCommand::Comment {
            number,
            body,
            body_file,
            editor,
            edit_last,
            delete_last,
            create_if_none,
            attachments,
            yes,
        } => {
            let body = if *editor {
                Some(super::edit_comment_body()?)
            } else {
                body.clone()
            };
            comment(
                &ctx,
                cli,
                &repo,
                *number,
                body,
                body_file.clone(),
                *edit_last,
                *delete_last,
                *create_if_none,
                attachments.clone(),
                *yes,
            )
            .await
        }
        IssueCommand::Close {
            number,
            comment,
            reason,
            duplicate_of,
        } => {
            if comment.is_none() && reason.is_none() && duplicate_of.is_none() {
                set_state(&ctx, cli, &repo, *number, "closed").await
            } else {
                close::run(
                    &ctx,
                    cli,
                    &repo,
                    *number,
                    comment.as_deref(),
                    reason.as_deref(),
                    duplicate_of.as_deref(),
                )
                .await
            }
        }
        IssueCommand::Reopen { number, comment } => {
            if let Some(comment) = comment {
                discussion::reopen(&ctx, cli, &repo, "issues", *number, comment).await
            } else {
                set_state(&ctx, cli, &repo, *number, "open").await
            }
        }
        IssueCommand::Edit {
            issue_type,
            clear_type,
            numbers,
            attachments,
            add_project,
            remove_project,
            expected_object_id,
            title,
            body,
            body_file,
            label,
            add_label,
            remove_label,
            clear_labels,
            assignee,
            add_assignee,
            remove_assignee,
            clear_assignees,
            milestone,
            remove_milestone,
            parent,
            remove_parent,
            add_child,
            remove_child,
            add_blocked_by,
            remove_blocked_by,
            add_blocks,
            remove_blocks,
            dry_run,
        } => {
            if !attachments.is_empty() && numbers.len() != 1 {
                return Err(AppError::Usage(
                    "--attach requires exactly one issue".into(),
                ));
            }
            let spec = EditSpec {
                issue_type: issue_type
                    .clone()
                    .map(Some)
                    .or_else(|| clear_type.then_some(None)),
                numbers: numbers.clone(),
                attachments: attachments.clone(),
                add_project: add_project.clone(),
                remove_project: remove_project.clone(),
                expected_object_id: *expected_object_id,
                title: title.clone(),
                body: match body_file {
                    Some(file) => {
                        Some(super::strip_bom(&super::read_input(file, "issue body")?).to_string())
                    }
                    None => body.clone(),
                },
                label: label.clone(),
                add_label: add_label.clone(),
                remove_label: remove_label.clone(),
                clear_labels: *clear_labels,
                assignee: assignee.clone(),
                add_assignee: add_assignee.clone(),
                remove_assignee: remove_assignee.clone(),
                clear_assignees: *clear_assignees,
                milestone: milestone.clone(),
                remove_milestone: *remove_milestone,
                parent: *parent,
                remove_parent: *remove_parent,
                add_child: add_child.clone(),
                remove_child: remove_child.clone(),
                add_blocked_by: add_blocked_by.clone(),
                remove_blocked_by: remove_blocked_by.clone(),
                add_blocks: add_blocks.clone(),
                remove_blocks: remove_blocks.clone(),
                dry_run: *dry_run,
            };
            edit(&ctx, cli, &repo, spec).await
        }
        IssueCommand::Pin { number } => flag(&ctx, cli, &repo, *number, FlagAction::Pin).await,
        IssueCommand::Unpin { number } => flag(&ctx, cli, &repo, *number, FlagAction::Unpin).await,
        IssueCommand::Lock { number, reason } => {
            if let Some(reason) = reason {
                discussion::lock(&ctx, cli, &repo, "issues", *number, reason).await
            } else {
                flag(&ctx, cli, &repo, *number, FlagAction::Lock).await
            }
        }
        IssueCommand::Unlock { number } => {
            flag(&ctx, cli, &repo, *number, FlagAction::Unlock).await
        }
        IssueCommand::Transfer {
            number,
            target,
            yes,
        } => transfer(&ctx, cli, &repo, *number, target, *yes).await,
        IssueCommand::Develop {
            number,
            base,
            name,
            list: list_branches,
            checkout,
            worktree,
        } => {
            develop(
                &ctx,
                cli,
                &repo,
                *number,
                base.clone(),
                name.clone(),
                *list_branches,
                *checkout,
                worktree.clone(),
            )
            .await
        }
        IssueCommand::Attachment { command } => {
            crate::cmd::attachment::run(
                &ctx,
                cli,
                &repo,
                ifg_client::AttachmentTarget::Issue,
                command,
            )
            .await
        }
    }
}

/// Rewrite a 404 on a newer endpoint so an older server is named explicitly
/// while keeping the not-found exit code.
fn endpoint_error(operation: &str, error: ifg_client::Error) -> AppError {
    if error.is_not_found() {
        AppError::NotFound(format!(
            "{operation}: not found, or the server does not support this operation \
             (HTTP 404; upgrade IronForge if the repository and issue exist): {error}"
        ))
    } else {
        AppError::Client(error)
    }
}

fn comment_endpoint_error(operation: &str, error: ifg_client::Error) -> AppError {
    if error.is_not_found() {
        AppError::NotFound(format!(
            "{operation}: comment not found, or the server does not support this operation \
             (HTTP 404; upgrade IronForge if the comment exists): {error}"
        ))
    } else {
        AppError::Client(error)
    }
}

fn parse_issue_label_names(value: &Value) -> Vec<String> {
    match &value["labels"] {
        Value::String(raw) => serde_json::from_str(raw).unwrap_or_default(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

fn sorted_names(value: &Value) -> Vec<String> {
    let mut names: Vec<String> = value["assignees"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn print_value(cli: &Cli, value: &Value) {
    match &cli.template {
        Some(template) => output::print_template(std::slice::from_ref(value), template),
        None => output::print_json(value),
    }
}

fn filter_of(
    state: &str,
    label: &Option<String>,
    assignee: &Option<String>,
    author: &Option<String>,
    milestone: Option<String>,
    search: &Option<String>,
) -> IssueListFilter {
    IssueListFilter {
        state: if state == "all" {
            None
        } else {
            Some(state.to_string())
        },
        labels: label.clone(),
        assignee: assignee.clone(),
        author: author.clone(),
        milestone,
        q: search.clone(),
        issue_type: None,
    }
}

async fn resolve_milestone_filter(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    milestone: &Option<String>,
) -> Result<Option<String>, AppError> {
    let Some(raw) = milestone
        .as_deref()
        .map(str::trim)
        .filter(|raw| !raw.is_empty())
    else {
        return Ok(None);
    };
    if raw == "none" || raw == "*" {
        return Ok(Some(raw.to_string()));
    }
    let milestones = ctx
        .client
        .milestones(&repo.owner, &repo.name)
        .list()
        .collect()
        .await?;
    if let Some(found) = milestones.iter().find(|item| item.title == raw) {
        return Ok(Some(found.id.to_string()));
    }
    if raw.parse::<i64>().is_ok() {
        return Ok(Some(raw.to_string()));
    }
    Err(AppError::Usage(format!(
        "no milestone '{raw}'; run `ifg milestone list -R {repo}`"
    )))
}

async fn template_command(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    command: &IssueTemplateCommand,
) -> Result<(), AppError> {
    match command {
        IssueTemplateCommand::List => {
            let issues = ctx.client.issues(&repo.owner, &repo.name);
            let value = issues
                .templates_raw()
                .await
                .map_err(|error| endpoint_error("issue template list", error))?;
            let templates = value.as_array().ok_or_else(|| {
                AppError::Other("invalid issue template response: expected an array".into())
            })?;
            if cli.structured() {
                match &cli.template {
                    Some(template) => output::print_template(templates, template),
                    None => output::print_json(&value),
                }
                return Ok(());
            }
            if templates.is_empty() {
                output::line!("No issue templates in {repo}.");
                return Ok(());
            }
            let rows: Vec<Vec<String>> = templates
                .iter()
                .map(|item| {
                    let labels = item["labels"]
                        .as_array()
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(|value| value.as_str())
                                .collect::<Vec<_>>()
                                .join(",")
                        })
                        .unwrap_or_default();
                    let assignees = item["assignees"]
                        .as_array()
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(|value| value.as_str())
                                .collect::<Vec<_>>()
                                .join(",")
                        })
                        .unwrap_or_default();
                    vec![
                        output::sanitize(item["name"].as_str().unwrap_or("")),
                        output::sanitize(item["title"].as_str().unwrap_or("")),
                        output::sanitize(&labels),
                        output::sanitize(&assignees),
                        output::sanitize(item["file_name"].as_str().unwrap_or("")),
                    ]
                })
                .collect();
            output::print_table(&["NAME", "TITLE", "LABELS", "ASSIGNEES", "FILE"], &rows);
            Ok(())
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn list(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    state: String,
    label: Option<String>,
    assignee: Option<String>,
    author: Option<String>,
    milestone: Option<String>,
    search: Option<String>,
    issue_type: Option<String>,
    limit: Option<u64>,
) -> Result<(), AppError> {
    let assignee = match assignee {
        Some(raw) => Some(crate::cmd::resolve_username(ctx, &raw).await?),
        None => None,
    };
    let author = match author {
        Some(raw) => Some(crate::cmd::resolve_username(ctx, &raw).await?),
        None => None,
    };
    let milestone = resolve_milestone_filter(ctx, repo, &milestone).await?;
    if issue_type.is_some() {
        require_issue_capabilities(ctx, repo, false, true).await?;
    }
    let mut filter = filter_of(&state, &label, &assignee, &author, milestone, &search);
    filter.issue_type = issue_type;
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    if cli.structured() {
        let items: Vec<Value> = ctx
            .client
            .issues(&repo.owner, &repo.name)
            .list_raw(&filter)
            .limit(limit)
            .collect()
            .await?;
        match &cli.template {
            Some(template) => output::print_template(&items, template),
            None => output::print_json(&Value::Array(items)),
        }
        return Ok(());
    }

    let issues = ctx
        .client
        .issues(&repo.owner, &repo.name)
        .list(&filter)
        .limit(limit)
        .collect()
        .await?;
    print_list(repo, &state, &issues)
}

fn print_list(
    repo: &RepoContext,
    state: &str,
    issues: &[ifg_client::Issue],
) -> Result<(), AppError> {
    let rows: Vec<Vec<String>> = issues
        .iter()
        .map(|issue| {
            vec![
                format!("#{}", issue.number),
                issue.state.clone(),
                issue.issue_type.clone().unwrap_or_else(|| "—".into()),
                issue.title.clone(),
                issue.label_list().join(","),
                issue.author.clone().unwrap_or_else(|| "—".into()),
                short_date(issue.updated_at.as_deref()),
            ]
        })
        .collect();
    if rows.is_empty() {
        output::line!("No {state} issues in {repo}.");
        return Ok(());
    }
    output::print_table(
        &["#", "STATE", "TYPE", "TITLE", "LABELS", "AUTHOR", "UPDATED"],
        &rows,
    );
    Ok(())
}

async fn view(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    number: i64,
    comments: bool,
    projects: bool,
) -> Result<(), AppError> {
    let issues = ctx.client.issues(&repo.owner, &repo.name);
    if cli.structured() {
        let mut value = issues.get_raw(number).await?;
        if projects {
            let id = value["id"]
                .as_i64()
                .ok_or_else(|| AppError::Other("issue response lacks stable ID".into()))?;
            value["projects"] = super::projects::memberships(ctx, "issue", id).await?;
        }
        // `--comments` used to be honoured only by the table renderer: the
        // machine modes returned before fetching them.
        if comments {
            value["comments"] = issues.comments_raw(number).await?;
        }
        match &cli.template {
            Some(template) => output::print_template(std::slice::from_ref(&value), template),
            None => output::print_json(&value),
        }
        return Ok(());
    }
    let issue = issues.get(number).await?;
    let memberships = if projects {
        Some(super::projects::memberships(ctx, "issue", issue.id).await?)
    } else {
        None
    };
    let rows = vec![
        vec!["title".into(), issue.title.clone()],
        vec!["state".into(), issue.state.clone()],
        vec![
            "type".into(),
            issue.issue_type.clone().unwrap_or_else(|| "—".into()),
        ],
        vec![
            "author".into(),
            issue.author.clone().unwrap_or_else(|| "—".into()),
        ],
        vec!["labels".into(), issue.label_list().join(", ")],
        vec!["assignees".into(), issue.assignees.join(", ")],
        vec![
            "milestone".into(),
            issue.milestone_title.clone().unwrap_or_else(|| "—".into()),
        ],
        vec!["pinned".into(), yes_no(issue.is_pinned)],
        vec![
            "locked".into(),
            issue
                .lock_reason
                .as_ref()
                .map(|reason| format!("yes ({reason})"))
                .unwrap_or_else(|| yes_no(issue.is_locked)),
        ],
        vec!["created".into(), short_date(issue.created_at.as_deref())],
        vec!["body".into(), issue.body.clone().unwrap_or_default()],
    ];
    let rows = if let Some(number) = issue.original_number {
        let mut rows = rows;
        rows.push(vec![
            "transferred from".into(),
            format!(
                "#{number} (repository {})",
                issue.original_repo_id.unwrap_or_default()
            ),
        ]);
        rows
    } else {
        rows
    };
    output::print_table(&["FIELD", "VALUE"], &rows);
    if let Some(memberships) = memberships {
        output::print_json(&memberships);
    }

    if comments {
        let list = issues.comments(number).await?;
        if list.is_empty() {
            output::line!("No comments.");
        }
        for comment in list {
            let author = output::sanitize(&comment.author.unwrap_or_else(|| "—".into()));
            let body = output::sanitize(&comment.body);
            output::line!(
                "\n{author} at {}: {body}",
                short_date(comment.created_at.as_deref())
            );
        }
    }
    Ok(())
}

struct CreateArgs {
    issue_type: Option<String>,
    title: Option<String>,
    body: Option<String>,
    body_file: Option<String>,
    labels: Vec<String>,
    assignees: Vec<String>,
    milestone: Option<String>,
    editor: bool,
    issue_template: Option<String>,
    attachments: Vec<String>,
    parent: Option<i64>,
    children: Vec<i64>,
    blocked_by: Vec<i64>,
    blocks: Vec<i64>,
    projects: Vec<String>,
}

fn duplicate_relation(kind: &str, numbers: &[i64]) -> Result<(), AppError> {
    let mut seen = std::collections::BTreeSet::new();
    for number in numbers {
        if !seen.insert(*number) {
            return Err(AppError::Usage(format!("duplicate {kind} issue #{number}")));
        }
    }
    Ok(())
}

fn validate_create_relations(
    parent: Option<i64>,
    children: &[i64],
    blocks: &[i64],
    blocked_by: &[i64],
) -> Result<(), AppError> {
    duplicate_relation("child", children)?;
    duplicate_relation("blocks", blocks)?;
    duplicate_relation("blocked-by", blocked_by)?;
    if let Some(parent) = parent {
        if children.contains(&parent) {
            return Err(AppError::Usage(format!(
                "issue #{parent} cannot be both the parent and a child of the same issue"
            )));
        }
    }
    if let Some(common) = blocks.iter().find(|number| blocked_by.contains(number)) {
        return Err(AppError::Usage(format!(
            "issue #{common} cannot both block and be blocked by the same issue"
        )));
    }
    Ok(())
}

/// Expand `@me` to the authenticated username. The shared context caches the
/// current user, so several lists in one invocation still make one request.
async fn expand_me(
    ctx: &super::CommandContext,
    values: &[String],
) -> Result<Vec<String>, AppError> {
    let mut out = Vec::with_capacity(values.len());
    for value in values {
        out.push(crate::cmd::resolve_username(ctx, value).await?);
    }
    Ok(out)
}

/// Validate a username list: no empty names and no duplicates after `@me`
/// expansion. This catches duplicate names before any network write.
async fn resolve_unique_usernames(
    ctx: &super::CommandContext,
    values: &[String],
) -> Result<Vec<String>, AppError> {
    let names = expand_me(ctx, values).await?;
    let mut seen = std::collections::BTreeSet::new();
    for name in &names {
        if !seen.insert(name.clone()) {
            return Err(AppError::Usage(format!("duplicate assignee '{name}'")));
        }
    }
    Ok(names)
}

/// Resolve a milestone by title (or numeric id) within `repo`. Removes the
/// ambiguity of a cross-repository numeric id: only milestones listed for
/// this repository are accepted.
async fn resolve_milestone_id(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    raw: &str,
) -> Result<i64, AppError> {
    let title = raw.trim();
    if title.is_empty() {
        return Err(AppError::Usage("milestone title cannot be empty".into()));
    }
    let milestones = ctx
        .client
        .milestones(&repo.owner, &repo.name)
        .list()
        .collect()
        .await?;
    if let Some(found) = milestones.iter().find(|item| item.title == title) {
        return Ok(found.id);
    }
    if let Ok(id) = title.parse::<i64>() {
        if let Some(found) = milestones.iter().find(|item| item.id == id) {
            return Ok(found.id);
        }
    }
    Err(AppError::Usage(format!(
        "no milestone '{title}' in {repo}; run `ifg milestone list -R {repo}`"
    )))
}

fn string_list(value: &Value, key: &str) -> Vec<String> {
    value[key]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Load a named issue template from the repository. Markdown templates fill
/// title, body, labels and assignees; interactive form templates can only be
/// used when they also carry static content (or the caller supplied a body).
async fn select_issue_template(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    name: &str,
) -> Result<Value, AppError> {
    let wanted = name.trim();
    if wanted.is_empty() {
        return Err(AppError::Usage(
            "issue template name cannot be empty".into(),
        ));
    }
    let value = ctx
        .client
        .issues(&repo.owner, &repo.name)
        .templates_raw()
        .await
        .map_err(|error| endpoint_error("issue template list", error))?;
    let templates = value.as_array().ok_or_else(|| {
        AppError::Other("invalid issue template response: expected an array".into())
    })?;
    let mut matching = templates.iter().filter(|item| {
        item["name"].as_str() == Some(wanted)
            || item["file_name"]
                .as_str()
                .is_some_and(|file| file == wanted || file.rsplit('/').next() == Some(wanted))
    });
    if let Some(found) = matching.next() {
        if matching.next().is_some() {
            return Err(AppError::Usage(format!(
                "ambiguous issue template '{wanted}'; pass the full repository path from `ifg issue template list --json`"
            )));
        }
        return Ok(found.clone());
    }
    let names: Vec<String> = templates
        .iter()
        .filter_map(|item| {
            item["name"]
                .as_str()
                .or_else(|| item["file_name"].as_str())
                .map(str::to_string)
        })
        .collect();
    let available = if names.is_empty() {
        "none".to_string()
    } else {
        names.join(", ")
    };
    Err(AppError::NotFound(format!(
        "no issue template '{wanted}' in {repo}; available: {available}"
    )))
}

/// Apply a selected template to the caller's explicit values. Explicit flags
/// always win; template values fill what was not passed.
type TemplateFields = (Option<String>, Option<String>, Vec<String>, Vec<String>);

fn apply_issue_template(
    template: &Value,
    title: Option<String>,
    body: Option<String>,
    labels: Vec<String>,
    assignees: Vec<String>,
) -> Result<TemplateFields, AppError> {
    let template_name = template["name"].as_str().unwrap_or("template");
    let template_title = template["title"]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let template_body = template["content"]
        .as_str()
        .map(str::to_string)
        .filter(|value| !value.is_empty());
    let is_form = template.get("form").is_some_and(|value| !value.is_null());
    let title = title.or(template_title);
    let body = match (body, template_body) {
        (Some(body), _) => Some(body),
        (None, Some(content)) => Some(content),
        (None, None) if is_form => {
            return Err(AppError::Usage(format!(
                "issue template '{template_name}' is an interactive form with no static body; fill it in the web UI or pass -b/--body-file"
            )))
        }
        (None, None) => None,
    };
    let labels = if labels.is_empty() {
        string_list(template, "labels")
    } else {
        labels
    };
    let assignees = if assignees.is_empty() {
        string_list(template, "assignees")
    } else {
        assignees
    };
    Ok((title, body, labels, assignees))
}

fn recovery_quote(path: &str) -> String {
    if !path.is_empty()
        && path
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '/' | '.' | '_' | '-' | ':'))
    {
        return path.to_string();
    }
    format!("'{}'", path.replace('\'', "'\\''"))
}

// Older servers ignore unknown JSON fields and may silently apply only part
// of a create or edit. Check support before any write, including attachments.
async fn require_issue_capabilities(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    relations: bool,
    issue_type: bool,
) -> Result<Value, AppError> {
    let capabilities = ctx.client.repos().get_raw(&repo.owner, &repo.name).await?;
    if relations && capabilities["supports_issue_relation_writes"] != true {
        return Err(AppError::Other("server does not advertise issue relationship writes. Upgrade IronForge before changing relationships".into()));
    }
    if issue_type && capabilities["supports_issue_type"] != true {
        return Err(AppError::Other("server does not advertise issue types. Upgrade IronForge before using --type or --clear-type".into()));
    }
    Ok(capabilities)
}

async fn create(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    args: CreateArgs,
) -> Result<(), AppError> {
    let CreateArgs {
        issue_type,
        mut title,
        mut body,
        body_file,
        mut labels,
        mut assignees,
        milestone,
        editor,
        issue_template,
        attachments,
        parent,
        children,
        blocked_by,
        blocks,
        projects,
    } = args;
    // ── Local validation before any network access ──
    validate_create_relations(parent, &children, &blocks, &blocked_by)?;
    if editor {
        super::validate_editor()?;
    }
    body = match (body.take(), body_file.as_deref()) {
        (Some(_), Some(_)) => {
            return Err(AppError::Usage(
                "-b and --body-file are mutually exclusive".into(),
            ))
        }
        (Some(body), None) => Some(body),
        (None, Some(file)) => {
            Some(super::strip_bom(&super::read_input(file, "issue body")?).to_string())
        }
        (None, None) => None,
    };
    let uploads = super::attachment::prepare_uploads(&attachments).await?;

    // Template discovery/selection is read-only and happens before identity or
    // milestone lookups so a bad name fails without writing anything.
    if let Some(name) = issue_template.as_deref() {
        let template = select_issue_template(ctx, repo, name).await?;
        let (next_title, next_body, next_labels, next_assignees) =
            apply_issue_template(&template, title, body, labels, assignees)?;
        title = next_title;
        body = next_body;
        labels = next_labels;
        assignees = next_assignees;
    }

    // `--editor` replaces -t/-b: the file is the single source of truth.
    let (title, body) = if editor {
        let (composed_title, composed_body) = super::compose_in_editor(
            title.as_deref().unwrap_or(""),
            body.as_deref().unwrap_or(""),
        )?;
        (Some(composed_title), Some(composed_body))
    } else {
        (title, body)
    };
    let title = title.ok_or_else(|| AppError::Usage("issue title required (-t)".into()))?;
    // Validate duplicate assignee names locally before any network write.
    let assignees = if assignees.is_empty() {
        None
    } else {
        Some(resolve_unique_usernames(ctx, &assignees).await?)
    };
    let milestone_id = match milestone {
        Some(raw) => Some(resolve_milestone_id(ctx, repo, &raw).await?),
        None => None,
    };
    let relations =
        parent.is_some() || !children.is_empty() || !blocks.is_empty() || !blocked_by.is_empty();
    let capabilities = if relations || issue_type.is_some() {
        Some(require_issue_capabilities(ctx, repo, relations, issue_type.is_some()).await?)
    } else {
        None
    };
    let plan = if projects.is_empty() {
        None
    } else {
        Some(super::project_links::preflight(ctx, &projects, &[], "issue", None).await?)
    };
    let options = CreateIssueOptions {
        issue_type,
        title,
        body,
        labels: (!labels.is_empty()).then_some(labels),
        assignees,
        milestone_id,
        parent,
        children: (!children.is_empty()).then_some(children),
        blocks: (!blocks.is_empty()).then_some(blocks),
        blocked_by: (!blocked_by.is_empty()).then_some(blocked_by),
    };
    if cli.idempotency.is_none() {
        let operation = recovery::Operation::IssueCreate;
        let scope = match capabilities {
            Some(value) => recovery::Scope::from_repository(ctx, operation, &value)?,
            None => recovery::Scope::resolve(ctx, repo, operation).await?,
        };
        if let Some(scope) = scope {
            let request = serde_json::to_value(&options)
                .map_err(|_| AppError::Other("cannot serialize issue creation input".into()))?;
            let follow_ups = recovery::FollowUps {
                projects: plan
                    .as_ref()
                    .map(|plan| plan.recovery_targets())
                    .unwrap_or_default(),
                uploads: recovery::Upload::prepare(&uploads).await?,
                ..Default::default()
            };
            return recovery::begin_create(
                ctx,
                cli,
                repo,
                scope,
                request,
                body_file.as_deref(),
                follow_ups,
            )
            .await;
        }
    }
    let issues = ctx.client.issues(&repo.owner, &repo.name);
    if uploads.is_empty() {
        if let Some(plan) = plan {
            let value = issues.create_raw(&options).await?;
            let number = value["number"].as_i64().ok_or_else(|| {
                AppError::Other(
                    "issue created but response lacks number; project links not attempted".into(),
                )
            })?;
            let id = value["id"].as_i64().ok_or_else(|| AppError::Other(format!("issue #{number} created but response lacks stable ID; project links not attempted")))?;
            super::project_links::apply(repo, "issue", number, id, plan)
                .await
                .map_err(|error| {
                    AppError::Other(format!("issue #{number} was created; {error}"))
                })?;
            if cli.structured() {
                match &cli.template {
                    Some(template) => {
                        output::print_template(std::slice::from_ref(&value), template)
                    }
                    None => output::print_json(&value),
                }
            } else {
                output::line!(
                    "Created {repo}#{number}: {}",
                    output::sanitize(value["title"].as_str().unwrap_or(""))
                );
            }
            return Ok(());
        }
        if cli.structured() {
            let value = issues.create_raw(&options).await?;
            match &cli.template {
                Some(template) => output::print_template(std::slice::from_ref(&value), template),
                None => output::print_json(&value),
            }
            return Ok(());
        }
        let issue = issues.create(&options).await?;
        output::line!("Created {repo}#{}: {}", issue.number, issue.title);
        return Ok(());
    }

    // Multi-step write: create the issue once, then upload each attachment.
    // The issue response is kept even when a later upload fails; every step is
    // reported as completed or incomplete.
    let issue_value = issues.create_raw(&options).await?;
    let number = issue_value["number"].as_i64().ok_or_else(|| {
        AppError::Other("created issue response lacks number; cannot attach files".into())
    })?;
    let linked_projects = plan.as_ref().map(|plan| plan.add_ids()).unwrap_or_default();
    if let Some(plan) = plan {
        let id = issue_value["id"].as_i64().ok_or_else(|| AppError::Other(format!("issue #{number} created but response lacks stable ID; project links and attachments not attempted")))?;
        if let Err(error) = super::project_links::apply(repo, "issue", number, id, plan).await {
            let repo_arg = recovery_quote(&output::sanitize(&repo.to_string()));
            let retry = uploads
                .iter()
                .map(|upload| {
                    format!(
                        "ifg -R {repo_arg} issue attachment upload {number} {}",
                        recovery_quote(&upload.path.display().to_string())
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            return Err(AppError::Other(format!("{error}; issue #{number} was created; attachments were not attempted; retry attachments: {retry}")));
        }
    }
    let assets = ctx.client.attachments(&repo.owner, &repo.name);
    let mut success_values: Vec<Value> = Vec::new();
    let mut completed: Vec<String> = vec!["issue".into()];
    completed.extend(linked_projects.iter().map(|id| format!("project:{id}")));
    let mut incomplete: Vec<Value> = Vec::new();
    for upload in &uploads {
        match assets
            .upload_file_raw(
                ifg_client::AttachmentTarget::Issue,
                number,
                &upload.path,
                &upload.filename,
                upload.content_type,
            )
            .await
        {
            Ok(value) => {
                success_values.push(value);
                completed.push(format!("attachment:{}", upload.filename));
            }
            Err(error) => {
                let error = AppError::Client(error);
                incomplete.push(json!({
                    "file": upload.path.display().to_string(),
                    "name": upload.filename,
                    "error": item_error(&error),
                }));
            }
        }
    }
    let repo_arg = recovery_quote(&output::sanitize(&repo.to_string()));
    let recovery: Vec<String> = incomplete
        .iter()
        .map(|item| {
            format!(
                "ifg -R {repo_arg} issue attachment upload {number} {}",
                recovery_quote(item["file"].as_str().unwrap_or(""))
            )
        })
        .collect();
    let failed = incomplete.len();
    let report = json!({
        "ok": incomplete.is_empty(),
        "issue": issue_value,
        "attachments": success_values,
        "completed": completed,
        "incomplete": incomplete,
        "partial": !incomplete.is_empty(),
        "recovery": recovery,
    });
    if cli.structured() {
        match &cli.template {
            Some(template) => output::print_template(std::slice::from_ref(&report), template),
            None => output::print_json(&report),
        }
    } else {
        output::line!(
            "Created {repo}#{number}: {}",
            report["issue"]["title"].as_str().unwrap_or("")
        );
        if !linked_projects.is_empty() {
            output::line!(
                "Linked project IDs {:?} to stable issue ID {}.",
                linked_projects,
                report["issue"]["id"]
            );
        }
        for item in report["attachments"].as_array().into_iter().flatten() {
            output::line!(
                "Attached {} (id {}, {} bytes, {})",
                output::sanitize(item["name"].as_str().unwrap_or("")),
                item["id"],
                item["size"],
                output::sanitize(item["content_type"].as_str().unwrap_or(""))
            );
        }
        for item in report["incomplete"].as_array().into_iter().flatten() {
            output::line!(
                "Incomplete attachment {}: {}",
                output::sanitize(item["name"].as_str().unwrap_or("")),
                output::sanitize(item["error"]["message"].as_str().unwrap_or("upload failed"))
            );
        }
        for command in report["recovery"].as_array().into_iter().flatten() {
            output::line!(
                "Recover: {}",
                output::sanitize(command.as_str().unwrap_or(""))
            );
        }
    }
    if failed > 0 {
        return Err(AppError::Other(format!(
            "{failed} of {} attachment(s) failed; the issue and successful attachments were kept",
            uploads.len()
        )));
    }
    Ok(())
}

/// Locate the current user's latest comment on an issue by `author_id`.
/// Comments from other users after it are never considered. Returns `None`
/// when the caller has not commented yet; other failures propagate.
async fn find_own_last_comment(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    number: i64,
) -> Result<(ifg_client::UserProfile, Option<(i64, Value)>), AppError> {
    let me = ctx.current_user().await?.clone();
    let comments = ctx
        .client
        .issues(&repo.owner, &repo.name)
        .comments_raw(number)
        .await?;
    let list = comments
        .as_array()
        .ok_or_else(|| AppError::Other("server returned a non-array comment list".into()))?;
    let own = list
        .iter()
        .rev()
        .find(|comment| comment["author_id"].as_i64() == Some(me.id));
    match own {
        Some(own) => {
            let id = own["id"]
                .as_i64()
                .ok_or_else(|| AppError::Other("comment response lacks id".into()))?;
            Ok((me, Some((id, own.clone()))))
        }
        None => Ok((me, None)),
    }
}

/// Upload already validated files to a comment and report each step. The
/// comment response is kept regardless; partial failures list completed and
/// incomplete items and retry commands, then exit non-zero.
async fn attach_comment_files(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    action: &str,
    human_message: &str,
    comment_value: Value,
    uploads: &[super::attachment::PreparedUpload],
) -> Result<(), AppError> {
    let comment_id = comment_value["id"]
        .as_i64()
        .ok_or_else(|| AppError::Other("comment response lacks id; cannot attach files".into()))?;
    let assets = ctx.client.attachments(&repo.owner, &repo.name);
    let mut success_values: Vec<Value> = Vec::new();
    let mut completed: Vec<String> = vec![format!("comment:{action}")];
    let mut incomplete: Vec<Value> = Vec::new();
    for upload in uploads {
        match assets
            .upload_file_raw(
                ifg_client::AttachmentTarget::IssueComment,
                comment_id,
                &upload.path,
                &upload.filename,
                upload.content_type,
            )
            .await
        {
            Ok(value) => {
                success_values.push(value);
                completed.push(format!("attachment:{}", upload.filename));
            }
            Err(error) => {
                let error = AppError::Client(error);
                incomplete.push(json!({
                    "file": upload.path.display().to_string(),
                    "name": upload.filename,
                    "error": item_error(&error),
                }));
            }
        }
    }
    let recovery: Vec<String> = incomplete
        .iter()
        .map(|item| {
            format!(
                "ifg -R {repo} issue attachment upload {comment_id} {} --comment",
                recovery_quote(item["file"].as_str().unwrap_or(""))
            )
        })
        .collect();
    let failed = incomplete.len();
    let report = json!({
        "ok": incomplete.is_empty(),
        "action": action,
        "comment": comment_value,
        "attachments": success_values,
        "completed": completed,
        "incomplete": incomplete,
        "partial": !incomplete.is_empty(),
        "recovery": recovery,
    });
    if cli.structured() {
        match &cli.template {
            Some(template) => output::print_template(std::slice::from_ref(&report), template),
            None => output::print_json(&report),
        }
    } else {
        output::line!("{human_message}");
        for item in report["attachments"].as_array().into_iter().flatten() {
            output::line!(
                "Attached {} (id {}, {} bytes, {})",
                output::sanitize(item["name"].as_str().unwrap_or("")),
                item["id"],
                item["size"],
                output::sanitize(item["content_type"].as_str().unwrap_or(""))
            );
        }
        for item in report["incomplete"].as_array().into_iter().flatten() {
            output::line!(
                "Incomplete attachment {}: {}",
                output::sanitize(item["name"].as_str().unwrap_or("")),
                output::sanitize(item["error"]["message"].as_str().unwrap_or("upload failed"))
            );
        }
        for command in report["recovery"].as_array().into_iter().flatten() {
            output::line!(
                "Recover: {}",
                output::sanitize(command.as_str().unwrap_or(""))
            );
        }
    }
    if failed > 0 {
        return Err(AppError::Other(format!(
            "{failed} of {} attachment(s) failed; the comment and successful attachments were kept",
            uploads.len()
        )));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn comment(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    number: i64,
    body: Option<String>,
    body_file: Option<String>,
    edit_last: bool,
    delete_last: bool,
    create_if_none: bool,
    attachments: Vec<String>,
    yes: bool,
) -> Result<(), AppError> {
    if edit_last && delete_last {
        return Err(AppError::Usage(
            "--edit-last and --delete-last are mutually exclusive".into(),
        ));
    }
    if create_if_none && !edit_last {
        return Err(AppError::Usage(
            "--create-if-none only applies with --edit-last".into(),
        ));
    }
    if delete_last && (body.is_some() || body_file.is_some()) {
        return Err(AppError::Usage(
            "--delete-last does not take a comment body".into(),
        ));
    }
    let uploads = super::attachment::prepare_uploads(&attachments).await?;
    if delete_last && !uploads.is_empty() {
        return Err(AppError::Usage(
            "--delete-last does not take --attach".into(),
        ));
    }
    let body = match (body, body_file) {
        (Some(_), Some(_)) => {
            return Err(AppError::Usage(
                "-b and --body-file are mutually exclusive".into(),
            ))
        }
        (Some(text), None) => Some(text),
        (None, Some(file)) => {
            Some(super::strip_bom(&super::read_input(&file, "comment body")?).to_string())
        }
        (None, None) => None,
    };
    if edit_last && body.is_none() {
        return Err(AppError::Usage(
            "--edit-last needs a new body via -b or --body-file".into(),
        ));
    }
    if !edit_last && !delete_last && body.is_none() {
        return Err(AppError::Usage(
            "comment body required (-b BODY or --body-file FILE)".into(),
        ));
    }

    let issues = ctx.client.issues(&repo.owner, &repo.name);
    if edit_last {
        let (me, own) = find_own_last_comment(ctx, repo, number).await?;
        let body = body.as_deref().unwrap_or_default();
        let (action, value, human_message, id) = match own {
            Some((id, _)) => {
                let value = issues
                    .update_comment_raw(id, body)
                    .await
                    .map_err(|error| comment_endpoint_error("issue comment --edit-last", error))?;
                (
                    "updated",
                    value,
                    format!("Updated comment {id} on {repo}#{number}."),
                    id,
                )
            }
            None if create_if_none => {
                let value = issues
                    .add_comment_raw(number, body)
                    .await
                    .map_err(|error| {
                        comment_endpoint_error("issue comment --create-if-none", error)
                    })?;
                let id = value["id"]
                    .as_i64()
                    .ok_or_else(|| AppError::Other("created comment response lacks id".into()))?;
                (
                    "created",
                    value,
                    format!("Commented on {repo}#{number} (created; no earlier comment to edit)."),
                    id,
                )
            }
            None => {
                return Err(AppError::NotFound(format!(
                    "no comment by {} on {repo}#{number}",
                    me.username
                )))
            }
        };
        let _ = id;
        if uploads.is_empty() {
            if cli.structured() {
                match &cli.template {
                    Some(template) => {
                        output::print_template(std::slice::from_ref(&value), template)
                    }
                    None => output::print_json(&value),
                }
            } else {
                output::line!("{human_message}");
            }
            return Ok(());
        }
        return attach_comment_files(ctx, cli, repo, action, &human_message, value, &uploads).await;
    }
    if delete_last {
        let (me, own) = find_own_last_comment(ctx, repo, number).await?;
        let Some((id, _)) = own else {
            return Err(AppError::NotFound(format!(
                "no comment by {} on {repo}#{number}",
                me.username
            )));
        };
        if !yes && !super::confirm(&format!("Delete your comment {id} on {repo}#{number}?"))? {
            output::line!("Aborted.");
            return Ok(());
        }
        issues
            .delete_comment(id)
            .await
            .map_err(|error| comment_endpoint_error("issue comment --delete-last", error))?;
        if cli.structured() {
            let value = json!({"deleted": true, "id": id});
            match &cli.template {
                Some(template) => output::print_template(std::slice::from_ref(&value), template),
                None => output::print_json(&value),
            }
        } else {
            output::line!("Deleted comment {id} on {repo}#{number}.");
        }
        return Ok(());
    }

    let body = body.expect("validated body");
    if uploads.is_empty() {
        if cli.structured() {
            let value = issues.add_comment_raw(number, &body).await?;
            match &cli.template {
                Some(template) => output::print_template(std::slice::from_ref(&value), template),
                None => output::print_json(&value),
            }
            return Ok(());
        }
        issues.add_comment(number, &body).await?;
        output::line!("Commented on {repo}#{number}.");
        return Ok(());
    }
    let value = issues.add_comment_raw(number, &body).await?;
    attach_comment_files(
        ctx,
        cli,
        repo,
        "created",
        &format!("Commented on {repo}#{number}."),
        value,
        &uploads,
    )
    .await
}

async fn set_state(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    number: i64,
    state: &str,
) -> Result<(), AppError> {
    let options = UpdateIssueOptions {
        state: Some(state.to_string()),
        ..Default::default()
    };
    let issues = ctx.client.issues(&repo.owner, &repo.name);
    if cli.structured() {
        let value = issues.update_raw(number, &options).await?;
        match &cli.template {
            Some(template) => output::print_template(std::slice::from_ref(&value), template),
            None => output::print_json(&value),
        }
        return Ok(());
    }
    let issue = issues.update(number, &options).await?;
    output::line!("{repo}#{} is {}.", issue.number, issue.state);
    Ok(())
}

/// Everything parsed from an `issue edit` invocation before any request.
struct EditSpec {
    issue_type: Option<Option<String>>,
    numbers: Vec<i64>,
    attachments: Vec<String>,
    add_project: Vec<String>,
    remove_project: Vec<String>,
    expected_object_id: Option<i64>,
    title: Option<String>,
    body: Option<String>,
    label: Vec<String>,
    add_label: Vec<String>,
    remove_label: Vec<String>,
    clear_labels: bool,
    assignee: Option<String>,
    add_assignee: Vec<String>,
    remove_assignee: Vec<String>,
    clear_assignees: bool,
    milestone: Option<String>,
    remove_milestone: bool,
    parent: Option<i64>,
    remove_parent: bool,
    add_child: Vec<i64>,
    remove_child: Vec<i64>,
    add_blocked_by: Vec<i64>,
    remove_blocked_by: Vec<i64>,
    add_blocks: Vec<i64>,
    remove_blocks: Vec<i64>,
    dry_run: bool,
}

/// Resolved per-invocation values shared by every issue in a batch.
struct ResolvedEditSpec {
    issue_type: Option<Option<String>>,
    numbers: Vec<i64>,
    title: Option<String>,
    body: Option<String>,
    labels: Option<Vec<String>>,
    add_labels: Option<Vec<String>>,
    remove_labels: Option<Vec<String>>,
    assignee_id: Option<Option<i64>>,
    assignee_name: Option<String>,
    assignees: Option<Vec<String>>,
    add_assignees: Option<Vec<String>>,
    remove_assignees: Option<Vec<String>>,
    milestone_id: Option<Option<i64>>,
    milestone_label: Option<String>,
    parent: Option<Option<i64>>,
    add_children: Option<Vec<i64>>,
    remove_children: Option<Vec<i64>>,
    add_blocked_by: Option<Vec<i64>>,
    remove_blocked_by: Option<Vec<i64>>,
    add_blocks: Option<Vec<i64>>,
    remove_blocks: Option<Vec<i64>>,
    dry_run: bool,
}

fn duplicate_name(kind: &str, names: &[String]) -> Result<(), AppError> {
    let mut seen = std::collections::BTreeSet::new();
    for name in names {
        if name.trim().is_empty() {
            return Err(AppError::Usage(format!("{kind} name cannot be empty")));
        }
        if !seen.insert(name.trim().to_string()) {
            return Err(AppError::Usage(format!(
                "duplicate {kind} '{}'",
                name.trim()
            )));
        }
    }
    Ok(())
}

fn check_intersection(kind: &str, add: &[String], remove: &[String]) -> Result<(), AppError> {
    if let Some(common) = add.iter().find(|name| remove.contains(name)) {
        return Err(AppError::Usage(format!(
            "{kind} '{common}' cannot be both added and removed"
        )));
    }
    Ok(())
}

async fn resolve_milestone_title(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    id: i64,
) -> Result<Option<String>, AppError> {
    let milestones = ctx
        .client
        .milestones(&repo.owner, &repo.name)
        .list()
        .collect()
        .await?;
    Ok(milestones
        .into_iter()
        .find(|milestone| milestone.id == id)
        .map(|milestone| milestone.title))
}

fn preview_issue_changes(current: &Value, spec: &ResolvedEditSpec) -> Value {
    let mut changes = Map::new();
    if let Some(issue_type) = &spec.issue_type {
        changes.insert("issue_type".into(), json!(issue_type));
    }
    if let Some(title) = &spec.title {
        changes.insert("title".into(), json!(title));
    }
    if let Some(body) = &spec.body {
        changes.insert("body".into(), json!(body));
    }
    if spec.labels.is_some() || spec.add_labels.is_some() || spec.remove_labels.is_some() {
        let current_labels: Vec<String> = match &current["labels"] {
            Value::String(raw) => serde_json::from_str(raw).unwrap_or_default(),
            Value::Array(items) => items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect(),
            _ => Vec::new(),
        };
        let mut labels = current_labels;
        if let Some(replace) = &spec.labels {
            labels = replace.clone();
        }
        if let Some(add) = &spec.add_labels {
            for name in add {
                if !labels.contains(name) {
                    labels.push(name.clone());
                }
            }
        }
        if let Some(remove) = &spec.remove_labels {
            labels.retain(|existing| !remove.contains(existing));
        }
        changes.insert("labels".into(), json!(labels));
    }
    let assignee_touched = spec.assignee_id.is_some()
        || spec.assignees.is_some()
        || spec.add_assignees.is_some()
        || spec.remove_assignees.is_some();
    if assignee_touched {
        let current_assignees: Vec<String> = current["assignees"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let mut assignees = current_assignees;
        if let Some(replace) = &spec.assignees {
            assignees = replace.clone();
        }
        if spec.assignee_id.is_some() {
            assignees.clear();
            if let Some(Some(id)) = spec.assignee_id {
                assignees.push(format!("id:{id}"));
            }
        }
        if let Some(add) = &spec.add_assignees {
            for name in add {
                if !assignees.contains(name) {
                    assignees.push(name.clone());
                }
            }
        }
        if let Some(remove) = &spec.remove_assignees {
            assignees.retain(|existing| !remove.contains(existing));
        }
        changes.insert("assignees".into(), json!(assignees));
    }
    if spec.milestone_id.is_some() {
        match (&spec.milestone_id, &spec.milestone_label) {
            (Some(Some(_)), Some(title)) => {
                changes.insert("milestone".into(), json!(title));
            }
            (Some(None), _) => {
                changes.insert("milestone".into(), Value::Null);
            }
            (Some(Some(id)), None) => {
                changes.insert("milestone".into(), json!(id));
            }
            _ => {}
        }
    }
    if let Some(parent) = spec.parent {
        changes.insert(
            "parent".into(),
            parent.map(|value| json!(value)).unwrap_or(Value::Null),
        );
    }
    if let Some(values) = &spec.add_children {
        changes.insert("add_children".into(), json!(values));
    }
    if let Some(values) = &spec.remove_children {
        changes.insert("remove_children".into(), json!(values));
    }
    if let Some(values) = &spec.add_blocked_by {
        changes.insert("add_blocked_by".into(), json!(values));
    }
    if let Some(values) = &spec.remove_blocked_by {
        changes.insert("remove_blocked_by".into(), json!(values));
    }
    if let Some(values) = &spec.add_blocks {
        changes.insert("add_blocks".into(), json!(values));
    }
    if let Some(values) = &spec.remove_blocks {
        changes.insert("remove_blocks".into(), json!(values));
    }
    Value::Object(changes)
}

fn item_error(error: &AppError) -> Value {
    let report = error.json_report();
    report["error"].clone()
}

/// Confirm that a 200 PATCH actually applied the fields supported only by
/// newer servers. An older server silently ignores unknown JSON fields, so
/// without this check a successful HTTP status would be reported as success.
fn verify_edit_applied(
    current: &Value,
    options: &UpdateIssueOptions,
    response: &Value,
) -> Result<(), AppError> {
    if let Some(issue_type) = &options.issue_type {
        if response.get("issue_type") != Some(&json!(issue_type)) {
            return Err(AppError::Other(
                "server response issue type does not match the requested edit".into(),
            ));
        }
    }
    if let Some(title) = &options.title {
        if response["title"].as_str() != Some(title.as_str()) {
            return Err(AppError::Other(
                "server response title does not match the requested edit".into(),
            ));
        }
    }
    if let Some(body) = &options.body {
        if response["body"].as_str() != Some(body.as_str()) {
            return Err(AppError::Other(
                "server response body does not match the requested edit".into(),
            ));
        }
    }
    let labels_touched =
        options.labels.is_some() || options.add_labels.is_some() || options.remove_labels.is_some();
    if labels_touched {
        let mut expected = parse_issue_label_names(current);
        if let Some(replace) = &options.labels {
            expected = replace.clone();
        }
        if let Some(add) = &options.add_labels {
            for name in add {
                if !expected.contains(name) {
                    expected.push(name.clone());
                }
            }
        }
        if let Some(remove) = &options.remove_labels {
            expected.retain(|name| !remove.contains(name));
        }
        let actual = parse_issue_label_names(response);
        if actual != expected {
            return Err(AppError::Other(format!(
                "server did not apply the requested label changes (expected {expected:?}, \
                 got {actual:?}); an older IronForge server may ignore incremental label \
                 fields — upgrade IronForge and retry"
            )));
        }
    }
    let assignees_touched = options.assignee_id.is_some()
        || options.assignees.is_some()
        || options.add_assignees.is_some()
        || options.remove_assignees.is_some();
    if assignees_touched {
        let mut expected = sorted_names(current);
        if let Some(replace) = &options.assignees {
            expected = replace.clone();
        }
        if let Some(None) = options.assignee_id {
            expected = Vec::new();
        }
        if let Some(add) = &options.add_assignees {
            for name in add {
                if !expected.contains(name) && !expected.iter().any(|n| n == &format!("id:{name}"))
                {
                    expected.push(name.clone());
                }
            }
        }
        if let Some(remove) = &options.remove_assignees {
            expected.retain(|name| !remove.contains(name));
        }
        // Legacy single-assignee edits are checked separately by the caller
        // when the username is known; skip the generic set compare there.
        if options.assignee_id.is_none() {
            expected.sort();
            let actual = sorted_names(response);
            if actual != expected {
                return Err(AppError::Other(format!(
                    "server did not apply the requested assignee changes (expected {expected:?}, \
                     got {actual:?}); an older IronForge server may ignore incremental assignee \
                     fields — upgrade IronForge and retry"
                )));
            }
        }
    }
    if let Some(milestone) = options.milestone_id {
        let actual = response["milestone_id"].as_i64();
        if actual != milestone {
            return Err(AppError::Other(format!(
                "server did not apply the requested milestone change (expected {milestone:?}, \
                 got {actual:?})"
            )));
        }
    }
    Ok(())
}

/// Verify the legacy single-assignee response when the username is known.
fn verify_legacy_assignee(
    assignee_name: Option<&str>,
    options: &UpdateIssueOptions,
    response: &Value,
) -> Result<(), AppError> {
    if options.assignee_id.is_none() {
        return Ok(());
    }
    if let Some(name) = assignee_name {
        let actual = sorted_names(response);
        let expected = vec![name.to_string()];
        if actual != expected {
            return Err(AppError::Other(format!(
                "server did not apply the assignee change (expected {expected:?}, got {actual:?}); \
                 upgrade IronForge and retry"
            )));
        }
    }
    Ok(())
}

async fn edit(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    spec: EditSpec,
) -> Result<(), AppError> {
    // ── Local validation: all conflicts fail before the first request ──
    if spec.numbers.is_empty() {
        return Err(AppError::Usage(
            "at least one issue number is required".into(),
        ));
    }
    let mut seen_numbers = std::collections::BTreeSet::new();
    for number in &spec.numbers {
        if !seen_numbers.insert(*number) {
            return Err(AppError::Usage(format!(
                "issue #{number} is listed more than once"
            )));
        }
    }
    if spec.label.iter().any(|l| l.trim().is_empty())
        || spec.add_label.iter().any(|l| l.trim().is_empty())
        || spec.remove_label.iter().any(|l| l.trim().is_empty())
    {
        return Err(AppError::Usage("label name cannot be empty".into()));
    }
    duplicate_name("label", &spec.label)?;
    duplicate_name("label", &spec.add_label)?;
    duplicate_name("label", &spec.remove_label)?;
    if !spec.label.is_empty()
        && (!spec.add_label.is_empty() || !spec.remove_label.is_empty() || spec.clear_labels)
    {
        return Err(AppError::Usage(
            "--label replaces the label set and cannot be combined with --add-label, --remove-label or --clear-labels"
                .into(),
        ));
    }
    if spec.clear_labels && (!spec.add_label.is_empty() || !spec.remove_label.is_empty()) {
        return Err(AppError::Usage(
            "--clear-labels cannot be combined with --add-label or --remove-label".into(),
        ));
    }
    check_intersection("label", &spec.add_label, &spec.remove_label)?;

    if spec.assignee.is_some()
        && (!spec.add_assignee.is_empty()
            || !spec.remove_assignee.is_empty()
            || spec.clear_assignees)
    {
        return Err(AppError::Usage(
            "--assignee replaces the assignee and cannot be combined with --add-assignee, --remove-assignee or --clear-assignees"
                .into(),
        ));
    }
    if spec.clear_assignees && (!spec.add_assignee.is_empty() || !spec.remove_assignee.is_empty()) {
        return Err(AppError::Usage(
            "--clear-assignees cannot be combined with --add-assignee or --remove-assignee".into(),
        ));
    }
    if spec.milestone.is_some() && spec.remove_milestone {
        return Err(AppError::Usage(
            "--milestone and --remove-milestone are mutually exclusive".into(),
        ));
    }
    if spec.parent.is_some() && spec.remove_parent {
        return Err(AppError::Usage(
            "--parent and --remove-parent are mutually exclusive".into(),
        ));
    }
    duplicate_relation("child", &spec.add_child)?;
    duplicate_relation("child", &spec.remove_child)?;
    duplicate_relation("blocked-by", &spec.add_blocked_by)?;
    duplicate_relation("blocked-by", &spec.remove_blocked_by)?;
    duplicate_relation("blocks", &spec.add_blocks)?;
    duplicate_relation("blocks", &spec.remove_blocks)?;
    if let Some(common) = spec
        .add_child
        .iter()
        .find(|number| spec.remove_child.contains(number))
    {
        return Err(AppError::Usage(format!(
            "child #{common} cannot be both added and removed"
        )));
    }
    if let Some(common) = spec
        .add_blocked_by
        .iter()
        .find(|number| spec.remove_blocked_by.contains(number))
    {
        return Err(AppError::Usage(format!(
            "blocked-by #{common} cannot be both added and removed"
        )));
    }
    if let Some(common) = spec
        .add_blocks
        .iter()
        .find(|number| spec.remove_blocks.contains(number))
    {
        return Err(AppError::Usage(format!(
            "blocks #{common} cannot be both added and removed"
        )));
    }
    for target in spec
        .parent
        .into_iter()
        .chain(spec.add_child.iter().copied())
        .chain(spec.remove_child.iter().copied())
        .chain(spec.add_blocked_by.iter().copied())
        .chain(spec.remove_blocked_by.iter().copied())
        .chain(spec.add_blocks.iter().copied())
        .chain(spec.remove_blocks.iter().copied())
    {
        if spec.numbers.contains(&target) {
            return Err(AppError::Usage(format!(
                "issue #{target} cannot link to itself"
            )));
        }
    }
    if let Some(parent) = spec.parent {
        if spec.add_child.contains(&parent) {
            return Err(AppError::Usage(format!(
                "issue #{parent} cannot be both the parent and a child of the same issue"
            )));
        }
    }
    if let Some(common) = spec
        .add_blocks
        .iter()
        .find(|number| spec.add_blocked_by.contains(number))
    {
        return Err(AppError::Usage(format!(
            "issue #{common} cannot both block and be blocked by the same issue"
        )));
    }
    let no_relation_change = spec.parent.is_none()
        && !spec.remove_parent
        && spec.add_child.is_empty()
        && spec.remove_child.is_empty()
        && spec.add_blocked_by.is_empty()
        && spec.remove_blocked_by.is_empty()
        && spec.add_blocks.is_empty()
        && spec.remove_blocks.is_empty();
    let no_body_change = spec.issue_type.is_none()
        && spec.title.is_none()
        && spec.body.is_none()
        && spec.label.is_empty()
        && spec.add_label.is_empty()
        && spec.remove_label.is_empty()
        && !spec.clear_labels
        && spec.assignee.is_none()
        && spec.add_assignee.is_empty()
        && spec.remove_assignee.is_empty()
        && !spec.clear_assignees
        && spec.milestone.is_none()
        && !spec.remove_milestone
        && no_relation_change;
    let project_changes = !spec.add_project.is_empty() || !spec.remove_project.is_empty();
    if spec.expected_object_id.is_some()
        && ((!project_changes && spec.attachments.is_empty()) || spec.numbers.len() != 1)
    {
        return Err(AppError::Usage(
            "--expected-object-id requires one issue and a project or attachment change".into(),
        ));
    }
    if no_body_change && !project_changes && spec.attachments.is_empty() {
        return Err(AppError::Usage(
            "nothing to edit: pass --title, --body, --type/--clear-type, --label/--add-label/--remove-label/--clear-labels, --assignee/--add-assignee/--remove-assignee/--clear-assignees, --milestone/--remove-milestone or relationship flags (--parent/--remove-parent/--add-child/--add-blocked-by/--add-blocks...)"
                .into(),
        ));
    }

    // Resolve @me and duplicates for assignee lists.
    let add_assignees = if spec.add_assignee.is_empty() {
        None
    } else {
        Some(resolve_unique_usernames(ctx, &spec.add_assignee).await?)
    };
    let remove_assignees = if spec.remove_assignee.is_empty() {
        None
    } else {
        Some(resolve_unique_usernames(ctx, &spec.remove_assignee).await?)
    };
    if let (Some(add), Some(remove)) = (&add_assignees, &remove_assignees) {
        check_intersection("assignee", add, remove)?;
    }

    let (assignee_id, assignee_name, assignee_replace) = match &spec.assignee {
        Some(raw) => {
            let names = resolve_unique_usernames(ctx, std::slice::from_ref(raw)).await?;
            // Replace by username so the server resolves it (and a
            // repository-restricted token does not need the user-scope
            // `/users/{username}` lookup).
            (None, None, Some(names))
        }
        None => (None, None, None),
    };

    let milestone_id = match (&spec.milestone, spec.remove_milestone) {
        (Some(raw), _) => Some(Some(resolve_milestone_id(ctx, repo, raw).await?)),
        (None, true) => Some(None),
        (None, false) => None,
    };
    let milestone_label = match (&spec.milestone, &milestone_id) {
        (Some(_), Some(Some(id))) => resolve_milestone_title(ctx, repo, *id).await?,
        _ => None,
    };

    if (!no_relation_change || spec.issue_type.is_some()) && !spec.dry_run {
        require_issue_capabilities(ctx, repo, !no_relation_change, spec.issue_type.is_some())
            .await?;
    }
    // Resolve every issue and project before the first write in a batch.
    let mut project_plans = std::collections::HashMap::new();
    if project_changes {
        for number in &spec.numbers {
            let current = ctx
                .client
                .issues(&repo.owner, &repo.name)
                .get_raw(*number)
                .await?;
            let id = current["id"]
                .as_i64()
                .ok_or_else(|| AppError::Other(format!("issue #{number} lacks stable ID")))?;
            if spec
                .expected_object_id
                .is_some_and(|expected| expected != id)
            {
                return Err(AppError::Other(format!(
                    "issue #{number} no longer has the expected stable ID; no writes attempted"
                )));
            }
            let plan = super::project_links::preflight(
                ctx,
                &spec.add_project,
                &spec.remove_project,
                "issue",
                Some(id),
            )
            .await?;
            project_plans.insert(*number, (id, plan));
        }
    }
    let mut attachment_plan =
        recovery::batch::Plan::prepare(ctx, repo, &spec.attachments, true, false).await?;
    let resolved = ResolvedEditSpec {
        issue_type: spec.issue_type,
        numbers: spec.numbers.clone(),
        title: spec.title.clone(),
        body: spec.body.clone(),
        labels: if !spec.label.is_empty() {
            Some(spec.label.clone())
        } else if spec.clear_labels {
            Some(Vec::new())
        } else {
            None
        },
        add_labels: (!spec.add_label.is_empty()).then(|| spec.add_label.clone()),
        remove_labels: (!spec.remove_label.is_empty()).then(|| spec.remove_label.clone()),
        assignee_id,
        assignee_name,
        assignees: assignee_replace.or_else(|| spec.clear_assignees.then(Vec::new)),
        add_assignees,
        remove_assignees,
        milestone_id,
        milestone_label,
        parent: spec
            .parent
            .map(Some)
            .or_else(|| spec.remove_parent.then_some(None)),
        add_children: (!spec.add_child.is_empty()).then(|| spec.add_child.clone()),
        remove_children: (!spec.remove_child.is_empty()).then(|| spec.remove_child.clone()),
        add_blocked_by: (!spec.add_blocked_by.is_empty()).then(|| spec.add_blocked_by.clone()),
        remove_blocked_by: (!spec.remove_blocked_by.is_empty())
            .then(|| spec.remove_blocked_by.clone()),
        add_blocks: (!spec.add_blocks.is_empty()).then(|| spec.add_blocks.clone()),
        remove_blocks: (!spec.remove_blocks.is_empty()).then(|| spec.remove_blocks.clone()),
        dry_run: spec.dry_run,
    };

    let single_live = resolved.numbers.len() == 1 && !resolved.dry_run;
    let issues = ctx.client.issues(&repo.owner, &repo.name);
    let mut items: Vec<Value> = Vec::new();
    let mut human_lines: Vec<String> = Vec::new();
    let mut failures: Vec<(i64, AppError)> = Vec::new();

    for number in resolved.numbers.clone() {
        let current = match issues.get_raw(number).await {
            Ok(value) => value,
            Err(error) => {
                let error = AppError::Client(error);
                let error = if let Some((id, plan)) = project_plans.remove(&number) {
                    super::project_links::not_attempted(repo, "issue", number, id, &plan, error)
                } else {
                    error
                };
                if single_live {
                    return Err(error);
                }
                human_lines.push(format!("{repo}#{number}: failed: {error}"));
                let item = json!({
                    "number": number,
                    "ok": false,
                    "error": item_error(&error),
                });
                items.push(item);
                failures.push((number, error));
                continue;
            }
        };

        if resolved.dry_run {
            let mut changes = preview_issue_changes(&current, &resolved);
            if project_changes {
                changes["projects"] = json!({"add":spec.add_project,"remove":spec.remove_project});
            }
            items.push(json!({
                "number": number,
                "ok": true,
                "dry_run": true,
                "changes": changes,
            }));
            human_lines.push(format!(
                "Would update {repo}#{number}: {}",
                serde_json::to_string(&changes).unwrap_or_else(|_| "{}".into())
            ));
            continue;
        }

        let attachment_parent = if let Some(plan) = &attachment_plan {
            let parent = recovery::Object::from_response(&current)?;
            if current["repo_id"].as_i64() != Some(plan.scope.repo_id)
                || parent.number != number
                || spec.expected_object_id.is_some_and(|id| id != parent.id)
            {
                return Err(AppError::Other(
                    "issue attachment parent changed identity".into(),
                ));
            }
            Some(parent)
        } else {
            None
        };
        let expected_updated_at = current["updated_at"].as_str().map(str::to_string);
        if let Some((id, _)) = project_plans.get(&number) {
            if current["id"].as_i64() != Some(*id) {
                let error = AppError::Other(format!(
                    "issue #{number} changed identity after preflight; no further writes attempted"
                ));
                if single_live {
                    return Err(error);
                }
                human_lines.push(format!("{repo}#{number}: failed: {error}"));
                items.push(json!({"number":number,"ok":false,"error":item_error(&error)}));
                failures.push((number, error));
                continue;
            }
        }
        let options = UpdateIssueOptions {
            issue_type: resolved.issue_type.clone(),
            title: resolved.title.clone(),
            body: resolved.body.clone(),
            state: None,
            labels: resolved.labels.clone(),
            add_labels: resolved.add_labels.clone(),
            remove_labels: resolved.remove_labels.clone(),
            assignees: resolved.assignees.clone(),
            add_assignees: resolved.add_assignees.clone(),
            remove_assignees: resolved.remove_assignees.clone(),
            assignee_id: resolved.assignee_id,
            milestone_id: resolved.milestone_id,
            expected_updated_at,
            parent: resolved.parent,
            add_children: resolved.add_children.clone(),
            remove_children: resolved.remove_children.clone(),
            add_blocked_by: resolved.add_blocked_by.clone(),
            remove_blocked_by: resolved.remove_blocked_by.clone(),
            add_blocks: resolved.add_blocks.clone(),
            remove_blocks: resolved.remove_blocks.clone(),
        };
        let updated = if no_body_change {
            Ok(current.clone())
        } else {
            issues.update_raw(number, &options).await
        };
        match updated {
            Ok(value) => {
                let verification = verify_edit_applied(&current, &options, &value).and_then(|()| {
                    verify_legacy_assignee(resolved.assignee_name.as_deref(), &options, &value)
                });
                if let Err(error) = verification {
                    let error = if let Some((id, plan)) = project_plans.remove(&number) {
                        super::project_links::not_attempted(repo, "issue", number, id, &plan, error)
                    } else {
                        error
                    };
                    if single_live {
                        return Err(error);
                    }
                    human_lines.push(format!("{repo}#{number}: failed: {error}"));
                    items.push(json!({
                        "number": number,
                        "ok": false,
                        "error": item_error(&error),
                    }));
                    failures.push((number, error));
                    continue;
                }
                if let Some((id, plan)) = project_plans.remove(&number) {
                    if let Err(error) =
                        super::project_links::apply(repo, "issue", number, id, plan).await
                    {
                        let error = if no_body_change {
                            error
                        } else {
                            AppError::Other(format!(
                                "issue #{number} metadata was updated; {error}"
                            ))
                        };
                        if single_live {
                            return Err(error);
                        }
                        human_lines.push(format!("{repo}#{number}: failed: {error}"));
                        items.push(json!({"number":number,"ok":false,"error":item_error(&error)}));
                        failures.push((number, error));
                        continue;
                    }
                }
                if let (Some(plan), Some(parent)) = (attachment_plan.take(), attachment_parent) {
                    if recovery::Object::from_response(&value)? != parent {
                        return Err(AppError::Other(
                            "issue attachment parent changed identity during edit".into(),
                        ));
                    }
                    return plan
                        .attach_existing(
                            ctx,
                            cli,
                            repo,
                            parent,
                            recovery::batch::Target::Root,
                            value,
                        )
                        .await;
                }
                if single_live {
                    if cli.structured() {
                        match &cli.template {
                            Some(template) => {
                                output::print_template(std::slice::from_ref(&value), template)
                            }
                            None => output::print_json(&value),
                        }
                        return Ok(());
                    }
                    output::line!("Updated {repo}#{number}.");
                    return Ok(());
                }
                human_lines.push(format!("Updated {repo}#{number}."));
                items.push(json!({
                    "number": number,
                    "ok": true,
                    "issue": value,
                }));
            }
            Err(error) => {
                let error = AppError::Client(error);
                let error = if let Some((id, plan)) = project_plans.remove(&number) {
                    super::project_links::not_attempted(repo, "issue", number, id, &plan, error)
                } else {
                    error
                };
                if single_live {
                    return Err(error);
                }
                human_lines.push(format!("{repo}#{number}: failed: {error}"));
                items.push(json!({
                    "number": number,
                    "ok": false,
                    "error": item_error(&error),
                }));
                failures.push((number, error));
            }
        }
    }

    if cli.structured() {
        match &cli.template {
            Some(template) => output::print_template(&items, template),
            None => output::print_json(&Value::Array(items)),
        }
    } else {
        for line in &human_lines {
            output::line!("{line}");
        }
    }
    if !failures.is_empty() {
        let total = resolved.numbers.len();
        return Err(AppError::Other(format!(
            "{} of {total} issue(s) failed",
            failures.len()
        )));
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum FlagAction {
    Pin,
    Unpin,
    Lock,
    Unlock,
}

impl FlagAction {
    fn endpoint(self) -> &'static str {
        match self {
            Self::Pin => "pin",
            Self::Unpin => "unpin",
            Self::Lock => "lock",
            Self::Unlock => "unlock",
        }
    }

    fn done(self, repo: &RepoContext, number: i64) -> String {
        match self {
            Self::Pin => format!("Pinned {repo}#{number}."),
            Self::Unpin => format!("Unpinned {repo}#{number}."),
            Self::Lock => format!("Locked {repo}#{number} (comments require write access)."),
            Self::Unlock => format!("Unlocked {repo}#{number}."),
        }
    }
}

async fn flag(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    number: i64,
    action: FlagAction,
) -> Result<(), AppError> {
    let issues = ctx.client.issues(&repo.owner, &repo.name);
    let operation = format!("issue {}", action.endpoint());
    if cli.structured() {
        let value = match action {
            FlagAction::Pin => issues.pin_raw(number).await,
            FlagAction::Unpin => issues.unpin_raw(number).await,
            FlagAction::Lock => issues.lock_raw(number).await,
            FlagAction::Unlock => issues.unlock_raw(number).await,
        }
        .map_err(|error| endpoint_error(&operation, error))?;
        print_value(cli, &value);
        return Ok(());
    }
    let _issue = match action {
        FlagAction::Pin => issues.pin(number).await,
        FlagAction::Unpin => issues.unpin(number).await,
        FlagAction::Lock => issues.lock(number).await,
        FlagAction::Unlock => issues.unlock(number).await,
    }
    .map_err(|error| endpoint_error(&operation, error))?;
    output::line!("{}", action.done(repo, number));
    Ok(())
}

fn parse_transfer_target(target: &str, current_owner: &str) -> Result<(String, String), AppError> {
    let trimmed = target.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return Err(AppError::Usage(format!(
            "invalid transfer target '{target}'; use OWNER/REPO or REPO"
        )));
    }
    if let Some((owner, name)) = trimmed.split_once('/') {
        if owner.is_empty() || name.is_empty() || name.contains('/') {
            return Err(AppError::Usage(format!(
                "invalid transfer target '{target}'; use OWNER/REPO or REPO"
            )));
        }
        Ok((owner.to_string(), name.to_string()))
    } else {
        Ok((current_owner.to_string(), trimmed.to_string()))
    }
}

async fn transfer(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    number: i64,
    target: &str,
    yes: bool,
) -> Result<(), AppError> {
    let (new_owner, repo_name) = parse_transfer_target(target, &repo.owner)?;
    if !yes
        && !super::confirm(&format!(
            "Transfer {repo}#{number} to {new_owner}/{repo_name}? The issue gets a new number in the target repository."
        ))?
    {
        output::line!("Aborted.");
        return Ok(());
    }
    // A legacy transfer can recycle an existing URL and strand private
    // project notes. Neither outcome can be fixed by inspecting the POST.
    let capabilities = ctx.client.repos().get_raw(&repo.owner, &repo.name).await?;
    if capabilities["supports_issue_transfer_identity"] != true {
        return Err(AppError::Other(
            "server does not support safe issue transfers. Upgrade IronForge to preserve old issue numbers and project links. No transfer was requested.".into(),
        ));
    }
    let options = TransferIssueOptions {
        new_owner: new_owner.clone(),
        repo_name: repo_name.clone(),
    };
    let issues = ctx.client.issues(&repo.owner, &repo.name);
    if cli.structured() {
        let value = issues
            .transfer_raw(number, &options)
            .await
            .map_err(|error| endpoint_error("issue transfer", error))?;
        print_value(cli, &value);
        return Ok(());
    }
    let issue = issues
        .transfer(number, &options)
        .await
        .map_err(|error| endpoint_error("issue transfer", error))?;
    output::line!(
        "Transferred {repo}#{number} to {new_owner}/{repo_name}#{}.",
        issue.number
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn develop(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    number: i64,
    base: Option<String>,
    name: Option<String>,
    list: bool,
    checkout: bool,
    worktree: Option<String>,
) -> Result<(), AppError> {
    if list && (base.is_some() || name.is_some() || checkout || worktree.is_some()) {
        return Err(AppError::Usage(
            "--list cannot be combined with --base, --name, --checkout or --worktree".into(),
        ));
    }
    let issues = ctx.client.issues(&repo.owner, &repo.name);
    if list {
        if cli.structured() {
            let value = issues
                .develop_list_raw(number)
                .await
                .map_err(|error| endpoint_error("issue develop --list", error))?;
            print_value(cli, &value);
            return Ok(());
        }
        let branches = issues
            .develop_list(number)
            .await
            .map_err(|error| endpoint_error("issue develop --list", error))?;
        if branches.branches.is_empty() {
            output::line!("No linked branches for {repo}#{number}.");
        } else {
            for branch in branches.branches {
                output::line!("{}", output::sanitize(&branch.name));
            }
        }
        return Ok(());
    }
    if checkout || worktree.is_some() {
        // Fail before creating a server branch when the local target cannot
        // possibly work: outside a git worktree, or an existing directory that
        // is not already a worktree of this repository.
        if !super::local_checkout::inside_git_worktree() {
            return Err(AppError::Usage(
                "--checkout/--worktree requires running inside a git work tree".into(),
            ));
        }
        if let Some(path) = worktree.as_deref() {
            let path = std::path::Path::new(path);
            if path.exists() && super::local_checkout::find_worktree(path)?.is_none() {
                return Err(AppError::Usage(format!(
                    "path '{}' already exists and is not a worktree of this repository; \
                     choose another --worktree path",
                    path.display()
                )));
            }
        }
    }
    let options = DevelopIssueOptions { name, base };
    let value = issues
        .develop(number, &options)
        .await
        .map_err(|error| endpoint_error("issue develop", error))?;
    let branch = value["name"].as_str().unwrap_or("?");
    let base = value["base"].as_str().unwrap_or("?");
    let sha = value["sha"]
        .as_str()
        .map(|sha| sha.chars().take(12).collect::<String>())
        .unwrap_or_default();
    if cli.structured() {
        if checkout || worktree.is_some() {
            super::issue_checkout::run(ctx, repo, branch, worktree.as_deref()).map_err(
                |error| {
                    super::issue_checkout::partial_error(
                        ctx,
                        repo,
                        branch,
                        worktree.as_deref(),
                        error,
                    )
                },
            )?;
        }
        print_value(cli, &value);
        return Ok(());
    }
    output::line!(
        "Created branch {} from {} for {repo}#{number} ({}).",
        output::sanitize(branch),
        output::sanitize(base),
        output::sanitize(&sha)
    );
    if checkout || worktree.is_some() {
        super::issue_checkout::run(ctx, repo, branch, worktree.as_deref()).map_err(|error| {
            super::issue_checkout::partial_error(ctx, repo, branch, worktree.as_deref(), error)
        })?;
    }
    Ok(())
}

fn yes_no(flag: bool) -> String {
    if flag {
        "yes".into()
    } else {
        "no".into()
    }
}

fn short_date(iso: Option<&str>) -> String {
    crate::output::human_time(iso)
}
