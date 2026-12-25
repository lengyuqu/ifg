//! `ifg search …` — one table across repositories, issues, pull requests, wiki
//! pages and (repository-scoped) code and commits.
//!
//! The legacy form `ifg search QUERY --type …` is unchanged: same table, same
//! JSON envelope (`results`, `total`, `page`, `per_page`, plus whatever else
//! the server sends), same paging. The subcommands add per-type entry points
//! and the two types the combined search leaves out.
//!
//! Paging: the server pages the combined result set, so the client asks for
//! whole pages and stops at `--limit`. Clamping a single page to the limit used
//! to make `--limit 200` silently return 100 hits.

use ifg_client::{CommitSearchQuery, SearchQuery};
use serde_json::Value;

use crate::cli::{Cli, SearchCommand};
use crate::cmd::{bootstrap, show};
use crate::context::resolve_repo;
use crate::error::AppError;
use crate::output;

const DEFAULT_LIMIT: u64 = 30;
/// The server caps `per_page`; asking for more does not return more.
const SERVER_PER_PAGE: u64 = 100;

pub async fn run(command: Option<&SearchCommand>, cli: &Cli) -> Result<(), AppError> {
    match command {
        None => {
            // The legacy positional form. `query` is read from the top-level
            // `Search` variant, which the dispatcher passes through
            // `run_legacy` below.
            unreachable!("the dispatcher calls run_legacy for the legacy form")
        }
        Some(SearchCommand::Repos {
            query,
            owner,
            visibility,
            archived,
            sort,
            order,
            created,
            updated,
            limit,
        }) => {
            let filters = SearchQuery {
                q: query.clone().unwrap_or_default(),
                kind: Some("repos".to_string()),
                sort: sort.clone(),
                order: order.clone(),
                created: created.clone(),
                updated: updated.clone(),
                visibility: visibility.clone(),
                archived: archived.clone(),
                owners: owner.clone().into_iter().collect(),
                ..Default::default()
            };
            search_global(cli, filters, *limit).await
        }
        Some(SearchCommand::Issues {
            query,
            author,
            assignee,
            no_assignee,
            no_label,
            milestone,
            mentions,
            participant,
            archived,
            owner,
            state,
            label,
            sort,
            order,
            created,
            updated,
            limit,
        }) => {
            let filters = SearchQuery {
                q: query.clone().unwrap_or_default(),
                kind: Some("issues".to_string()),
                author: author.clone(),
                assignee: assignee.clone(),
                no_assignee: *no_assignee,
                no_label: *no_label,
                milestone: milestone.clone(),
                mentions: mentions.clone(),
                participant: participant.clone(),
                archived: archived.clone(),
                owners: owner.clone(),
                state: state.clone(),
                label: label.clone(),
                sort: sort.clone(),
                order: order.clone(),
                created: created.clone(),
                updated: updated.clone(),
                ..Default::default()
            };
            search_global(cli, filters, *limit).await
        }
        Some(SearchCommand::Prs {
            query,
            author,
            assignee,
            no_assignee,
            state,
            label,
            draft,
            review_requested,
            checks,
            no_label,
            milestone,
            mentions,
            participant,
            archived,
            owner,
            base,
            head,
            sort,
            order,
            created,
            updated,
            merged,
            limit,
        }) => {
            let filters = SearchQuery {
                q: query.clone().unwrap_or_default(),
                kind: Some("prs".to_string()),
                author: author.clone(),
                assignee: assignee.clone(),
                no_assignee: *no_assignee,
                state: state.clone(),
                label: label.clone(),
                draft: draft.clone(),
                review_requested: review_requested.clone(),
                checks: checks.clone(),
                no_label: *no_label,
                milestone: milestone.clone(),
                mentions: mentions.clone(),
                participant: participant.clone(),
                archived: archived.clone(),
                owners: owner.clone(),
                base: base.clone(),
                head: head.clone(),
                sort: sort.clone(),
                order: order.clone(),
                created: created.clone(),
                updated: updated.clone(),
                merged: merged.clone(),
                ..Default::default()
            };
            search_global(cli, filters, *limit).await
        }
        Some(SearchCommand::Wiki {
            query,
            author,
            sort,
            order,
            limit,
        }) => {
            let filters = SearchQuery {
                q: query.clone().unwrap_or_default(),
                kind: Some("wiki".to_string()),
                author: author.clone(),
                sort: sort.clone(),
                order: order.clone(),
                ..Default::default()
            };
            search_global(cli, filters, *limit).await
        }
        Some(SearchCommand::Code {
            query,
            git_ref,
            path,
            language,
            filename,
            limit,
        }) => {
            let limit = limit.unwrap_or(DEFAULT_LIMIT).clamp(1, SERVER_PER_PAGE);
            search_code(
                cli,
                query,
                git_ref.as_deref(),
                path.as_deref(),
                language.as_deref(),
                filename.as_deref(),
                limit,
            )
            .await
        }
        Some(SearchCommand::Commits {
            query,
            git_ref,
            path,
            author,
            sort,
            order,
            limit,
        }) => {
            let limit = limit.unwrap_or(DEFAULT_LIMIT).clamp(1, SERVER_PER_PAGE);
            search_commits(
                cli,
                query.clone().unwrap_or_default(),
                git_ref.clone(),
                path.clone(),
                author.clone(),
                sort.clone(),
                order.clone(),
                limit,
            )
            .await
        }
    }
}

/// The arguments of the legacy `ifg search QUERY --type …` form.
///
/// Grouped into a struct so the dispatcher passes one value instead of ten
/// positional ones that are easy to swap.
pub struct LegacySearch<'a> {
    pub query: &'a str,
    pub search_type: &'a str,
    pub limit: Option<u64>,
    pub author: Option<&'a str>,
    pub state: Option<&'a str>,
    pub label: &'a [String],
    pub sort: Option<&'a str>,
    pub order: Option<&'a str>,
}

/// The legacy `ifg search QUERY --type …` form.
pub async fn run_legacy(cli: &Cli, args: LegacySearch<'_>) -> Result<(), AppError> {
    let filters = SearchQuery {
        q: args.query.to_string(),
        kind: Some(args.search_type.to_string()),
        author: args.author.map(str::to_string),
        state: args.state.map(str::to_string),
        label: args.label.to_vec(),
        sort: args.sort.map(str::to_string),
        order: args.order.map(str::to_string),
        ..Default::default()
    };
    search_global(cli, filters, args.limit).await
}

/// Append a qualifier to the free text, keeping the text readable.
#[cfg(test)]
fn join_qualifier(text: &str, qualifier: &str) -> String {
    let text = text.trim();
    if text.is_empty() {
        qualifier.to_string()
    } else {
        format!("{text} {qualifier}")
    }
}

/// Expand every `@me` in one search filter set through the shared cached
/// identity lookup. At most one `GET /users/me` is sent per command.
async fn resolve_search_me(
    ctx: &crate::cmd::CommandContext,
    filters: &mut SearchQuery,
) -> Result<(), AppError> {
    let needs_me = filters.author.as_deref() == Some("@me")
        || filters.assignee.as_deref() == Some("@me")
        || filters.review_requested.as_deref() == Some("@me")
        || filters.mentions.as_deref() == Some("@me")
        || filters.participant.as_deref() == Some("@me");
    if !needs_me {
        return Ok(());
    }
    let username = ctx.current_user().await?.username.clone();
    for slot in [
        &mut filters.author,
        &mut filters.assignee,
        &mut filters.review_requested,
        &mut filters.mentions,
        &mut filters.participant,
    ] {
        if slot.as_deref() == Some("@me") {
            *slot = Some(username.clone());
        }
    }
    Ok(())
}

/// Page through the global search and render it.
async fn search_global(
    cli: &Cli,
    mut filters: SearchQuery,
    limit: Option<u64>,
) -> Result<(), AppError> {
    let ctx = bootstrap(cli)?;
    for (flag, slot) in [
        ("--author", &mut filters.author),
        ("--assignee", &mut filters.assignee),
        ("--review-requested", &mut filters.review_requested),
        ("--mentions", &mut filters.mentions),
        ("--participant", &mut filters.participant),
    ] {
        if let Some(value) = slot.as_mut() {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Err(AppError::Usage(format!(
                    "{flag} requires a non-empty username (or @me)"
                )));
            }
            *value = trimmed.to_string();
        }
    }
    if filters.owners.iter().any(|owner| owner.trim().is_empty()) {
        return Err(AppError::Usage(
            "--owner requires a non-empty user or organization name".into(),
        ));
    }
    resolve_search_me(&ctx, &mut filters).await?;
    // Global search stays global unless the caller explicitly chose a repo.
    if let Some(target) = cli.repo.as_deref() {
        filters.repo = Some(resolve_repo(Some(target), &ctx.host)?.to_string());
    }
    let limit = limit.unwrap_or(DEFAULT_LIMIT).max(1);
    // Fetch whole pages and stop at `limit`: clamping a single page to 100
    // used to make `--limit 200` silently return 100 hits.
    let per_page = limit.min(SERVER_PER_PAGE);

    let mut hits: Vec<Value> = Vec::new();
    let mut envelope = None;
    // Assigned on the first iteration, which always runs before the loop can
    // break, so the later read is definite.
    let mut total: u64;
    let mut page_no = 1u64;
    loop {
        let page = ctx
            .client
            .search()
            .page(&filters, page_no, per_page)
            .await?;
        // A server predating the explicit P1 filters can silently ignore them.
        // Never print unfiltered or partially filtered results as a match.
        let item_kind = matches!(filters.kind.as_deref(), Some("issues") | Some("prs"));
        for (name, requested) in [
            (
                "pr_assignee",
                filters.kind.as_deref() == Some("prs") && filters.assignee.is_some(),
            ),
            ("no_assignee", filters.no_assignee),
            ("no_label", filters.no_label),
            ("review_requested", filters.review_requested.is_some()),
            ("checks", filters.checks.is_some()),
            ("milestone", filters.milestone.is_some()),
            ("mentions", filters.mentions.is_some()),
            ("participant", filters.participant.is_some()),
            ("archived", item_kind && filters.archived.is_some()),
            ("owner", !filters.owners.is_empty()),
        ] {
            if requested
                && !page["applied_filters"]
                    .as_array()
                    .is_some_and(|keys| keys.iter().any(|key| key == name))
            {
                return Err(AppError::Other(format!(
                    "server did not confirm --{}; upgrade IronForge before using this filter",
                    name.replace('_', "-")
                )));
            }
        }
        total = page["total"].as_u64().unwrap_or(0);
        let results = page["results"].as_array().ok_or_else(|| {
            AppError::Other("invalid search response: results must be an array".into())
        })?;
        let received = results.len();
        hits.extend(results.iter().cloned());
        if envelope.is_none() {
            envelope = Some(page.clone());
        }
        let short_page = received < per_page as usize;
        if received == 0 || short_page || hits.len() as u64 >= limit {
            break;
        }
        page_no += 1;
    }
    hits.truncate(limit as usize);

    if cli.structured() {
        match &cli.template {
            Some(template) => output::print_template(&hits, template),
            None if cli.items => {
                output::print_json(&Value::Array(hits));
            }
            None => {
                let mut value = envelope.unwrap_or_else(|| serde_json::json!({}));
                value["results"] = Value::Array(hits);
                if value.get("total").is_some() {
                    value["total"] = serde_json::json!(total);
                }
                output::print_json(&value);
            }
        }
        return Ok(());
    }

    if hits.is_empty() {
        output::line!("No matches for '{}'.", filters.q);
        return Ok(());
    }
    let hits: Vec<ifg_client::SearchHit> = hits
        .into_iter()
        .map(serde_json::from_value)
        .collect::<Result<_, _>>()
        .map_err(|error| AppError::Other(format!("could not decode search result: {error}")))?;
    let rows: Vec<Vec<String>> = hits
        .iter()
        .map(|hit| {
            vec![
                hit.result_type.clone(),
                hit.repo_label(),
                match (&hit.number, &hit.state) {
                    (Some(number), Some(state)) => format!("#{number} [{state}]"),
                    (Some(number), None) => format!("#{number}"),
                    _ => "—".to_string(),
                },
                truncate(&hit.title, 60),
            ]
        })
        .collect();
    output::print_table(&["TYPE", "REPO", "NUMBER", "TITLE"], &rows);
    eprintln!(
        "({} of {} match(es))",
        hits.len(),
        total.max(hits.len() as u64)
    );
    Ok(())
}

/// `ifg search code`: repository-scoped, so `-R` (or a checkout) is required.
#[allow(clippy::too_many_arguments)]
async fn search_code(
    cli: &Cli,
    query: &str,
    git_ref: Option<&str>,
    path: Option<&str>,
    language: Option<&str>,
    filename: Option<&str>,
    limit: u64,
) -> Result<(), AppError> {
    if query.trim().is_empty() {
        return Err(AppError::Usage("ifg search code needs a query".to_string()));
    }
    let ctx = bootstrap(cli)?;
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;

    let filters = ifg_client::CodeSearchFilters {
        path,
        filename,
        language,
        git_tree: git_ref.is_some(),
    };
    let query_args = ifg_client::CodeSearchQuery {
        q: query.to_string(),
        git_ref: git_ref.map(str::to_string),
        limit: Some(limit),
        offset: None,
    };
    let page = ctx
        .client
        .ai()
        .search_code_filtered(&repo.owner, &repo.name, &query_args, &filters)
        .await?;
    if cli.structured() {
        show(cli, &page.results);
        return Ok(());
    }
    let results = page
        .results
        .as_array()
        .ok_or_else(|| AppError::Other("invalid code search response: expected an array".into()))?;
    output::line!("# Code search \"{}\" in {repo}", output::sanitize(query));
    match page.total {
        Some(total) => output::line!("{} of {total} result(s)", results.len()),
        None => output::line!("{} result(s)", results.len()),
    }
    if results.is_empty() {
        output::line!("No matches.");
    }
    for hit in results {
        output::line!();
        let file = hit["file_path"]
            .as_str()
            .or_else(|| hit["file_name"].as_str())
            .unwrap_or("?");
        match hit["language"].as_str() {
            Some(language) => output::line!("## {} ({language})", output::sanitize(file)),
            None => output::line!("## {}", output::sanitize(file)),
        }
        if let Some(snippet) = hit["snippet"].as_str() {
            for line in snippet.lines() {
                output::line!("    {}", output::sanitize(line));
            }
        }
    }
    Ok(())
}

/// `ifg search commits`: repository-scoped, so `-R` (or a checkout) is required.
#[allow(clippy::too_many_arguments)]
async fn search_commits(
    cli: &Cli,
    query: String,
    git_ref: Option<String>,
    path: Option<String>,
    author: Option<String>,
    sort: Option<String>,
    order: Option<String>,
    limit: u64,
) -> Result<(), AppError> {
    let ctx = bootstrap(cli)?;
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    let query_args = CommitSearchQuery {
        q: query.clone(),
        git_ref,
        path,
        author,
        sort,
        order,
        limit: Some(limit),
        offset: None,
    };
    let page = ctx
        .client
        .search()
        .commits(&repo.owner, &repo.name, &query_args)
        .await?;
    if cli.structured() {
        show(cli, &page);
        return Ok(());
    }
    let commits = page["commits"].as_array().ok_or_else(|| {
        AppError::Other("invalid commit search response: expected commits".into())
    })?;
    let total = page["total"].as_u64().unwrap_or(commits.len() as u64);
    output::line!(
        "# Commits matching \"{}\" in {repo}",
        output::sanitize(&query)
    );
    output::line!("{} of {total} match(es)", commits.len());
    if page["truncated"].as_bool() == Some(true) {
        output::line!("The walk was truncated: total is a lower bound.");
    }
    if commits.is_empty() {
        output::line!("No matches.");
    }
    for commit in commits {
        let sha = commit["sha"].as_str().unwrap_or("?");
        let short: String = sha.chars().take(10).collect();
        output::line!(
            "- {} {} ({}, {})",
            short,
            output::sanitize(commit["message"].as_str().unwrap_or("")),
            output::sanitize(commit["author"].as_str().unwrap_or("?")),
            output::sanitize(commit["date"].as_str().unwrap_or("?")),
        );
    }
    Ok(())
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::{join_qualifier, truncate};

    #[test]
    fn qualifiers_join_without_double_spaces() {
        assert_eq!(join_qualifier("", "owner:alice"), "owner:alice");
        assert_eq!(
            join_qualifier("fix bug", "owner:alice"),
            "fix bug owner:alice"
        );
        assert_eq!(join_qualifier("  fix  ", "owner:a"), "fix owner:a");
    }

    #[test]
    fn truncate_counts_characters_not_bytes() {
        assert_eq!(truncate("abc", 5), "abc");
        assert_eq!(truncate("中文测试", 3), "中文…");
    }
}
