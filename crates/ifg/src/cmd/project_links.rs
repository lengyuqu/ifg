//! Project link preflight and recoverable writes for issue and PR commands.
use super::CommandContext;
use crate::{context::RepoContext, error::AppError, output};
use ifg_client::{AddProjectItem, ListProjectItemsOptions, Project, ProjectItem};
use std::collections::HashSet;

fn shell_quote(value: &str) -> String {
    format!("'{}'", output::sanitize(value).replace('\'', "'\\''"))
}

#[derive(Clone)]
pub(super) struct Plan {
    adds: Vec<Project>,
    removes: Vec<(Project, ProjectItem)>,
}

impl Plan {
    pub(super) fn add_ids(&self) -> Vec<i64> {
        self.adds.iter().map(|project| project.id).collect()
    }
    pub(super) fn retry_flags(&self) -> String {
        self.adds
            .iter()
            .map(|p| format!("--add-project id:{}", p.id))
            .chain(
                self.removes
                    .iter()
                    .map(|(p, _)| format!("--remove-project id:{}", p.id)),
            )
            .collect::<Vec<_>>()
            .join(" ")
    }
}

pub(super) fn not_attempted(
    repo: &RepoContext,
    kind: &str,
    number: i64,
    object_id: i64,
    plan: &Plan,
    error: AppError,
) -> AppError {
    AppError::Other(format!("{kind} #{number}, stable ID {object_id}: project changes were not attempted; inspect the object before retrying any uncertain metadata step. Retry only project changes: ifg -R {} {kind} edit {number} --expected-object-id {object_id} {}; error: {error}", shell_quote(&repo.to_string()), plan.retry_flags()))
}

pub(super) async fn preflight(
    ctx: &CommandContext,
    add: &[String],
    remove: &[String],
    kind: &str,
    object_id: Option<i64>,
) -> Result<Plan, AppError> {
    let mut seen = HashSet::new();
    let mut adds = Vec::new();
    let mut removes = Vec::new();
    for (selectors, adding) in [(add, true), (remove, false)] {
        for selector in selectors {
            let project = super::projects::resolve_project_for_write(ctx, selector).await?;
            if !seen.insert(project.id) {
                return Err(AppError::Usage(format!(
                    "project #{} was selected more than once",
                    project.id
                )));
            }
            if project.state != "open" {
                return Err(AppError::Other(format!(
                    "project '{}' (#{}) is closed",
                    output::sanitize(&project.name),
                    project.id
                )));
            }
            let raw = ctx.client.projects().get_raw(project.id).await?;
            if raw["supports_stable_item_write"].as_bool() != Some(true) {
                return Err(AppError::Other("server does not support stable project link writes; upgrade IronForge before writing".into()));
            }
            let mut existing = None;
            if let Some(id) = object_id {
                let mut page = 1;
                loop {
                    let opts = ListProjectItemsOptions {
                        object_type: Some(kind.into()),
                        page: Some(page),
                        per_page: Some(100),
                        ..Default::default()
                    };
                    let result = ctx.client.projects().items(project.id, &opts).await?;
                    if let Some(item) = result
                        .data
                        .into_iter()
                        .find(|item| item.object_type == kind && item.object_id == id)
                    {
                        existing = Some(item);
                        break;
                    }
                    if !result.pagination.has_next {
                        break;
                    }
                    page += 1;
                }
                if adding && existing.is_some() {
                    return Err(AppError::Other(format!(
                        "object #{id} already belongs to project '{}' (#{})",
                        output::sanitize(&project.name),
                        project.id
                    )));
                }
            }
            if adding {
                adds.push(project);
            } else {
                removes.push((
                    project,
                    existing.ok_or_else(|| {
                        AppError::NotFound("object is not linked to the selected project".into())
                    })?,
                ));
            }
        }
    }
    Ok(Plan { adds, removes })
}

pub(super) async fn apply(
    ctx: &CommandContext,
    repo: &RepoContext,
    kind: &str,
    number: i64,
    object_id: i64,
    plan: Plan,
) -> Result<(), AppError> {
    let mut completed = Vec::new();
    let mut pending = Vec::new();
    for project in &plan.adds {
        pending.push((true, project.id));
    }
    for (project, _) in &plan.removes {
        pending.push((false, project.id));
    }
    for (index, (adding, id)) in pending.iter().copied().enumerate() {
        let result = if adding {
            let item = AddProjectItem {
                repo: repo.to_string(),
                object_type: kind.into(),
                number,
                status: None,
                note: None,
            };
            ctx.client
                .projects()
                .add_item_with_identity_raw(id, &item, object_id)
                .await
                .map(|_| ())
        } else {
            let (_, item) = plan
                .removes
                .iter()
                .find(|(p, _)| p.id == id)
                .expect("preflight remove");
            ctx.client
                .projects()
                .remove_item(id, item.id, item.version)
                .await
        };
        if let Err(error) = result {
            let retry = pending[index..]
                .iter()
                .map(|(add, id)| {
                    format!("--{}-project id:{id}", if *add { "add" } else { "remove" })
                })
                .collect::<Vec<_>>()
                .join(" ");
            let repo_name = shell_quote(&repo.to_string());
            return Err(AppError::Other(format!("project link write failed for stable {kind} ID {object_id}; completed project IDs: {}; pending project IDs: {}; the first pending step has an uncertain outcome: inspect `ifg -R {repo_name} {kind} view {number} --projects`, omit any confirmed completed step, then retry only the remaining flags: ifg -R {repo_name} {kind} edit {number} --expected-object-id {object_id} {retry}; error: {error}", completed.join(", "), pending[index..].iter().map(|(_, id)| id.to_string()).collect::<Vec<_>>().join(", "))));
        }
        completed.push(id.to_string());
    }
    Ok(())
}
