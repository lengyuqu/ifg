//! Observe tasks on the caller's selected IronForge deployment. A batch can
//! narrow the selection but never supplies credentials or an HTTP destination.
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use ifg_client::{collab_segment, Client, Collaboration, Method};
use serde_json::{json, Value};
use tokio::time::{timeout_at, Instant};

use super::{handoff, Repo, Snapshot};
use crate::{cli::Cli, cmd::bootstrap, config, error::AppError};

type Read<T> = Result<T, &'static str>;
const UNBOUND: &str = "PLATFORM_UNBOUND";
const UNAVAILABLE: &str = "PLATFORM_UNAVAILABLE";
const MISMATCH: &str = "PLATFORM_MISMATCH";
const CHANGED: &str = "OBSERVATION_CHANGED";
const SCOPE: &str = "SCOPE_CONFLICT";
const GROUP_PAGE_SIZE: u64 = 100;
const GROUP_PAGE_LIMIT: usize = 32;

fn endpoint<'a>(repo: &'a Repo, base: &str) -> Read<(&'a str, &'a str, i64)> {
    let id = repo.repo_id.filter(|id| *id > 0).ok_or(UNBOUND)?;
    let (prefix, name) = repo.identity.rsplit_once('/').ok_or(UNBOUND)?;
    let (origin, owner) = prefix.rsplit_once('/').ok_or(UNBOUND)?;
    let host = config::host_key_for_url(base).ok_or(UNBOUND)?;
    let url = url::Url::parse(base).map_err(|_| UNBOUND)?;
    let expected = format!("{host}{}", url.path().trim_end_matches('/'));
    if origin != expected
        || [owner, name].iter().any(|s| {
            s.is_empty()
                || matches!(*s, "." | "..")
                || s.contains(['?', '#', '\\', '@'])
                || s.chars().any(char::is_control)
        })
    {
        return Err(MISMATCH);
    }
    Ok((owner, name, id))
}

async fn repository<'a>(client: &'a Client, repo: &Repo, base: &str) -> Read<Collaboration<'a>> {
    let (owner, name, id) = endpoint(repo, base)?;
    let data = client
        .repos()
        .get_raw(owner, name)
        .await
        .map_err(|_| UNAVAILABLE)?;
    if data["id"] != id || data["name"] != name {
        return Err(MISMATCH);
    }
    Ok(client.collaboration(owner, name))
}

#[derive(PartialEq)]
struct TaskData {
    task: Value,
    status: Value,
    dependencies: Value,
}

// Keep all evidence identities and outcomes when comparing live evaluations.
// Timestamps describing *when we read* the same data change at every request.
fn strip_observation_times(status: &mut Value) {
    if let Some(obj) = status.as_object_mut() {
        obj.remove("evaluated_at");
    }
    for key in ["/conditions", "/defined/conditions"] {
        if let Some(conditions) = status.pointer_mut(key).and_then(Value::as_array_mut) {
            for c in conditions {
                if let Some(evidence) = c.get_mut("evidence").and_then(Value::as_array_mut) {
                    for row in evidence {
                        if let Some(obj) = row.as_object_mut() {
                            obj.remove("resolved_at");
                        }
                    }
                }
            }
        }
    }
}

async fn task_read(collab: &Collaboration<'_>, id: &str) -> Read<TaskData> {
    let path = format!("tasks/{}", collab_segment(id));
    let status_path = format!("{path}/completion-status");
    let deps_path = format!("{path}/dependencies");
    let (task, status, dependencies) = tokio::join!(
        collab.request(Method::GET, &path, None, None),
        collab.request(Method::GET, &status_path, None, None),
        collab.request(Method::GET, &deps_path, None, None),
    );
    let task = task.map_err(|_| UNAVAILABLE)?;
    if task["id"] != id
        || task["version"].as_i64().is_none_or(|v| v <= 0)
        || !task["status"].is_string()
    {
        return Err(MISMATCH);
    }
    // Failed optional endpoints must not hide other observations. Never retain
    // data after an explicit denial; an absent section is unknown to the judge.
    let section = |result: Result<Value, ifg_client::Error>| match result {
        Ok(value) => Ok(value),
        Err(e) if e.is_forbidden() || e.is_unauthorized() => Err(UNAVAILABLE),
        Err(_) => Ok(Value::Null),
    };
    let mut status = section(status)?;
    let dependencies = section(dependencies)?;
    if !status.is_null() {
        if status["task_id"] != id || !status["conditions"].is_array() {
            return Err(MISMATCH);
        }
        if status["task_version"] != task["version"] || status["declared_status"] != task["status"]
        {
            return Err(CHANGED);
        }
    }
    if !dependencies.is_null()
        && (dependencies["task_id"] != id
            || !dependencies["dependencies"].is_array()
            || !dependencies["blocked_by"].is_array()
            || !dependencies["graph_version"].is_i64()
            || dependencies["status_source"] != "declared")
    {
        return Err(MISMATCH);
    }
    strip_observation_times(&mut status);
    Ok(TaskData {
        task,
        status,
        dependencies,
    })
}

#[derive(Debug, Default, PartialEq)]
struct Links {
    tasks: BTreeMap<(i64, String), (i64, Option<String>)>,
    commits: BTreeSet<(i64, String)>,
}

async fn links(collab: &Collaboration<'_>, group: &str, anchor: i64) -> Read<Links> {
    let detail = collab
        .get_group(group, Some(GROUP_PAGE_SIZE))
        .await
        .map_err(|_| UNAVAILABLE)?;
    if detail["anchor_repo_id"] != anchor || detail["id"] != group {
        return Err(MISMATCH);
    }
    let mut page = detail["links"].clone();
    let mut found = Links::default();
    let mut cursors = BTreeSet::new();
    for _ in 0..GROUP_PAGE_LIMIT {
        for row in page["items"].as_array().ok_or(MISMATCH)? {
            if row["group_id"] != group {
                return Err(MISMATCH);
            }
            let id = row["target_repo"]["id"].as_i64().ok_or(MISMATCH)?;
            let commit = if row["commit"].is_null() {
                None
            } else {
                if row["commit"]["commit_state"] != "available" {
                    return Err(UNAVAILABLE);
                }
                Some(row["commit"]["sha"].as_str().ok_or(MISMATCH)?.to_owned())
            };
            if row["task"].is_null() {
                if !found.commits.insert((id, commit.ok_or(MISMATCH)?)) {
                    return Err(SCOPE);
                }
                continue;
            }
            let task = row["task"]["id"].as_str().ok_or(MISMATCH)?;
            let version = row["task"]["version"].as_i64().ok_or(MISMATCH)?;
            if found
                .tasks
                .insert((id, task.to_owned()), (version, commit))
                .is_some()
            {
                return Err(SCOPE);
            }
        }
        if page["has_more"] == false && page["next_cursor"].is_null() {
            return Ok(found);
        }
        let cursor = page["next_cursor"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(MISMATCH)?;
        if page["has_more"] != true || !cursors.insert(cursor.to_owned()) {
            return Err(CHANGED);
        }
        page = collab
            .group_links(group, Some(GROUP_PAGE_SIZE), Some(cursor))
            .await
            .map_err(|_| UNAVAILABLE)?;
    }
    Err(UNAVAILABLE)
}

async fn stable_group(client: &Client, base: &str, snap: &Snapshot, group: &str) -> Read<Links> {
    let anchor = snap.batch.anchor.as_deref().ok_or(UNBOUND)?;
    let repo = snap
        .batch
        .repos
        .iter()
        .find(|r| r.id == anchor && r.kind == "ironforge")
        .ok_or(UNBOUND)?;
    let collab = repository(client, repo, base).await?;
    let id = repo.repo_id.ok_or(UNBOUND)?;
    let first = links(&collab, group, id).await?;
    let current = links(&collab, group, id).await?;
    if current != first && links(&collab, group, id).await? != current {
        return Err(CHANGED);
    }
    repository(client, repo, base).await?;
    Ok(current)
}

// Compare visible links to the explicit manifest. An absent link might be
// hidden. Do not infer how many hidden objects exist or print their names.
fn compare_group(snap: &mut Snapshot, links: Read<Links>) {
    let full = snap
        .batch
        .items
        .iter()
        .all(|item| snap.facts.contains_key(&item.id));
    let mut seen = BTreeSet::new();
    let mut commits = BTreeSet::new();
    for item in &snap.batch.items {
        let Some(repo) = snap
            .batch
            .repos
            .iter()
            .find(|r| r.id == item.repo && r.kind == "ironforge")
        else {
            continue;
        };
        if snap.batch.platform_binding.is_some() && item.task_id.is_none() {
            continue;
        }
        let Some(facts) = snap.facts.get_mut(&item.id) else {
            continue;
        };
        let Some(repo_id) = repo.repo_id else {
            facts.issues.push(UNBOUND.into());
            continue;
        };
        let group = match &links {
            Ok(group) => group,
            Err(code) => {
                facts.issues.push((*code).into());
                continue;
            }
        };
        let oid = facts.delivery["candidate_oid"].as_str();
        if let Some(sha) = oid {
            commits.insert((repo_id, sha.to_owned()));
        }
        let Some(task) = &item.task_id else {
            if !oid.is_some_and(|sha| group.commits.contains(&(repo_id, sha.to_owned()))) {
                facts.issues.push(UNAVAILABLE.into());
            }
            continue;
        };
        let key = (repo_id, task.clone());
        seen.insert(key.clone());
        match group.tasks.get(&key) {
            None => facts.issues.push(UNAVAILABLE.into()),
            Some((v, _)) if facts.task["version"] != *v => facts.issues.push(CHANGED.into()),
            Some((_, Some(sha))) if oid != Some(sha.as_str()) => facts.issues.push(SCOPE.into()),
            _ => {}
        }
    }
    // A subset cannot attest to unrelated links. A whole-batch verification
    // must never silently omit an unexpected visible task or commit.
    if full
        && links.is_ok_and(|g| {
            g.tasks.keys().any(|key| !seen.contains(key)) || !g.commits.is_subset(&commits)
        })
    {
        for item in snap.batch.items.iter().filter(|item| {
            (snap.batch.platform_binding.is_none() || item.task_id.is_some())
                && snap
                    .batch
                    .repos
                    .iter()
                    .any(|repo| repo.id == item.repo && repo.kind == "ironforge")
        }) {
            if let Some(facts) = snap.facts.get_mut(&item.id) {
                facts.issues.push(SCOPE.into());
            }
        }
    }
}

pub async fn enrich(cli: &Cli, snap: &mut Snapshot, offline: bool) -> Result<(), AppError> {
    let mut by_repo = BTreeMap::<String, BTreeMap<String, Vec<String>>>::new();
    for item in &snap.batch.items {
        if !snap.facts.contains_key(&item.id) {
            continue;
        }
        let Some(id) = item.task_id.as_ref() else {
            continue;
        };
        if snap
            .batch
            .repos
            .iter()
            .any(|r| r.id == item.repo && r.kind == "ironforge")
        {
            by_repo
                .entry(item.repo.clone())
                .or_default()
                .entry(id.clone())
                .or_default()
                .push(item.id.clone());
        }
    }
    let group = snap.batch.group_id.clone().filter(|_| {
        snap.batch.items.iter().any(|i| {
            snap.facts.contains_key(&i.id)
                && (snap.batch.platform_binding.is_none() || i.task_id.is_some())
                && snap
                    .batch
                    .repos
                    .iter()
                    .any(|r| r.id == i.repo && r.kind == "ironforge")
        })
    });
    if by_repo.is_empty() && group.is_none() {
        return Ok(());
    }
    let ctx = if offline {
        None
    } else {
        bootstrap(cli).ok().filter(|c| c.host.token.is_some())
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    for (repo_key, tasks) in by_repo {
        let repo = snap
            .batch
            .repos
            .iter()
            .find(|r| r.id == repo_key)
            .ok_or_else(|| AppError::Usage("unbound batch repository".into()))?;
        let fetch = async {
            let ctx = ctx.as_ref().ok_or(UNAVAILABLE)?;
            let collab = repository(&ctx.client, repo, &ctx.host.url).await?;
            let mut readings = BTreeMap::new();
            for id in tasks.keys() {
                readings.insert(id.clone(), task_read(&collab, id).await);
            }
            for (id, initial) in &mut readings {
                let latest = task_read(&collab, id).await;
                *initial = if latest.is_ok() && latest != *initial {
                    if task_read(&collab, id).await == latest {
                        latest
                    } else {
                        Err(CHANGED)
                    }
                } else {
                    latest
                };
            }
            repository(&ctx.client, repo, &ctx.host.url).await?;
            Ok::<_, &'static str>(readings)
        };
        let readings = timeout_at(deadline, fetch)
            .await
            .unwrap_or(Err(UNAVAILABLE));
        for (id, items) in tasks {
            let result = readings
                .as_ref()
                .map_err(|e| *e)
                .and_then(|all| all[&id].as_ref().map_err(|e| *e));
            for key in items {
                let facts = snap.facts.entry(key).or_default();
                match result {
                    Ok(row) => {
                        facts.task = row.task.clone();
                        facts.completion = row.status.clone();
                        facts.dependencies = row.dependencies.clone();
                    }
                    Err(code) => facts.issues.push(code.into()),
                }
            }
        }
    }
    if let Some(group) = &group {
        let result = match ctx {
            Some(ctx) => timeout_at(
                deadline,
                stable_group(&ctx.client, &ctx.host.url, snap, group),
            )
            .await
            .unwrap_or(Err(UNAVAILABLE)),
            None => Err(UNAVAILABLE),
        };
        compare_group(snap, result);
    }
    Ok(())
}

/// Read handoff metadata separately from the delivery gate. A denied, slow,
/// or changing handoff endpoint must not change a formal delivery verdict.
pub(crate) async fn enrich_handoffs(
    cli: &Cli,
    snapshot: &mut Snapshot,
    extended: bool,
) -> Result<(), AppError> {
    enrich(cli, snapshot, false).await?;
    let ctx = bootstrap(cli).ok().filter(|ctx| ctx.host.token.is_some());
    let deadline = Instant::now() + Duration::from_secs(5);
    for repo in snapshot
        .batch
        .repos
        .iter()
        .filter(|repo| repo.kind == "ironforge")
    {
        let mut tasks: BTreeMap<&str, (Value, Vec<&str>)> = BTreeMap::new();
        for item in snapshot
            .batch
            .items
            .iter()
            .filter(|item| item.repo == repo.id)
        {
            let Some(task) = item.task_id.as_deref() else {
                continue;
            };
            let Some(facts) = snapshot.facts.get_mut(&item.id) else {
                continue;
            };
            facts.handoff = json!({"source":"ironforge","status":"unavailable"});
            if facts.task["id"] == task {
                tasks
                    .entry(task)
                    .or_insert_with(|| (facts.task.clone(), Vec::new()))
                    .1
                    .push(&item.id);
            }
        }
        let Some(ctx) = ctx.as_ref().filter(|_| !tasks.is_empty()) else {
            continue;
        };
        let read = async {
            let collab = repository(&ctx.client, repo, &ctx.host.url).await?;
            let mut results = BTreeMap::new();
            for (&id, (task, _)) in &tasks {
                let before = handoff_read(&collab, id).await;
                let after = handoff_read(&collab, id).await;
                let current = match after {
                    Ok(after) if Ok(&after) == before.as_ref() => Ok(after),
                    Ok(after) if handoff_read(&collab, id).await == Ok(after.clone()) => Ok(after),
                    Ok(_) => Err("HANDOFF_OBSERVATION_CHANGED"),
                    Err(reason) => Err(reason),
                };
                let context = if extended {
                    handoff_context(&collab, id, task).await
                } else {
                    Ok(Value::Null)
                };
                let current = if context.is_err() {
                    Err("HANDOFF_TASK_UNAVAILABLE")
                } else {
                    current
                };
                results.insert(id, (current, context));
            }
            repository(&ctx.client, repo, &ctx.host.url).await?;
            Ok::<_, &'static str>(results)
        };
        if let Ok(Ok(results)) = timeout_at(deadline, read).await {
            for (id, (_, items)) in tasks {
                let (result, context) = &results[id];
                let status = match result {
                    Ok(value) => value.clone(),
                    Err(reason) => {
                        json!({"source":"ironforge","status":"unavailable","reason":reason})
                    }
                };
                for item in items {
                    if let Some(facts) = snapshot.facts.get_mut(item) {
                        facts.handoff = status.clone();
                        if let Ok(context) = context {
                            facts.handoff_context = context.clone();
                        } else {
                            facts.task = Value::Null;
                            facts.completion = Value::Null;
                            facts.dependencies = Value::Null;
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

async fn handoff_read(collab: &Collaboration<'_>, id: &str) -> Read<Value> {
    // Read one bounded page. The compact report makes partial absence
    // explicit and points readers at the existing handoff-list command.
    let path = format!("tasks/{}/handoffs?limit=10", collab_segment(id));
    let value = collab
        .request(Method::GET, &path, None, None)
        .await
        .map_err(|error| {
            if error.is_unauthorized() || error.is_forbidden() {
                "HANDOFF_ACCESS_DENIED"
            } else {
                "HANDOFF_UNAVAILABLE"
            }
        })?;
    let items = value["items"]
        .as_array()
        .filter(|items| items.len() <= 10)
        .ok_or("HANDOFF_RESPONSE_INVALID")?;
    let complete = match value.get("next_cursor") {
        Some(Value::Null) => true,
        Some(Value::String(cursor)) if !cursor.is_empty() => false,
        _ => return Err("HANDOFF_RESPONSE_INVALID"),
    };
    let mut accepted: Option<(&str, Option<std::time::SystemTime>)> = None;
    for item in items {
        let reference = handoff::valid_reference(&item["id"]).ok_or("HANDOFF_RESPONSE_INVALID")?;
        match item["status"].as_str() {
            Some("accepted") if item["task_id"] == id => {
                let at = item["accepted_at"]
                    .as_str()
                    .and_then(crate::time::parse_rfc3339);
                if accepted.is_none_or(|(_, previous)| at > previous) {
                    accepted = Some((reference, at));
                }
            }
            Some("pending" | "cancelled") if item["task_id"] == id => {}
            _ => return Err("HANDOFF_RESPONSE_INVALID"),
        }
    }
    let status = match (accepted, complete) {
        (Some(_), _) => "accepted_observed",
        (None, true) => "no_accepted_handoff",
        (None, false) => "partial",
    };
    Ok(
        json!({"source":"ironforge","status":status,"id":accepted.map(|(id, _)| id),"complete":complete}),
    )
}

async fn handoff_context(collab: &Collaboration<'_>, id: &str, task: &Value) -> Read<Value> {
    let root = format!("tasks/{}", collab_segment(id));
    let (owner, questions, decisions, takeovers) = tokio::join!(
        owner_diagnostics(collab, id, task),
        context_page(collab, &root, id, "questions", task),
        context_page(collab, &root, id, "decisions", task),
        context_page(collab, &root, id, "takeovers", task),
    );
    // Do not surface history from a task that changed owner or became unreadable
    // between the ordinary evaluation and these optional reads.
    let current = collab
        .request(Method::GET, &root, None, None)
        .await
        .map_err(|_| UNAVAILABLE)?;
    for field in ["id", "version", "status", "owner_session_id"] {
        if current.get(field) != task.get(field) {
            return Err(CHANGED);
        }
    }
    let mut context = json!({"questions":questions,"decisions":decisions,"takeovers":takeovers});
    if let Ok((state, claim)) = owner {
        context["owner_state"] = json!(state);
        context["claim"] = json!(claim);
    } else {
        context["owner_state"] = json!("unverified");
        context["claim"] = json!("unverified");
    }
    Ok(context)
}

async fn owner_diagnostics(
    collab: &Collaboration<'_>,
    id: &str,
    task: &Value,
) -> Read<(&'static str, &'static str)> {
    let active = matches!(
        task["status"].as_str(),
        Some("open" | "in_progress" | "waiting" | "blocked")
    );
    if task.get("owner_session_id") == Some(&Value::Null) {
        let claim = match (active, task["status"].as_str()) {
            (true, _) => "may_request",
            (_, Some("done")) => "closed",
            _ => "unverified",
        };
        return Ok(("unassigned", claim));
    }
    let owner = handoff::valid_reference(&task["owner_session_id"]).ok_or(UNAVAILABLE)?;
    let path = format!("diagnostics?task_id={}", collab_segment(id));
    let result = collab
        .request(Method::GET, &path, None, None)
        .await
        .map_err(|_| UNAVAILABLE)?;
    if result["authority"] != "derived_from_records"
        || result["subject"]["type"] != "task"
        || result["subject"]["id"] != id
    {
        return Err(MISMATCH);
    }
    let findings = result["findings"].as_array().ok_or(MISMATCH)?;
    let trusted = |finding: &Value| finding["confidence"] == "established";
    if !findings
        .iter()
        .filter(|finding| trusted(finding))
        .any(|finding| {
            finding["code"] == "TASK_DECLARED_STATE"
                && finding["source"]["id"] == id
                && finding["details"]["version"] == task["version"]
                && finding["details"]["status"] == task["status"]
        })
    {
        return Err(CHANGED);
    }
    let state = findings
        .iter()
        .filter(|finding| trusted(finding))
        .find_map(|finding| {
            if finding["source"]["record"] != "agent_session"
                || finding["source"]["id"] != owner
                || finding["details"]["role"] != "owner"
            {
                return None;
            }
            match finding["code"].as_str() {
                Some("SESSION_ONLINE") if finding["details"]["state"] == "online" => Some("online"),
                Some("SESSION_OFFLINE") if finding["details"]["state"] == "offline" => {
                    Some("offline")
                }
                Some("SESSION_ENDED") if finding["details"]["state"] == "ended" => Some("ended"),
                Some("SESSION_EXPIRED") if finding["details"]["state"] == "expired" => {
                    Some("expired")
                }
                _ => None,
            }
        })
        .ok_or(UNAVAILABLE)?;
    let claim = if task["status"] == "done" {
        "closed"
    } else if !active {
        "unverified"
    } else if matches!(state, "ended" | "expired") {
        "may_request"
    } else {
        "coordinate_with_owner"
    };
    Ok((state, claim))
}

async fn context_page(
    collab: &Collaboration<'_>,
    root: &str,
    task_id: &str,
    section: &str,
    task: &Value,
) -> Value {
    let questions = if section == "questions" {
        "&status=open"
    } else {
        ""
    };
    let path = format!("{root}/{section}?limit=10{questions}");
    let data = match collab.request(Method::GET, &path, None, None).await {
        Ok(data) => data,
        Err(error) => {
            return json!({
                "status":"unavailable","reason":if error.is_forbidden() || error.is_unauthorized() {
                    "ACCESS_DENIED"
                } else { "SOURCE_UNAVAILABLE" },
            })
        }
    };
    let Some(items) = data["items"].as_array().filter(|items| items.len() <= 10) else {
        return json!({"status":"unavailable","reason":"INVALID_RESPONSE"});
    };
    let status = match data.get("next_cursor") {
        Some(Value::Null) => "complete",
        Some(Value::String(cursor)) if !cursor.is_empty() => "partial",
        _ => return json!({"status":"unavailable","reason":"INVALID_RESPONSE"}),
    };
    let mut seen = BTreeSet::new();
    let mut projected = Vec::new();
    for item in items {
        let Some(id) = handoff::valid_reference(&item["id"])
            .filter(|id| item["task_id"] == task_id && seen.insert(*id))
        else {
            return json!({"status":"unavailable","reason":"INVALID_RESPONSE"});
        };
        match section {
            "questions" if item["status"] == "open" => {
                projected.push(json!({"id":id,"status":"open"}))
            }
            "decisions" if item["status"] == "active" => {
                let freshness = match item["context_freshness"].as_str() {
                    Some("fresh") => "fresh",
                    Some("stale") => "stale",
                    _ => "unknown",
                };
                projected.push(json!({"id":id,"status":"active","context_freshness":freshness}));
            }
            "takeovers"
                if matches!(item["outcome"].as_str(), Some("claimed" | "reassigned"))
                    && item["new_task_version"]
                        .as_i64()
                        .zip(task["version"].as_i64())
                        .is_some_and(|(changed, current)| changed > 0 && changed <= current)
                    && handoff::valid_reference(&item["to_session_id"]).is_some()
                    && item["to_session_id"] == task["owner_session_id"] =>
            {
                projected.push(
                    json!({"id":id,"status":"taken_over","outcome":item["outcome"],
                    "task_version":item["new_task_version"]}),
                );
            }
            _ => {}
        }
    }
    json!({"status":status,"items":projected})
}

#[cfg(test)]
mod tests;
