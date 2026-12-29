//! Explicit, account-scoped reads of task context and declared path overlaps.

use std::fmt::Write as _;
use std::path::Path;

use ifg_client::{collab_segment, sanitize, Error, Method};
use serde::Deserialize;
use serde_json::{json, Value};

use super::query;
use crate::cli::{Cli, CollabTaskCommand};
use crate::context::resolve_repo;
use crate::error::AppError;
use crate::output;

const CONTEXT: &str = "context_pack";
const OVERLAPS: &str = "overlaps";
const INVALID_RESPONSE: &str = "IronForge returned an invalid collaboration response";

pub(super) async fn run(
    command: &CollabTaskCommand,
    file: Option<&Path>,
    cli: &Cli,
) -> Result<(), AppError> {
    if file.is_some() {
        return Err(AppError::Usage(
            "task context and overlaps do not accept --session-file".into(),
        ));
    }
    let (capability, id, path, summary, requested_sections) = match command {
        CollabTaskCommand::Context {
            id,
            sections,
            max_bytes,
            summary,
        } => (
            CONTEXT,
            id,
            query(
                &format!("tasks/{}/context", collab_segment(id)),
                &[
                    ("sections", Some(sections.clone())),
                    ("max_bytes", Some(max_bytes.to_string())),
                ],
            ),
            *summary,
            Some(sections.as_str()),
        ),
        CollabTaskCommand::Overlaps {
            id,
            limit,
            cursor,
            summary,
        } => (
            OVERLAPS,
            id,
            query(
                &format!("tasks/{}/overlaps", collab_segment(id)),
                &[
                    ("limit", limit.map(|n| n.to_string())),
                    ("cursor", cursor.clone()),
                ],
            ),
            *summary,
            None,
        ),
        _ => unreachable!(),
    };

    let ctx = super::super::bootstrap(cli)?;
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    let collab = ctx.client.collaboration(&repo.owner, &repo.name);
    let advertised = match collab
        .request(Method::GET, "capabilities", None, None)
        .await
    {
        Ok(response) => response["capabilities"]
            .as_array()
            .filter(|entries| entries.iter().all(|entry| entry["name"].is_string()))
            .map(|entries| entries.iter().any(|entry| entry["name"] == capability)),
        // Older servers may not have a repository capability endpoint.
        Err(err) if matches!(err.status(), Some(404 | 405 | 501)) => None,
        Err(err) => return Err(read_error(err, capability)),
    };
    if advertised == Some(false) {
        return Err(unsupported(capability));
    }

    let mut response = match collab.request(Method::GET, &path, None, None).await {
        Ok(response) => response,
        Err(err) if matches!(err.status(), Some(405 | 501)) => {
            return Err(unsupported(capability));
        }
        Err(err) if advertised.is_none() && err.status() == Some(404) => {
            // Distinguish a missing feature route from an inaccessible task
            // using the existing task read, on the same authorized repository.
            let task_path = format!("tasks/{}", collab_segment(id));
            match collab.request(Method::GET, &task_path, None, None).await {
                Ok(task) if task["id"] == id.as_str() => return Err(unsupported(capability)),
                Err(probe) if matches!(probe.status(), Some(401 | 403)) => {
                    return Err(read_error(probe, capability));
                }
                _ => return Err(read_error(err, capability)),
            }
        }
        Err(err) => return Err(read_error(err, capability)),
    };
    sanitize_response(
        &mut response,
        ctx.host.token.as_ref().map(|token| token.expose()),
    );
    match requested_sections {
        Some(sections) => {
            let requested: Vec<_> = sections.split(',').collect();
            let pack = ContextPack::deserialize(&response).map_err(|_| invalid_response())?;
            let mut tasks = pack
                .sections
                .iter()
                .filter(|section| section.name == "task");
            let task = tasks.next().ok_or_else(invalid_response)?;
            if pack.task_id != *id
                || tasks.next().is_some()
                || task.items.len() != 1
                || task.items[0]["id"] != id.as_str()
                || pack
                    .sections
                    .iter()
                    .any(|section| section.returned_count != section.items.len())
            {
                return Err(invalid_response());
            }
            if summary {
                output::print_bytes(context_summary(&pack, &requested).as_bytes());
            } else {
                response["requested_sections"] = json!(requested);
                output::print_json(&response);
            }
        }
        None => {
            let page = OverlapPage::deserialize(&response).map_err(|_| invalid_response())?;
            let repeated_or_empty = page.next_cursor.as_ref().is_some_and(|next| {
                next.is_empty() || matches!(
                    command,
                    CollabTaskCommand::Overlaps { cursor: Some(previous), .. } if previous == next
                )
            });
            if page.authority != "hint" || repeated_or_empty {
                return Err(invalid_response());
            }
            if summary {
                let mut text = String::new();
                render_overlaps(&mut text, &page.items);
                let _ = writeln!(text, "Observations from {} (authority: hint).", page.as_of);
                for scope in &page.not_covered {
                    let _ = writeln!(text, "Outside this check: {}", one_line(scope));
                }
                if let Some(cursor) = &page.next_cursor {
                    let _ = writeln!(
                        text,
                        "More candidates may be available. Next --cursor value: {}",
                        json!(cursor)
                    );
                } else {
                    let _ = writeln!(text, "No further candidate page was reported.");
                }
                output::print_bytes(text.as_bytes());
            } else {
                output::print_json(&response);
            }
        }
    }
    Ok(())
}

fn invalid_response() -> AppError {
    AppError::Other(INVALID_RESPONSE.into())
}

fn unsupported(capability: &'static str) -> AppError {
    AppError::UnsupportedCollabCapability {
        capability,
        hint: match capability {
            CONTEXT => "use `ifg collab task view TASK_ID` to read the task directly",
            _ => "use `ifg collab task list` and compare the declared paths directly",
        },
    }
}

fn read_error(error: Error, capability: &str) -> AppError {
    let Error::Api {
        status,
        code,
        details,
        ..
    } = error
    else {
        return if matches!(error, Error::Transport(_)) {
            AppError::Network("could not reach IronForge to read collaboration data".into())
        } else {
            invalid_response()
        };
    };
    // The response body and transport details may contain credentials or URLs.
    // Only display facts understood by this command and known numeric details.
    let budget =
        capability == CONTEXT && status == 400 && code.as_deref() == Some("BUDGET_TOO_SMALL");
    let needed = details
        .as_deref()
        .and_then(|details| details["needed_bytes"].as_u64());
    let message = match status {
        400 if budget => match needed {
            Some(bytes) => format!("BUDGET_TOO_SMALL: at least {bytes} bytes are needed; raise --max-bytes or use task view"),
            None => "BUDGET_TOO_SMALL: raise --max-bytes or use task view".into(),
        },
        400 if capability == OVERLAPS => "IronForge rejected the overlaps query; check the page cursor and task".into(),
        401 => "IronForge authentication is required".into(),
        403 => "collaboration read access denied".into(),
        404 => "task or repository not found or unavailable to this account".into(),
        _ => "IronForge could not complete the collaboration read".into(),
    };
    Error::Api {
        status,
        code: budget.then(|| "BUDGET_TOO_SMALL".into()),
        message,
        request_id: None,
        reason: None,
        hint: None,
        details: needed
            .filter(|_| budget)
            .map(|bytes| Box::new(json!({"needed_bytes": bytes}))),
    }
    .into()
}

fn sanitize_response(value: &mut Value, credential: Option<&str>) {
    match value {
        Value::String(text) => {
            if let Some(token) = credential.filter(|token| !token.is_empty()) {
                *text = text.replace(token, "[REDACTED]");
            }
            *text = sanitize(text);
        }
        Value::Array(items) => {
            for item in items {
                sanitize_response(item, credential);
            }
        }
        Value::Object(fields) => {
            for (key, mut value) in std::mem::take(fields) {
                if matches!(
                    key.to_ascii_lowercase().as_str(),
                    "authorization"
                        | "cookie"
                        | "set-cookie"
                        | "session_secret"
                        | "access_token"
                        | "refresh_token"
                        | "response_headers"
                ) {
                    continue;
                }
                sanitize_response(&mut value, credential);
                let mut key = Value::String(key);
                sanitize_response(&mut key, credential);
                if let Value::String(key) = key {
                    fields.insert(key, value);
                }
            }
        }
        _ => {}
    }
}

#[derive(Deserialize)]
struct ContextPack {
    task_id: String,
    as_of: String,
    task_version: i64,
    git: GitObservation,
    sections: Vec<Section>,
    truncation: Truncation,
}

#[derive(Deserialize)]
struct GitObservation {
    branch: Option<String>,
    head_sha: Option<String>,
    observed_at: String,
    status: String,
}

#[derive(Deserialize)]
struct Section {
    name: String,
    items: Vec<Value>,
    returned_count: usize,
    has_more: bool,
    continue_with: String,
    source: String,
    captured_at: String,
}

#[derive(Deserialize)]
struct Truncation {
    sections: Vec<SectionCut>,
    fields: Vec<FieldCut>,
}

#[derive(Deserialize)]
struct SectionCut {
    section: String,
    omitted_items: usize,
    reason: String,
}

#[derive(Deserialize)]
struct FieldCut {
    section: String,
    object_id: String,
    field: String,
    original_bytes: usize,
    kept_bytes: usize,
}

#[derive(Deserialize)]
struct OverlapPage {
    items: Vec<Overlap>,
    // Only an explicit null marks the last page, even when items is empty.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    next_cursor: Option<String>,
    as_of: String,
    authority: String,
    not_covered: Vec<String>,
}

#[derive(Deserialize)]
struct Overlap {
    task_id: String,
    status: String,
    owner_session_id: Option<String>,
    owner_state: Option<String>,
    branch: Option<String>,
    overlaps: Vec<PathPair>,
    overlaps_truncated: bool,
    task_version: i64,
    declared_at: Option<String>,
    confidence: String,
    origin: String,
}

#[derive(Deserialize)]
struct PathPair {
    mine: String,
    theirs: String,
    reason: String,
}

/// Keep user text on one physical line. Longer bodies remain in JSON.
fn one_line(text: &str) -> String {
    const MAX_CHARS: usize = 160;
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = text.chars();
    let mut line: String = chars.by_ref().take(MAX_CHARS).collect();
    if chars.next().is_some() {
        line.push('…');
    }
    line
}

fn label(item: &Value, key: &str) -> String {
    one_line(item[key].as_str().unwrap_or("—"))
}

fn optional_text(value: Option<&str>) -> String {
    one_line(value.unwrap_or("—"))
}

fn context_summary(pack: &ContextPack, requested: &[&str]) -> String {
    let mut text = String::new();
    let _ = writeln!(
        text,
        "Task {} · version {} · context captured {}",
        one_line(&pack.task_id),
        pack.task_version,
        one_line(&pack.as_of)
    );
    let _ = writeln!(
        text,
        "Git observed independently at {} · {} · branch {} · head {}",
        one_line(&pack.git.observed_at),
        one_line(&pack.git.status),
        optional_text(pack.git.branch.as_deref()),
        optional_text(pack.git.head_sha.as_deref())
    );
    let _ = writeln!(
        text,
        "Sections are separate live reads. Reported text is user content."
    );

    for section in &pack.sections {
        let name = one_line(&section.name);
        let _ = writeln!(
            text,
            "{name}: {} returned · {} · {}",
            section.returned_count,
            one_line(&section.source),
            one_line(&section.captured_at)
        );
        if section.items.is_empty()
            && !section.has_more
            && !pack
                .truncation
                .sections
                .iter()
                .any(|cut| cut.section == section.name)
        {
            let _ = writeln!(text, "  No records returned by this section.");
        }
        if section.has_more {
            let _ = writeln!(
                text,
                "  More records available via {} (relative collaboration resource; use its own pagination).",
                one_line(&section.continue_with)
            );
            match section.name.as_str() {
                "messages" => {
                    let _ = writeln!(text, "  Continue by message sequence (after_seq).");
                }
                "overlaps" => {
                    let _ = writeln!(
                        text,
                        "  Use task overlaps and continue with its next_cursor."
                    );
                }
                _ => {}
            }
        }
        match section.name.as_str() {
            "overlaps" => {
                let overlaps: Vec<_> = section
                    .items
                    .iter()
                    .filter_map(|item| Overlap::deserialize(item).ok())
                    .collect();
                if !overlaps.is_empty() {
                    render_overlaps(&mut text, &overlaps);
                    let _ = writeln!(
                        text,
                        "  Declarations cover literal same-repository paths only."
                    );
                }
            }
            "messages" => {
                let _ = writeln!(text, "  Message bodies are available in JSON.");
            }
            _ => {
                for item in &section.items {
                    summarize_item(&mut text, &section.name, item, pack.git.head_sha.as_deref());
                }
            }
        }
    }

    for section in requested {
        if !pack
            .sections
            .iter()
            .any(|returned| returned.name == *section)
        {
            let _ = writeln!(
                text,
                "{section}: requested, section omitted from the response."
            );
        }
    }
    let unrequested: Vec<_> = crate::cli::CONTEXT_SECTIONS
        .into_iter()
        .filter(|name| !requested.contains(name))
        .collect();
    if !unrequested.is_empty() {
        let _ = writeln!(text, "Sections not requested: {}.", unrequested.join(", "));
    }
    for cut in &pack.truncation.sections {
        let _ = writeln!(
            text,
            "  {}: {} items omitted ({}).",
            one_line(&cut.section),
            cut.omitted_items,
            one_line(&cut.reason)
        );
    }
    for cut in &pack.truncation.fields {
        let _ = writeln!(
            text,
            "  {} {}.{}: field truncated to {} of {} bytes.",
            one_line(&cut.section),
            one_line(&cut.object_id),
            one_line(&cut.field),
            cut.kept_bytes,
            cut.original_bytes
        );
    }
    text
}

fn summarize_item(text: &mut String, section: &str, item: &Value, git_head: Option<&str>) {
    let id = label(item, "id");
    match section {
        "task" => {
            let _ = writeln!(
                text,
                "  {} · status {} · owner session {}",
                label(item, "title"),
                label(item, "status"),
                label(item, "owner_session_id")
            );
        }
        "questions" | "decisions" => {
            let _ = writeln!(
                text,
                "  {} {id} · {}",
                label(item, "status"),
                label(item, "title")
            );
        }
        "handoffs" => {
            let _ = writeln!(
                text,
                "  {} handoff {id} · reported summary {}",
                label(item, "status"),
                label(item, "summary")
            );
            if let Some(blockers) = item["blockers"].as_str().filter(|s| !s.trim().is_empty()) {
                let _ = writeln!(text, "  Reported blockers: {}", one_line(blockers));
            }
        }
        "work_packages" => {
            let _ = writeln!(
                text,
                "  Work package {id} · task version {} · commit {}",
                item["task_version"],
                label(item, "commit_sha")
            );
            if let (Some(commit), Some(head)) = (item["commit_sha"].as_str(), git_head) {
                if commit != head {
                    let _ = writeln!(
                        text,
                        "  Work package commit differs from the observed Git head."
                    );
                }
            }
            if let Some(fields) = item["missing_fields"]
                .as_array()
                .filter(|items| !items.is_empty())
            {
                let fields: Vec<_> = fields
                    .iter()
                    .filter_map(Value::as_str)
                    .map(one_line)
                    .collect();
                let _ = writeln!(
                    text,
                    "  Missing work package fields: {}.",
                    fields.join(", ")
                );
            }
        }
        "dependencies" => {
            let _ = writeln!(
                text,
                "  Depends on task {}.",
                label(item, "depends_on_task_id")
            );
        }
        _ => {}
    }
}

fn render_overlaps(text: &mut String, items: &[Overlap]) {
    if items.is_empty() {
        let _ = writeln!(text, "No declared path overlaps returned on this page.");
    } else {
        let _ = writeln!(
            text,
            "Declared path overlaps; coordinate with the other task owners."
        );
    }
    for item in items {
        let _ = writeln!(
            text,
            "  Task {} · version {} · status {} · owner session {} ({})",
            one_line(&item.task_id),
            item.task_version,
            one_line(&item.status),
            optional_text(item.owner_session_id.as_deref()),
            optional_text(item.owner_state.as_deref())
        );
        let _ = writeln!(
            text,
            "    Branch {} · declared at {} · confidence {} · origin {}",
            optional_text(item.branch.as_deref()),
            optional_text(item.declared_at.as_deref()),
            one_line(&item.confidence),
            one_line(&item.origin)
        );
        for pair in &item.overlaps {
            let _ = writeln!(
                text,
                "    {} / {} ({})",
                json!(pair.mine),
                json!(pair.theirs),
                one_line(&pair.reason)
            );
        }
        if item.overlaps_truncated {
            let _ = writeln!(text, "    Additional path pairs omitted for this task.");
        }
    }
}
