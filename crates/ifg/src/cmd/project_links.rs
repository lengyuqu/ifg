//! Project link preflight and recoverable writes for issue and PR commands.
use super::CommandContext;
use crate::{context::RepoContext, error::AppError, output};
use ifg_client::{AddProjectItem, ListProjectItemsOptions, ProjectItem, Projects};
use std::collections::HashSet;

fn shell_quote(value: &str) -> String {
    format!("'{}'", output::sanitize(value).replace('\'', "'\\''"))
}

#[derive(Clone)]
struct SelectedProject<'a> {
    client: Projects<'a>,
    id: i64,
    retry_selector: String,
}

#[derive(Clone)]
pub(super) struct Plan<'a> {
    adds: Vec<SelectedProject<'a>>,
    removes: Vec<(SelectedProject<'a>, ProjectItem)>,
}

impl Plan<'_> {
    pub(super) fn add_ids(&self) -> Vec<i64> {
        self.adds.iter().map(|project| project.id).collect()
    }

    pub(super) fn recovery_targets(&self) -> Vec<RecoveryTarget> {
        self.adds
            .iter()
            .map(|project| RecoveryTarget {
                id: project.id,
                organization_id: project.client.organization_id(),
            })
            .collect()
    }

    pub(super) fn retry_flags(&self) -> String {
        self.adds
            .iter()
            .map(|project| retry_flag(true, project))
            .chain(
                self.removes
                    .iter()
                    .map(|(project, _)| retry_flag(false, project)),
            )
            .collect::<Vec<_>>()
            .join(" ")
    }
}

fn retry_flag(adding: bool, project: &SelectedProject<'_>) -> String {
    let selector = if project.client.organization_id().is_some() {
        shell_quote(&project.retry_selector)
    } else {
        project.retry_selector.clone()
    };
    format!(
        "--{}-project {selector}",
        if adding { "add" } else { "remove" }
    )
}

fn split_selector(selector: &str) -> Result<(Option<&str>, &str), AppError> {
    let Some(scoped) = selector.strip_prefix("org:") else {
        return Ok((None, selector));
    };
    let (org, project) = scoped.split_once(':').ok_or_else(|| {
        AppError::Usage("use org:ORG:id:ID or org:ORG:name:NAME for an organization project".into())
    })?;
    if org.is_empty() || !(project.starts_with("id:") || project.starts_with("name:")) {
        return Err(AppError::Usage(
            "use org:ORG:id:ID or org:ORG:name:NAME for an organization project".into(),
        ));
    }
    Ok((Some(org), project))
}

pub(super) fn not_attempted(
    repo: &RepoContext,
    kind: &str,
    number: i64,
    object_id: i64,
    plan: &Plan<'_>,
    error: AppError,
) -> AppError {
    AppError::Other(format!("{kind} #{number}, stable ID {object_id}: project changes were not attempted; inspect the object before retrying any uncertain metadata step. Retry only project changes: ifg -R {} {kind} edit {number} --expected-object-id {object_id} {}; error: {error}", shell_quote(&repo.to_string()), plan.retry_flags()))
}

pub(super) async fn preflight<'a>(
    ctx: &'a CommandContext,
    add: &[String],
    remove: &[String],
    kind: &str,
    object_id: Option<i64>,
) -> Result<Plan<'a>, AppError> {
    let mut seen = HashSet::new();
    let mut adds = Vec::new();
    let mut removes = Vec::new();
    for (selectors, adding) in [(add, true), (remove, false)] {
        for selector in selectors {
            let (org, selector) = split_selector(selector)?;
            let scope = super::projects::ProjectContext::new(ctx, org).await?;
            let project =
                super::projects::resolve_scoped_project_for_write(&scope, selector).await?;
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
            let raw = scope.client.get_raw(project.id).await?;
            if org.is_some() && raw["can_edit_items"].as_bool() != Some(true) {
                return Err(AppError::Auth(
                    "editing items in this project is not permitted".into(),
                ));
            }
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
                    let result = scope.client.items(project.id, &opts).await?;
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
            let selected = SelectedProject {
                client: scope.client,
                id: project.id,
                retry_selector: match org {
                    Some(org) => format!("org:{org}:id:{}", project.id),
                    None => format!("id:{}", project.id),
                },
            };
            if adding {
                adds.push(selected);
            } else {
                removes.push((
                    selected,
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
    repo: &RepoContext,
    kind: &str,
    number: i64,
    object_id: i64,
    plan: Plan<'_>,
) -> Result<(), AppError> {
    let mut completed = Vec::new();
    let pending: Vec<_> = plan
        .adds
        .iter()
        .map(|project| (project, None))
        .chain(
            plan.removes
                .iter()
                .map(|(project, item)| (project, Some(item))),
        )
        .collect();

    for (index, (project, remove)) in pending.iter().copied().enumerate() {
        let id = project.id;
        let result = if let Some(item) = remove {
            project.client.remove_item(id, item.id, item.version).await
        } else {
            let item = AddProjectItem {
                repo: repo.to_string(),
                object_type: kind.into(),
                number,
                status: None,
                note: None,
            };
            project
                .client
                .add_item_with_identity_raw(id, &item, object_id)
                .await
                .map(|_| ())
        };
        if let Err(error) = result {
            let retry = pending[index..]
                .iter()
                .map(|(project, remove)| retry_flag(remove.is_none(), project))
                .collect::<Vec<_>>()
                .join(" ");
            let repo_name = shell_quote(&repo.to_string());
            return Err(AppError::Other(format!("project link write failed for stable {kind} ID {object_id}; completed project IDs: {}; pending project IDs: {}; the first pending step has an uncertain outcome: inspect `ifg -R {repo_name} {kind} view {number} --projects`, omit any confirmed completed step, then retry only the remaining flags: ifg -R {repo_name} {kind} edit {number} --expected-object-id {object_id} {retry}; error: {error}", completed.join(", "), pending[index..].iter().map(|(project, _)| project.id.to_string()).collect::<Vec<_>>().join(", "))));
        }
        completed.push(id.to_string());
    }
    Ok(())
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct RecoveryTarget {
    pub id: i64,
    organization_id: Option<i64>,
}

impl RecoveryTarget {
    pub async fn attach(
        &self,
        ctx: &CommandContext,
        repo: &RepoContext,
        kind: &str,
        object: super::recovery::Object,
    ) -> Result<(), AppError> {
        let projects = ctx
            .client
            .projects()
            .with_organization_id(self.organization_id);
        let mut page = 1;
        loop {
            let options = ListProjectItemsOptions {
                object_type: Some(kind.into()),
                page: Some(page),
                per_page: Some(100),
                ..Default::default()
            };
            let items = projects.items(self.id, &options).await?;
            if items
                .data
                .iter()
                .any(|item| item.object_type == kind && item.object_id == object.id)
            {
                return Ok(());
            }
            if !items.pagination.has_next {
                break;
            }
            page += 1;
        }
        let item = AddProjectItem {
            repo: repo.to_string(),
            object_type: kind.into(),
            number: object.number,
            status: None,
            note: None,
        };
        projects
            .add_item_with_identity_raw(self.id, &item, object.id)
            .await?;
        Ok(())
    }
}
