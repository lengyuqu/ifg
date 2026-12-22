//! `ifg issue …` (design doc §4.3).

use ifg_client::{
    CreateIssueOptions, DevelopIssueOptions, IssueListFilter, TransferIssueOptions,
    UpdateIssueOptions,
};
use serde_json::{json, Map, Value};

use super::bootstrap;
use crate::cli::{Cli, IssueCommand};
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
        IssueCommand::Relation { number, command } => {
            super::issue_relation::run(&ctx, cli, &repo, *number, command.as_ref()).await
        }
        IssueCommand::Status { .. } => unreachable!("handled before repository resolution"),
        IssueCommand::List {
            state,
            label,
            assignee,
            author,
            milestone,
            search,
            limit,
        } => {
            list(
                &ctx,
                cli,
                &repo,
                state.clone(),
                label.clone(),
                assignee.clone(),
                author.clone(),
                milestone.clone(),
                search.clone(),
                *limit,
            )
            .await
        }
        IssueCommand::View {
            number,
            comments,
            web,
        } => {
            if *web {
                return crate::web::open(&crate::web::issue_url(&ctx.host.url, &repo, *number));
            }
            view(&ctx, cli, &repo, *number, *comments).await
        }
        IssueCommand::Create {
            title,
            body,
            body_file,
            label,
            assignee,
            milestone,
            editor,
        } => {
            create(
                &ctx,
                cli,
                &repo,
                CreateArgs {
                    title: title.clone(),
                    body: body.clone(),
                    body_file: body_file.clone(),
                    labels: label.clone(),
                    assignees: assignee.clone(),
                    milestone: milestone.clone(),
                    editor: *editor,
                },
            )
            .await
        }
        IssueCommand::Comment {
            number,
            body,
            body_file,
            edit_last,
            delete_last,
            yes,
        } => {
            comment(
                &ctx,
                cli,
                &repo,
                *number,
                body.clone(),
                body_file.clone(),
                *edit_last,
                *delete_last,
                *yes,
            )
            .await
        }
        IssueCommand::Close { number } => set_state(&ctx, cli, &repo, *number, "closed").await,
        IssueCommand::Reopen { number } => set_state(&ctx, cli, &repo, *number, "open").await,
        IssueCommand::Edit {
            numbers,
            title,
            body,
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
            dry_run,
        } => {
            let spec = EditSpec {
                numbers: numbers.clone(),
                title: title.clone(),
                body: body.clone(),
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
                dry_run: *dry_run,
            };
            edit(&ctx, cli, &repo, spec).await
        }
        IssueCommand::Pin { number } => flag(&ctx, cli, &repo, *number, FlagAction::Pin).await,
        IssueCommand::Unpin { number } => flag(&ctx, cli, &repo, *number, FlagAction::Unpin).await,
        IssueCommand::Lock { number } => flag(&ctx, cli, &repo, *number, FlagAction::Lock).await,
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
    limit: Option<u64>,
) -> Result<(), AppError> {
    let milestone = resolve_milestone_filter(ctx, repo, &milestone).await?;
    let filter = filter_of(&state, &label, &assignee, &author, milestone, &search);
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
    let rows: Vec<Vec<String>> = issues
        .iter()
        .map(|issue| {
            vec![
                format!("#{}", issue.number),
                issue.state.clone(),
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
        &["#", "STATE", "TITLE", "LABELS", "AUTHOR", "UPDATED"],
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
) -> Result<(), AppError> {
    let issues = ctx.client.issues(&repo.owner, &repo.name);
    if cli.structured() {
        let mut value = issues.get_raw(number).await?;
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
    let rows = vec![
        vec!["title".into(), issue.title.clone()],
        vec!["state".into(), issue.state.clone()],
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
        vec!["locked".into(), yes_no(issue.is_locked)],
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
    title: Option<String>,
    body: Option<String>,
    body_file: Option<String>,
    labels: Vec<String>,
    assignees: Vec<String>,
    milestone: Option<String>,
    editor: bool,
}

/// Expand `@me` to the authenticated username. `me` is fetched at most once
/// and only when the placeholder is actually used.
async fn expand_me(
    ctx: &super::CommandContext,
    values: &[String],
) -> Result<Vec<String>, AppError> {
    let needs_me = values.iter().any(|value| value.trim() == "@me");
    let me = if needs_me {
        Some(ctx.client.users().me().await?.username)
    } else {
        None
    };
    let mut out = Vec::with_capacity(values.len());
    for value in values {
        let name = value.trim();
        if name.is_empty() {
            return Err(AppError::Usage("username cannot be empty".into()));
        }
        out.push(if name == "@me" {
            me.clone().expect("me fetched")
        } else {
            name.to_string()
        });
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

async fn create(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    args: CreateArgs,
) -> Result<(), AppError> {
    let CreateArgs {
        title,
        body,
        body_file,
        labels,
        assignees,
        milestone,
        editor,
    } = args;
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
    let body = match (body, body_file) {
        (Some(_), Some(_)) => {
            return Err(AppError::Usage(
                "-b and --body-file are mutually exclusive".into(),
            ))
        }
        (Some(body), None) => Some(body),
        (None, Some(file)) => {
            Some(super::strip_bom(&super::read_input(&file, "issue body")?).to_string())
        }
        (None, None) => None,
    };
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
    let options = CreateIssueOptions {
        title,
        body,
        labels: (!labels.is_empty()).then_some(labels),
        assignees,
        milestone_id,
    };
    let issues = ctx.client.issues(&repo.owner, &repo.name);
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
    Ok(())
}

/// Locate the current user's latest comment on an issue by `author_id`.
/// Comments from other users after it are never considered.
async fn find_own_last_comment(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    number: i64,
) -> Result<(i64, Value), AppError> {
    let me = ctx.client.users().me().await?;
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
        .find(|comment| comment["author_id"].as_i64() == Some(me.id))
        .ok_or_else(|| {
            AppError::NotFound(format!("no comment by {} on {repo}#{number}", me.username))
        })?;
    let id = own["id"]
        .as_i64()
        .ok_or_else(|| AppError::Other("comment response lacks id".into()))?;
    Ok((id, own.clone()))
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
    yes: bool,
) -> Result<(), AppError> {
    if edit_last && delete_last {
        return Err(AppError::Usage(
            "--edit-last and --delete-last are mutually exclusive".into(),
        ));
    }
    if delete_last && (body.is_some() || body_file.is_some()) {
        return Err(AppError::Usage(
            "--delete-last does not take a comment body".into(),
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
        let (id, _) = find_own_last_comment(ctx, repo, number).await?;
        let value = issues
            .update_comment_raw(id, body.as_deref().unwrap_or_default())
            .await
            .map_err(|error| comment_endpoint_error("issue comment --edit-last", error))?;
        if cli.structured() {
            match &cli.template {
                Some(template) => output::print_template(std::slice::from_ref(&value), template),
                None => output::print_json(&value),
            }
        } else {
            output::line!("Updated comment {id} on {repo}#{number}.");
        }
        return Ok(());
    }
    if delete_last {
        let (id, _) = find_own_last_comment(ctx, repo, number).await?;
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
    Ok(())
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
    numbers: Vec<i64>,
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
    dry_run: bool,
}

/// Resolved per-invocation values shared by every issue in a batch.
struct ResolvedEditSpec {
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
    let no_body_change = spec.title.is_none()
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
        && !spec.remove_milestone;
    if no_body_change {
        return Err(AppError::Usage(
            "nothing to edit: pass --title, --body, --label/--add-label/--remove-label/--clear-labels, --assignee/--add-assignee/--remove-assignee/--clear-assignees, --milestone or --remove-milestone"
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

    let (assignee_id, assignee_name) = match &spec.assignee {
        Some(raw) => {
            let names = resolve_unique_usernames(ctx, std::slice::from_ref(raw)).await?;
            let username = names[0].clone();
            let user = ctx.client.users().get(&username).await.map_err(|error| {
                AppError::Usage(format!("unknown assignee '{username}': {error}"))
            })?;
            (Some(Some(user.id)), Some(username))
        }
        None => (None, None),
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

    let resolved = ResolvedEditSpec {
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
        assignees: spec.clear_assignees.then(Vec::new),
        add_assignees,
        remove_assignees,
        milestone_id,
        milestone_label,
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
            let changes = preview_issue_changes(&current, &resolved);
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

        let expected_updated_at = current["updated_at"].as_str().map(str::to_string);
        let options = UpdateIssueOptions {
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
        };
        match issues.update_raw(number, &options).await {
            Ok(value) => {
                let verification = verify_edit_applied(&current, &options, &value).and_then(|()| {
                    verify_legacy_assignee(resolved.assignee_name.as_deref(), &options, &value)
                });
                if let Err(error) = verification {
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
