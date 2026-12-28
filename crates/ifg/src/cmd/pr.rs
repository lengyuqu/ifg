//! `ifg pr …` (design doc §4.4, minus `checkout` which lands in M3).

use super::{discussion, recovery};
use crate::cli::{
    CheckOptions, PrCommand, PrFilters, PrQueueCommand, PrReviewersCommand, PrSuggestionCommand,
};
use crate::cmd::local_checkout;
use ifg_client::{CreatePrOptions, MergeStrategy, ReviewAction, UpdatePrOptions};
use serde_json::{json, Value};
mod checkout;
mod comment;
pub(super) mod conflicts;
mod diff;
mod dismiss;
mod edit;
mod fill;
mod history;
pub(crate) mod resolve;
mod revert;
pub(super) mod reviewers;
mod update_branch;
mod workflow;

use super::bootstrap;
use crate::cli::Cli;
use crate::context::{resolve_repo, RepoContext};
use crate::error::AppError;
use crate::output;

const DEFAULT_LIMIT: u64 = 30;

pub async fn run(command: &PrCommand, cli: &Cli) -> Result<(), AppError> {
    let ctx = bootstrap(cli)?;
    if let PrCommand::Status {
        all,
        org,
        conflict_status,
    } = command
    {
        if *all || org.is_some() {
            return crate::cmd::dashboard::run_pr_sections(
                &ctx,
                cli,
                org.clone(),
                *conflict_status,
            )
            .await;
        }
    }
    let selector = resolve::command_target(command);
    let repo = select_repo(&ctx, cli.repo.as_deref(), selector)?;
    match command {
        PrCommand::Status {
            conflict_status, ..
        } => workflow::status(&ctx, cli, &repo, *conflict_status).await,
        PrCommand::List {
            state,
            limit,
            query,
            filters,
            web,
        } => {
            if *web {
                crate::web::validate_list_state(state.as_deref(), &["open", "closed", "merged"])?;
                let url = format!("{}/pulls", crate::web::repo_url(&ctx.host.url, &repo));
                let query = state.iter().map(|state| ("state", state.as_str()));
                return crate::web::open_with_query(url, query);
            }
            list(
                &ctx,
                cli,
                &repo,
                state.as_deref(),
                *limit,
                filters,
                query.as_deref(),
            )
            .await
        }
        PrCommand::View {
            target,
            web,
            comments,
            projects,
        } => {
            let number = resolve_target(&ctx, &repo, target.as_deref()).await?;
            if *web {
                return crate::web::open(&crate::web::pr_url(&ctx.host.url, &repo, number));
            }
            view(&ctx, cli, &repo, number, *comments, *projects).await
        }
        PrCommand::Diff {
            target,
            name_only,
            patch,
            exclude,
            web,
        } => {
            let number = resolve_target(&ctx, &repo, target.as_deref()).await?;
            if *web {
                let url = crate::web::pr_url(&ctx.host.url, &repo, number);
                return crate::web::open_with_query(url, [("tab", "changes")]);
            }
            diff::run(&ctx, &repo, number, *name_only, *patch, exclude).await
        }
        PrCommand::Create {
            output_template: _,
            pr_template,
            repo_template,
            recover,
            attachments,
            base,
            head,
            title,
            body,
            body_file,
            draft,
            editor,
            fill,
            fill_first,
            fill_verbose,
            reviewer,
            label,
            assignee,
            milestone,
            projects,
            dry_run,
        } => {
            if let Some(selection) = recover {
                return recovery::recover_create(
                    &ctx,
                    cli,
                    &repo,
                    recovery::Operation::PrCreate,
                    selection,
                    recovery::CreateInput {
                        title: title.as_deref(),
                        body: body.as_deref(),
                        body_file: body_file.as_deref(),
                        head: head.as_deref(),
                        base: base.as_deref(),
                    },
                )
                .await;
            }
            let args = CreateArgs {
                pr_template: pr_template.clone(),
                repo_template: *repo_template,
                attachments: attachments.clone(),
                base: base.clone(),
                head: head.clone(),
                title: title.clone(),
                body: body.clone(),
                body_file: body_file.clone(),
                draft: *draft,
                editor: *editor,
                fill: match (*fill, *fill_first, *fill_verbose) {
                    (true, _, _) => Some(fill::Mode::Summary),
                    (_, true, _) => Some(fill::Mode::First),
                    (_, _, true) => Some(fill::Mode::Verbose),
                    _ => None,
                },
                reviewers: reviewer.clone(),
                labels: label.clone(),
                assignees: assignee.clone(),
                milestone: milestone.clone(),
                projects: projects.clone(),
                dry_run: *dry_run,
            };
            create(&ctx, cli, &repo, &args).await
        }
        PrCommand::Merge {
            target,
            merge,
            squash,
            rebase,
            auto,
            disable_auto,
            delete_branch,
            expected_head,
            subject,
            body,
            body_file,
        } => {
            let body = match body_file {
                Some(file) => Some(
                    super::strip_bom(&super::read_input(file, "merge commit body")?).to_string(),
                ),
                None => body.clone(),
            };
            if subject
                .as_deref()
                .is_some_and(|text| text.trim().is_empty() || text.contains(['\n', '\r', '\0']))
            {
                return Err(AppError::Usage(
                    "merge subject must be a nonempty single line".into(),
                ));
            }
            if body.as_deref().is_some_and(|text| text.contains('\0')) {
                return Err(AppError::Usage("merge body cannot contain NUL".into()));
            }
            let number = resolve_target(&ctx, &repo, target.as_deref()).await?;
            if *disable_auto {
                return disable_auto_merge(&ctx, cli, &repo, number).await;
            }
            let args = MergeArgs {
                number,
                strategy: strategy_flag(*merge, *squash, *rebase),
                auto: *auto,
                expected_head: expected_head.as_deref(),
                subject: subject.as_deref(),
                body: body.as_deref(),
            };
            if *delete_branch {
                workflow::merge_and_clean(&ctx, cli, &repo, args).await
            } else {
                execute_merge(&ctx, cli, &repo, &args).await.map(|_| ())
            }
        }
        PrCommand::Readiness {
            target,
            strategy,
            conflicts_after,
        } => {
            let number = resolve_target(&ctx, &repo, target.as_deref()).await?;
            let strategy = strategy.as_deref().map(parse_strategy);
            let value = ctx
                .client
                .pulls(&repo.owner, &repo.name)
                .merge_readiness_raw(number, strategy, conflicts_after.as_deref())
                .await?;
            if cli.structured() {
                show_value(cli, &value);
            } else {
                print_readiness(&repo, number, &value);
            }
            Ok(())
        }
        PrCommand::UpdateBranch {
            target,
            expected_head,
            rebase,
            maintainer_edit,
            dry_run,
        } => {
            let number = resolve_target(&ctx, &repo, target.as_deref()).await?;
            let pulls = ctx.client.pulls(&repo.owner, &repo.name);
            update_branch::run(
                &pulls,
                cli,
                &repo,
                number,
                update_branch::Options {
                    expected_head,
                    rebase: *rebase,
                    maintainer_edit: *maintainer_edit,
                    dry_run: *dry_run,
                },
            )
            .await
        }
        PrCommand::Review {
            target,
            attachments,
            approve,
            request_changes,
            comment,
            body,
            body_file,
        } => {
            let body = match body_file {
                Some(file) => {
                    Some(super::strip_bom(&super::read_input(file, "review body")?).to_string())
                }
                None => body.clone(),
            };
            if *comment && !body.as_deref().is_some_and(|body| !body.trim().is_empty()) {
                return Err(AppError::Usage(
                    "--comment needs a non-empty review body via -b or --body-file".into(),
                ));
            }
            let number = resolve_target(&ctx, &repo, target.as_deref()).await?;
            let action = review_action(*approve, *request_changes);
            if let Some(plan) =
                recovery::batch::Plan::prepare(&ctx, &repo, attachments, false, true).await?
            {
                return plan
                    .create_review(
                        &ctx,
                        cli,
                        &repo,
                        number,
                        recovery::batch::Target::Review,
                        body_file.as_deref(),
                        serde_json::json!({"action":action.as_str(),"body":body}),
                    )
                    .await;
            }
            review(&ctx, cli, &repo, number, action, body).await
        }
        PrCommand::DismissReview {
            target,
            review_id,
            reason,
            yes,
        } => dismiss::run(&ctx, cli, &repo, target, *review_id, reason, *yes).await,
        PrCommand::Checkout {
            target,
            branch,
            detach,
            worktree,
            recurse_submodules,
        } => {
            checkout::run(
                &ctx,
                &repo,
                target,
                branch.as_deref(),
                *detach,
                worktree.as_deref(),
                *recurse_submodules,
            )
            .await
        }
        PrCommand::Checks { target, options } => {
            let number = resolve_target(&ctx, &repo, target.as_deref()).await?;
            if options.web {
                return crate::web::open(&crate::web::pr_url(&ctx.host.url, &repo, number));
            }
            checks(&ctx, cli, &repo, number, options).await
        }
        PrCommand::Ready { target, undo } => {
            let args = edit::EditArgs {
                target: target.clone(),
                draft: *undo,
                ready: !undo,
                ..Default::default()
            };
            edit::run(&ctx, cli, &repo, args).await
        }
        PrCommand::Attachment { command } => {
            crate::cmd::attachment::run(
                &ctx,
                cli,
                &repo,
                ifg_client::AttachmentTarget::PullRequest,
                command,
            )
            .await
        }
        PrCommand::Edit {
            target,
            allow_maintainer_edit,
            attachments,
            add_project,
            remove_project,
            expected_object_id,
            title,
            body,
            body_file,
            base,
            milestone,
            remove_milestone,
            add_label,
            remove_label,
            add_assignee,
            remove_assignee,
            add_reviewer,
            remove_reviewer,
            draft,
            ready,
        } => {
            if let Some(enabled) = allow_maintainer_edit {
                let number = resolve_target(&ctx, &repo, target.as_deref()).await?;
                let pulls = ctx.client.pulls(&repo.owner, &repo.name);
                return update_branch::set_maintainer_edit(&pulls, cli, number, *enabled).await;
            }
            let args = edit::EditArgs {
                target: target.clone(),
                attachments: attachments.clone(),
                add_project: add_project.clone(),
                remove_project: remove_project.clone(),
                expected_object_id: *expected_object_id,
                title: title.clone(),
                body: body.clone(),
                body_file: body_file.clone(),
                base: base.clone(),
                milestone: milestone.clone(),
                remove_milestone: *remove_milestone,
                add_label: add_label.clone(),
                remove_label: remove_label.clone(),
                add_assignee: add_assignee.clone(),
                remove_assignee: remove_assignee.clone(),
                add_reviewer: add_reviewer.clone(),
                remove_reviewer: remove_reviewer.clone(),
                draft: *draft,
                ready: *ready,
            };
            edit::run(&ctx, cli, &repo, args).await
        }
        PrCommand::Timeline { target, limit } => {
            history::timeline(&ctx, cli, &repo, target.as_deref(), *limit).await
        }
        PrCommand::Commits { target, limit } => {
            history::commits(&ctx, cli, &repo, target.as_deref(), *limit).await
        }
        PrCommand::Revert {
            target,
            mainline,
            commits,
            branch,
            title,
            body,
            body_file,
            draft,
            dry_run,
        } => {
            let args = revert::RevertArgs {
                target: target.clone(),
                mainline: *mainline,
                commits: commits.clone(),
                branch: branch.clone(),
                title: title.clone(),
                body: body.clone(),
                body_file: body_file.clone(),
                draft: *draft,
                dry_run: *dry_run,
            };
            revert::run(&ctx, cli, &repo, args).await
        }
        PrCommand::Close {
            target,
            comment,
            delete_branch,
            yes,
        } => {
            let node = resolve_target(&ctx, &repo, target.as_deref()).await?;
            if *delete_branch {
                workflow::close_and_delete_branch(&ctx, cli, &repo, node, *yes, comment.as_deref())
                    .await
            } else if let Some(comment) = comment {
                let pulls = ctx.client.pulls(&repo.owner, &repo.name);
                let current = pulls.get_raw(node).await?;
                let result = close_with_comment(&pulls, node, &current, comment).await?;
                show_value(cli, &result);
                Ok(())
            } else {
                set_pr_state(&ctx, cli, &repo, node, "closed").await
            }
        }
        PrCommand::Reopen { target, comment } => {
            let node = resolve_target(&ctx, &repo, Some(target.as_str())).await?;
            if let Some(comment) = comment {
                discussion::reopen(&ctx, cli, &repo, "pulls", node, comment).await
            } else {
                set_pr_state(&ctx, cli, &repo, node, "open").await
            }
        }
        PrCommand::Lock {
            target,
            reason: Some(reason),
        } => {
            let number = resolve_target(&ctx, &repo, target.as_deref()).await?;
            discussion::lock(&ctx, cli, &repo, "pulls", number, reason).await
        }
        PrCommand::Lock {
            target,
            reason: None,
        }
        | PrCommand::Unlock { target } => {
            let number = resolve_target(&ctx, &repo, target.as_deref()).await?;
            let pulls = ctx.client.pulls(&repo.owner, &repo.name);
            let pr = pulls.get_raw(number).await?;
            if pr["supports_discussion_lock"] != true {
                return Err(AppError::Other("server does not support pull request discussion locks; upgrade IronForge. No change was requested.".into()));
            }
            let value = pulls
                .set_discussion_lock_raw(number, matches!(command, PrCommand::Lock { .. }))
                .await?;
            super::show(cli, &value);
            Ok(())
        }
        PrCommand::Comment {
            target,
            attachments,
            body,
            body_file,
            editor,
            edit_last,
            delete_last,
            create_if_none,
            yes,
            path,
            line,
            side,
            start_line,
            start_side,
            suggestion,
            reply_to,
        } => {
            if *editor {
                super::validate_comment_editor()?;
            }
            let number = resolve_target(&ctx, &repo, target.as_deref()).await?;
            let request = comment::CommentRequest {
                number,
                attachments: attachments.clone(),
                body: body.clone(),
                body_file: body_file.clone(),
                editor: *editor,
                edit_last: *edit_last,
                delete_last: *delete_last,
                create_if_none: *create_if_none,
                yes: *yes,
                path: path.clone(),
                line: *line,
                side: side.clone(),
                start_line: *start_line,
                start_side: start_side.clone(),
                suggestion: suggestion.clone(),
                reply_to: *reply_to,
            };
            comment::run(&ctx, cli, &repo, request).await
        }
        PrCommand::Resolve {
            target,
            comment,
            reopen,
        } => {
            let number = resolve_target(&ctx, &repo, Some(target.as_str())).await?;
            resolve_thread(&ctx, cli, &repo, number, *comment, *reopen).await
        }
        PrCommand::Suggestion { command } => suggestion(&ctx, cli, &repo, command).await,
        PrCommand::Reviews { target } => {
            let value = ctx
                .client
                .pulls(&repo.owner, &repo.name)
                .reviews_raw(resolve_target(&ctx, &repo, target.as_deref()).await?)
                .await?;
            show_value(cli, &value);
            Ok(())
        }
        PrCommand::Reviewers { command } => {
            let pulls = ctx.client.pulls(&repo.owner, &repo.name);
            let value = match command {
                PrReviewersCommand::List { target } => {
                    pulls
                        .reviewers_with_teams(
                            resolve_target(&ctx, &repo, Some(target.as_str())).await?,
                        )
                        .await?
                }
                PrReviewersCommand::Add { target, username } => {
                    let handle = reviewers::handle(username)?;
                    reviewers::require_team_support(&ctx.client, &repo, [handle], None).await?;
                    let number = resolve_target(&ctx, &repo, Some(target.as_str())).await?;
                    reviewers::request(&pulls, number, handle).await?
                }
                PrReviewersCommand::Remove { target, username } => {
                    let handle = reviewers::handle(username)?;
                    reviewers::require_team_support(&ctx.client, &repo, [handle], None).await?;
                    let number = resolve_target(&ctx, &repo, Some(target.as_str())).await?;
                    reviewers::remove(&pulls, number, handle).await?;
                    serde_json::json!({"removed":handle})
                }
            };
            show_value(cli, &value);
            Ok(())
        }
        PrCommand::Queue { command } => queue(&ctx, cli, &repo, command).await,
    }
}

async fn close_with_comment(
    pulls: &ifg_client::Pulls<'_>,
    number: i64,
    current: &Value,
    comment: &str,
) -> Result<Value, AppError> {
    if comment.trim().is_empty() {
        return Err(AppError::Usage("comment cannot be empty".into()));
    }
    if current["supports_close_with_comment"] != true {
        return Err(AppError::Other("server does not support atomic PR closing comments; upgrade IronForge. No change was requested.".into()));
    }
    let version = current["updated_at"].as_str().ok_or_else(|| {
        AppError::Other("PR response lacks version; no change was requested".into())
    })?;
    Ok(pulls
        .close_with_comment_raw(number, version, current, comment)
        .await?)
}

async fn resolve_target(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    target: Option<&str>,
) -> Result<i64, AppError> {
    workflow::resolve(ctx, repo, target).await
}

/// Resolve the repository for a command. A PR URL names its repository when
/// `-R` is absent and must agree with `-R` when both are given.
fn select_repo(
    ctx: &super::CommandContext,
    repo_arg: Option<&str>,
    selector: Option<&str>,
) -> Result<RepoContext, AppError> {
    if let Some(raw) = selector.filter(|raw| resolve::is_url_like(raw)) {
        let parsed = resolve::parse_pull_url(raw).ok_or_else(|| {
            AppError::Usage(format!(
                "invalid pull request URL '{raw}'; expected https://HOST[/BASE]/OWNER/REPO/pull/NUMBER"
            ))
        })?;
        let repo = match repo_arg {
            Some(_) => resolve_repo(repo_arg, &ctx.host)?,
            None => RepoContext {
                owner: parsed.owner.clone(),
                name: parsed.name.clone(),
            },
        };
        resolve::validate_url_for(&parsed, ctx, &repo)?;
        return Ok(repo);
    }
    resolve_repo(repo_arg, &ctx.host)
}

async fn set_pr_state(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    number: i64,
    state: &str,
) -> Result<(), AppError> {
    let options = UpdatePrOptions {
        state: Some(state.into()),
        ..Default::default()
    };
    let value = ctx
        .client
        .pulls(&repo.owner, &repo.name)
        .update_raw(number, &options)
        .await?;
    show_value(cli, &value);
    Ok(())
}

fn show_value(cli: &Cli, value: &Value) {
    if let Some(template) = &cli.template {
        if let Some(items) = value.as_array() {
            output::print_template(items, template);
        } else {
            output::print_template(std::slice::from_ref(value), template);
        }
    } else {
        output::print_json(value);
    }
}

async fn list(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    state: Option<&str>,
    limit: Option<u64>,
    filters: &PrFilters,
    query: Option<&str>,
) -> Result<(), AppError> {
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    let items = if let Some(query) = query {
        let mut args: Vec<_> = [
            ("query", Some(query)),
            ("state", state),
            ("author", filters.author.as_deref()),
            ("assignee", filters.assignee.as_deref()),
            ("base", filters.base.as_deref()),
            ("head", filters.head.as_deref()),
            (
                "draft",
                filters
                    .draft
                    .map(|value| if value { "true" } else { "false" }),
            ),
        ]
        .into_iter()
        .filter_map(|(key, value)| value.map(|value| (key, value)))
        .collect();
        args.extend(filters.label.iter().map(|label| ("label", label.as_str())));
        super::list_query::collect(ctx, repo, true, limit, &args).await?
    } else {
        workflow::filtered(ctx, repo, state.unwrap_or("open"), limit, filters).await?
    };
    if cli.structured() {
        show_value(cli, &Value::Array(items));
        return Ok(());
    }
    let prs: Vec<ifg_client::PullRequest> = items
        .into_iter()
        .map(serde_json::from_value)
        .collect::<Result<_, _>>()
        .map_err(|e| AppError::Other(format!("could not decode pull request: {e}")))?;
    let rows: Vec<Vec<String>> = prs
        .iter()
        .map(|pr| {
            vec![
                format!("#{}", pr.number),
                pr.state.clone(),
                pr.title.clone(),
                pr.branch_label(),
                short_date(pr.updated_at.as_deref()),
            ]
        })
        .collect();
    if rows.is_empty() {
        let state = state.unwrap_or(if query.is_some() { "matching" } else { "open" });
        output::line!("No {state} pull requests in {repo}.");
        return Ok(());
    }
    output::print_table(&["#", "STATE", "TITLE", "HEAD -> BASE", "UPDATED"], &rows);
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
    let pulls = ctx.client.pulls(&repo.owner, &repo.name);
    if cli.structured() {
        let mut value = pulls.get_raw(number).await?;
        if projects {
            let id = value["id"]
                .as_i64()
                .ok_or_else(|| AppError::Other("pull request response lacks stable ID".into()))?;
            value["projects"] = super::projects::memberships(ctx, "pr", id).await?;
        }
        if comments {
            let list = pulls.comments_raw(number).await?;
            value["comments"] = list;
        }
        match &cli.template {
            Some(template) => output::print_template(std::slice::from_ref(&value), template),
            None => output::print_json(&value),
        }
        return Ok(());
    }
    let pr = pulls.get(number).await?;
    let memberships = if projects {
        Some(super::projects::memberships(ctx, "pr", pr.id).await?)
    } else {
        None
    };
    let rows = vec![
        vec!["title".into(), pr.title.clone()],
        vec!["state".into(), pr.state.clone()],
        vec![
            "locked".into(),
            pr.lock_reason
                .as_ref()
                .map(|reason| format!("yes ({reason})"))
                .unwrap_or_else(|| {
                    if pr.discussion_locked {
                        "yes".into()
                    } else {
                        "no".into()
                    }
                }),
        ],
        vec!["draft".into(), pr.is_draft.to_string()],
        vec!["branches".into(), pr.branch_label()],
        vec![
            "head".into(),
            pr.head_sha.clone().unwrap_or_else(|| "—".into()),
        ],
        vec![
            "merge commit".into(),
            pr.merge_commit_sha.clone().unwrap_or_else(|| "—".into()),
        ],
        vec!["created".into(), short_date(pr.created_at.as_deref())],
        vec!["merged".into(), short_date(pr.merged_at.as_deref())],
        vec!["body".into(), pr.body.clone().unwrap_or_default()],
    ];
    output::print_table(&["FIELD", "VALUE"], &rows);
    if let Some(memberships) = memberships {
        output::print_json(&memberships);
    }

    if comments {
        let list = pulls.comments(number).await?;
        if list.is_empty() {
            output::line!("\nNo inline review comments.");
        } else {
            output::line!();
            for comment in &list {
                let location = match (&comment.path, comment.line) {
                    (Some(path), Some(line)) => format!("{path}:{line}"),
                    (Some(path), None) => path.clone(),
                    _ => "general".to_string(),
                };
                output::line!(
                    "{} (author {}, {}):\n  {}\n",
                    output::sanitize(&location),
                    comment
                        .author_id
                        .map(|id| id.to_string())
                        .unwrap_or_else(|| "—".into()),
                    short_date(comment.created_at.as_deref()),
                    output::sanitize(comment.body.trim()).replace('\n', "\n  ")
                );
            }
        }
    }
    Ok(())
}

/// `pr checks`: the combined status of the pull request's head commit. A
/// pending or failing check is data, not an error, so the exit code is 0
/// whenever the status was fetched.
async fn checks(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    number: i64,
    options: &CheckOptions,
) -> Result<(), AppError> {
    let (head_sha, status) = workflow::wait(ctx, repo, number, options).await?;
    render_checks(cli, number, &head_sha, &status)?;
    if options.report_only {
        return Ok(());
    }
    match status["state"].as_str() {
        Some("success") => Ok(()),
        Some("pending") => Err(AppError::Pending),
        _ => Err(AppError::Other(format!("PR #{number} checks did not pass"))),
    }
}

fn render_checks(cli: &Cli, number: i64, head_sha: &str, status: &Value) -> Result<(), AppError> {
    if cli.structured() {
        let value = serde_json::json!({
            "number": number,
            "head_sha": head_sha,
            "status": status,
        });
        show_value(cli, &value);
        return Ok(());
    }

    let short = output::sanitize(&head_sha.chars().take(7).collect::<String>());
    let state = status["state"].as_str().unwrap_or("unknown");
    output::line!("PR #{number} @ {short}  state: {}", output::sanitize(state));
    match status.get("statuses").and_then(Value::as_array) {
        None => output::line!(
            "The status response has no per-check list (statuses); use --json to inspect it."
        ),
        Some(checks) if checks.is_empty() => output::line!("No checks reported for this commit."),
        Some(checks) => {
            let rows: Vec<Vec<String>> = checks
                .iter()
                .map(|check| {
                    vec![
                        check_text(check, "context"),
                        check_text(check, "state"),
                        check_text(check, "description"),
                        check_text(check, "target_url"),
                    ]
                })
                .collect();
            output::print_table(&["CHECK", "STATE", "DESCRIPTION", "TARGET URL"], &rows);
        }
    }
    Ok(())
}

/// A string field of one check, sanitised for the terminal; `—` when absent.
fn check_text(check: &Value, key: &str) -> String {
    check
        .get(key)
        .and_then(Value::as_str)
        .map(output::sanitize)
        .unwrap_or_else(|| "—".into())
}

/// `pr create` flags, bundled to keep the handler signature sane.
#[derive(Debug, Clone)]
struct CreateArgs {
    pr_template: Option<String>,
    repo_template: bool,
    attachments: Vec<String>,
    base: Option<String>,
    head: Option<String>,
    title: Option<String>,
    body: Option<String>,
    body_file: Option<String>,
    draft: bool,
    editor: bool,
    fill: Option<fill::Mode>,
    reviewers: Vec<String>,
    labels: Vec<String>,
    assignees: Vec<String>,
    milestone: Option<String>,
    projects: Vec<String>,
    dry_run: bool,
}

async fn create(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    args: &CreateArgs,
) -> Result<(), AppError> {
    let uploads = super::attachment::prepare_uploads(&args.attachments).await?;
    if args.editor && args.body_file.is_some() {
        return Err(AppError::Usage(
            "--editor and --body-file are mutually exclusive".into(),
        ));
    }
    if args.editor {
        super::validate_editor()?;
    }
    let body = if args.repo_template {
        let template = ctx
            .client
            .pulls(&repo.owner, &repo.name)
            .template_raw()
            .await?;
        if template.is_null() {
            return Err(AppError::NotFound(format!(
                "no default PR template in {repo}"
            )));
        }
        Some(
            template["content"]
                .as_str()
                .ok_or_else(|| {
                    AppError::Other("invalid PR template response: missing content".into())
                })?
                .to_owned(),
        )
    } else if let Some(file) = args.pr_template.as_deref().or(args.body_file.as_deref()) {
        let text = super::read_input(file, "PR body")?;
        Some(super::strip_bom(&text).to_owned())
    } else {
        args.body.clone()
    };
    if (args.pr_template.is_some() || args.repo_template)
        && body.as_deref().is_none_or(|text| text.trim().is_empty())
    {
        return Err(AppError::Usage("the selected PR template is empty".into()));
    }
    let reviewers = reviewers::handles(&args.reviewers)?;
    let mut labels: Vec<String> = Vec::new();
    for raw in &args.labels {
        let name = raw.trim();
        if name.is_empty() {
            return Err(AppError::Usage("label name cannot be empty".into()));
        }
        if !labels.iter().any(|existing| existing == name) {
            labels.push(name.to_string());
        }
    }
    let mut assignees: Vec<String> = Vec::new();
    for raw in &args.assignees {
        let name = raw.trim();
        if name.is_empty() || name.chars().any(char::is_whitespace) {
            return Err(AppError::Usage(format!(
                "invalid assignee username {raw:?}"
            )));
        }
        if !assignees.iter().any(|existing| existing == name) {
            assignees.push(name.to_string());
        }
    }
    if assignees.iter().any(|name| name == "@me") {
        let me = ctx.client.users().me().await?;
        for name in assignees.iter_mut() {
            if name == "@me" {
                *name = me.username.clone();
            }
        }
    }
    // Resolve and validate everything before any write so a bad label,
    // assignee or milestone title creates nothing and needs no rollback.
    let milestone_id = match &args.milestone {
        Some(title) => Some(resolve_milestone(ctx, repo, title).await?),
        None => None,
    };
    if !labels.is_empty() {
        let known: Vec<ifg_client::Label> = ctx
            .client
            .labels(&repo.owner, &repo.name)
            .list()
            .collect()
            .await?;
        for label in &labels {
            if !known.iter().any(|item| item.name == *label) {
                return Err(AppError::Usage(format!(
                    "label '{label}' does not exist in {repo}; run `ifg label list`"
                )));
            }
        }
    }
    for username in &assignees {
        if let Err(error) = ctx.client.users().get(username).await {
            if error.status() == Some(404) {
                return Err(AppError::Usage(format!("unknown assignee: {username}")));
            }
            return Err(error.into());
        }
    }

    // Only a head taken from the current checkout must be pushed; an explicit
    // `--head` names a branch the server may already know. A dry run checks
    // nothing locally and never publishes a branch.
    let (head, head_is_local) = match &args.head {
        Some(head) => (head.clone(), false),
        None => (current_branch()?, true),
    };

    let (base, capabilities) = match &args.base {
        Some(base) => (base.clone(), None),
        None => {
            let value = ctx.client.repos().get_raw(&repo.owner, &repo.name).await?;
            let base = value["default_branch"].as_str().ok_or_else(|| {
                AppError::Other("repository response lacks its default branch".into())
            })?;
            (base.to_owned(), Some(value))
        }
    };

    reviewers::require_team_support(&ctx.client, repo, &reviewers, capabilities.as_ref()).await?;
    let project_plan = if args.projects.is_empty() {
        None
    } else {
        Some(super::project_links::preflight(ctx, &args.projects, &[], "pr", None).await?)
    };
    let linked_project_ids = project_plan
        .as_ref()
        .map(|plan| plan.add_ids())
        .unwrap_or_default();
    if head_is_local && !args.dry_run {
        ensure_branch_pushed(ctx, repo, &head)?;
    }

    let (title, body) = match args.fill {
        Some(mode) if args.title.is_none() || body.is_none() => {
            let (subject, notes) = fill::from_commits(ctx, repo, &head, &base, mode)?;
            (args.title.clone().or(Some(subject)), body.or(notes))
        }
        _ => (args.title.clone(), body),
    };
    // `--editor` replaces -t/-b with a composed file.
    let (title, body) = if args.editor {
        let (composed_title, composed_body) = super::compose_in_editor(
            title.as_deref().unwrap_or(""),
            body.as_deref().unwrap_or(""),
        )?;
        (Some(composed_title), Some(composed_body))
    } else {
        (title, body)
    };
    let title = match title {
        Some(title) => title,
        None => {
            head_commit_subject().ok_or_else(|| AppError::Usage("PR title required (-t)".into()))?
        }
    };

    let options = CreatePrOptions {
        title,
        body,
        head,
        base,
        draft: args.draft,
        milestone_id,
        dry_run: args.dry_run,
    };
    let pulls = ctx.client.pulls(&repo.owner, &repo.name);
    if args.dry_run {
        let mut value = pulls.create_raw(&options).await?;
        if value["dry_run"].as_bool() != Some(true) {
            return Err(AppError::Other(format!(
                "the server did not honor --dry-run (response: {value}); a pull request may have been created"
            )));
        }
        if !args.projects.is_empty() {
            value["projects"] = serde_json::json!(args.projects);
        }
        if reviewers.iter().any(|name| name.contains('/')) {
            value["requested_reviewers"] = serde_json::json!(reviewers);
        }
        if cli.structured() {
            show_value(cli, &value);
            return Ok(());
        }
        print_create_preview(
            repo,
            &value,
            args.milestone.as_deref(),
            &reviewers,
            &labels,
            &assignees,
        );
        if let Some(plan) = &project_plan {
            output::line!("Planned project changes: {}", plan.retry_flags());
        }
        return Ok(());
    }

    let operation = recovery::Operation::PrCreate;
    let scope = if cli.idempotency.is_none() {
        match capabilities {
            Some(value) => recovery::Scope::from_repository(ctx, operation, &value)?,
            None => recovery::Scope::resolve(ctx, repo, operation).await?,
        }
    } else {
        None
    };
    if scope.is_none() && !uploads.is_empty() {
        return Err(AppError::Other("server does not advertise recoverable PR attachments; upgrade IronForge before creating with --attach".into()));
    }
    let prepared = recovery::Upload::prepare(&uploads).await?;

    if let Some(scope) = scope {
        let request = serde_json::to_value(&options)
            .map_err(|_| AppError::Other("cannot serialize PR creation input".into()))?;
        let follow_ups = recovery::FollowUps {
            projects: project_plan
                .as_ref()
                .map(|plan| plan.recovery_targets())
                .unwrap_or_default(),
            uploads: prepared,
            reviewers,
            labels,
            assignees,
            ..Default::default()
        };
        return recovery::begin_create(
            ctx,
            cli,
            repo,
            scope,
            request,
            // An editor may change the template. In that case recover the
            // composed body, not the file that originally seeded it.
            if args.editor {
                None
            } else {
                args.body_file.as_deref().or(args.pr_template.as_deref())
            },
            follow_ups,
        )
        .await;
    }

    if cli.structured() {
        let value = pulls.create_raw(&options).await?;
        let number = value["number"]
            .as_i64()
            .ok_or_else(|| AppError::Other("created PR response lacks number".into()))?;
        if let Some(plan) = project_plan.clone() {
            let id = value["id"].as_i64().ok_or_else(|| AppError::Other(format!("PR #{number} created but lacks stable ID; project links and follow-ups not attempted")))?;
            super::project_links::apply(repo, "pr", number, id, plan).await.map_err(|error| AppError::Other(format!("PR #{number} was created; reviewers, labels and assignees were not attempted; retry them with: {}; {error}", pending_follow_up_commands(repo, number, &reviewers, &labels, &assignees))))?;
        }
        let failures = follow_ups(&pulls, number, &reviewers, &labels, &assignees).await;
        if !failures.is_empty() {
            let error = follow_up_error(ctx, repo, number, &failures);
            return Err(if args.projects.is_empty() {
                error
            } else {
                AppError::Other(format!(
                    "project IDs {:?} were linked to PR #{number} (stable ID {}); {error}",
                    linked_project_ids, value["id"]
                ))
            });
        }
        show_value(cli, &value);
        return Ok(());
    }
    let value = pulls.create_raw(&options).await?;
    let number = value["number"]
        .as_i64()
        .ok_or_else(|| AppError::Other("created PR response lacks number".into()))?;
    if let Some(plan) = project_plan {
        let id = value["id"].as_i64().ok_or_else(|| AppError::Other(format!("PR #{number} created but lacks stable ID; project links and follow-ups not attempted")))?;
        super::project_links::apply(repo, "pr", number, id, plan).await.map_err(|error| AppError::Other(format!("PR #{number} was created; reviewers, labels and assignees were not attempted; retry them with: {}; {error}", pending_follow_up_commands(repo, number, &reviewers, &labels, &assignees))))?;
    }
    output::line!(
        "Created {repo}#{}: {} ({} -> {})",
        number,
        value["title"].as_str().unwrap_or(""),
        value["head_branch"].as_str().unwrap_or(""),
        value["base_branch"].as_str().unwrap_or("")
    );
    let failures = follow_ups(&pulls, number, &reviewers, &labels, &assignees).await;
    if !failures.is_empty() {
        let error = follow_up_error(ctx, repo, number, &failures);
        return Err(if args.projects.is_empty() {
            error
        } else {
            AppError::Other(format!(
                "project IDs {:?} were linked to PR #{number} (stable ID {}); {error}",
                linked_project_ids, value["id"]
            ))
        });
    }
    for reviewer in &reviewers {
        output::line!("Requested review from {reviewer}.");
    }
    if !labels.is_empty() {
        output::line!("Added labels: {}.", labels.join(", "));
    }
    if !assignees.is_empty() {
        output::line!("Assigned: {}.", assignees.join(", "));
    }
    Ok(())
}

/// One failed follow-up after the PR was created: description, recovery
/// command, and the server error.
pub(super) struct FollowUpFailure {
    description: String,
    recovery: String,
}

/// Run every follow-up write after creation. Each reviewer is attempted on
/// its own; labels and assignees are added in one call per kind. Nothing stops
/// at the first failure so the report lists everything that still needs
/// recovery.
pub(super) async fn follow_ups(
    pulls: &ifg_client::Pulls<'_>,
    number: i64,
    reviewers: &[String],
    labels: &[String],
    assignees: &[String],
) -> Vec<FollowUpFailure> {
    let mut failures = Vec::new();
    for reviewer in reviewers {
        if let Err(error) = reviewers::request(pulls, number, reviewer).await {
            failures.push(FollowUpFailure {
                description: format!("request reviewer '{reviewer}' ({error})"),
                recovery: format!(
                    "ifg -R {{repo}} pr reviewers add {number} {}",
                    shell_quote(reviewer)
                ),
            });
        }
    }
    if !labels.is_empty() {
        if let Err(error) = pulls.add_labels_raw(number, labels).await {
            let flags = labels
                .iter()
                .map(|label| format!("--add-label {}", shell_quote(label)))
                .collect::<Vec<_>>()
                .join(" ");
            failures.push(FollowUpFailure {
                description: format!("add labels {} ({error})", labels.join(", ")),
                recovery: format!("ifg -R {{repo}} pr edit {number} {flags}"),
            });
        }
    }
    if !assignees.is_empty() {
        if let Err(error) = pulls.add_assignees_raw(number, assignees).await {
            let flags = assignees
                .iter()
                .map(|name| format!("--add-assignee {}", shell_quote(name)))
                .collect::<Vec<_>>()
                .join(" ");
            failures.push(FollowUpFailure {
                description: format!("add assignees {} ({error})", assignees.join(", ")),
                recovery: format!("ifg -R {{repo}} pr edit {number} {flags}"),
            });
        }
    }
    failures
}

/// Quote a value for the recovery command lines shown to the user.
fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ':'))
    {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

fn pending_follow_up_commands(
    repo: &RepoContext,
    number: i64,
    reviewers: &[String],
    labels: &[String],
    assignees: &[String],
) -> String {
    let repo = shell_quote(&output::sanitize(&repo.to_string()));
    let mut commands: Vec<String> = reviewers
        .iter()
        .map(|name| {
            format!(
                "ifg -R {repo} pr reviewers add {number} {}",
                shell_quote(name)
            )
        })
        .collect();
    if !labels.is_empty() || !assignees.is_empty() {
        let flags = labels
            .iter()
            .map(|value| format!("--add-label {}", shell_quote(value)))
            .chain(
                assignees
                    .iter()
                    .map(|value| format!("--add-assignee {}", shell_quote(value))),
            )
            .collect::<Vec<_>>()
            .join(" ");
        commands.push(format!("ifg -R {repo} pr edit {number} {flags}"));
    }
    if commands.is_empty() {
        "none".into()
    } else {
        commands.join("; ")
    }
}

pub(super) fn follow_up_error(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    number: i64,
    failures: &[FollowUpFailure],
) -> AppError {
    let url = crate::web::pr_url(&ctx.host.url, repo, number);
    let failed: Vec<String> = failures
        .iter()
        .map(|failure| failure.description.clone())
        .collect();
    let recovery: Vec<String> = failures
        .iter()
        .map(|failure| failure.recovery.replace("{repo}", &repo.to_string()))
        .collect();
    AppError::Other(format!(
        "created pull request {repo}#{number} ({url}), but follow-up operations failed: {}; recover with: {}",
        failed.join("; "),
        recovery.join("; ")
    ))
}

async fn resolve_milestone(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    title: &str,
) -> Result<i64, AppError> {
    let milestones: Vec<ifg_client::Milestone> = ctx
        .client
        .milestones(&repo.owner, &repo.name)
        .list()
        .collect()
        .await?;
    let mut matching: Vec<_> = milestones
        .into_iter()
        .filter(|milestone| milestone.title == title)
        .collect();
    match matching.len() {
        0 => Err(AppError::Usage(format!(
            "no milestone '{title}' in {repo}; run `ifg milestone list`"
        ))),
        1 => Ok(matching.remove(0).id),
        _ => Err(AppError::Usage(format!(
            "multiple milestones titled '{title}' in {repo}; resolve the duplicate first"
        ))),
    }
}

fn print_create_preview(
    repo: &RepoContext,
    value: &Value,
    milestone: Option<&str>,
    reviewers: &[String],
    labels: &[String],
    assignees: &[String],
) {
    output::line!("Dry run: no pull request was created and no branch was published.");
    if let Some(would) = value["would"].as_array().and_then(|items| items.first()) {
        output::line!(
            "would create {repo}#{}: {} -> {} ({})",
            would["number"].as_i64().unwrap_or(0),
            would["head_branch"].as_str().unwrap_or("?"),
            would["base_branch"].as_str().unwrap_or("?"),
            if would["draft"].as_bool() == Some(true) {
                "draft"
            } else {
                "open"
            }
        );
        if would["publishes_pull_ref"].as_bool() == Some(true) {
            output::line!(
                "would publish refs/pull/{}/head at {}",
                would["number"].as_i64().unwrap_or(0),
                would["head_sha"].as_str().unwrap_or("?")
            );
        } else if value["head_branch_found"].as_bool() == Some(false) {
            output::line!(
                "head branch was not found on the server; it would need to be pushed first"
            );
        }
        if value["base_branch_found"].as_bool() == Some(false) {
            output::line!("base branch was not found on the server");
        }
    }
    if let Some(milestone) = milestone {
        output::line!("milestone: {milestone}");
    }
    if !reviewers.is_empty() {
        output::line!("would request reviewers: {}", reviewers.join(", "));
    }
    if !labels.is_empty() {
        output::line!("would add labels: {}", labels.join(", "));
    }
    if !assignees.is_empty() {
        output::line!("would assign: {}", assignees.join(", "));
    }
    if let Some(existing) = value["existing_open_pull_requests"].as_array() {
        if !existing.is_empty() {
            output::line!(
                "existing open pull requests for these branches: {}",
                existing
                    .iter()
                    .map(|number| format!("#{number}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
    }
    if let Some(not_evaluated) = value["not_evaluated"].as_array() {
        let items: Vec<&str> = not_evaluated.iter().filter_map(Value::as_str).collect();
        if !items.is_empty() {
            output::line!("not evaluated: {}", items.join(", "));
        }
    }
}

/// Current branch via `git symbolic-ref --short HEAD`.
pub(crate) fn current_branch() -> Result<String, AppError> {
    let output = crate::git::command()
        .args(["symbolic-ref", "--short", "HEAD"])
        .output()
        .map_err(|e| AppError::Other(format!("could not run git: {e}")))?;
    if !output.status.success() {
        return Err(AppError::Usage(
            "not inside a git work tree; pass --head BRANCH".into(),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// First commit subject of HEAD, as a default PR title.
fn head_commit_subject() -> Option<String> {
    let output = crate::git::command()
        .args(["log", "-1", "--pretty=%s"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let subject = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if subject.is_empty() {
        None
    } else {
        Some(subject)
    }
}

/// Fail unless `branch` is on the remote that corresponds to the target
/// repository.
///
/// Checking any `refs/remotes/*/<branch>` was not enough: a `backup` remote (or
/// a stale `origin`) could satisfy it while the target repository stayed
/// behind. Only remotes whose URL parses to `repo` on the resolved host count,
/// and an upstream pointing somewhere else is refused too.
fn ensure_branch_pushed(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    branch: &str,
) -> Result<(), AppError> {
    let remotes = matching_remotes(ctx, repo);
    if remotes.is_empty() {
        return Err(AppError::Other(format!(
            "no git remote points at {repo} on {}; add one or pass --head",
            ctx.host.url
        )));
    }

    if let Some((upstream_remote, upstream)) = upstream_ref(branch) {
        if !remotes.iter().any(|name| name == &upstream_remote) {
            return Err(AppError::Other(format!(
                "branch '{branch}' tracks {upstream}, which is not {repo} on {}; \
                 push it to {repo} first",
                ctx.host.url
            )));
        }
        // The API receives the local branch's name as `head`. An upstream
        // such as origin/published does not prove origin/feature has HEAD.
        let target = format!("{upstream_remote}/{branch}");
        let target_ref = format!("refs/remotes/{target}");
        match rev_count(&format!("{target_ref}..HEAD")) {
            Some(0) => Ok(()),
            Some(count) => Err(AppError::Other(format!(
                "{count} local commit(s) on '{branch}' are not pushed to {target}; \
                 push first: git push {upstream_remote} {branch}"
            ))),
            // Cannot tell: refuse rather than create a PR that may lack commits.
            None => Err(AppError::Other(format!(
                "could not compare '{branch}' with {target}; \
                 push first: git push {upstream_remote} {branch}"
            ))),
        }
    } else if remotes
        .iter()
        .any(|name| remote_tracking_matches_head(name, branch))
    {
        // Pushed without `-u`: no upstream, but the right remote has HEAD.
        Ok(())
    } else {
        Err(AppError::Other(format!(
            "branch '{branch}' is not pushed to {repo} on {}; run: git push {} {branch}",
            ctx.host.url,
            remotes.first().map(String::as_str).unwrap_or("origin")
        )))
    }
}

/// Remotes whose URL resolves to `repo` on the resolved host.
fn matching_remotes(ctx: &super::CommandContext, repo: &RepoContext) -> Vec<String> {
    crate::git::git_remotes()
        .into_iter()
        .filter(|(_, remote)| {
            remote.owner == repo.owner
                && remote.name == repo.name
                && crate::context::remote_matches_url(remote, &ctx.host.url)
        })
        .map(|(name, _)| name)
        .collect()
}

/// The configured upstream's remote and display name. Git supplies the remote
/// explicitly because remote names may themselves contain `/`.
fn upstream_ref(branch: &str) -> Option<(String, String)> {
    let output = crate::git::command()
        .args([
            "for-each-ref",
            "--format=%(upstream:remotename)%00%(upstream:short)",
            &format!("refs/heads/{branch}"),
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let (remote, name) = text.trim_end().split_once('\0')?;
    (!remote.is_empty() && !name.is_empty()).then(|| (remote.to_string(), name.to_string()))
}

fn rev_count(range: &str) -> Option<u64> {
    let output = crate::git::command()
        .args(["rev-list", "--count", range])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout).trim().parse().ok()
}

fn git_rev_parse(reference: &str) -> Option<String> {
    let output = crate::git::command()
        .args(["rev-parse", "--verify", "--quiet", reference])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!sha.is_empty()).then_some(sha)
}

/// Whether `<remote>/<branch>` already points at HEAD.
fn remote_tracking_matches_head(remote: &str, branch: &str) -> bool {
    let Some(head) = git_rev_parse("HEAD") else {
        return false;
    };
    git_rev_parse(&format!("refs/remotes/{remote}/{branch}")).as_deref() == Some(head.as_str())
}

/// Parsed `pr merge` flags. With `auto`, `expected_head` binds the
/// auto-merge to that commit instead of being refused.
struct MergeArgs<'a> {
    number: i64,
    strategy: Option<MergeStrategy>,
    auto: bool,
    expected_head: Option<&'a str>,
    subject: Option<&'a str>,
    body: Option<&'a str>,
}

// Legacy servers ignore an unknown expected_head_sha field and can merge
// immediately, before any compensating request could possibly run.
async fn require_head_binding(pulls: &ifg_client::Pulls<'_>, number: i64) -> Result<(), AppError> {
    let pr = pulls.get_raw(number).await?;
    if pr["supports_expected_head_binding"] != true {
        return Err(AppError::Other(
            "server does not advertise expected-head binding; upgrade IronForge before scheduling a pinned merge (nothing was changed)".into(),
        ));
    }
    Ok(())
}

async fn execute_merge(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    args: &MergeArgs<'_>,
) -> Result<Value, AppError> {
    let MergeArgs {
        number,
        strategy,
        auto,
        expected_head,
        subject,
        body,
    } = *args;
    let pulls = ctx.client.pulls(&repo.owner, &repo.name);
    if auto {
        if expected_head.is_some() {
            require_head_binding(&pulls, number).await?;
        }
        let value = pulls
            .enable_auto_merge_with_method(number, strategy, expected_head)
            .await?;
        if let Some(expected) = expected_head {
            if value["expected_head_sha"].as_str() != Some(expected) {
                // An older server ignored the binding and enabled an unbound
                // auto-merge. Turn it off instead of leaving a merge that could
                // take a commit the caller never reviewed.
                let cleanup = pulls.disable_auto_merge_raw(number).await;
                let suffix = match cleanup {
                    Ok(_) => "auto-merge was turned off".to_string(),
                    Err(error) => format!(
                        "turning auto-merge off also failed ({error}); run `ifg -R {repo} pr merge {number} --disable-auto`"
                    ),
                };
                return Err(AppError::Other(format!(
                    "server did not confirm the expected-head binding for auto-merge (an older IronForge server may ignore expected_head_sha); {suffix}"
                )));
            }
        }
        // Enabling auto-merge can merge the PR immediately. Report what
        // actually happened, including the nested cleanup result.
        let status = value["status"].as_str();
        let method = output::sanitize(
            value["merge"]["strategy"]
                .as_str()
                .or_else(|| value["strategy"].as_str())
                .unwrap_or_else(|| strategy.unwrap_or(MergeStrategy::Merge).as_str()),
        );
        let message = match status {
            Some("merged") => {
                let sha = short_sha(&value["merge"]["merge_commit_sha"]);
                format!("Merged {repo}#{number} ({method}): {sha}")
            }
            Some("pending") => format!("Auto-merge pending for {repo}#{number} ({method})."),
            Some("canceled") => format!("Auto-merge canceled for {repo}#{number}."),
            Some("disabled") => format!("Auto-merge disabled for {repo}#{number}."),
            None if value["enabled"] == true => {
                format!("Auto-merge enabled for {repo}#{number} ({method}).")
            }
            _ => format!(
                "Auto-merge for {repo}#{number}: {}.",
                field(&value, "status", "status unavailable")
            ),
        };
        if cli.structured() {
            show_value(cli, &value);
            eprintln!("{message}");
        } else {
            output::line!("{message}");
            if status == Some("merged") {
                print_branch_cleanup(&value["merge"]["branch_cleanup"]);
            } else {
                if let Some(reason) = value["reason"].as_str().filter(|s| !s.is_empty()) {
                    output::line!("{}", output::sanitize(reason));
                }
                if let Some(expected) = expected_head.filter(|_| {
                    status == Some("pending") || (status.is_none() && value["enabled"] == true)
                }) {
                    output::line!("Bound to head commit {}.", short_merge_sha(expected));
                }
            }
        }
        return Ok(value);
    }
    if subject.is_some() || body.is_some() {
        let pr = pulls.get_raw(number).await?;
        if pr["supports_merge_message"] != true
            || expected_head.is_some() && pr["supports_expected_head_binding"] != true
        {
            return Err(AppError::Other("server does not support the requested merge options; upgrade IronForge to use a custom commit message".into()));
        }
    }
    let value = pulls
        .merge_with_method_raw(number, strategy, expected_head, subject, body)
        .await
        .inspect_err(|error| {
            if !cli.structured()
                && error.status() == Some(409)
                && error.reason() == Some("REF_ADVANCED")
            {
                eprintln!("rerun 'ifg pr checks {number}' to read the current head");
            }
        })?;
    if cli.structured() {
        show_value(cli, &value);
        return Ok(value);
    }
    let outcome: ifg_client::MergeOutcome =
        serde_json::from_value(value.clone()).map_err(|source| ifg_client::Error::Decode {
            body_snippet: "merge response".to_string(),
            source,
        })?;
    match outcome.merge_commit_sha {
        Some(sha) => output::line!(
            "Merged {repo}#{number} ({}): {}",
            outcome
                .strategy
                .as_deref()
                .unwrap_or_else(|| strategy.unwrap_or(MergeStrategy::Merge).as_str()),
            short_merge_sha(&sha)
        ),
        None => output::line!("Merged {repo}#{number}."),
    }
    print_branch_cleanup(&value["branch_cleanup"]);
    Ok(value)
}

fn print_branch_cleanup(cleanup: &Value) {
    let branch = field(cleanup, "branch", "");
    match cleanup["status"].as_str() {
        Some("deleted") => output::line!("Deleted the merged source branch {branch}."),
        Some("skipped" | "failed") => output::line!(
            "Source branch {branch} kept. {}. {}.",
            field(cleanup, "reason", "Cleanup did not run"),
            field(cleanup, "remediation", "Review the source branch"),
        ),
        _ => {}
    }
}

fn strategy_flag(merge: bool, squash: bool, rebase: bool) -> Option<MergeStrategy> {
    match (merge, squash, rebase) {
        (true, _, _) => Some(MergeStrategy::Merge),
        (_, true, _) => Some(MergeStrategy::Squash),
        (_, _, true) => Some(MergeStrategy::Rebase),
        _ => None,
    }
}

/// Shorten a server-supplied SHA on character boundaries. Byte slicing can
/// panic when the server returns multi-byte UTF-8.
fn short_merge_sha(sha: &str) -> String {
    sha.chars().take(12).collect()
}

fn parse_strategy(name: &str) -> MergeStrategy {
    match name {
        "squash" => MergeStrategy::Squash,
        "rebase" => MergeStrategy::Rebase,
        _ => MergeStrategy::Merge,
    }
}

/// A server string for the terminal: sanitized, `fallback` when absent.
fn field(value: &Value, key: &str, fallback: &str) -> String {
    output::sanitize(value[key].as_str().unwrap_or(fallback))
}

fn short_sha(value: &Value) -> String {
    match value.as_str() {
        Some(sha) => output::sanitize(&sha.chars().take(12).collect::<String>()),
        None => "—".to_string(),
    }
}

/// The human view of `merge-readiness`. File content (conflict excerpts) is
/// deliberately left out: it is user data, and `--json` carries it.
fn print_readiness(repo: &RepoContext, number: i64, value: &Value) {
    let verdict = match value["ready"].as_bool() {
        Some(true) => "READY",
        Some(false) => "NOT READY",
        None => "UNKNOWN",
    };
    output::line!(
        "{repo}#{number} ({}): {verdict}",
        field(value, "strategy", "merge")
    );
    let reasons: Vec<String> = value["ready_reason"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(output::sanitize)
        .collect();
    if !reasons.is_empty() {
        output::line!("reasons: {}", reasons.join(", "));
    }
    output::line!(
        "head {} @ {}   base {} @ {}",
        field(&value["head"], "ref", "?"),
        short_sha(&value["head"]["sha"]),
        field(&value["base"], "ref", "?"),
        short_sha(&value["base"]["sha"]),
    );
    let merge = &value["merge"];
    let conflict_files = merge["conflict_files"].as_u64().unwrap_or(0);
    if conflict_files > 0 {
        output::line!("conflicts: {conflict_files} file(s)");
        for file in merge["conflicts"].as_array().into_iter().flatten() {
            output::line!(
                "  {}  {}",
                field(file, "kind", "?"),
                field(file, "path", "?")
            );
        }
        if let Some(next) = merge["continue_with"].as_str() {
            output::line!(
                "  (list cut; continue with --conflicts-after '{}')",
                output::sanitize(next)
            );
        }
    }
    let gates: Vec<&Value> = value["gates"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|gate| matches!(gate["result"].as_str(), Some("FAIL" | "WARN" | "UNKNOWN")))
        .collect();
    if !gates.is_empty() {
        output::line!("gates:");
        for gate in gates {
            output::line!(
                "  {}  {}  {}",
                field(gate, "result", "?"),
                field(gate, "code", "?"),
                field(gate, "detail", "")
            );
        }
    }
    if let Some(checks) = value["required_checks"]["checks"].as_array() {
        if !checks.is_empty() {
            output::line!("required checks:");
            for check in checks {
                output::line!(
                    "  {}  {}",
                    field(check, "result", "?"),
                    field(check, "name", "?")
                );
            }
        }
    }
    for item in value["unavailable"].as_array().into_iter().flatten() {
        output::line!(
            "could not judge: {}  {}",
            field(item, "code", "?"),
            field(item, "detail", "")
        );
    }
    let actions = value["actions"].as_array().map_or(&[][..], Vec::as_slice);
    if !actions.is_empty() {
        output::line!("next:");
        for action in actions {
            output::line!(
                "  {} {}  {}",
                field(action, "method", "?"),
                field(action, "path", "?"),
                field(action, "effect", "")
            );
        }
    }
}

fn print_update_branch(repo: &RepoContext, number: i64, value: &Value) {
    if value["outcome"].as_str() == Some("already_up_to_date") {
        output::line!("{repo}#{number}: the head branch already contains the base branch.");
    } else if value["dry_run"].as_bool() == Some(true) {
        output::line!("Dry run: nothing was written. The server would do this:");
        output::print_json(value);
    } else {
        let action = if value["strategy"] == "rebase" {
            "Rebased"
        } else {
            "Updated"
        };
        output::line!(
            "{action} the head branch of {repo}#{number}: {} (was {})",
            short_sha(&value["head_sha_after"]),
            short_sha(&value["head_sha_before"])
        );
    }
}

fn review_action(approve: bool, request_changes: bool) -> ReviewAction {
    if approve {
        ReviewAction::Approve
    } else if request_changes {
        ReviewAction::RequestChanges
    } else {
        ReviewAction::Comment
    }
}

async fn review(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    number: i64,
    action: ReviewAction,
    body: Option<String>,
) -> Result<(), AppError> {
    let value = ctx
        .client
        .pulls(&repo.owner, &repo.name)
        .review_raw(number, action, body.as_deref())
        .await?;
    super::show(cli, &value);
    Ok(())
}

fn short_date(iso: Option<&str>) -> String {
    crate::output::human_time(iso)
}

/// `git fetch <url> <refspec>` wrapper for commands that only need the fetch
/// side effect. The token is passed through GIT_CONFIG_* so it never lands in
/// argv or a stored remote URL.
pub(super) fn fetch_ref(
    ctx: &super::CommandContext,
    url: &str,
    refspec: &str,
) -> Result<(), AppError> {
    local_checkout::fetch_ref(ctx, url, refspec).map(|_| ())
}

/// Allow exactly one fully qualified source ref. Git validates the ref name
/// without interpreting it as a fetch refspec or expanding a wildcard.
pub(super) fn safe_fetch_ref(reference: &str) -> bool {
    local_checkout::safe_fetch_ref(reference)
}

/// Whether a local branch with this name exists.
fn branch_exists(name: &str) -> bool {
    local_checkout::branch_exists(name)
}

/// Run a git command, erroring with its stderr when it fails.
pub(super) fn git_success(args: &[&str]) -> Result<(), AppError> {
    local_checkout::git_success_in(args, None)
}

async fn disable_auto_merge(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    number: i64,
) -> Result<(), AppError> {
    let value = ctx
        .client
        .pulls(&repo.owner, &repo.name)
        .disable_auto_merge_raw(number)
        .await?;
    if cli.structured() {
        show_value(cli, &value);
        return Ok(());
    }
    output::line!("Auto-merge disabled for {repo}#{number}.");
    Ok(())
}

async fn resolve_thread(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    number: i64,
    comment: i64,
    reopen: bool,
) -> Result<(), AppError> {
    let value = ctx
        .client
        .pulls(&repo.owner, &repo.name)
        .set_thread_resolution_raw(number, comment, !reopen)
        .await?;
    if cli.structured() {
        show_value(cli, &value);
        return Ok(());
    }
    let action = if reopen { "Reopened" } else { "Resolved" };
    output::line!("{action} review thread on {repo}#{number} (comment #{comment}).");
    Ok(())
}

async fn suggestion(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    command: &PrSuggestionCommand,
) -> Result<(), AppError> {
    let (target, comments, dry_run) = match command {
        PrSuggestionCommand::Preview { target, comments } => (target, comments, true),
        PrSuggestionCommand::Apply {
            target,
            comments,
            dry_run,
        } => (target, comments, *dry_run),
    };
    let number = resolve::resolve_number(ctx, repo, Some(target)).await?;
    let pulls = ctx.client.pulls(&repo.owner, &repo.name);
    let value = if dry_run {
        pulls
            .preview_suggestions_raw(number, comments)
            .await
            .map_err(|error| {
                if error.status() == Some(404)
                    || matches!(&error, ifg_client::Error::Decode { body_snippet, .. }
                        if body_snippet.trim_start().to_ascii_lowercase().starts_with("<!doctype html"))
                {
                    AppError::NotFound(
                        "suggestion preview is not available on this server; upgrade IronForge (HTTP 404); nothing was applied"
                            .into(),
                    )
                } else {
                    AppError::Client(error)
                }
            })?
    } else if comments.len() == 1 {
        pulls.apply_suggestion_raw(number, comments[0]).await?
    } else {
        pulls.apply_suggestions_raw(number, comments).await?
    };
    if cli.structured() {
        show_value(cli, &value);
        return Ok(());
    }
    if dry_run || value["dry_run"].as_bool() == Some(true) {
        print_suggestion_preview(repo, number, &value);
        return Ok(());
    }
    let commit = value["commit_sha"].as_str().map(short_merge_sha);
    match commit {
        Some(sha) => output::line!(
            "Applied {} suggestion(s) to {repo}#{number} in commit {sha}.",
            comments.len()
        ),
        None => output::line!(
            "Applied {} suggestion(s) to {repo}#{number}.",
            comments.len()
        ),
    }
    Ok(())
}

fn print_suggestion_preview(repo: &RepoContext, number: i64, value: &Value) {
    output::line!("Dry run: no commit was created for {repo}#{number}.");
    if let Some(head) = value["head_sha"].as_str() {
        output::line!("head {}", short_merge_sha(head));
    }
    if let Some(message) = value["message"].as_str() {
        output::line!("{}", output::sanitize(message));
    }
    if let Some(files) = value["files"].as_array() {
        for file in files {
            let path = output::sanitize(file["path"].as_str().unwrap_or("?"));
            let ids: Vec<String> = file["comment_ids"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_i64)
                .map(|id| format!("#{id}"))
                .collect();
            output::line!("  {path} (suggestions {})", ids.join(", "));
            if let (Some(before), Some(after)) = (file["before"].as_str(), file["after"].as_str()) {
                print_line_preview(before, after);
            }
        }
    }
    if let Some(not_evaluated) = value["not_evaluated"].as_array() {
        let items: Vec<&str> = not_evaluated.iter().filter_map(Value::as_str).collect();
        if !items.is_empty() {
            output::line!("not evaluated: {}", items.join(", "));
        }
    }
}

/// Minimal line preview: show removed/added lines around the change without
/// claiming to be a full patch.
fn print_line_preview(before: &str, after: &str) {
    let old: Vec<&str> = before.lines().collect();
    let new: Vec<&str> = after.lines().collect();
    let mut prefix = 0usize;
    while prefix < old.len() && prefix < new.len() && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix + prefix < old.len()
        && suffix + prefix < new.len()
        && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let old_end = old.len() - suffix;
    let new_end = new.len() - suffix;
    for line in &old[prefix..old_end] {
        output::line!("    - {line}");
    }
    for line in &new[prefix..new_end] {
        output::line!("    + {line}");
    }
}

async fn queue(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    command: &PrQueueCommand,
) -> Result<(), AppError> {
    let pulls = ctx.client.pulls(&repo.owner, &repo.name);
    match command {
        PrQueueCommand::List => {
            let value = pulls.merge_queue_raw().await?;
            if cli.structured() {
                show_value(cli, &value);
                return Ok(());
            }
            let entries = value.as_array().map(Vec::as_slice).unwrap_or(&[]);
            if entries.is_empty() {
                output::line!("Merge queue is empty for {repo}.");
                return Ok(());
            }
            let rows: Vec<Vec<String>> = entries
                .iter()
                .map(|entry| {
                    vec![
                        entry["position"].as_i64().unwrap_or(0).to_string(),
                        format!("#{}", entry["pr_number"].as_i64().unwrap_or(0)),
                        entry["status"].as_str().unwrap_or("?").to_string(),
                        entry["strategy"].as_str().unwrap_or("?").to_string(),
                        output::sanitize(entry["title"].as_str().unwrap_or("")),
                    ]
                })
                .collect();
            output::print_table(&["POS", "PR", "STATE", "STRATEGY", "TITLE"], &rows);
            Ok(())
        }
        PrQueueCommand::Add {
            target,
            squash,
            rebase,
            merge,
            expected_head,
        } => {
            let number = resolve::resolve_number(ctx, repo, Some(target)).await?;
            let strategy = strategy_flag(*merge, *squash, *rebase);
            if expected_head.is_some() {
                require_head_binding(&pulls, number).await?;
            }
            let value = pulls
                .enqueue_merge_queue_with_method_raw(number, strategy, expected_head.as_deref())
                .await?;
            if let Some(expected) = expected_head.as_deref() {
                if value["entry"]["expected_head_sha"].as_str() != Some(expected) {
                    let cleanup = pulls.remove_from_merge_queue(number).await;
                    let suffix = match cleanup {
                        Ok(()) => "the queue entry was removed".to_string(),
                        Err(error) => format!(
                            "removing the queue entry also failed ({error}); run `ifg -R {repo} pr queue remove {number}`"
                        ),
                    };
                    return Err(AppError::Other(format!(
                        "server did not confirm the expected-head binding for the merge queue (an older IronForge server may ignore expected_head_sha); {suffix}"
                    )));
                }
            }
            if cli.structured() {
                show_value(cli, &value);
                return Ok(());
            }
            let method = output::sanitize(
                value["entry"]["strategy"]
                    .as_str()
                    .unwrap_or_else(|| strategy.unwrap_or(MergeStrategy::Merge).as_str()),
            );
            output::line!("Added {repo}#{number} to the merge queue ({method}).");
            if let Some(expected) = expected_head.as_deref() {
                output::line!("Bound to head commit {}.", short_merge_sha(expected));
            }
            if let Some(reason) = value["process"]["waiting_reason"].as_str() {
                output::line!("waiting: {}", output::sanitize(reason));
            }
            if let Some(failed) = value["process"]["failed"].as_array() {
                if !failed.is_empty() {
                    output::line!(
                        "merge queue failed {} entry(ies); see `ifg pr queue list` and the PR timeline.",
                        failed.len()
                    );
                }
            }
            if let Some(cleanups) = value["process"]["branch_cleanup"].as_object() {
                for cleanup in cleanups.values() {
                    print_branch_cleanup(cleanup);
                }
            }
            if let Some(merged) = value["process"]["merged"].as_array() {
                if !merged.is_empty() {
                    output::line!("merge queue processed {} entry(ies).", merged.len());
                }
            }
            Ok(())
        }
        PrQueueCommand::Remove { target } => {
            let number = resolve::resolve_number(ctx, repo, Some(target)).await?;
            pulls.remove_from_merge_queue(number).await?;
            let value = json!({"removed": true, "number": number});
            if cli.structured() {
                show_value(cli, &value);
                return Ok(());
            }
            output::line!("Removed {repo}#{number} from the merge queue.");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{safe_fetch_ref, short_merge_sha};

    #[test]
    fn fetch_ref_accepts_qualified_branches_and_pull_mirrors() {
        for reference in [
            "refs/heads/main",
            "refs/heads/feature/c++",
            "refs/pull/42/head",
        ] {
            assert!(safe_fetch_ref(reference), "{reference}");
        }
    }

    #[test]
    fn merge_sha_truncates_on_character_boundaries() {
        assert_eq!(short_merge_sha("0123456789abcdef"), "0123456789ab");
        assert_eq!(short_merge_sha("0123456789a中def"), "0123456789a中");
        assert_eq!(short_merge_sha("中文"), "中文");
    }

    #[test]
    fn fetch_ref_rejects_refspecs_and_git_options() {
        for reference in [
            "",
            "-x",
            "+x:refs/heads/main",
            "refs/heads/main:refs/heads/main",
            "HEAD:refs/heads/main",
            "refs/heads/a b",
            "refs/heads/a..b",
            "refs/heads/a@{b",
            "refs/heads/a.lock",
            "refs/heads/a\\b",
            "refs/heads/a\nb",
            "refs/heads/a~1",
            "refs/heads/a^",
            "refs/heads/a?",
            "refs/heads/a*",
            "refs/heads/a[1]",
        ] {
            assert!(!safe_fetch_ref(reference), "{reference}");
        }
    }
}
