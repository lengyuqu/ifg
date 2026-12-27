//! `ifg projects …`: cross-repository projects of issues and pull
//! requests. Distinct from `ifg project` (the singular alias for `ifg board`,
//! which stays repository-scoped and unchanged).
//!
//! None of these commands resolve a repository (no `-R` or Git checkout is
//! needed). Every item is addressed by an explicit `OWNER/REPO`, type and
//! number when added, and reads are filtered by the server according to the
//! current visibility of each source repository and the token's repository
//! allow-list. Structured output (`--json` / `--jsonl` / `--template` /
//! `--fields` / `--jq`) keeps the server's field names.

use ifg_client::{
    AddProjectItem, Error as ClientError, ListProjectItemsOptions, ListProjectsOptions, Project,
    ProjectItem, ProjectItemsPage, Projects, ProjectsPage, UpdateProjectItemOptions,
    UpdateProjectOptions,
};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};

use super::{bootstrap, confirm, show, CommandContext};
use crate::cli::{
    Cli, ProjectDraftCommand, ProjectRoleCommand, ProjectsCommand, ProjectsItemCommand,
};
use crate::error::AppError;
use crate::output;

#[path = "project_lifecycle.rs"]
mod lifecycle;

#[path = "project_planning.rs"]
mod planning;

#[path = "project_item_columns.rs"]
mod item_columns;

const DEFAULT_LIMIT: u64 = 30;
const MAX_LIMIT: u64 = 100;

pub async fn run(command: &ProjectsCommand, cli: &Cli, org: Option<&str>) -> Result<(), AppError> {
    // Clap also supplies the local repository argument under the global ID
    // for these subcommands. Their repositories are association or item targets.
    if cli.repo.is_some()
        && !matches!(
            command,
            ProjectsCommand::Link { .. }
                | ProjectsCommand::Unlink { .. }
                | ProjectsCommand::Item {
                    command: ProjectsItemCommand::Add { .. }
                }
                | ProjectsCommand::Draft {
                    command: ProjectDraftCommand::Convert { .. }
                }
        )
    {
        return Err(AppError::Usage(
            "ifg projects uses the personal namespace or --org; use ifg board -R OWNER/REPO for repository boards".into(),
        ));
    }
    let command_ctx = bootstrap(cli)?;
    let ctx = ProjectContext::new(&command_ctx, org).await?;
    match command {
        ProjectsCommand::List {
            templates,
            search,
            state,
            page,
            limit,
            all,
        } => {
            let mode = if *templates {
                ListMode::Templates
            } else {
                ListMode::Active
            };
            let opts = ListProjectsOptions {
                search: search.clone(),
                state: state.clone(),
                page: *page,
                per_page: *limit,
            };
            list_projects(&ctx, cli, mode, opts, *all).await
        }
        ProjectsCommand::Deleted { page, limit, all } => {
            let opts = ListProjectsOptions {
                page: *page,
                per_page: *limit,
                ..Default::default()
            };
            list_projects(&ctx, cli, ListMode::Deleted, opts, *all).await
        }
        ProjectsCommand::Links { project } => lifecycle::links(&ctx, cli, project).await,
        ProjectsCommand::Link { project, target } => {
            lifecycle::set_link(&ctx, cli, project, target, true).await
        }
        ProjectsCommand::Unlink { project, target } => {
            lifecycle::set_link(&ctx, cli, project, target, false).await
        }
        ProjectsCommand::Template {
            project,
            unset,
            expected_version,
        } => lifecycle::template(&ctx, cli, project, !*unset, *expected_version).await,
        ProjectsCommand::Delete {
            project,
            expected_version,
            yes,
        } => lifecycle::delete(&ctx, cli, project, *expected_version, *yes).await,
        ProjectsCommand::Restore {
            project,
            expected_version,
        } => lifecycle::restore(&ctx, cli, project, *expected_version).await,
        ProjectsCommand::View { project } => view_project(&ctx, cli, project).await,
        ProjectsCommand::Create { name, description } => {
            create_project(&ctx, cli, name, description.as_deref()).await
        }
        ProjectsCommand::Edit {
            project,
            name,
            description,
            clear_description,
            readme,
            clear_readme,
            visibility,
            expected_version,
        } => {
            let options = UpdateProjectOptions {
                name: name.clone(),
                description: update_text(description, *clear_description),
                readme: update_text(readme, *clear_readme),
                visibility: visibility.clone(),
                ..Default::default()
            };
            edit_project(&ctx, cli, project, options, *expected_version).await
        }
        ProjectsCommand::Close {
            project,
            expected_version,
        } => set_state(&ctx, cli, project, *expected_version, true).await,
        ProjectsCommand::Reopen {
            project,
            expected_version,
        } => set_state(&ctx, cli, project, *expected_version, false).await,
        ProjectsCommand::Item { command } => run_item(&ctx, cli, command).await,
        ProjectsCommand::Role { command } => run_roles(&ctx, cli, command).await,
        ProjectsCommand::Field { command } => planning::fields(&ctx, cli, command).await,
        ProjectsCommand::Iteration { command } => planning::iterations(&ctx, cli, command).await,
        ProjectsCommand::Draft { command } => planning::drafts(&ctx, cli, command).await,
        ProjectsCommand::Copy {
            source,
            from_org,
            name,
            description,
            drafts,
        } => {
            planning::copy(
                &ctx,
                cli,
                source,
                from_org.as_deref(),
                name,
                description.as_deref(),
                *drafts,
            )
            .await
        }
    }
}

pub(super) struct ProjectContext<'a> {
    command: &'a CommandContext,
    pub(super) client: Projects<'a>,
    organization: Option<String>,
}

impl<'a> ProjectContext<'a> {
    pub(super) async fn new(
        command: &'a CommandContext,
        organization: Option<&str>,
    ) -> Result<Self, AppError> {
        let client = command.client.projects();
        let client = match organization {
            Some(name) => client.for_organization(name).await?,
            None => client,
        };
        Ok(Self {
            command,
            client,
            organization: organization.map(str::to_owned),
        })
    }

    pub(super) fn identity(&self, project: &Project) -> String {
        let name = clean(&project.name, 80);
        let scope = match (project.organization_id, self.organization.as_deref()) {
            (Some(id), Some(name)) => format!("organization '{}' (ID {id})", clean(name, 80)),
            (Some(id), None) => format!("organization ID {id}"),
            (None, _) => format!("personal (owner ID {})", project.owner_id),
        };
        format!(
            "cross-repository project '{name}' (#{}) in {scope}",
            project.id
        )
    }
}

/// Walk the server's already-authorized project and item pages, comparing
/// only stable object IDs and type. Never infer membership from a number.
pub(super) async fn memberships(
    ctx: &CommandContext,
    kind: &str,
    object_id: i64,
) -> Result<Value, AppError> {
    let projects = ctx.client.projects();
    match projects.capabilities(None).await {
        Ok(caps) if caps["organization_projects"] == true => {
            return Ok(projects.object_links(kind, object_id).await?);
        }
        Ok(_) => {}
        Err(error) if error.is_not_found() => {}
        Err(error) => return Err(error.into()),
    }

    let mut matches = Vec::new();
    for project in mapped(
        ctx,
        "project memberships",
        ctx.client.projects().list_all(None).await,
    )
    .await?
    {
        let mut page = 1;
        loop {
            let opts = ListProjectItemsOptions {
                object_type: Some(kind.to_owned()),
                page: Some(page),
                per_page: Some(100),
                ..Default::default()
            };
            let result = mapped(
                ctx,
                "project memberships",
                ctx.client.projects().items(project.id, &opts).await,
            )
            .await?;
            for item in result.data {
                if item.object_type == kind && item.object_id == object_id {
                    matches.push(json!({"project_id": project.id, "project_name": project.name, "project_state": project.state, "item_id": item.id}));
                }
            }
            if !result.pagination.has_next {
                break;
            }
            page += 1;
        }
    }
    Ok(Value::Array(matches))
}

/// Rewrite a 404 from a projects endpoint: an old server without the projects
/// family reports it as unknown-route 404. Ask the capability document whether
/// `projects.v1` is advertised; when it is not, tell the user to upgrade
/// instead of letting the command look like a missing object (and never fall
/// back to repository boards).
async fn endpoint_error(
    ctx: &CommandContext,
    operation: &str,
    error: ClientError,
    route_missing: bool,
) -> AppError {
    if !error.is_not_found() {
        return AppError::Client(error);
    }
    // Ask the capability document whether the server knows projects.v1. The
    // endpoint needs an admin-scoped token, so an ordinary token may get 403;
    // that is "unknown", not "unsupported".
    let advertised: Option<bool> = match ctx.client.capabilities().await {
        Ok(value) => Some(value["api_capabilities"].as_array().is_some_and(|items| {
            items
                .iter()
                .any(|item| item.as_str() == Some("projects.v1"))
        })),
        Err(_) => None,
    };
    let upgrade = || {
        AppError::Other(format!(
            "{operation}: this server does not support cross-repository projects \
             (HTTP 404 and no `projects.v1` capability); upgrade IronForge. \
             `ifg project` and `ifg board` only manage repository boards: {error}"
        ))
    };
    match advertised {
        Some(true) => AppError::Client(error),
        Some(false) => upgrade(),
        None if route_missing => upgrade(),
        None => AppError::NotFound(format!(
            "{operation}: not found, or the server predates cross-repository projects \
             (HTTP 404; upgrade IronForge if the project exists): {error}"
        )),
    }
}

async fn mapped<T>(
    ctx: &CommandContext,
    operation: &str,
    result: Result<T, ClientError>,
) -> Result<T, AppError> {
    match result {
        Ok(value) => Ok(value),
        Err(error) => Err(endpoint_error(ctx, operation, error, false).await),
    }
}

async fn mapped_route<T>(
    ctx: &CommandContext,
    operation: &str,
    result: Result<T, ClientError>,
) -> Result<T, AppError> {
    match result {
        Ok(value) => Ok(value),
        Err(error) => Err(endpoint_error(ctx, operation, error, true).await),
    }
}

fn parse<T: DeserializeOwned>(value: Value, what: &str) -> Result<T, AppError> {
    serde_json::from_value(value)
        .map_err(|error| AppError::Other(format!("unexpected {what} response: {error}")))
}

fn item_id(raw: &str) -> Result<i64, AppError> {
    raw.parse::<i64>().ok().filter(|id| *id > 0).ok_or_else(|| {
        AppError::Usage(format!(
            "item '{}' must be a numeric item id; run `ifg projects item list` to find it",
            clean(raw, 80)
        ))
    })
}

pub(super) async fn resolve_project(
    ctx: &ProjectContext<'_>,
    selector: &str,
) -> Result<Project, AppError> {
    let (selector, by_name) = if let Some(name) = selector.strip_prefix("name:") {
        (name, true)
    } else if let Some(id) = selector.strip_prefix("id:") {
        let id = id.parse::<i64>().ok().filter(|id| *id > 0).ok_or_else(|| {
            AppError::Usage("project id: selector must contain a positive numeric ID".into())
        })?;
        let value = mapped(ctx.command, "ifg projects", ctx.client.get_raw(id).await).await?;
        return parse(value, "project");
    } else {
        (selector, false)
    };
    if !by_name {
        if let Ok(id) = selector.parse::<i64>() {
            if id > 0 {
                let value =
                    mapped(ctx.command, "ifg projects", ctx.client.get_raw(id).await).await?;
                return parse(value, "project");
            }
        }
    }
    let all = mapped(ctx.command, "ifg projects", ctx.client.list_all(None).await).await?;
    let matches: Vec<Project> = all
        .into_iter()
        .filter(|project| project.name == selector)
        .collect();
    match matches.len() {
        1 => Ok(matches.into_iter().next().expect("one match")),
        0 => Err(AppError::NotFound(format!(
            "project '{}' not found; run `ifg projects list`",
            clean(selector, 80)
        ))),
        _ => {
            let candidates: Vec<String> = matches
                .iter()
                .map(|project| format!("#{}", project.id))
                .collect();
            Err(AppError::Usage(format!(
                "project name '{}' is ambiguous: candidates {}; use id:<ID>",
                clean(selector, 80),
                candidates.join(", ")
            )))
        }
    }
}

/// Preserve legacy numeric IDs in scripts, but make an interactive write
/// stop when the same spelling also names a different project.
pub(super) async fn resolve_scoped_project_for_write(
    ctx: &ProjectContext<'_>,
    selector: &str,
) -> Result<Project, AppError> {
    use std::io::IsTerminal;
    let project = resolve_project(ctx, selector).await?;
    if std::io::stdin().is_terminal()
        && !crate::input::enabled()
        && selector.parse::<i64>().is_ok_and(|id| id > 0)
    {
        let all = mapped(ctx.command, "ifg projects", ctx.client.list_all(None).await).await?;
        if let Some(error) = numeric_name_conflict(selector, &project, &all) {
            return Err(AppError::Usage(format!(
                "{}: {error}",
                ctx.identity(&project)
            )));
        }
    }
    Ok(project)
}

fn numeric_name_conflict(
    selector: &str,
    selected: &Project,
    projects: &[Project],
) -> Option<AppError> {
    let others: Vec<String> = projects
        .iter()
        .filter(|p| p.name == selector && p.id != selected.id)
        .map(|p| format!("'{}' (#{})", clean(&p.name, 80), p.id))
        .collect();
    (!others.is_empty()).then(|| AppError::Usage(format!(
        "project '{}' selects '{}' (#{}), but also matches name(s) {}; use id:{} or an explicit name: selector",
        clean(selector, 80), clean(&selected.name, 80), selected.id, others.join(", "), selected.id
    )))
}

/// Print a paginated list: plain `--json` keeps the envelope (data +
/// pagination); per-item modes print `data` as an array/JSONL lines.
fn show_list(cli: &Cli, envelope: Value, data: &[Value]) {
    let per_item = cli.jsonl
        || cli.template.is_some()
        || cli.output_fields.is_some()
        || cli.jq.is_some()
        || cli.list_fields;
    if per_item {
        show(cli, &Value::Array(data.to_vec()));
    } else {
        show(cli, &envelope);
    }
}

fn clean(text: &str, max_chars: usize) -> String {
    let sanitized = output::sanitize(text);
    let collapsed = sanitized.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let mut out: String = collapsed
        .chars()
        .take(max_chars.saturating_sub(1))
        .collect();
    out.push('…');
    out
}

fn clean_option(text: Option<&str>, max_chars: usize) -> String {
    text.map(|text| clean(text, max_chars)).unwrap_or_default()
}

fn print_projects_table(parsed: &[Project]) {
    if parsed.is_empty() {
        output::line!("No projects.");
        return;
    }
    let rows: Vec<Vec<String>> = parsed
        .iter()
        .map(|project| {
            vec![
                project.id.to_string(),
                clean(&project.name, 60),
                project.visibility.as_deref().unwrap_or("—").to_string(),
                project.state.clone(),
                project.version.to_string(),
                project.item_count.to_string(),
                project.status_counts.todo.to_string(),
                project.status_counts.in_progress.to_string(),
                project.status_counts.done.to_string(),
            ]
        })
        .collect();
    output::print_table(
        &[
            "ID",
            "NAME",
            "VISIBILITY",
            "STATE",
            "VERSION",
            "ITEMS",
            "TODO",
            "IN_PROGRESS",
            "DONE",
        ],
        &rows,
    );
}

async fn check_search(ctx: &ProjectContext<'_>, search: Option<&str>) -> Result<(), AppError> {
    if let Some(query) = search {
        let query = query.trim();
        if query.is_empty() || query.chars().count() > 200 {
            return Err(AppError::Usage(
                "search must contain 1 to 200 characters".into(),
            ));
        }
        planning::require(ctx.client, "project_search").await?;
    }
    Ok(())
}

/// Buffer an export until all pages agree. A concurrent edit can move
/// the same row across a page boundary. Never print a partial JSONL file
/// or count that row twice when applying a limit.
#[derive(Default)]
struct ProjectExport {
    rows: Vec<Value>,
    seen: std::collections::HashSet<i64>,
    total: Option<u64>,
}

impl ProjectExport {
    fn append(
        &mut self,
        value: Value,
        expected: u64,
        limit: Option<u64>,
    ) -> Result<bool, AppError> {
        let page: ifg_client::Page<Value> = parse(value, "project page")?;
        let meta = page.pagination;
        let invalid = || {
            AppError::Other(
                "project list changed or returned an incomplete page; retry the export".into(),
            )
        };
        let count = self.rows.len() as u64 + page.data.len() as u64;
        if meta.page != expected
            || meta.per_page == 0
            || self.total.is_some_and(|total| total != meta.total)
            || count > meta.total
            || meta.has_next != (count < meta.total)
            || meta.has_next != (expected < meta.total_pages)
            || (page.data.is_empty() && (expected != 1 || meta.total != 0))
        {
            return Err(invalid());
        }
        self.total = Some(meta.total);
        for row in page.data {
            let id = row["id"].as_i64().ok_or_else(invalid)?;
            if !self.seen.insert(id) {
                return Err(invalid());
            }
            self.rows.push(row);
            if Some(self.rows.len() as u64) == limit {
                return Ok(false);
            }
        }
        Ok(meta.has_next)
    }
}

#[derive(Clone, Copy)]
enum ListMode {
    Active,
    Templates,
    Deleted,
}

impl ListMode {
    async fn page(
        self,
        ctx: &ProjectContext<'_>,
        opts: &ListProjectsOptions,
    ) -> Result<Value, AppError> {
        match self {
            Self::Active => {
                mapped_route(
                    ctx.command,
                    "ifg projects list",
                    ctx.client.list_raw(opts).await,
                )
                .await
            }
            Self::Templates => Ok(ctx.client.templates_raw(opts).await?),
            Self::Deleted => Ok(ctx
                .client
                .deleted_raw(
                    None,
                    opts.page.unwrap_or(1),
                    opts.per_page.unwrap_or(DEFAULT_LIMIT),
                )
                .await?),
        }
    }

    fn print(self, parsed: &[Project]) {
        if matches!(self, Self::Deleted) {
            lifecycle::print_deleted(parsed);
        } else {
            print_projects_table(parsed);
        }
    }
}

async fn list_projects(
    ctx: &ProjectContext<'_>,
    cli: &Cli,
    mode: ListMode,
    mut opts: ListProjectsOptions,
    all: bool,
) -> Result<(), AppError> {
    if !matches!(mode, ListMode::Active) {
        ctx.client.require_lifecycle().await?;
    }
    check_search(ctx, opts.search.as_deref()).await?;
    let structured = cli.structured();
    let limit = opts.per_page;
    if all {
        let mut export = ProjectExport::default();
        let mut next_page = 1u64;
        opts.per_page = Some(MAX_LIMIT);
        loop {
            opts.page = Some(next_page);
            let value = mode.page(ctx, &opts).await?;
            if !export.append(value, next_page, limit)? {
                break;
            }
            next_page += 1;
        }
        let items = export.rows;
        if structured {
            show(cli, &Value::Array(items));
            return Ok(());
        }
        let mut parsed = Vec::with_capacity(items.len());
        for item in items {
            parsed.push(parse::<Project>(item, "project")?);
        }
        mode.print(&parsed);
        return Ok(());
    }
    opts.page = Some(opts.page.unwrap_or(1));
    opts.per_page = Some(limit.unwrap_or(DEFAULT_LIMIT).min(MAX_LIMIT));
    let value = mode.page(ctx, &opts).await?;
    if structured {
        let data = value
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        show_list(cli, value, &data);
        return Ok(());
    }
    let parsed: ProjectsPage = parse(value, "project list")?;
    mode.print(&parsed.data);
    if parsed.pagination.total > 0 {
        output::line!(
            "Page {}/{} (total {}).",
            parsed.pagination.page,
            parsed.pagination.total_pages,
            parsed.pagination.total
        );
    }
    Ok(())
}

async fn view_project(ctx: &ProjectContext<'_>, cli: &Cli, selector: &str) -> Result<(), AppError> {
    let project = resolve_project(ctx, selector).await?;
    if cli.structured() {
        let value = mapped(
            ctx.command,
            "ifg projects view",
            ctx.client.get_raw(project.id).await,
        )
        .await?;
        show(cli, &value);
        return Ok(());
    }
    output::line!(
        "{} [{}] version {}",
        ctx.identity(&project),
        project.state,
        project.version
    );
    if let Some(visibility) = project.visibility.as_deref() {
        output::line!("  Visibility: {}", clean(visibility, 30));
    }
    if project.is_template {
        output::line!("  Template");
    }
    if let Some(description) = project.description.as_deref() {
        output::line!("  {}", clean(description, 200));
    }
    output::line!(
        "  Items: {} (todo {}, in_progress {}, done {})",
        project.item_count,
        project.status_counts.todo,
        project.status_counts.in_progress,
        project.status_counts.done
    );
    if let Some(readme) = project.readme.as_deref() {
        output::line!("\n{}", output::sanitize(readme));
    }
    Ok(())
}

async fn create_project(
    ctx: &ProjectContext<'_>,
    cli: &Cli,
    name: &str,
    description: Option<&str>,
) -> Result<(), AppError> {
    let value = mapped_route(
        ctx.command,
        "ifg projects create",
        ctx.client.create_raw(name, description).await,
    )
    .await?;
    if cli.structured() {
        show(cli, &value);
        return Ok(());
    }
    let created: Project = parse(value, "project")?;
    output::line!(
        "Created {} version {}.",
        ctx.identity(&created),
        created.version
    );
    Ok(())
}

fn update_text(value: &Option<String>, clear: bool) -> Option<Option<String>> {
    if clear {
        Some(None)
    } else {
        value.clone().map(Some)
    }
}

async fn edit_project(
    ctx: &ProjectContext<'_>,
    cli: &Cli,
    selector: &str,
    mut options: UpdateProjectOptions,
    expected_version: Option<i64>,
) -> Result<(), AppError> {
    if options.name.is_none()
        && options.description.is_none()
        && options.readme.is_none()
        && options.visibility.is_none()
    {
        return Err(AppError::Usage(
            "specify --name, --description, --clear-description, --readme, --clear-readme or --visibility".into(),
        ));
    }
    if ctx.organization.is_none() && options.visibility.as_deref() == Some("organization") {
        return Err(AppError::Usage(
            "organization visibility requires an organization project selected with --org".into(),
        ));
    }
    let project = resolve_scoped_project_for_write(ctx, selector).await?;
    options.expected_version = expected_version.unwrap_or(project.version);
    let value = mapped(
        ctx.command,
        "ifg projects edit",
        ctx.client.update_raw(project.id, &options).await,
    )
    .await?;
    if cli.structured() {
        show(cli, &value);
        return Ok(());
    }
    let updated: Project = parse(value, "project")?;
    output::line!(
        "Updated {} version {}.",
        ctx.identity(&updated),
        updated.version
    );
    Ok(())
}

async fn set_state(
    ctx: &ProjectContext<'_>,
    cli: &Cli,
    selector: &str,
    expected_version: Option<i64>,
    close: bool,
) -> Result<(), AppError> {
    let project = resolve_scoped_project_for_write(ctx, selector).await?;
    let version = expected_version.unwrap_or(project.version);
    let operation = if close {
        "ifg projects close"
    } else {
        "ifg projects reopen"
    };
    let value = mapped(
        ctx.command,
        operation,
        if close {
            ctx.client.close_raw(project.id, version).await
        } else {
            ctx.client.reopen_raw(project.id, version).await
        },
    )
    .await?;
    if cli.structured() {
        show(cli, &value);
        return Ok(());
    }
    let updated: Project = parse(value, "project")?;
    output::line!(
        "{} {} version {}.",
        if close { "Closed" } else { "Reopened" },
        ctx.identity(&updated),
        updated.version
    );
    Ok(())
}

async fn run_roles(
    ctx: &ProjectContext<'_>,
    cli: &Cli,
    command: &ProjectRoleCommand,
) -> Result<(), AppError> {
    if ctx.client.organization_id().is_none() {
        return Err(AppError::Usage("project roles require --org ORG".into()));
    }
    let value = match command {
        ProjectRoleCommand::List { project } => {
            let project = resolve_project(ctx, project).await?;
            ctx.client.roles(project.id).await?
        }
        ProjectRoleCommand::Set {
            project,
            member,
            role,
            expected_version,
        } => {
            let project = resolve_scoped_project_for_write(ctx, project).await?;
            ctx.client
                .set_role(
                    project.id,
                    member,
                    role,
                    expected_version.unwrap_or(project.version),
                )
                .await?
        }
        ProjectRoleCommand::Remove {
            project,
            member,
            expected_version,
            yes,
        } => {
            let project = resolve_scoped_project_for_write(ctx, project).await?;
            if !yes
                && !confirm(&format!(
                    "Remove the role for {} from {}?",
                    clean(member, 80),
                    ctx.identity(&project)
                ))?
            {
                if cli.structured() {
                    show(cli, &json!({"removed": false, "project_id": project.id}));
                } else {
                    output::line!("Aborted.");
                }
                return Ok(());
            }
            ctx.client
                .remove_role(
                    project.id,
                    member,
                    expected_version.unwrap_or(project.version),
                )
                .await?
        }
    };
    if cli.structured() {
        show(cli, &value);
    } else if let Some(roles) = value.as_array() {
        let rows: Vec<_> = roles
            .iter()
            .map(|entry| {
                vec![
                    clean(entry["username"].as_str().unwrap_or_default(), 80),
                    clean(entry["role"].as_str().unwrap_or_default(), 20),
                    if entry["inherited"] == true {
                        "organization".into()
                    } else {
                        "project".into()
                    },
                ]
            })
            .collect();
        output::print_table(&["MEMBER", "ROLE", "GRANT"], &rows);
    } else {
        output::line!("Project roles updated.");
    }
    Ok(())
}

async fn run_item(
    ctx: &ProjectContext<'_>,
    cli: &Cli,
    command: &ProjectsItemCommand,
) -> Result<(), AppError> {
    match command {
        ProjectsItemCommand::Plan { .. } => planning::item_plan(ctx, cli, command).await,
        ProjectsItemCommand::Archive {
            project,
            item,
            expected_version,
        }
        | ProjectsItemCommand::Restore {
            project,
            item,
            expected_version,
        } => {
            let project = resolve_scoped_project_for_write(ctx, project).await?;
            let id = item_id(item)?;
            let capabilities = mapped(
                ctx.command,
                "ifg projects item",
                ctx.client.get_raw(project.id).await,
            )
            .await?;
            if capabilities["supports_item_archive"].as_bool() != Some(true) {
                return Err(AppError::Other("server does not advertise project item archive support; upgrade IronForge before writing".into()));
            }
            let current = mapped(
                ctx.command,
                "ifg projects item",
                ctx.client.item_raw(project.id, id).await,
            )
            .await?;
            if current.get("archived").and_then(Value::as_bool).is_none() {
                return Err(AppError::Other("server does not advertise project item archive support; upgrade IronForge before writing".into()));
            }
            let version = expected_version
                .or_else(|| current["version"].as_i64())
                .ok_or_else(|| AppError::Other("project item response lacks version".into()))?;
            let archived = matches!(command, ProjectsItemCommand::Archive { .. });
            let value = mapped(
                ctx.command,
                "ifg projects item",
                ctx.client
                    .set_item_archived_raw(project.id, id, version, archived)
                    .await,
            )
            .await?;
            if cli.structured() {
                show(cli, &value);
            } else {
                output::line!(
                    "{} item #{} in project '{}' (#{}).",
                    if archived { "Archived" } else { "Restored" },
                    id,
                    clean(&project.name, 80),
                    project.id
                );
            }
            Ok(())
        }
        ProjectsItemCommand::View { project, item } => {
            let project = resolve_project(ctx, project).await?;
            let id = item_id(item)?;
            let value = mapped(
                ctx.command,
                "ifg projects item view",
                ctx.client.item_raw(project.id, id).await,
            )
            .await?;
            if cli.structured() {
                show(cli, &value);
            } else {
                let item: ProjectItem = parse(value, "project item")?;
                output::line!(
                    "Project '{}' (#{}) · item #{} · stable {} ID {} · version {}",
                    clean(&project.name, 80),
                    project.id,
                    item.id,
                    clean(&item.object_type, 20),
                    item.object_id,
                    item.version
                );
                print_items_table(&[item], &[]);
            }
            Ok(())
        }
        ProjectsItemCommand::List {
            search,
            query,
            field_names,
            field_ids,
            project,
            status,
            kind,
            source_repo,
            assignee,
            label,
            object_state,
            archived,
            page,
            limit,
            all,
        } => {
            list_items(
                ctx,
                cli,
                project,
                ListProjectItemsOptions {
                    search: search.clone(),
                    query: query.clone(),
                    status: status.clone(),
                    object_type: kind.clone(),
                    repo: source_repo.clone(),
                    assignee: assignee.clone(),
                    label: label.clone(),
                    object_state: object_state.clone(),
                    archived: *archived,
                    page: *page,
                    per_page: *limit,
                },
                field_names,
                field_ids,
                *all,
            )
            .await
        }
        ProjectsItemCommand::Add {
            project,
            repo,
            kind,
            number,
            status,
            note,
        } => {
            add_item(
                ctx,
                cli,
                project,
                repo,
                kind,
                *number,
                status.as_deref(),
                note.as_deref(),
            )
            .await
        }
        ProjectsItemCommand::Edit {
            project,
            item,
            status,
            note,
            clear_note,
            expected_version,
        } => {
            edit_item(
                ctx,
                cli,
                project,
                item,
                status.as_deref(),
                note.as_deref(),
                *clear_note,
                *expected_version,
            )
            .await
        }
        ProjectsItemCommand::Remove {
            project,
            item,
            expected_version,
            yes,
        } => remove_item(ctx, cli, project, item, *expected_version, *yes).await,
    }
}

fn print_items_table(items: &[ProjectItem], columns: &[item_columns::Column]) {
    if items.is_empty() {
        output::line!("No items.");
        return;
    }
    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|item| {
            let mut row = vec![
                item.id.to_string(),
                item.object_type.clone(),
                format!("#{}", item.number),
                item.status.clone(),
                if item.archived { "yes" } else { "no" }.into(),
                clean(&format!("{}/{}", item.repo_owner, item.repo_name), 40),
                clean(&item.title, 60),
                clean_option(item.note.as_deref(), 40),
            ];
            row.extend(columns.iter().map(|column| {
                clean_option(item.field_values.get(&column.key).map(String::as_str), 60)
            }));
            row
        })
        .collect();
    let heading_names: Vec<_> = columns
        .iter()
        .map(|column| clean(&column.name, 60))
        .collect();
    let mut headings = vec![
        "ID", "TYPE", "REF", "STATUS", "ARCHIVED", "REPO", "TITLE", "NOTE",
    ];
    headings.extend(heading_names.iter().map(String::as_str));
    output::print_table(&headings, &rows);
}

async fn list_items(
    ctx: &ProjectContext<'_>,
    cli: &Cli,
    project_selector: &str,
    mut opts: ListProjectItemsOptions,
    field_names: &[String],
    field_ids: &[String],
    all: bool,
) -> Result<(), AppError> {
    if opts
        .assignee
        .as_deref()
        .is_some_and(|value| value.trim().is_empty())
        || opts
            .label
            .as_deref()
            .is_some_and(|value| value.trim().is_empty())
    {
        return Err(AppError::Usage(
            "assignee and label filters cannot be empty".into(),
        ));
    }
    check_search(ctx, opts.search.as_deref()).await?;
    let project = resolve_project(ctx, project_selector).await?;
    if opts.assignee.is_some()
        || opts.label.is_some()
        || opts.object_state.is_some()
        || opts.archived.is_some()
    {
        let capabilities = mapped(
            ctx.command,
            "ifg projects item list",
            ctx.client.get_raw(project.id).await,
        )
        .await?;
        if capabilities["supports_item_filters"].as_bool() != Some(true) {
            return Err(AppError::Other(
                "server does not support project item filters; upgrade IronForge".into(),
            ));
        }
    }
    let columns = item_columns::resolve(ctx, project.id, field_names, field_ids).await?;
    let structured = cli.structured();
    let limit = opts.per_page;
    let per_page = limit.unwrap_or(DEFAULT_LIMIT).min(MAX_LIMIT);
    if all {
        let mut export = ProjectExport::default();
        let mut next_page = 1u64;
        loop {
            opts.page = Some(next_page);
            opts.per_page = Some(MAX_LIMIT);
            let value = mapped(
                ctx.command,
                "ifg projects item list",
                ctx.client.items_raw(project.id, &opts).await,
            )
            .await?;
            if !export.append(value, next_page, limit)? {
                break;
            }
            next_page += 1;
        }
        let items = export.rows;
        if structured {
            show(cli, &Value::Array(items));
            return Ok(());
        }
        let mut parsed = Vec::with_capacity(items.len());
        for item in items {
            parsed.push(parse::<ProjectItem>(item, "project item")?);
        }
        print_items_table(&parsed, &columns);
        return Ok(());
    }
    opts.page = Some(opts.page.unwrap_or(1));
    opts.per_page = Some(per_page);
    let value = mapped(
        ctx.command,
        "ifg projects item list",
        ctx.client.items_raw(project.id, &opts).await,
    )
    .await?;
    if structured {
        let data = value
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        show_list(cli, value, &data);
        return Ok(());
    }
    let parsed: ProjectItemsPage = parse(value, "project item list")?;
    print_items_table(&parsed.data, &columns);
    output::line!(
        "Visible: {} (todo {}, in_progress {}, done {}); matching page {}/{} ({} total).",
        parsed.item_count,
        parsed.status_counts.todo,
        parsed.status_counts.in_progress,
        parsed.status_counts.done,
        parsed.pagination.page,
        parsed.pagination.total_pages,
        parsed.pagination.total
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn add_item(
    ctx: &ProjectContext<'_>,
    cli: &Cli,
    project_selector: &str,
    repo: &str,
    kind: &str,
    number: i64,
    status: Option<&str>,
    note: Option<&str>,
) -> Result<(), AppError> {
    let project = resolve_scoped_project_for_write(ctx, project_selector).await?;
    let request = AddProjectItem {
        repo: repo.to_string(),
        object_type: kind.to_string(),
        number,
        status: status.map(str::to_string),
        note: note.map(str::to_string),
    };
    let value = mapped(
        ctx.command,
        "ifg projects item add",
        ctx.client.add_item_raw(project.id, &request).await,
    )
    .await?;
    if cli.structured() {
        show(cli, &value);
        return Ok(());
    }
    let item: ProjectItem = parse(value, "project item")?;
    output::line!(
        "Added {} {}/{}#{} to project '{}' (#{}) as item #{} (status {}).",
        item.object_type,
        clean(&item.repo_owner, 40),
        clean(&item.repo_name, 40),
        item.number,
        clean(&project.name, 80),
        project.id,
        item.id,
        item.status
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn edit_item(
    ctx: &ProjectContext<'_>,
    cli: &Cli,
    project_selector: &str,
    item_selector: &str,
    status: Option<&str>,
    note: Option<&str>,
    clear_note: bool,
    expected_version: Option<i64>,
) -> Result<(), AppError> {
    if status.is_none() && note.is_none() && !clear_note {
        return Err(AppError::Usage(
            "specify --status, --note or --clear-note".into(),
        ));
    }
    let project = resolve_scoped_project_for_write(ctx, project_selector).await?;
    let id = item_id(item_selector)?;
    let version = match expected_version {
        Some(version) => version,
        None => {
            let current = mapped(
                ctx.command,
                "ifg projects item edit",
                ctx.client.item_raw(project.id, id).await,
            )
            .await?;
            parse::<ProjectItem>(current, "project item")?.version
        }
    };
    let options = UpdateProjectItemOptions {
        status: status.map(str::to_string),
        note: if clear_note {
            Some(None)
        } else {
            note.map(|text| Some(text.to_string()))
        },
        expected_version: version,
    };
    let value = mapped(
        ctx.command,
        "ifg projects item edit",
        ctx.client.update_item_raw(project.id, id, &options).await,
    )
    .await?;
    if cli.structured() {
        show(cli, &value);
        return Ok(());
    }
    let item: ProjectItem = parse(value, "project item")?;
    output::line!(
        "Updated item #{} in project '{}' (#{}) status {} version {}.",
        item.id,
        clean(&project.name, 80),
        project.id,
        item.status,
        item.version
    );
    Ok(())
}

async fn remove_item(
    ctx: &ProjectContext<'_>,
    cli: &Cli,
    project_selector: &str,
    item_selector: &str,
    expected_version: Option<i64>,
    yes: bool,
) -> Result<(), AppError> {
    let project = resolve_scoped_project_for_write(ctx, project_selector).await?;
    let id = item_id(item_selector)?;
    let current = mapped(
        ctx.command,
        "ifg projects item remove",
        ctx.client.item_raw(project.id, id).await,
    )
    .await?;
    let current: ProjectItem = parse(current, "project item")?;
    let version = expected_version.unwrap_or(current.version);
    let prompt = format!(
        "Remove {} {}/{}#{} ('{}') from {}?",
        current.object_type,
        clean(&current.repo_owner, 40),
        clean(&current.repo_name, 40),
        current.number,
        clean(&current.title, 60),
        ctx.identity(&project),
    );
    if !yes && !confirm(&prompt)? {
        return aborted(cli, project.id, id);
    }
    mapped(
        ctx.command,
        "ifg projects item remove",
        ctx.client.remove_item(project.id, id, version).await,
    )
    .await?;
    let result = json!({
        "removed": true,
        "project_id": project.id,
        "item_id": id,
        "expected_version": version,
    });
    if cli.structured() {
        show(cli, &result);
    } else {
        output::line!(
            "Removed item #{} from project '{}' (#{}).",
            id,
            clean(&project.name, 80),
            project.id
        );
    }
    Ok(())
}

fn aborted(cli: &Cli, project_id: i64, item_id: i64) -> Result<(), AppError> {
    if cli.structured() {
        show(
            cli,
            &json!({"removed": false, "project_id": project_id, "item_id": item_id}),
        );
    } else {
        output::line!("Aborted.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_id_requires_a_positive_number() {
        assert_eq!(item_id("7").unwrap(), 7);
        assert!(matches!(item_id("0"), Err(AppError::Usage(_))));
        assert!(matches!(item_id("abc"), Err(AppError::Usage(_))));
    }

    #[test]
    fn clean_collapses_whitespace_and_truncates() {
        assert_eq!(clean("a\n b\tc", 20), "a b c");
        assert_eq!(clean("中文标题很长", 5), "中文标题…");
    }

    #[test]
    fn interactive_numeric_collision_names_both_targets() {
        let selected: Project = serde_json::from_value(
            json!({"id":1,"owner_id":7,"name":"Plan","state":"open","version":1}),
        )
        .unwrap();
        let named: Project = serde_json::from_value(
            json!({"id":2,"owner_id":7,"name":"01","state":"open","version":1}),
        )
        .unwrap();
        let error = numeric_name_conflict("01", &selected, &[selected.clone(), named])
            .unwrap()
            .to_string();
        assert!(error.contains("Plan") && error.contains("#1") && error.contains("'01' (#2)"));
        assert!(numeric_name_conflict("1", &selected, std::slice::from_ref(&selected)).is_none());
    }
}
