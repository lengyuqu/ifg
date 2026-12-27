//! Field definitions, iterations, drafts and structure copies.

use ifg_client::{PlanningCollection, Projects};
use serde_json::{json, Map, Value};

use super::{clean, resolve_project, resolve_scoped_project_for_write, ProjectContext};
use crate::cli::{Cli, ProjectDraftCommand, ProjectFieldCommand, ProjectIterationCommand};
use crate::cmd::{confirm, show};
use crate::{error::AppError, output};

pub(super) async fn require(client: Projects<'_>, feature: &str) -> Result<(), AppError> {
    match client.capabilities(None).await {
        Ok(caps) if caps[feature] == true => Ok(()),
        Ok(_) => Err(upgrade(feature)),
        Err(error) if error.is_not_found() => Err(upgrade(feature)),
        Err(error) => Err(error.into()),
    }
}

fn upgrade(feature: &str) -> AppError {
    AppError::Other(format!(
        "server does not advertise {feature}; upgrade IronForge"
    ))
}

pub(super) fn present(cli: &Cli, value: &Value, columns: &[(&str, &str)]) {
    if cli.structured() {
        show(cli, value);
        return;
    }
    let values = value
        .as_array()
        .map_or_else(|| std::slice::from_ref(value), Vec::as_slice);
    let rows: Vec<_> = values
        .iter()
        .map(|entry| {
            columns
                .iter()
                .map(|(key, _)| match &entry[key] {
                    Value::String(text) => clean(text, 100),
                    Value::Null => String::new(),
                    other => clean(&other.to_string(), 100),
                })
                .collect()
        })
        .collect();
    let headers: Vec<_> = columns.iter().map(|(_, title)| *title).collect();
    output::print_table(&headers, &rows);
}

fn set_if_present<T: serde::Serialize>(body: &mut Value, field: &str, value: Option<T>) {
    if let Some(value) = value {
        body[field] = json!(value);
    }
}

fn version(raw: &Value, name: &str) -> Result<i64, AppError> {
    raw["version"]
        .as_i64()
        .filter(|version| *version > 0)
        .ok_or_else(|| AppError::Other(format!("server {name} response lacks a valid version")))
}

pub(super) async fn fields(
    ctx: &ProjectContext<'_>,
    cli: &Cli,
    command: &ProjectFieldCommand,
) -> Result<(), AppError> {
    require(ctx.client, "project_planning").await?;
    let collection = PlanningCollection::Fields;
    let value = match command {
        ProjectFieldCommand::List { project } => {
            let project = resolve_project(ctx, project).await?;
            ctx.client
                .planning_definitions(project.id, collection)
                .await?
        }
        ProjectFieldCommand::Create {
            project,
            key,
            kind,
            name,
            options,
            expected_version,
        } => {
            let project = resolve_scoped_project_for_write(ctx, project).await?;
            let body = json!({
                "key": key, "kind": kind, "name": name.as_ref().unwrap_or(key),
                "options": options, "expected_version": expected_version.unwrap_or(project.version)
            });
            ctx.client
                .create_planning_definition(project.id, collection, &body)
                .await?
        }
        ProjectFieldCommand::Edit {
            project,
            key,
            name,
            options,
            expected_version,
        } => {
            if name.is_none() && options.is_empty() {
                return Err(AppError::Usage("specify --name or --option".into()));
            }
            let project = resolve_scoped_project_for_write(ctx, project).await?;
            let mut body = json!({"expected_version": expected_version.unwrap_or(project.version)});
            set_if_present(&mut body, "name", name.as_ref());
            if !options.is_empty() {
                body["options"] = json!(options);
            }
            ctx.client
                .update_planning_definition(project.id, collection, key, &body)
                .await?
        }
        ProjectFieldCommand::Remove {
            project,
            key,
            expected_version,
            yes,
        } => {
            let project = resolve_scoped_project_for_write(ctx, project).await?;
            if !yes
                && !confirm(&format!(
                    "Remove field '{}' from {}?",
                    clean(key, 80),
                    ctx.identity(&project)
                ))?
            {
                return aborted(cli);
            }
            ctx.client
                .remove_planning_definition(
                    project.id,
                    collection,
                    key,
                    expected_version.unwrap_or(project.version),
                )
                .await?
        }
    };
    if value["removed"] == true {
        report_removal(cli, &value, "Field removed.");
    } else {
        present(
            cli,
            &value,
            &[
                ("key", "KEY"),
                ("name", "NAME"),
                ("kind", "TYPE"),
                ("options", "OPTIONS"),
            ],
        );
    }
    Ok(())
}

pub(super) async fn iterations(
    ctx: &ProjectContext<'_>,
    cli: &Cli,
    command: &ProjectIterationCommand,
) -> Result<(), AppError> {
    require(ctx.client, "project_planning").await?;
    let collection = PlanningCollection::Iterations;
    let value = match command {
        ProjectIterationCommand::List { project } => {
            let project = resolve_project(ctx, project).await?;
            ctx.client
                .planning_definitions(project.id, collection)
                .await?
        }
        ProjectIterationCommand::Create {
            project,
            name,
            start,
            end,
            expected_version,
        } => {
            let project = resolve_scoped_project_for_write(ctx, project).await?;
            let body = json!({
                "name": name, "start_date": start, "end_date": end,
                "expected_version": expected_version.unwrap_or(project.version)
            });
            ctx.client
                .create_planning_definition(project.id, collection, &body)
                .await?
        }
        ProjectIterationCommand::Edit {
            project,
            iteration,
            name,
            start,
            end,
            expected_version,
        } => {
            if name.is_none() && start.is_none() && end.is_none() {
                return Err(AppError::Usage("specify --name, --start or --end".into()));
            }
            let project = resolve_scoped_project_for_write(ctx, project).await?;
            let mut body = json!({"expected_version": expected_version.unwrap_or(project.version)});
            set_if_present(&mut body, "name", name.as_ref());
            set_if_present(&mut body, "start_date", start.as_ref());
            set_if_present(&mut body, "end_date", end.as_ref());
            ctx.client
                .update_planning_definition(project.id, collection, &iteration.to_string(), &body)
                .await?
        }
        ProjectIterationCommand::Remove {
            project,
            iteration,
            expected_version,
            yes,
        } => {
            let project = resolve_scoped_project_for_write(ctx, project).await?;
            if !yes
                && !confirm(&format!(
                    "Remove iteration #{iteration} from {}?",
                    ctx.identity(&project)
                ))?
            {
                return aborted(cli);
            }
            ctx.client
                .remove_planning_definition(
                    project.id,
                    collection,
                    &iteration.to_string(),
                    expected_version.unwrap_or(project.version),
                )
                .await?
        }
    };
    if value["removed"] == true {
        report_removal(cli, &value, "Iteration removed.");
    } else {
        present(
            cli,
            &value,
            &[
                ("id", "ID"),
                ("name", "NAME"),
                ("start_date", "START"),
                ("end_date", "END"),
            ],
        );
    }
    Ok(())
}

pub(super) async fn item_plan(
    ctx: &ProjectContext<'_>,
    cli: &Cli,
    command: &crate::cli::ProjectsItemCommand,
) -> Result<(), AppError> {
    let crate::cli::ProjectsItemCommand::Plan {
        project,
        item,
        fields,
        clear_fields,
        iteration,
        clear_iteration,
        expected_version,
    } = command
    else {
        unreachable!("item plan command")
    };
    let changes = field_changes(fields, clear_fields)?;
    if changes.is_empty() && iteration.is_none() && !clear_iteration {
        return Err(AppError::Usage(
            "specify a field change or iteration assignment".into(),
        ));
    }
    require(ctx.client, "project_planning").await?;
    let project = resolve_scoped_project_for_write(ctx, project).await?;
    let current = ctx.client.item_raw(project.id, *item).await?;
    let mut body = json!({
        "expected_version": expected_version.unwrap_or(version(&current, "project item")?),
        "field_values": changes
    });
    if *clear_iteration {
        body["iteration_id"] = Value::Null;
    } else {
        set_if_present(&mut body, "iteration_id", *iteration);
    }
    let item = ctx
        .client
        .update_item_planning(project.id, *item, &body)
        .await?;
    present(
        cli,
        &item,
        &[
            ("id", "ITEM"),
            ("version", "VERSION"),
            ("field_values", "FIELDS"),
            ("iteration_id", "ITERATION"),
        ],
    );
    Ok(())
}

fn field_changes(
    fields: &[String],
    clear_fields: &[String],
) -> Result<Map<String, Value>, AppError> {
    let mut changes = Map::new();
    for field in fields {
        let (key, value) = field
            .split_once('=')
            .filter(|(key, _)| !key.is_empty())
            .ok_or_else(|| AppError::Usage("use --field KEY=VALUE".into()))?;
        if changes.insert(key.to_owned(), json!(value)).is_some() {
            return Err(duplicate_field(key));
        }
    }
    for key in clear_fields {
        if changes.insert(key.to_owned(), Value::Null).is_some() {
            return Err(duplicate_field(key));
        }
    }
    Ok(changes)
}

fn duplicate_field(key: &str) -> AppError {
    AppError::Usage(format!(
        "field '{}' was specified more than once",
        clean(key, 80)
    ))
}

pub(super) async fn drafts(
    ctx: &ProjectContext<'_>,
    cli: &Cli,
    command: &ProjectDraftCommand,
) -> Result<(), AppError> {
    require(ctx.client, "project_drafts").await?;
    let value = match command {
        ProjectDraftCommand::List {
            project,
            include_converted,
        } => {
            let project = resolve_project(ctx, project).await?;
            ctx.client.drafts(project.id, *include_converted).await?
        }
        ProjectDraftCommand::View { project, draft } => {
            let project = resolve_project(ctx, project).await?;
            ctx.client.draft(project.id, *draft).await?
        }
        ProjectDraftCommand::Create {
            project,
            title,
            body,
        } => {
            let project = resolve_scoped_project_for_write(ctx, project).await?;
            ctx.client
                .create_draft(project.id, title, body.as_deref())
                .await?
        }
        ProjectDraftCommand::Edit {
            project,
            draft,
            title,
            body,
            clear_body,
            status,
            fields,
            clear_fields,
            iteration,
            clear_iteration,
            expected_version,
        } => {
            let field_values = field_changes(fields, clear_fields)?;
            if title.is_none()
                && body.is_none()
                && !clear_body
                && status.is_none()
                && field_values.is_empty()
                && iteration.is_none()
                && !clear_iteration
            {
                return Err(AppError::Usage(
                    "specify a title, body, status or planning change".into(),
                ));
            }
            let project = resolve_scoped_project_for_write(ctx, project).await?;
            let mut edits = json!({
                "expected_version": draft_version(ctx.client, project.id, *draft, *expected_version).await?
            });
            set_if_present(&mut edits, "title", title.as_ref());
            set_if_present(&mut edits, "status", status.as_ref());
            if !field_values.is_empty() {
                edits["field_values"] = json!(field_values);
            }
            if *clear_iteration {
                edits["iteration_id"] = Value::Null;
            } else {
                set_if_present(&mut edits, "iteration_id", *iteration);
            }
            if *clear_body {
                edits["body"] = Value::Null;
            } else {
                set_if_present(&mut edits, "body", body.as_ref());
            }
            ctx.client.update_draft(project.id, *draft, &edits).await?
        }
        ProjectDraftCommand::Archive {
            project,
            draft,
            expected_version,
        }
        | ProjectDraftCommand::Restore {
            project,
            draft,
            expected_version,
        } => {
            let project = resolve_scoped_project_for_write(ctx, project).await?;
            let body = json!({
                "expected_version": draft_version(ctx.client, project.id, *draft, *expected_version).await?,
                "archived": matches!(command, ProjectDraftCommand::Archive { .. })
            });
            ctx.client.update_draft(project.id, *draft, &body).await?
        }
        ProjectDraftCommand::Convert {
            project,
            draft,
            repo,
            expected_version,
            yes,
        } => {
            let project = resolve_scoped_project_for_write(ctx, project).await?;
            let version = draft_version(ctx.client, project.id, *draft, *expected_version).await?;
            if !yes
                && !confirm(&format!(
                    "Convert draft #{draft} from {} to an issue in {}?",
                    ctx.identity(&project),
                    clean(repo, 100)
                ))?
            {
                return aborted(cli);
            }
            let converted = ctx
                .client
                .convert_draft(project.id, *draft, repo, version)
                .await?;
            present(
                cli,
                &converted,
                &[
                    ("draft_id", "DRAFT"),
                    ("item_id", "ITEM"),
                    ("issue_id", "ISSUE ID"),
                    ("number", "ISSUE #"),
                ],
            );
            return Ok(());
        }
    };
    let columns = if matches!(command, ProjectDraftCommand::View { .. }) {
        &[
            ("id", "ID"),
            ("title", "TITLE"),
            ("body", "BODY"),
            ("archived", "ARCHIVED"),
            ("version", "VERSION"),
        ][..]
    } else {
        &[
            ("id", "ID"),
            ("title", "TITLE"),
            ("archived", "ARCHIVED"),
            ("version", "VERSION"),
        ][..]
    };
    present(cli, &value, columns);
    Ok(())
}

async fn draft_version(
    client: Projects<'_>,
    project: i64,
    draft: i64,
    expected: Option<i64>,
) -> Result<i64, AppError> {
    match expected {
        Some(version) => Ok(version),
        None => version(&client.draft(project, draft).await?, "draft"),
    }
}

pub(super) async fn copy(
    ctx: &ProjectContext<'_>,
    cli: &Cli,
    source: &str,
    from_org: Option<&str>,
    name: &str,
    description: Option<&str>,
    drafts: bool,
) -> Result<(), AppError> {
    require(ctx.client, "project_structure_copy").await?;
    let origin = ProjectContext::new(ctx.command, from_org).await?;
    let source = resolve_project(&origin, source).await?;
    let source_org = origin.client.organization_id();
    let copied = if drafts {
        ctx.client
            .copy_with_drafts(source.id, source_org, name, description)
            .await?
    } else {
        ctx.client
            .copy_structure(source.id, source_org, name, description)
            .await?
    };
    present(
        cli,
        &copied,
        &[("id", "ID"), ("name", "NAME"), ("organization_id", "ORG")],
    );
    Ok(())
}

fn aborted(cli: &Cli) -> Result<(), AppError> {
    report_removal(cli, &json!({"aborted": true}), "Aborted.");
    Ok(())
}

fn report_removal(cli: &Cli, value: &Value, message: &str) {
    if cli.structured() {
        show(cli, value);
    } else {
        output::line!("{message}");
    }
}
