//! `ifg pr edit`: metadata, base branch, milestone, and incremental labels and
//! assignees. Inputs and server capabilities are checked before writing where
//! possible; every response is verified so an older server that silently
//! ignores a field is reported instead of treated as success.

use serde_json::Value;

use super::resolve;
use crate::cli::Cli;
use crate::cmd::{recovery, CommandContext};
use crate::context::RepoContext;
use crate::error::AppError;
use ifg_client::UpdatePrOptions;

#[derive(Default)]
pub(super) struct EditArgs {
    pub target: Option<String>,
    pub attachments: Vec<String>,
    pub add_project: Vec<String>,
    pub remove_project: Vec<String>,
    pub expected_object_id: Option<i64>,
    pub title: Option<String>,
    pub body: Option<String>,
    pub body_file: Option<String>,
    pub base: Option<String>,
    pub milestone: Option<String>,
    pub remove_milestone: bool,
    pub add_label: Vec<String>,
    pub remove_label: Vec<String>,
    pub add_assignee: Vec<String>,
    pub remove_assignee: Vec<String>,
    pub add_reviewer: Vec<String>,
    pub remove_reviewer: Vec<String>,
    pub draft: bool,
    pub ready: bool,
}

fn clean_list(kind: &str, values: &[String]) -> Result<Vec<String>, AppError> {
    let mut cleaned: Vec<String> = Vec::new();
    for raw in values {
        let name = raw.trim();
        if name.is_empty() {
            return Err(AppError::Usage(format!("{kind} cannot be empty")));
        }
        if kind == "assignee" && name.chars().any(char::is_whitespace) {
            return Err(AppError::Usage(format!(
                "invalid assignee username {raw:?}"
            )));
        }
        if !cleaned.iter().any(|existing| existing == name) {
            cleaned.push(name.to_string());
        }
    }
    Ok(cleaned)
}

fn check_intersection(kind: &str, add: &[String], remove: &[String]) -> Result<(), AppError> {
    if let Some(common) = add.iter().find(|name| remove.contains(name)) {
        return Err(AppError::Usage(format!(
            "{kind} '{common}' cannot be both added and removed"
        )));
    }
    Ok(())
}

fn string_list(value: &Value, field: &str) -> Vec<String> {
    value[field]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn parse_labels_field(value: &Value) -> Vec<String> {
    match &value["labels"] {
        Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                item.as_str()
                    .map(str::to_string)
                    .or_else(|| item["name"].as_str().map(str::to_string))
            })
            .collect(),
        Value::String(raw) => serde_json::from_str::<Vec<String>>(raw).unwrap_or_else(|_| {
            raw.split(',')
                .map(|item| item.trim().to_string())
                .filter(|item| !item.is_empty())
                .collect()
        }),
        _ => Vec::new(),
    }
}

fn applied_summary(labels: &Option<Vec<String>>, assignees: &Option<Vec<String>>) -> String {
    let mut parts = Vec::new();
    if let Some(labels) = labels {
        parts.push(format!("labels now [{}]", labels.join(", ")));
    }
    if let Some(assignees) = assignees {
        parts.push(format!("assignees now [{}]", assignees.join(", ")));
    }
    if parts.is_empty() {
        "no label or assignee changes were made".into()
    } else {
        parts.join("; ")
    }
}

pub(super) async fn run(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    args: EditArgs,
) -> Result<(), AppError> {
    let reviewers = super::reviewers::Changes::parse(&args.add_reviewer, &args.remove_reviewer)?;
    if args.title.is_none()
        && args.body.is_none()
        && args.body_file.is_none()
        && args.base.is_none()
        && args.milestone.is_none()
        && !args.remove_milestone
        && args.add_label.is_empty()
        && args.remove_label.is_empty()
        && args.add_assignee.is_empty()
        && args.remove_assignee.is_empty()
        && reviewers.is_empty()
        && !args.draft
        && !args.ready
        && args.add_project.is_empty()
        && args.remove_project.is_empty()
        && args.attachments.is_empty()
    {
        return Err(AppError::Usage(
            "provide at least one of --title, --body, --body-file, --base, --milestone, --remove-milestone, --add-label, --remove-label, --add-assignee, --remove-assignee, --add-reviewer, --remove-reviewer, --add-project, --remove-project, --attach, --draft or --ready"
                .into(),
        ));
    }
    let body = match (args.body.clone(), args.body_file.as_deref()) {
        (Some(_), Some(_)) => {
            return Err(AppError::Usage(
                "-b/--body and --body-file are mutually exclusive".into(),
            ))
        }
        (Some(body), None) => Some(body),
        (None, Some(file)) => {
            Some(super::super::strip_bom(&super::super::read_input(file, "PR body")?).to_string())
        }
        (None, None) => None,
    };
    let add_labels = clean_list("label", &args.add_label)?;
    let remove_labels = clean_list("label", &args.remove_label)?;
    check_intersection("label", &add_labels, &remove_labels)?;
    let add_assignees = clean_list("assignee", &args.add_assignee)?;
    let remove_assignees = clean_list("assignee", &args.remove_assignee)?;
    check_intersection("assignee", &add_assignees, &remove_assignees)?;

    let number = resolve::resolve_number(ctx, repo, args.target.as_deref()).await?;
    let pulls = ctx.client.pulls(&repo.owner, &repo.name);
    let project_changes = !args.add_project.is_empty() || !args.remove_project.is_empty();
    let attachment_plan =
        recovery::batch::Plan::prepare(ctx, repo, &args.attachments, false, false).await?;
    let attachment_parent = if let Some(plan) = &attachment_plan {
        let parent = recovery::batch::checked_parent(ctx, repo, &plan.scope, number, None).await?;
        if args.expected_object_id.is_some_and(|id| id != parent.id) {
            return Err(AppError::Other(
                "PR attachment parent changed identity".into(),
            ));
        }
        Some(parent)
    } else {
        None
    };
    if args.expected_object_id.is_some() && !project_changes && attachment_plan.is_none() {
        return Err(AppError::Usage(
            "--expected-object-id requires a project change or attachment".into(),
        ));
    }

    // Resolve everything that can be checked locally before the first write.
    let milestone_id = match &args.milestone {
        Some(title) => Some(super::resolve_milestone(ctx, repo, title).await?),
        None => None,
    };
    let mut add_assignees = add_assignees;
    if add_assignees.iter().any(|name| name == "@me") {
        let me = ctx.client.users().me().await?;
        for name in add_assignees.iter_mut() {
            if name == "@me" {
                *name = me.username.clone();
            }
        }
        for name in remove_assignees.iter() {
            if name == "@me" {
                return Err(AppError::Usage(
                    "--remove-assignee @me cannot be resolved after login changed; pass the username"
                        .into(),
                ));
            }
        }
    }
    if !add_labels.is_empty() {
        let known: Vec<ifg_client::Label> = ctx
            .client
            .labels(&repo.owner, &repo.name)
            .list()
            .collect()
            .await?;
        for label in &add_labels {
            if !known.iter().any(|item| item.name == *label) {
                return Err(AppError::Usage(format!(
                    "label '{label}' does not exist in {repo}; run `ifg label list`"
                )));
            }
        }
    }
    for username in &add_assignees {
        if let Err(error) = ctx.client.users().get(username).await {
            if error.status() == Some(404) {
                return Err(AppError::Usage(format!("unknown assignee: {username}")));
            }
            return Err(error.into());
        }
    }

    if let Some(base) = args.base.as_deref() {
        let base = base.trim();
        if base.is_empty() {
            return Err(AppError::Usage("--base must not be empty".into()));
        }
        let current = pulls.get_raw(number).await?;
        if current["state"].as_str() != Some("open") {
            return Err(AppError::Other(format!(
                "only an open pull request can change its base branch (current state: {})",
                current["state"].as_str().unwrap_or("?")
            )));
        }
        if current["head_repo_id"].is_null() && current["head_branch"].as_str() == Some(base) {
            return Err(AppError::Usage(
                "base branch cannot equal the head branch".into(),
            ));
        }
        let branches = ctx
            .client
            .repos()
            .list_branches(&repo.owner, &repo.name)
            .await?;
        if !branches.iter().any(|name| name == base) {
            return Err(AppError::Usage(format!(
                "base branch '{base}' does not exist in {repo}"
            )));
        }
    }

    let (object_id, mut project_plan) = if project_changes {
        let current = pulls.get_raw(number).await?;
        let id = current["id"]
            .as_i64()
            .ok_or_else(|| AppError::Other("PR response lacks stable ID".into()))?;
        if args
            .expected_object_id
            .is_some_and(|expected| expected != id)
        {
            return Err(AppError::Other(
                "PR no longer has the expected stable ID; no writes attempted".into(),
            ));
        }
        let plan = super::super::project_links::preflight(
            ctx,
            &args.add_project,
            &args.remove_project,
            "pr",
            Some(id),
        )
        .await?;
        (Some(id), Some(plan))
    } else {
        (None, None)
    };
    let retry_flags = project_plan
        .as_ref()
        .map(|plan| plan.retry_flags())
        .unwrap_or_default();
    let mut applied_notes: Vec<String> = Vec::new();
    let mut project_started = false;
    let result: Result<Value, AppError> = async {
    let requested_reviewers = if reviewers.is_empty() {
        None
    } else {
        reviewers.preflight(&ctx.client, repo).await?;
        Some(reviewers.apply(&pulls, number, &mut applied_notes).await?)
    };
    let mut labels_state: Option<Vec<String>> = None;
    let mut assignees_state: Option<Vec<String>> = None;

    // Labels first: dedicated routes fail loudly (404) on servers without
    // them, before any PATCH could change other metadata.
    if !add_labels.is_empty() {
        let value = pulls
            .add_labels_raw(number, &add_labels)
            .await
            .map_err(|error| label_endpoint_error("add labels", error))?;
        if value["labels"].as_array().is_none() {
            return Err(AppError::Other(
                "server response lacks labels array; the label change was not confirmed".into(),
            ));
        }
        let names: Vec<String> = string_list(&value, "labels");
        for label in &add_labels {
            if !names.contains(label) {
                return Err(AppError::Other(format!(
                    "server did not apply label '{label}' (labels now: [{}])",
                    names.join(", ")
                )));
            }
        }
        labels_state = Some(names);
        applied_notes.push(format!("added labels {}", add_labels.join(", ")));
    }
    for label in &remove_labels {
        let value = pulls
            .remove_label_raw(number, label)
            .await
            .map_err(|error| label_endpoint_error("remove labels", error))?;
        if value["labels"].as_array().is_none() {
            return Err(AppError::Other(
                "server response lacks labels array; the label removal was not confirmed".into(),
            ));
        }
        let names = string_list(&value, "labels");
        if names.contains(label) {
            return Err(AppError::Other(format!(
                "server did not remove label '{label}' (labels now: [{}])",
                names.join(", ")
            )));
        }
        labels_state = Some(names);
        applied_notes.push(format!("removed label {label}"));
    }
    if !add_assignees.is_empty() {
        let value = pulls
            .add_assignees_raw(number, &add_assignees)
            .await
            .map_err(|error| label_endpoint_error("add assignees", error))?;
        if value["assignees"].as_array().is_none() {
            return Err(AppError::Other(
                "server response lacks assignees array; the assignee change was not confirmed"
                    .into(),
            ));
        }
        let names = string_list(&value, "assignees");
        for assignee in &add_assignees {
            if !names.contains(assignee) {
                return Err(AppError::Other(format!(
                    "server did not add assignee '{assignee}' (assignees now: [{}])",
                    names.join(", ")
                )));
            }
        }
        assignees_state = Some(names);
        applied_notes.push(format!("added assignees {}", add_assignees.join(", ")));
    }
    for username in &remove_assignees {
        let value = pulls
            .remove_assignee_raw(number, username)
            .await
            .map_err(|error| label_endpoint_error("remove assignees", error))?;
        if value["assignees"].as_array().is_none() {
            return Err(AppError::Other(
                "server response lacks assignees array; the assignee removal was not confirmed"
                    .into(),
            ));
        }
        let names = string_list(&value, "assignees");
        if names.contains(username) {
            return Err(AppError::Other(format!(
                "server did not remove assignee '{username}' (assignees now: [{}])",
                names.join(", ")
            )));
        }
        assignees_state = Some(names);
        applied_notes.push(format!("removed assignee {username}"));
    }

    let draft = if args.draft {
        Some(true)
    } else if args.ready {
        Some(false)
    } else {
        None
    };
    let milestone_set = if args.remove_milestone {
        Some(None)
    } else {
        milestone_id.map(Some)
    };
    let base_branch = args.base.as_ref().map(|base| base.trim().to_string());
    let patch_needed = args.title.is_some()
        || body.is_some()
        || draft.is_some()
        || milestone_set.is_some()
        || base_branch.is_some();
    let options = UpdatePrOptions {
        title: args.title.clone(),
        body: body.clone(),
        draft,
        milestone_id: milestone_set,
        base_branch: base_branch.clone(),
        ..Default::default()
    };
    let mut final_value: Option<Value> = None;
    if patch_needed {
        let value = pulls
            .update_raw(number, &options)
            .await
            .map_err(|error| {
                if applied_notes.is_empty() {
                    AppError::Client(error)
                } else {
                    AppError::Other(format!(
                        "metadata update failed ({error}) after earlier changes were applied: {}; recover with `ifg -R {repo} pr edit {number} ...`",
                        applied_notes.join("; ")
                    ))
                }
            })?;
        applied_notes.push("metadata PATCH accepted (verify fields)".into());
        let mut mismatches = Vec::new();
        if let Some(title) = &args.title {
            if value["title"].as_str() != Some(title.as_str()) {
                mismatches.push("title");
            }
        }
        if let Some(body) = &body {
            if value["body"].as_str() != Some(body.as_str()) {
                mismatches.push("body");
            }
        }
        if let Some(draft) = draft {
            if value["is_draft"].as_bool() != Some(draft) {
                mismatches.push("draft");
            }
        }
        match &milestone_set {
            Some(Some(id)) => {
                if value["milestone_id"].as_i64() != Some(*id) {
                    mismatches.push("milestone");
                }
            }
            Some(None) if !value["milestone_id"].is_null() => mismatches.push("milestone"),
            Some(None) => {}
            None => {}
        }
        if let Some(base) = &base_branch {
            if value["base_branch"].as_str() != Some(base.as_str()) {
                mismatches.push("base_branch");
            }
        }
        if !mismatches.is_empty() {
            return Err(AppError::Other(format!(
                "server did not apply {} (an older IronForge server may ignore these fields); earlier changes: {}",
                mismatches.join(", "),
                applied_summary(&labels_state, &assignees_state)
            )));
        }
        final_value = Some(value);
    }

    let labels_touched = !add_labels.is_empty() || !remove_labels.is_empty();
    let assignees_touched = !add_assignees.is_empty() || !remove_assignees.is_empty();
    let mut value = match final_value {
        Some(value) if !labels_touched && !assignees_touched => value,
        _ => pulls.get_raw(number).await?,
    };
    if labels_touched || assignees_touched {
        let label_names = if labels_touched {
            Some(
                labels_state
                    .clone()
                    .unwrap_or_else(|| parse_labels_field(&value)),
            )
        } else {
            None
        };
        let assignee_names = if assignees_touched {
            Some(match &assignees_state {
                Some(names) => names.clone(),
                None => string_list(&pulls.list_assignees_raw(number).await?, "assignees"),
            })
        } else {
            None
        };
        let Some(map) = value.as_object_mut() else {
            return Err(AppError::Other(
                "pull request response is not an object".into(),
            ));
        };
        if let Some(names) = label_names {
            map.insert("label_names".into(), serde_json::json!(names));
        }
        if let Some(names) = assignee_names {
            map.insert("assignees".into(), serde_json::json!(names));
        }
    }
    if let Some(requests) = requested_reviewers {
        let map = value.as_object_mut().ok_or_else(|| AppError::Other("pull request response is not an object".into()))?;
        map.insert("requested_reviewers".into(), requests);
    }
    if let Some(plan) = project_plan.take() {
        let id = object_id.expect("preflight recorded ID");
        if value["id"].as_i64() != Some(id) { return Err(AppError::Other("PR identity changed after preflight; project writes not attempted".into())); }
        project_started = true;
        super::super::project_links::apply(repo, "pr", number, id, plan).await?;
    }
    Ok(value)
    }.await;
    let value = match result {
        Ok(value) => value,
        Err(error) if project_changes => {
            let completed = if applied_notes.is_empty() {
                "none confirmed".to_string()
            } else {
                applied_notes.join("; ")
            };
            let id = object_id.expect("preflight recorded ID");
            let repo_arg = super::shell_quote(&crate::output::sanitize(&repo.to_string()));
            if project_started {
                return Err(AppError::Other(format!(
                    "confirmed PR metadata steps: {completed}; {error}"
                )));
            }
            return Err(AppError::Other(format!("PR stable ID {id}; confirmed metadata steps: {completed}; project changes not attempted. Inspect the PR before retrying any uncertain metadata step; retry projects only: ifg -R {repo_arg} pr edit {number} --expected-object-id {id} {retry_flags}; {error}")));
        }
        Err(error) if !reviewers.is_empty() => {
            let completed = if applied_notes.is_empty() {
                "none confirmed".to_string()
            } else {
                applied_notes.join(", ")
            };
            let repo_arg = super::shell_quote(&crate::output::sanitize(&repo.to_string()));
            eprintln!(
                "PR edit incomplete. Confirmed changes: {completed}. Inspect review requests with `ifg -R {repo_arg} pr reviewers list {number}` and retry the pending edit flags."
            );
            return Err(error);
        }
        Err(error) => return Err(error),
    };
    if let (Some(plan), Some(parent)) = (attachment_plan, attachment_parent) {
        if recovery::Object::from_response(&value)? != parent {
            return Err(AppError::Other(
                "PR attachment parent changed identity during edit".into(),
            ));
        }
        return plan
            .attach_existing(ctx, cli, repo, parent, recovery::batch::Target::Root, value)
            .await;
    }
    // Preserve the existing PR object on stdout.
    super::show_value(cli, &value);
    Ok(())
}

fn label_endpoint_error(action: &str, error: ifg_client::Error) -> AppError {
    let html = matches!(&error, ifg_client::Error::Decode { body_snippet, .. }
        if body_snippet.trim_start().to_ascii_lowercase().starts_with("<!doctype html"));
    if error.status() == Some(404) || html {
        AppError::NotFound(format!(
            "server does not support pull request label/assignee endpoints ({action} needs a newer IronForge); nothing was changed by this step"
        ))
    } else {
        AppError::Client(error)
    }
}
