//! Read local plans or a single page of coordination group summaries.
use std::collections::HashSet;
use std::path::Path;

use ifg_client::{Client, Error, Method};
use serde::{Deserialize, Serialize};

use crate::batch::observe::inventory;
use crate::cli::Cli;
use crate::context::{resolve_host, resolve_repo};
use crate::error::{AppError, EXIT_AUTH, EXIT_GENERAL, EXIT_NOT_FOUND, EXIT_USAGE};
use crate::output;
use crate::time::parse_rfc3339;

const GROUP_LIST_HINT: &str =
    "Use collab resume --group ID, collab resume --task ID or collab resume --batch DIR.";

pub(super) fn list_batches(
    root: &Path,
    summary: bool,
    session_file: Option<&Path>,
    cli: &Cli,
) -> Result<(), AppError> {
    reject_session_file(session_file)?;
    if cli.repo.is_some() || cli.host.is_some() {
        return Err(AppError::Usage(
            "collab batch list accepts only a local --root; remove --host and --repo/-R".into(),
        ));
    }
    let report = inventory::list(root)?;
    if summary {
        output::line!("{} batch plan(s)", report.items.len());
        for item in &report.items {
            let conflict = if item.conflict {
                " · ambiguous ID and revision"
            } else {
                ""
            };
            output::line!(
                "  {} · revision {} · {} · {} · {} group(s) · {} required item(s){}",
                item.batch_id,
                item.revision,
                summary_text(&item.directory),
                summary_text(&item.title),
                item.group_count,
                item.required_item_count,
                conflict
            );
            output::line!("    Repositories: {}", item.repo_aliases.join(", "));
        }
        for issue in &report.issues {
            output::line!(
                "  {} · {}",
                issue
                    .directory
                    .as_deref()
                    .map(summary_text)
                    .unwrap_or_else(|| "(unrepresentable directory)".into()),
                issue.reason
            );
        }
        if !report.scan_complete {
            output::line!("Scan incomplete.");
        }
        if !report.items.is_empty() {
            output::line!("Choose a directory and run ifg collab resume --batch DIR.");
        }
    } else {
        print_json(&report)?;
    }
    if report.scan_complete {
        Ok(())
    } else {
        Err(AppError::Exit(EXIT_GENERAL))
    }
}

#[derive(Deserialize, Serialize)]
struct GroupPage {
    items: Vec<GroupSummary>,
    // A missing field is a malformed page, whereas null ends the listing.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    next_cursor: Option<String>,
    as_of: String,
}

#[derive(Deserialize, Serialize)]
struct GroupSummary {
    id: String,
    anchor_repo_id: i64,
    title: String,
    created_at: String,
    origin: String,
}

pub(super) async fn list_groups(
    limit: Option<u64>,
    cursor: Option<&str>,
    summary: bool,
    session_file: Option<&Path>,
    cli: &Cli,
) -> Result<(), AppError> {
    reject_session_file(session_file)?;
    let anchor = cli.repo.as_deref().ok_or_else(|| {
        AppError::Usage("specify the anchor repository with -R OWNER/REPO".into())
    })?;
    let config = crate::config::load().map_err(|error| safe_context_error(error.into()))?;
    let host = resolve_host(cli.host.as_deref(), Some(anchor), None, &config)
        .map_err(safe_context_error)?;
    let repo = resolve_repo(Some(anchor), &host).map_err(safe_context_error)?;
    let token = host.token.ok_or_else(|| {
        AppError::Auth("coordination group list needs an IronForge login or IRONFORGE_PAT".into())
    })?;
    let client = Client::builder(host.url)
        .user_agent(super::super::user_agent())
        .token(token.clone())
        .max_retries(0)
        .build()
        .map_err(|error| safe_context_error(error.into()))?;
    let collab = client.collaboration(&repo.owner, &repo.name);

    // Use collaboration's non-redirecting HTTP client for both requests.
    match collab
        .request(Method::GET, "capabilities", None, None)
        .await
    {
        Ok(capabilities) => {
            if capabilities["caller"]["repo_collab_read"] == false {
                return Err(AppError::Auth(
                    "access denied to the anchor repository".into(),
                ));
            }
            if let Some(entries) = capabilities["capabilities"].as_array() {
                let names = entries.iter().map(|entry| entry["name"].as_str());
                if names.clone().all(|name| name.is_some())
                    && !names.flatten().any(|name| name == "group_list")
                {
                    return Err(group_list_unsupported());
                }
            }
        }
        // An older server or its proxy may send HTML, or have no route at
        // all. Make one business query at the same anchor; that query must
        // still authenticate and authorize the caller.
        Err(Error::Decode { .. }) => {}
        Err(error)
            if error.status() == Some(405)
                || (error.status() == Some(404) && error.code().is_none()) => {}
        Err(error) => {
            return Err(safe_request_error(
                error,
                "read repository capabilities",
                false,
            ))
        }
    }

    let value = collab.list_groups(limit, cursor).await.map_err(|error| {
        if error.status() == Some(405) {
            group_list_unsupported()
        } else {
            safe_request_error(error, "list coordination groups", cursor.is_some())
        }
    })?;
    let mut page: GroupPage = serde_json::from_value(value).map_err(|_| invalid_page())?;
    let mut seen = HashSet::new();
    let page_anchor = page.items.first().map(|group| group.anchor_repo_id);
    if parse_rfc3339(&page.as_of).is_none()
        || page.items.len() > limit.unwrap_or(50) as usize
        || page.next_cursor.as_deref().is_some_and(|next| {
            next.is_empty() || Some(next) == cursor || next.contains(token.expose())
        })
        || page.items.iter().any(|group| {
            !crate::cmd::collab_batch::valid_id(&group.id)
                || group.id.contains(token.expose())
                || !seen.insert(&group.id)
                || group.anchor_repo_id <= 0
                || Some(group.anchor_repo_id) != page_anchor
                || parse_rfc3339(&group.created_at).is_none()
                || group.origin != "user_content"
        })
    {
        return Err(invalid_page());
    }
    for group in &mut page.items {
        group.title = group.title.replace(token.expose(), "[REDACTED]");
    }
    if summary {
        output::line!(
            "{} coordination group(s) in this page · {} · observed {}",
            page.items.len(),
            repo,
            page.as_of
        );
        for group in &page.items {
            output::line!(
                "  {} · {} · {}",
                group.id,
                group.created_at,
                summary_text(&group.title)
            );
        }
        if let Some(next) = &page.next_cursor {
            output::line!(
                "Next page --cursor {}",
                serde_json::Value::String(next.clone())
            );
        } else {
            output::line!("End of listing.");
        }
        if !page.items.is_empty() {
            output::line!("Choose a group ID and run ifg -R {repo} collab resume --group ID.");
        }
        Ok(())
    } else {
        print_json(&page)
    }
}

fn reject_session_file(session_file: Option<&Path>) -> Result<(), AppError> {
    if session_file.is_some() {
        Err(AppError::Usage(
            "--session-file is unavailable for collab batch list and group list".into(),
        ))
    } else {
        Ok(())
    }
}

fn print_json(value: &impl Serialize) -> Result<(), AppError> {
    let json = serde_json::to_value(value)
        .map_err(|_| AppError::Other("could not serialize the discovery report".into()))?;
    output::print_json(&json);
    Ok(())
}

fn summary_text(value: &str) -> String {
    let mut text = ifg_client::sanitize(value);
    text.retain(|ch| !matches!(ch, '\n' | '\t' | '\u{2028}' | '\u{2029}'));
    text
}

fn invalid_page() -> AppError {
    AppError::Other("IronForge returned an incomplete or invalid coordination group page".into())
}

fn group_list_unsupported() -> AppError {
    AppError::UnsupportedCollabCapability {
        capability: "group_list",
        hint: GROUP_LIST_HINT,
    }
}

fn safe_context_error(error: AppError) -> AppError {
    match error.exit_code() {
        EXIT_USAGE => AppError::Usage(
            "could not resolve the anchor repository; check --host and -R OWNER/REPO".into(),
        ),
        EXIT_AUTH => AppError::Auth("could not load IronForge credentials".into()),
        EXIT_NOT_FOUND => AppError::NotFound("IronForge host or repository was not found".into()),
        _ => AppError::Other("could not load the IronForge host or repository context".into()),
    }
}

fn safe_request_error(error: Error, action: &str, has_cursor: bool) -> AppError {
    match error {
        Error::Api { status, code, .. } => {
            // The page size has already been validated by clap. The endpoint
            // uses BAD_REQUEST for an unusable cursor regardless of cause.
            let invalid_cursor =
                has_cursor && status == 400 && code.as_deref() == Some("BAD_REQUEST");
            let (reason, hint) = if invalid_cursor {
                (
                    Some("invalid_cursor"),
                    Some("Refresh the first page for this anchor to get a new cursor."),
                )
            } else if status == 404 && code.is_none() {
                (
                    Some("endpoint_or_repository_unavailable"),
                    Some(GROUP_LIST_HINT),
                )
            } else {
                (None, None)
            };
            let message = match status {
                401 | 403 => "access denied to the anchor repository".into(),
                404 if code.is_some() => "anchor repository was not found or is unavailable".into(),
                404 => {
                    "anchor repository or coordination group listing endpoint was not found".into()
                }
                400 if invalid_cursor => "IronForge rejected the coordination group cursor".into(),
                _ => format!("could not {action}"),
            };
            AppError::Client(Error::Api {
                status,
                code: None,
                message,
                request_id: None,
                reason: reason.map(Into::into),
                hint: hint.map(Into::into),
                details: None,
            })
        }
        Error::Transport(_) => AppError::Network(format!("could not reach IronForge to {action}")),
        _ => AppError::Other(format!("IronForge did not return valid JSON to {action}")),
    }
}
