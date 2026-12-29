//! Discovery uses only repository-scoped GET requests and reports visible facts.
use std::collections::HashSet;
use std::future::Future;

use ifg_client::{collab_segment, Collaboration, Error, Method};
use serde_json::{json, Value};

use super::list;
use crate::cli::Cli;
use crate::cmd::collab::query;
use crate::context::resolve_repo;
use crate::error::{AppError, EXIT_AUTH, EXIT_NOT_FOUND, EXIT_USAGE};

const PAGE_SIZE: u64 = 100;
const MAX_PAGES: usize = 100;

#[derive(Clone, Copy)]
pub(super) enum Source<'a> {
    Group(&'a str),
    Task(&'a str),
}

impl<'a> Source<'a> {
    fn parts(self) -> (&'static str, &'a str) {
        match self {
            Self::Group(id) => ("group", id),
            Self::Task(id) => ("task", id),
        }
    }
}

pub(in crate::cmd) fn valid_id(id: &str) -> bool {
    id.len() <= 128
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && !id.ends_with('.')
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

pub(super) async fn read(
    source: Source<'_>,
    cli: &Cli,
    offline: bool,
    observed_at: &str,
) -> Result<Value, AppError> {
    let (kind, id) = source.parts();
    if !valid_id(id) {
        return Err(AppError::Usage(format!(
            "--{kind} needs a nonempty IronForge ID"
        )));
    }

    let mut info = json!({"kind": kind, "id": id, "anchor_repo": null});
    if matches!(source, Source::Group(_)) {
        info["links_complete"] = json!(false);
        info["visible_link_count"] = Value::Null;
        info["unique_task_count"] = Value::Null;
        info["commit_only_link_count"] = Value::Null;
        info["local_batch_bound"] = json!(false);
    }
    let mut reasons = vec![json!({"code": "SCOPE_UNKNOWN"})];
    let items = if offline {
        reasons.push(json!({"code": "OFFLINE"}));
        Vec::new()
    } else {
        let ctx = super::super::bootstrap(cli).map_err(safe_context_error)?;
        let repo = resolve_repo(cli.repo.as_deref(), &ctx.host).map_err(safe_context_error)?;
        let token = ctx.host.token.as_ref().ok_or_else(|| {
            AppError::Auth(
                "collaboration discovery needs an IronForge login or IRONFORGE_PAT".into(),
            )
        })?;
        let repo_name = repo.to_string();
        info["anchor_repo"] = json!(repo_name);
        let collab = ctx.client.collaboration(&repo.owner, &repo.name);
        let mut items = match source {
            Source::Group(_) => group(&collab, id, &mut info, &mut reasons).await?,
            Source::Task(_) => task(&collab, id, &repo_name, &mut reasons).await?,
        };
        super::clean_report(&mut info, Some(token.expose()));
        for item in &mut items {
            super::clean_report(item, Some(token.expose()));
        }
        items
    };
    Ok(json!({
        "schema": "ifg.collab.report/1",
        "command": "resume",
        "observed_at": observed_at,
        "batch_id": null,
        "revision": null,
        "stage": null,
        "scope": {"kind": "discovery", "known": false, "selected": [], "added_dependencies": []},
        "complete": false,
        "verdict": "unknown",
        "counts": {
            "required": null, "located": items.len(), "complete": null,
            "ready": null, "blocked": null, "stale": null, "unknown": null, "optional": null
        },
        "items": items,
        "reasons": reasons,
        "warnings": [],
        "discovery": info,
    }))
}

fn safe_context_error(error: AppError) -> AppError {
    match error.exit_code() {
        EXIT_USAGE => AppError::Usage(
            "could not resolve the IronForge host or repository; check --host and -R OWNER/NAME"
                .into(),
        ),
        EXIT_AUTH => AppError::Auth("could not load IronForge credentials".into()),
        EXIT_NOT_FOUND => AppError::NotFound("IronForge host or repository was not found".into()),
        _ => AppError::Other("could not load the IronForge host or repository context".into()),
    }
}

fn safe_request_error(error: Error, resource: &str) -> AppError {
    if let Some(status) = error.status() {
        if status == 405 || (status == 404 && error.code().is_none()) {
            return AppError::NotFound(format!(
                "{resource} was not found or this IronForge server lacks the discovery endpoint"
            ));
        }
        let code = if error.is_unauthorized() {
            Some("UNAUTHORIZED")
        } else if error.is_forbidden() {
            Some("FORBIDDEN")
        } else if error.is_not_found() {
            Some("NOT_FOUND")
        } else {
            None
        };
        return AppError::Client(Error::Api {
            status,
            code: code.map(str::to_owned),
            message: format!("could not read {resource}"),
            request_id: None,
            reason: None,
            hint: None,
            details: None,
        });
    }
    if matches!(&error, Error::Transport(_)) {
        return AppError::Network(format!(
            "could not reach IronForge while reading {resource}"
        ));
    }
    AppError::Other(format!(
        "could not read a valid IronForge response for {resource}"
    ))
}

struct Pages {
    items: Vec<Value>,
    issue: Option<Value>,
}

async fn pages<F, R>(first: Option<Value>, mut next: F) -> Pages
where
    F: FnMut(Option<String>) -> R,
    R: Future<Output = Result<Value, Error>>,
{
    let mut first = first;
    let mut ids = HashSet::new();
    let mut cursors = HashSet::new();
    let mut cursor = None;
    let mut items = Vec::new();
    let issue = 'collect: {
        for _ in 0..MAX_PAGES {
            let page = match first.take() {
                Some(page) => page,
                None => match next(cursor.take()).await {
                    Ok(page) => page,
                    Err(error) => break 'collect Some(section_issue(&error)),
                },
            };
            let (Some(rows), Some(next_cursor)) =
                (page["items"].as_array(), page.get("next_cursor"))
            else {
                break 'collect Some(json!({"code": "INVALID_RESPONSE"}));
            };
            for row in rows {
                let Some(id) = row["id"].as_str().filter(|id| valid_id(id)) else {
                    break 'collect Some(json!({"code": "INVALID_RESPONSE"}));
                };
                if !ids.insert(id.to_owned()) {
                    break 'collect Some(json!({"code": "OBSERVATION_CHANGED"}));
                }
                items.push(row.clone());
            }
            if next_cursor.is_null() && page["has_more"] != true {
                break 'collect None;
            }
            let Some(next_cursor) = next_cursor.as_str().filter(|cursor| !cursor.is_empty()) else {
                break 'collect Some(json!({"code": "PAGINATION_INCOMPLETE"}));
            };
            if page["has_more"] == false || !cursors.insert(next_cursor.to_owned()) {
                break 'collect Some(json!({"code": "PAGINATION_INCOMPLETE"}));
            }
            cursor = Some(next_cursor.to_owned());
        }
        Some(json!({"code": "PAGINATION_INCOMPLETE"}))
    };
    Pages { items, issue }
}

fn section_issue(error: &Error) -> Value {
    let code = if error.is_unauthorized() || error.is_forbidden() {
        "ACCESS_DENIED"
    } else if error.status() == Some(405) || (error.status() == Some(404) && error.code().is_none())
    {
        "ENDPOINT_UNAVAILABLE"
    } else if error.is_not_found() {
        "OBJECT_UNAVAILABLE"
    } else if matches!(error, Error::Decode { .. }) {
        "INVALID_RESPONSE"
    } else {
        "READ_UNAVAILABLE"
    };
    json!({"code": code, "http_status": error.status()})
}

fn add_issue(reasons: &mut Vec<Value>, section: &str, issue: Option<Value>) {
    if let Some(mut issue) = issue {
        issue["section"] = json!(section);
        reasons.push(issue);
    }
}

fn validated_object(value: Value, expected_id: &str) -> Result<Value, AppError> {
    if value["id"] != expected_id {
        return Err(AppError::Other(
            "IronForge returned an unexpected discovery object".into(),
        ));
    }
    Ok(value)
}

fn id(value: &Value) -> Option<&str> {
    value.as_str().filter(|value| valid_id(value))
}

fn oid(value: &Value) -> Option<&str> {
    value.as_str().filter(|value| {
        matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

fn item(id: &str, task_id: Option<&str>, repo: Option<&str>, status: Option<&str>) -> Value {
    json!({
        "id": id, "task_id": task_id, "group": null, "repo": repo, "owner": null,
        "declared_status": status, "evaluated_stage": null, "complete": false, "located": true,
        "required": null, "own_verdict": "unknown", "verdict": "unknown",
        "candidate_oid": null, "remote_oid": null, "checks": [], "reasons": [], "next_action": null
    })
}

async fn group(
    collab: &Collaboration<'_>,
    group_id: &str,
    info: &mut Value,
    reasons: &mut Vec<Value>,
) -> Result<Vec<Value>, AppError> {
    let group = collab
        .get_group(group_id, Some(PAGE_SIZE))
        .await
        .map_err(|error| safe_request_error(error, "the named coordination group"))?;
    let group = validated_object(group, group_id)?;
    let pages = pages(Some(group["links"].clone()), |cursor| async move {
        collab
            .group_links(group_id, Some(PAGE_SIZE), cursor.as_deref())
            .await
    })
    .await;
    let lost_access = pages.issue.as_ref().is_some_and(|issue| {
        matches!(
            issue["code"].as_str(),
            Some("ACCESS_DENIED" | "OBJECT_UNAVAILABLE")
        )
    });
    info["links_complete"] = json!(pages.issue.is_none());
    add_issue(reasons, "links", pages.issue);
    if lost_access {
        return Ok(Vec::new());
    }
    info["group_version"] = json!(group["version"].as_u64());
    let mut tasks = HashSet::new();
    let mut commit_only = 0;
    let items = pages
        .items
        .iter()
        .filter_map(|link| {
            let link_id = id(&link["id"])?;
            let task_id = id(&link["task"]["id"]);
            let repo = &link["target_repo"];
            let repo_name = id(&repo["owner"])
                .zip(id(&repo["name"]))
                .map(|(owner, name)| format!("{owner}/{name}"));
            let mut row = item(
                link_id,
                task_id,
                repo_name.as_deref(),
                id(&link["task"]["status"]),
            );
            row["group"] = json!(group_id);
            let repo_id = repo["id"].as_u64().filter(|&id| id > 0);
            let commit = oid(&link["commit"]["sha"]);
            row["repository_id"] = json!(repo_id);
            row["linked_oid"] = json!(commit);
            row["linked_commit_state"] = json!(id(&link["commit"]["commit_state"]));
            row["task_version"] = json!(link["task"]["version"].as_u64());
            if let Some(key) = repo_id.zip(task_id) {
                tasks.insert(key);
                if repo_name.is_some() {
                    row["next_action"] = json!("read_task_context");
                }
            } else if link["task"].is_null() && commit.is_some() {
                commit_only += 1;
                row["next_action"] = json!("inspect_linked_commit");
            }
            Some(row)
        })
        .collect::<Vec<_>>();
    info["visible_link_count"] = json!(items.len());
    info["unique_task_count"] = json!(tasks.len());
    info["commit_only_link_count"] = json!(commit_only);
    Ok(items)
}

async fn task_get(collab: &Collaboration<'_>, path: &str) -> Result<Value, Error> {
    collab.request(Method::GET, path, None, None).await
}

async fn task(
    collab: &Collaboration<'_>,
    task_id: &str,
    repo: &str,
    reasons: &mut Vec<Value>,
) -> Result<Vec<Value>, AppError> {
    let path = format!("tasks/{}", collab_segment(task_id));
    let task = task_get(collab, &path)
        .await
        .map_err(|error| safe_request_error(error, "the named collaboration task"))?;
    let task = validated_object(task, task_id)?;
    let completion_path = format!("{path}/completion-status");
    let dependency_path = format!("{path}/dependencies");
    let packages_path = format!("{path}/work-packages");
    let (completion, dependencies, packages) = tokio::join!(
        task_get(collab, &completion_path),
        task_get(collab, &dependency_path),
        pages(None, |cursor| {
            let path = query(
                &packages_path,
                &[("limit", Some(PAGE_SIZE.to_string())), ("cursor", cursor)],
            );
            async move { task_get(collab, &path).await }
        }),
    );

    let mut row = item(task_id, Some(task_id), Some(repo), id(&task["status"]));
    let version = task["version"].as_u64();
    row["owner"] = json!(id(&task["owner_session_id"]));
    row["task_version"] = json!(version);
    row["completion"] = match completion {
        Ok(completion) if completion["task_id"] == task_id => {
            if completion["task_version"].as_u64() != version {
                add_issue(
                    reasons,
                    "completion",
                    Some(json!({"code": "OBSERVATION_CHANGED"})),
                );
            }
            completion_view(&completion)
        }
        result => failed_section(reasons, "completion", result),
    };
    row["dependencies"] = match dependencies {
        Ok(dependencies) if dependencies["task_id"] == task_id => dependency_view(&dependencies),
        result => failed_section(reasons, "dependencies", result),
    };
    row["work_packages_complete"] = json!(packages.issue.is_none());
    add_issue(reasons, "work_packages", packages.issue);
    row["work_packages"] = Value::Array(
        packages.items.iter().map(|package| json!({
            "id": id(&package["id"]),
            "revision": package["revision"].as_u64(),
            "commit_oid": oid(&package["commit_sha"]),
            "task_version": package["task_version"].as_u64(),
            "missing_fields": list(&package["missing_fields"]).filter_map(id).collect::<Vec<_>>(),
        })).collect(),
    );
    Ok(vec![row])
}

fn failed_section(reasons: &mut Vec<Value>, section: &str, result: Result<Value, Error>) -> Value {
    let issue = match result {
        Err(error) => section_issue(&error),
        Ok(_) => json!({"code": "INVALID_RESPONSE"}),
    };
    add_issue(reasons, section, Some(issue));
    Value::Null
}

fn completion_view(completion: &Value) -> Value {
    let defined = &completion["defined"];
    json!({
        "declared_done_without_evidence": completion["declared_done_without_evidence"].as_bool(),
        "observed_branch_head": oid(&completion["observed_branch_head"]),
        "default": {
            "overall": id(&completion["overall"]),
            "conditions": condition_view(&completion["conditions"]),
        },
        "defined": (!defined.is_null()).then(|| json!({
            "version": defined["condition_set_version"].as_u64(),
            "overall": id(&defined["overall"]),
            "conditions": condition_view(&defined["conditions"]),
        })),
    })
}

fn condition_view(conditions: &Value) -> Vec<Value> {
    list(conditions)
        .map(|condition| {
            json!({
                "id": id(&condition["id"]),
                "status": id(&condition["status"]),
                "evidence": list(&condition["evidence"]).map(|evidence| json!({
                    "pipeline_id": evidence["pipeline_id"].as_u64(),
                    "verification": id(&evidence["verification"]),
                    "status": id(&evidence["status"]),
                    "commit_oid": oid(&evidence["commit_sha"]),
                })).collect::<Vec<_>>(),
            })
        })
        .collect()
}

fn dependency_view(dependencies: &Value) -> Value {
    json!({
        "graph_version": dependencies["graph_version"].as_u64(),
        "blocked_by": list(&dependencies["blocked_by"]).filter_map(id).collect::<Vec<_>>(),
        "items": list(&dependencies["dependencies"]).map(|dependency| json!({
            "task_id": id(&dependency["depends_on_task_id"]),
            "declared_status": id(&dependency["status"]),
            "task_version": dependency["task_version"].as_u64(),
        })).collect::<Vec<_>>(),
    })
}
