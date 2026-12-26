//! CLI commands for explicit associations, templates and recoverable deletion.

use ifg_client::{Project, ProjectLinkKind, ProjectsPage};
use serde_json::{json, Value};

use super::{
    clean, parse, planning::present, resolve_project, resolve_scoped_project_for_write,
    ProjectContext,
};
use crate::{
    cli::{Cli, ProjectLinkTarget},
    cmd::{confirm, show},
    error::AppError,
    output,
};

pub(super) async fn links(
    ctx: &ProjectContext<'_>,
    cli: &Cli,
    project: &str,
) -> Result<(), AppError> {
    ctx.client.require_lifecycle().await?;
    let project = resolve_project(ctx, project).await?;
    let value = ctx.client.links(project.id).await?;
    if !cli.structured() && value.as_array().is_some_and(Vec::is_empty) {
        output::line!("No project associations.");
        return Ok(());
    }
    present(
        cli,
        &value,
        &[("kind", "KIND"), ("target_id", "ID"), ("target", "TARGET")],
    );
    Ok(())
}

pub(super) async fn set_link(
    ctx: &ProjectContext<'_>,
    cli: &Cli,
    project: &str,
    target: &ProjectLinkTarget,
    linked: bool,
) -> Result<(), AppError> {
    let (kind, target) = match (&target.repo, &target.team) {
        (Some(repo), None) => (ProjectLinkKind::Repository, repo),
        (None, Some(team)) => (ProjectLinkKind::Team, team),
        _ => return Err(AppError::Usage("choose either --repo or --team".into())),
    };
    if !target.split_once('/').is_some_and(|(namespace, name)| {
        !namespace.is_empty()
            && !name.is_empty()
            && (!matches!(kind, ProjectLinkKind::Repository) || !name.contains('/'))
    }) {
        return Err(AppError::Usage(
            "association target must be namespace/name".into(),
        ));
    }
    ctx.client.require_lifecycle().await?;
    let project = resolve_scoped_project_for_write(ctx, project).await?;
    let value = ctx
        .client
        .set_link(project.id, kind, target, linked)
        .await?;
    if cli.structured() {
        show(cli, &value);
        return Ok(());
    }
    let target = value["link"]["target"]
        .as_str()
        .ok_or_else(|| AppError::Other("server did not return the association target".into()))?;
    let action = match (linked, value["changed"].as_bool()) {
        (true, Some(true)) => "Linked",
        (true, Some(false)) => "Already linked",
        (false, Some(true)) => "Unlinked",
        (false, Some(false)) => "Already unlinked",
        _ => {
            return Err(AppError::Other(
                "server did not confirm the association change".into(),
            ))
        }
    };
    output::line!(
        "{} {} (project #{})",
        action,
        clean(target, 100),
        project.id
    );
    Ok(())
}

pub(super) async fn template(
    ctx: &ProjectContext<'_>,
    cli: &Cli,
    project: &str,
    is_template: bool,
    expected_version: Option<i64>,
) -> Result<(), AppError> {
    ctx.client.require_lifecycle().await?;
    let project = resolve_scoped_project_for_write(ctx, project).await?;
    let value = ctx
        .client
        .set_template(
            project.id,
            is_template,
            expected_version.unwrap_or(project.version),
        )
        .await?;
    present(
        cli,
        &value,
        &[
            ("id", "ID"),
            ("name", "NAME"),
            ("is_template", "TEMPLATE"),
            ("version", "VERSION"),
        ],
    );
    Ok(())
}

pub(super) fn print_deleted(projects: &[Project]) {
    if projects.is_empty() {
        output::line!("No recoverable projects.");
        return;
    }
    let rows: Vec<_> = projects
        .iter()
        .map(|row| {
            vec![
                row.id.to_string(),
                clean(&row.name, 60),
                clean(row.deleted_at.as_deref().unwrap_or_default(), 50),
                row.version.to_string(),
            ]
        })
        .collect();
    output::print_table(&["ID", "NAME", "DELETED AT", "VERSION"], &rows);
}

pub(super) async fn delete(
    ctx: &ProjectContext<'_>,
    cli: &Cli,
    project: &str,
    expected_version: Option<i64>,
    yes: bool,
) -> Result<(), AppError> {
    ctx.client.require_lifecycle().await?;
    let project = resolve_scoped_project_for_write(ctx, project).await?;
    let question = format!(
        "Move project '{}' (#{}) to the recycle bin?",
        clean(&project.name, 80),
        project.id
    );
    if !yes && !confirm(&question)? {
        if cli.structured() {
            show(cli, &json!({"aborted": true, "project_id": project.id}));
        } else {
            output::line!("Aborted.");
        }
        return Ok(());
    }
    let value = ctx
        .client
        .delete_project(project.id, expected_version.unwrap_or(project.version))
        .await?;
    present(
        cli,
        &value,
        &[
            ("id", "ID"),
            ("name", "NAME"),
            ("deleted_at", "DELETED AT"),
            ("version", "VERSION"),
        ],
    );
    Ok(())
}

pub(super) async fn restore(
    ctx: &ProjectContext<'_>,
    cli: &Cli,
    project: &str,
    expected_version: Option<i64>,
) -> Result<(), AppError> {
    let id = project
        .strip_prefix("id:")
        .unwrap_or(project)
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| {
            AppError::Usage("restore requires a positive project ID from projects deleted".into())
        })?;
    ctx.client.require_lifecycle().await?;
    let page: ProjectsPage = parse(
        ctx.client.deleted_raw(Some(id), 1, 1).await?,
        "deleted projects",
    )?;
    let project = page
        .data
        .into_iter()
        .find(|row| row.id == id && row.deleted_at.is_some())
        .ok_or_else(|| AppError::NotFound(format!("recoverable project #{id} not found")))?;
    let value: Value = ctx
        .client
        .restore_project(id, expected_version.unwrap_or(project.version))
        .await?;
    present(
        cli,
        &value,
        &[
            ("id", "ID"),
            ("name", "NAME"),
            ("state", "STATE"),
            ("version", "VERSION"),
        ],
    );
    Ok(())
}
