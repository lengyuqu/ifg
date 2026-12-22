//! `ifg issue …` (design doc §4.3).

use ifg_client::{
    CreateIssueOptions, DevelopIssueOptions, IssueListFilter, TransferIssueOptions,
    UpdateIssueOptions,
};
use serde_json::Value;

use super::bootstrap;
use crate::cli::{Cli, IssueCommand};
use crate::context::{resolve_repo, RepoContext};
use crate::error::AppError;
use crate::output;

const DEFAULT_LIMIT: u64 = 30;

pub async fn run(command: &IssueCommand, cli: &Cli) -> Result<(), AppError> {
    let ctx = bootstrap(cli)?;
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    match command {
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
            editor,
        } => {
            create(
                &ctx,
                cli,
                &repo,
                title.clone(),
                body.clone(),
                body_file.clone(),
                label.clone(),
                *editor,
            )
            .await
        }
        IssueCommand::Comment { number, body } => comment(&ctx, cli, &repo, *number, body).await,
        IssueCommand::Close { number } => set_state(&ctx, cli, &repo, *number, "closed").await,
        IssueCommand::Reopen { number } => set_state(&ctx, cli, &repo, *number, "open").await,
        IssueCommand::Edit {
            number,
            title,
            body,
            label,
            assignee,
            milestone,
        } => {
            edit(
                &ctx,
                cli,
                &repo,
                *number,
                title.clone(),
                body.clone(),
                label,
                assignee.clone(),
                milestone.clone(),
            )
            .await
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
    if cli.json || cli.template.is_some() {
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
    if cli.json || cli.template.is_some() {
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

#[allow(clippy::too_many_arguments)]
async fn create(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    title: Option<String>,
    body: Option<String>,
    body_file: Option<String>,
    label: Vec<String>,
    editor: bool,
) -> Result<(), AppError> {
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
        (None, Some(file)) => Some(
            std::fs::read_to_string(&file)
                .map_err(|e| AppError::Other(format!("could not read {file}: {e}")))?,
        ),
        (None, None) => None,
    };
    let options = CreateIssueOptions {
        title,
        body,
        labels: (!label.is_empty()).then_some(label),
        assignees: None,
    };
    let issues = ctx.client.issues(&repo.owner, &repo.name);
    if cli.json || cli.template.is_some() {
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

async fn comment(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    number: i64,
    body: &str,
) -> Result<(), AppError> {
    let issues = ctx.client.issues(&repo.owner, &repo.name);
    if cli.json || cli.template.is_some() {
        let value = issues.add_comment_raw(number, body).await?;
        match &cli.template {
            Some(template) => output::print_template(std::slice::from_ref(&value), template),
            None => output::print_json(&value),
        }
        return Ok(());
    }
    issues.add_comment(number, body).await?;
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
    if cli.json || cli.template.is_some() {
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

#[allow(clippy::too_many_arguments)]
async fn edit(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    number: i64,
    title: Option<String>,
    body: Option<String>,
    labels: &[String],
    assignee: Option<String>,
    milestone: Option<String>,
) -> Result<(), AppError> {
    if title.is_none()
        && body.is_none()
        && labels.is_empty()
        && assignee.is_none()
        && milestone.is_none()
    {
        return Err(AppError::Usage(
            "nothing to edit: pass --title, --body, --label, --assignee or --milestone".into(),
        ));
    }
    // Names to ids where the server wants ids.
    let assignee_id = match &assignee {
        Some(username) => Some(
            ctx.client
                .users()
                .get(username)
                .await
                .map_err(|e| AppError::Usage(format!("unknown assignee '{username}': {e}")))?
                .id,
        ),
        None => None,
    };
    let milestone_id = match &milestone {
        Some(title) => {
            let found = ctx
                .client
                .milestones(&repo.owner, &repo.name)
                .list()
                .collect()
                .await?
                .into_iter()
                .find(|milestone| milestone.title == *title);
            Some(
                found
                    .ok_or_else(|| {
                        AppError::Usage(format!("no milestone '{title}'; run `ifg milestone list`"))
                    })?
                    .id,
            )
        }
        None => None,
    };
    let options = UpdateIssueOptions {
        title,
        body,
        state: None,
        labels: if labels.is_empty() {
            None
        } else {
            Some(labels.to_vec())
        },
        assignee_id,
        milestone_id,
    };
    let issues = ctx.client.issues(&repo.owner, &repo.name);
    if cli.json || cli.template.is_some() {
        let value = issues.update_raw(number, &options).await?;
        match &cli.template {
            Some(template) => output::print_template(std::slice::from_ref(&value), template),
            None => output::print_json(&value),
        }
        return Ok(());
    }
    let issue = issues.update(number, &options).await?;
    output::line!("Updated {repo}#{}.", issue.number);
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
    if cli.json || cli.template.is_some() {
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
    if cli.json || cli.template.is_some() {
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
        if cli.json || cli.template.is_some() {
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
    if cli.json || cli.template.is_some() {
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
