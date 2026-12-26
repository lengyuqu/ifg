//! Field definitions, iterations, drafts and structure copies.

use ifg_client::{PlanningCollection, Projects};
use serde_json::{json, Map, Value};

use super::{clean, resolve_project, resolve_scoped_project_for_write, ProjectContext};
use crate::cli::{Cli, ProjectFieldCommand, ProjectIterationCommand};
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

fn present(cli: &Cli, value: &Value, columns: &[(&str, &str)]) {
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
            if !yes && !confirm(&format!("Remove field '{}'?", clean(key, 80)))? {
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
            if !yes && !confirm(&format!("Remove iteration #{iteration}?"))? {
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
