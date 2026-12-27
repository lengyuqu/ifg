//! Cross-repository personal work: shared logic for `status --all`,
//! `status --org`, `issue status` and `pr status --all`.
//!
//! Every section is read from `GET /users/me/work-items`, whose server-side
//! query authorizes, filters and sorts before counting and paging. This module
//! only pages through the visible results and aggregates them by repository
//! and organization. Empty sections, forbidden sections, unavailable sections
//! and partial results are represented distinctly; an old server without the
//! endpoint falls back to the limited dashboard preview with an explicit
//! incomplete marker and a stderr warning instead of pretending the list is
//! complete.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use super::pr::conflicts;
use crate::cli::Cli;
use crate::cmd::CommandContext;
use crate::error::AppError;
use crate::output;

pub const ASSIGNED_ISSUES: &str = "assigned_issues";
pub const REQUESTED_REVIEWS: &str = "requested_reviews";
pub const AUTHORED_PULLS: &str = "authored_pulls";
pub const FAILED_CI: &str = "failed_ci";
pub const PENDING_CI: &str = "pending_ci";
pub const UNREAD_NOTIFICATIONS: &str = "unread_notifications";

pub const ALL_SECTIONS: &[&str] = &[
    ASSIGNED_ISSUES,
    REQUESTED_REVIEWS,
    AUTHORED_PULLS,
    FAILED_CI,
    PENDING_CI,
    UNREAD_NOTIFICATIONS,
];
pub const PR_SECTIONS: &[&str] = &[REQUESTED_REVIEWS, AUTHORED_PULLS];
pub const ISSUE_SECTIONS: &[&str] = &[ASSIGNED_ISSUES];

const PER_PAGE: u64 = 100;
const MAX_PAGES: u64 = 10_000;

#[derive(Debug, Clone)]
pub struct SectionOutcome {
    pub name: &'static str,
    /// ok / forbidden / unavailable / error / incomplete
    pub status: &'static str,
    pub items: Vec<Value>,
    pub total: Option<u64>,
    pub error: Option<String>,
}

impl SectionOutcome {
    fn empty(name: &'static str) -> Self {
        Self {
            name,
            status: "unavailable",
            items: Vec::new(),
            total: None,
            error: Some("not requested".into()),
        }
    }

    fn is_ok(&self) -> bool {
        self.status == "ok"
    }

    fn to_json(&self) -> Value {
        let mut object = serde_json::Map::new();
        object.insert("status".into(), Value::String(self.status.into()));
        object.insert(
            "empty".into(),
            Value::Bool(self.status == "ok" && self.items.is_empty()),
        );
        object.insert("items".into(), Value::Array(self.items.clone()));
        if let Some(total) = self.total {
            object.insert("total".into(), json!(total));
        }
        match &self.error {
            Some(error) => {
                object.insert("error".into(), Value::String(error.clone()));
            }
            None => {
                object.insert("error".into(), Value::Null);
            }
        }
        Value::Object(object)
    }
}

fn is_unsupported(error: &ifg_client::Error) -> bool {
    if matches!(error.status(), Some(404) | Some(405)) {
        return true;
    }
    // An older IronForge with the web UI answers unknown API routes with the
    // SPA HTML document rather than a JSON error.
    matches!(
        error,
        ifg_client::Error::Decode { body_snippet, .. }
            if body_snippet
                .trim_start()
                .to_ascii_lowercase()
                .starts_with("<!doctype html")
    )
}

fn with_section(mut item: Value, section: &str) -> Value {
    if let Value::Object(map) = &mut item {
        map.entry("section".to_string())
            .or_insert_with(|| Value::String(section.to_string()));
    }
    item
}

async fn fetch_section(
    ctx: &CommandContext,
    name: &'static str,
    org: Option<&str>,
    exclude: &[String],
) -> SectionOutcome {
    let mut items: Vec<Value> = Vec::new();
    let mut total: Option<u64> = None;
    let mut page = 1u64;
    loop {
        if page > MAX_PAGES {
            return SectionOutcome {
                name,
                status: "error",
                items,
                total,
                error: Some(format!("pagination exceeded {MAX_PAGES} pages")),
            };
        }
        match ctx
            .client
            .work_items_filtered_page(name, org, exclude, page, PER_PAGE)
            .await
        {
            Ok(value) => {
                if !exclude.is_empty()
                    && !value["applied_filters"]
                        .as_array()
                        .is_some_and(|filters| filters.iter().any(|filter| filter == "exclude"))
                {
                    return SectionOutcome {
                        name,
                        status: "error",
                        items: Vec::new(),
                        total: None,
                        error: Some("server did not confirm --exclude; upgrade IronForge before using this filter".into()),
                    };
                }
                if total.is_none() {
                    total = value["pagination"]["total"].as_u64();
                }
                let Some(data) = value["data"].as_array() else {
                    return SectionOutcome {
                        name,
                        status: "error",
                        items,
                        total,
                        error: Some("invalid work-items response: data must be an array".into()),
                    };
                };
                let has_next = value["pagination"]["has_next"].as_bool().unwrap_or(false);
                if data.is_empty() {
                    if has_next {
                        return SectionOutcome {
                            name,
                            status: "error",
                            items,
                            total,
                            error: Some(
                                "empty work-items page with more results advertised".into(),
                            ),
                        };
                    }
                    break;
                }
                items.extend(data.iter().cloned().map(|item| with_section(item, name)));
                if !has_next {
                    break;
                }
                page += 1;
            }
            Err(error) if is_unsupported(&error) => {
                return SectionOutcome {
                    name,
                    status: "unavailable",
                    items,
                    total,
                    error: Some(format!(
                        "server does not support /users/me/work-items ({error})"
                    )),
                };
            }
            Err(error) if error.is_forbidden() || error.is_unauthorized() => {
                return SectionOutcome {
                    name,
                    status: "forbidden",
                    items,
                    total,
                    error: Some(error.to_string()),
                };
            }
            Err(error) => {
                return SectionOutcome {
                    name,
                    status: "error",
                    items,
                    total,
                    error: Some(error.to_string()),
                };
            }
        }
    }
    if !exclude.is_empty() && total != Some(items.len() as u64) {
        return SectionOutcome {
            name,
            status: "error",
            items: Vec::new(),
            total: None,
            error: Some("filtered work-items total changed during pagination; retry status".into()),
        };
    }
    let total = total.or(Some(items.len() as u64));
    SectionOutcome {
        name,
        status: "ok",
        items,
        total,
        error: None,
    }
}

fn preview_section(
    preview: &Value,
    name: &'static str,
    org: Option<&str>,
) -> Option<SectionOutcome> {
    let key = match name {
        ASSIGNED_ISSUES => "assigned_issues",
        REQUESTED_REVIEWS => "requested_reviews",
        FAILED_CI => "failed_runs",
        _ => return None,
    };
    let items = preview.get(key)?.as_array()?;
    let mut mapped: Vec<Value> = items
        .iter()
        .filter(|item| match org {
            Some(org) => item["owner"].as_str() == Some(org),
            None => true,
        })
        .cloned()
        .map(|item| with_section(item, name))
        .collect();
    if name == FAILED_CI {
        for item in &mut mapped {
            if let Value::Object(map) = item {
                map.entry("status".to_string())
                    .or_insert_with(|| Value::String("failed".into()));
                if let Some(number) = map.get("number").cloned() {
                    map.insert("id".to_string(), number);
                }
            }
        }
    }
    Some(SectionOutcome {
        name,
        status: "incomplete",
        total: Some(mapped.len() as u64),
        items: mapped,
        error: Some(
            "server returned the dashboard preview (at most 8 per section, may be incomplete); \
             upgrade IronForge for the paginated cross-repository endpoint"
                .into(),
        ),
    })
}

fn aggregate(org: Option<&str>, outcomes: &[SectionOutcome]) -> Value {
    let mut section_map = serde_json::Map::new();
    let mut errors: Vec<Value> = Vec::new();
    let mut orgs: BTreeMap<String, BTreeMap<String, BTreeMap<String, u64>>> = BTreeMap::new();
    let mut complete = !outcomes.is_empty();
    for outcome in outcomes {
        if outcome.status != "ok" {
            complete = false;
            if outcome.status != "unavailable" || outcome.error.is_some() {
                errors.push(json!({
                    "section": outcome.name,
                    "status": outcome.status,
                    "error": outcome.error,
                }));
            }
        }
        section_map.insert(outcome.name.to_string(), outcome.to_json());
        for item in &outcome.items {
            let Some(owner) = item["owner"].as_str() else {
                continue;
            };
            let Some(repo) = item["repo"].as_str() else {
                continue;
            };
            if let Some(org) = org {
                if owner != org {
                    continue;
                }
            }
            *orgs
                .entry(owner.to_string())
                .or_default()
                .entry(format!("{owner}/{repo}"))
                .or_default()
                .entry(outcome.name.to_string())
                .or_default() += 1;
        }
    }
    let mut organizations = Vec::new();
    let mut repositories = Vec::new();
    for (owner, repos) in &orgs {
        let mut org_counts: BTreeMap<String, u64> = BTreeMap::new();
        let mut org_total = 0u64;
        let mut org_repos = Vec::new();
        for (repo_label, counts) in repos {
            let mut repo_counts = serde_json::Map::new();
            let mut repo_total = 0u64;
            for (section, count) in counts {
                repo_counts.insert(section.clone(), json!(count));
                *org_counts.entry(section.clone()).or_default() += count;
                repo_total += count;
            }
            org_total += repo_total;
            let entry = json!({
                "repository": repo_label,
                "owner": owner,
                "repo": repo_label.split_once('/').map(|(_, r)| r).unwrap_or(repo_label),
                "counts": Value::Object(repo_counts),
                "total": repo_total,
            });
            repositories.push(entry.clone());
            org_repos.push(entry);
        }
        organizations.push(json!({
            "org": owner,
            "counts": org_counts,
            "total": org_total,
            "repositories": org_repos,
        }));
    }
    json!({
        "scope": if org.is_some() { "org" } else { "all" },
        "org": org,
        "complete": complete,
        "sections": Value::Object(section_map),
        "repositories": repositories,
        "organizations": organizations,
        "errors": errors,
    })
}

const SECTION_LABELS: &[(&str, &str)] = &[
    (ASSIGNED_ISSUES, "Assigned issues"),
    (REQUESTED_REVIEWS, "Review requests"),
    (AUTHORED_PULLS, "Open pull requests you created"),
    (FAILED_CI, "Failed CI runs"),
    (PENDING_CI, "Pending CI runs"),
    (UNREAD_NOTIFICATIONS, "Unread notifications"),
];

fn section_label(name: &str) -> &'static str {
    SECTION_LABELS
        .iter()
        .find_map(|(key, label)| (*key == name).then_some(*label))
        .unwrap_or("Work")
}

fn human_item(item: &Value, section: &str) -> String {
    let title = output::sanitize(item["title"].as_str().unwrap_or("(untitled)"));
    if section == UNREAD_NOTIFICATIONS {
        let id = item["id"].as_i64().unwrap_or(0);
        return format!("notification #{id}  {title}");
    }
    if let Some(number) = item["number"].as_i64() {
        let state = item["state"].as_str().unwrap_or("");
        let conflict = conflicts::suffix(item);
        if state.is_empty() {
            format!("#{number}  {title}{conflict}")
        } else {
            format!("#{number} [{state}] {title}{conflict}")
        }
    } else if let Some(id) = item["id"].as_i64() {
        let status = item["status"].as_str().unwrap_or("");
        format!("#{id} [{status}] {title}")
    } else {
        title
    }
}

fn print_human(org: Option<&str>, outcomes: &[SectionOutcome]) {
    if let Some(org) = org {
        output::line!("Work in organization {org}");
    } else {
        output::line!("Work across repositories");
    }
    for outcome in outcomes {
        output::line!();
        match outcome.status {
            "ok" => {
                output::line!("{} ({})", section_label(outcome.name), outcome.items.len());
                if outcome.items.is_empty() {
                    output::line!("  (none)");
                    continue;
                }
                let mut by_repo: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
                for item in &outcome.items {
                    let label = match (item["owner"].as_str(), item["repo"].as_str()) {
                        (Some(owner), Some(repo)) => format!("{owner}/{repo}"),
                        _ => "(no repository)".to_string(),
                    };
                    by_repo.entry(label).or_default().push(item);
                }
                for (repo, items) in by_repo {
                    output::line!("  {repo}");
                    for item in items {
                        output::line!("    {}", human_item(item, outcome.name));
                    }
                }
            }
            status => {
                let detail = outcome.error.as_deref().unwrap_or(status);
                let label = match status {
                    "forbidden" => "no permission",
                    "unavailable" => "unavailable",
                    "incomplete" => "incomplete",
                    _ => "error",
                };
                output::line!(
                    "{} ({label}: {})",
                    section_label(outcome.name),
                    output::sanitize(detail)
                );
                for item in &outcome.items {
                    if item.get("conflict_status").is_some() {
                        let owner = item["owner"].as_str().unwrap_or("");
                        let repo = item["repo"].as_str().unwrap_or("");
                        output::line!(
                            "  {}/{} {}",
                            output::sanitize(owner),
                            output::sanitize(repo),
                            human_item(item, outcome.name)
                        );
                    }
                }
            }
        }
    }
}

/// Fetch, aggregate and render the requested sections. Used by
/// `status --all`, `status --org`, `issue status` and `pr status --all`.
pub async fn run_sections(
    ctx: &CommandContext,
    cli: &Cli,
    names: &[&'static str],
    org: Option<String>,
    single_section: bool,
) -> Result<(), AppError> {
    let filters = DashboardFilters {
        org,
        exclude: Vec::new(),
    };
    run_filtered_sections(ctx, cli, names, &filters, single_section, None, false).await
}

pub(super) async fn run_pr_sections(
    ctx: &CommandContext,
    cli: &Cli,
    org: Option<String>,
    conflict_status: bool,
) -> Result<(), AppError> {
    let filters = DashboardFilters {
        org,
        ..Default::default()
    };
    run_filtered_sections(
        ctx,
        cli,
        PR_SECTIONS,
        &filters,
        false,
        None,
        conflict_status,
    )
    .await
}

#[derive(Default, serde::Deserialize, serde::Serialize)]
pub(super) struct DashboardFilters {
    pub org: Option<String>,
    pub exclude: Vec<String>,
}

pub(super) async fn run_filtered_sections(
    ctx: &CommandContext,
    cli: &Cli,
    names: &[&'static str],
    filters: &DashboardFilters,
    single_section: bool,
    persist: Option<&std::path::Path>,
    conflict_status: bool,
) -> Result<(), AppError> {
    let org_ref = filters.org.as_deref();
    let exclude = filters.exclude.as_slice();
    if exclude.len() > 32
        || exclude.iter().any(|repo| {
            !repo.split_once('/').is_some_and(|(owner, name)| {
                [owner, name].into_iter().all(|part| {
                    !part.is_empty()
                        && part
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
                })
            })
        })
    {
        return Err(AppError::Usage(
            "--exclude takes up to 32 OWNER/NAME repositories".into(),
        ));
    }
    let mut outcomes: Vec<SectionOutcome> = Vec::with_capacity(names.len());
    let mut skip_requests = false;
    for name in names {
        if skip_requests {
            outcomes.push(SectionOutcome::empty(name));
            continue;
        }
        let outcome = fetch_section(ctx, name, org_ref, exclude).await;
        if !exclude.is_empty() && !outcome.is_ok() {
            return Err(AppError::Other(
                outcome
                    .error
                    .unwrap_or_else(|| "filtered work-items request failed".into()),
            ));
        }
        if outcome.status == "unavailable" {
            // The route is missing on this server: do not hammer it for every
            // section; mark the remaining ones unavailable and try the preview.
            skip_requests = true;
        }
        outcomes.push(outcome);
    }

    let any_unavailable = outcomes
        .iter()
        .any(|outcome| outcome.status == "unavailable");
    let mut preview_used = false;
    if any_unavailable {
        match ctx
            .client
            .send(ifg_client::Method::GET, "users/me/work", None)
            .await
        {
            Ok(preview) => {
                preview_used = true;
                for outcome in &mut outcomes {
                    if outcome.status == "unavailable" {
                        if let Some(replacement) = preview_section(&preview, outcome.name, org_ref)
                        {
                            *outcome = replacement;
                        }
                    }
                }
                eprintln!(
                    "ifg: warning: cross-repository work items are unavailable on this server; \
                     showing the limited dashboard preview, so results are incomplete"
                );
            }
            Err(error) if error.is_not_found() || error.is_forbidden() => {}
            Err(error) => {
                tracing::debug!(%error, "dashboard preview fallback failed");
            }
        }
    }

    let succeeded = outcomes.iter().filter(|outcome| outcome.is_ok()).count();
    if succeeded == 0 && !preview_used {
        let forbidden = outcomes.iter().any(|outcome| outcome.status == "forbidden");
        let detail = outcomes
            .iter()
            .filter_map(|outcome| outcome.error.as_deref())
            .next()
            .unwrap_or("no cross-repository work available");
        return Err(AppError::Other(if forbidden {
            format!("no permission to read cross-repository work: {detail}")
        } else {
            format!("cross-repository work items are unavailable: {detail}")
        }));
    }

    let incomplete = preview_used || outcomes.iter().any(|outcome| !outcome.is_ok());
    if incomplete {
        let partial: Vec<&str> = outcomes
            .iter()
            .filter(|outcome| !outcome.is_ok())
            .map(|outcome| outcome.name)
            .collect();
        if !partial.is_empty() {
            eprintln!(
                "ifg: warning: partial results; incomplete sections: {}",
                partial.join(", ")
            );
        }
        for outcome in &outcomes {
            if matches!(outcome.status, "forbidden" | "error") {
                if let Some(error) = &outcome.error {
                    eprintln!("ifg: warning: {} {}: {error}", outcome.name, outcome.status);
                }
            }
        }
    }

    if let Some(path) = persist {
        if incomplete {
            return Err(AppError::Other(
                "cannot save status filters without a complete result".into(),
            ));
        }
        super::saved_filters::save(path, filters)?;
    }
    let conflicts_complete = if conflict_status {
        let evaluated = conflicts::enrich(
            ctx,
            None,
            outcomes
                .iter_mut()
                .map(|outcome| outcome.items.as_mut_slice()),
        )
        .await;
        Some(!incomplete && evaluated)
    } else {
        None
    };
    if cli.structured() {
        let mut value = aggregate(org_ref, &outcomes);
        if let Some(complete) = conflicts_complete {
            value["conflict_status_complete"] = json!(complete);
            value["complete"] = json!(complete);
        }
        if single_section {
            if let Some(outcome) = outcomes.first() {
                if let Value::Object(map) = &mut value {
                    map.insert("section".into(), Value::String(outcome.name.into()));
                    map.insert("status".into(), Value::String(outcome.status.into()));
                    map.insert("items".into(), Value::Array(outcome.items.clone()));
                    if let Some(total) = outcome.total {
                        map.insert("total".into(), json!(total));
                    }
                    map.insert(
                        "empty".into(),
                        Value::Bool(outcome.is_ok() && outcome.items.is_empty()),
                    );
                    map.insert(
                        "error".into(),
                        outcome
                            .error
                            .clone()
                            .map(Value::String)
                            .unwrap_or(Value::Null),
                    );
                }
            }
        }
        super::show(cli, &value);
    } else {
        print_human(org_ref, &outcomes);
    }
    conflicts::finish(conflicts_complete)
}
