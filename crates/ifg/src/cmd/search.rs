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

use crate::cli::{
    Cli, CodeSearchRefinements, CommitSearchRefinements, ItemSearchRefinements, SavedFilterArgs,
    SearchCommand,
};
use crate::cmd::{bootstrap, saved_filters, show, CommandContext};
use crate::context::{resolve_repo, RepoContext};
use crate::error::AppError;
use crate::output;

mod owner;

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
            saved,
            query,
            owner,
            stars,
            license,
            forks,
            topics,
            size,
            topic,
            language,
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
                stars: stars.clone(),
                license: license.clone(),
                forks: forks.clone(),
                topics: topics.clone(),
                size: size.clone(),
                topic: topic.clone(),
                language: language.clone(),
                owners: owner.clone().into_iter().collect(),
                ..Default::default()
            };
            search_global(cli, filters, *limit, Some(saved), None).await
        }
        Some(SearchCommand::Issues {
            issue_type,
            include_prs,
            refinements,
            saved,
            query,
            author,
            assignee,
            no_assignee,
            no_label,
            milestone,
            no_milestone,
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
                issue_type: issue_type.clone(),
                include_prs: *include_prs,
                author: author.clone(),
                assignee: assignee.clone(),
                no_assignee: *no_assignee,
                no_label: *no_label,
                milestone: if *no_milestone {
                    Some("none".to_owned())
                } else {
                    milestone.clone()
                },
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
            search_global(cli, filters, *limit, Some(saved), Some(refinements)).await
        }
        Some(SearchCommand::Prs {
            refinements,
            saved,
            query,
            author,
            assignee,
            no_assignee,
            state,
            label,
            draft,
            review_requested,
            reviewed_by,
            review_status,
            checks,
            no_label,
            milestone,
            no_milestone,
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
                reviewed_by: reviewed_by.clone(),
                review_status: review_status.clone(),
                checks: checks.clone(),
                no_label: *no_label,
                milestone: if *no_milestone {
                    Some("none".to_owned())
                } else {
                    milestone.clone()
                },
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
            search_global(cli, filters, *limit, Some(saved), Some(refinements)).await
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
            search_global(cli, filters, *limit, None, None).await
        }
        Some(SearchCommand::Code {
            refinements,
            query,
            repos,
            owner,
            page,
            git_ref,
            path,
            language,
            filename,
            limit,
        }) => {
            let limit = limit.unwrap_or(DEFAULT_LIMIT).clamp(1, SERVER_PER_PAGE);
            if !repos.is_empty() || owner.is_some() {
                return search_multi(
                    cli,
                    owner
                        .as_deref()
                        .map_or(MultiScope::Explicit(repos), MultiScope::Owner),
                    *page,
                    limit,
                    MultiSearch::Code {
                        query,
                        git_ref: git_ref.as_deref(),
                        path: path.as_deref(),
                        language: language.as_deref(),
                        filename: filename.as_deref(),
                        refinements,
                    },
                )
                .await;
            }
            if *page != 1 {
                return Err(AppError::Usage(
                    "--page needs --owner or --scope-repo".into(),
                ));
            }
            search_code(
                cli,
                query,
                git_ref.as_deref(),
                path.as_deref(),
                language.as_deref(),
                filename.as_deref(),
                refinements,
                limit,
            )
            .await
        }
        Some(SearchCommand::Commits {
            refinements,
            query,
            repos,
            owner,
            page,
            git_ref,
            path,
            author,
            sort,
            order,
            limit,
        }) => {
            let limit = limit.unwrap_or(DEFAULT_LIMIT).clamp(1, SERVER_PER_PAGE);
            if !repos.is_empty() || owner.is_some() {
                return search_multi(
                    cli,
                    owner
                        .as_deref()
                        .map_or(MultiScope::Explicit(repos), MultiScope::Owner),
                    *page,
                    limit,
                    MultiSearch::Commits {
                        query: query.as_deref().unwrap_or_default(),
                        git_ref: git_ref.as_deref(),
                        path: path.as_deref(),
                        author: author.as_deref(),
                        sort: sort.as_deref(),
                        order: order.as_deref(),
                        refinements,
                    },
                )
                .await;
            }
            if *page != 1 {
                return Err(AppError::Usage(
                    "--page needs --owner or --scope-repo".into(),
                ));
            }
            search_commits(
                cli,
                query.clone().unwrap_or_default(),
                git_ref.clone(),
                path.clone(),
                author.clone(),
                sort.clone(),
                order.clone(),
                refinements,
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
    search_global(cli, filters, args.limit, None, None).await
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
        || filters.reviewed_by.as_deref() == Some("@me")
        || filters.mentions.as_deref() == Some("@me")
        || filters.participant.as_deref() == Some("@me")
        || filters.commenter.as_deref() == Some("@me");
    if !needs_me {
        return Ok(());
    }
    let username = ctx.current_user().await?.username.clone();
    for slot in [
        &mut filters.author,
        &mut filters.assignee,
        &mut filters.review_requested,
        &mut filters.reviewed_by,
        &mut filters.mentions,
        &mut filters.participant,
        &mut filters.commenter,
    ] {
        if slot.as_deref() == Some("@me") {
            *slot = Some(username.clone());
        }
    }
    Ok(())
}

/// Mirror the server's quote-aware token boundaries when checking whether a
/// new qualifier needs an acknowledgement from older servers.
fn has_qualifier(query: &str, name: &str) -> bool {
    let mut token = String::new();
    let mut quoted = false;
    let prefix = format!("{name}:");
    let matches = |token: &str| {
        token
            .to_ascii_lowercase()
            .strip_prefix(&prefix)
            .is_some_and(|value| !value.trim().is_empty())
    };
    for ch in query.chars().chain(std::iter::once(' ')) {
        match ch {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if matches(&token) {
                    return true;
                }
                token.clear();
            }
            c => token.push(c),
        }
    }
    matches(&token)
}

/// Page through the global search and render it.
async fn search_global(
    cli: &Cli,
    mut filters: SearchQuery,
    limit: Option<u64>,
    saved: Option<&SavedFilterArgs>,
    refinements: Option<&ItemSearchRefinements>,
) -> Result<(), AppError> {
    let ctx = bootstrap(cli)?;
    let mut project = None;
    if let Some(extra) = refinements {
        filters.visibility = extra.visibility.clone();
        filters.language = extra.language.clone();
        filters.no_project = extra.no_project;
        filters.locked = extra.locked.clone();
        filters.commenter = extra.commenter.clone();
        filters.comments = extra.comments.clone();
        filters.team_mentions = extra.team_mentions.clone();
        filters.interactions = extra.interactions.clone();
        filters.reactions = extra.reactions.clone();
        filters.closed = extra.closed.clone();
        filters.match_fields =
            (!extra.match_fields.is_empty()).then(|| extra.match_fields.join(","));
        if let Some(selector) = extra.project.as_deref() {
            project = Some((selector.to_owned(), extra.project_org.clone()));
        }
    }
    if let Some(target) = cli.repo.as_deref() {
        filters.repo = Some(resolve_repo(Some(target), &ctx.host)?.to_string());
    }
    let kind = match filters.kind.as_deref() {
        Some("repos") => "repos",
        Some("issues") => "issues",
        Some("prs") => "prs",
        _ => "other",
    };
    if let Some(name) = saved.and_then(|args| args.use_filter.as_deref()) {
        let empty = SearchQuery {
            kind: filters.kind.clone(),
            ..Default::default()
        };
        if filters != empty || project.is_some() {
            return Err(AppError::Usage(
                "--use-filter cannot be combined with other search filters".into(),
            ));
        }
        let path = saved_filters::path(&ctx, kind, name).await?;
        let stored: SavedSearch = saved_filters::read(&path)?;
        if stored.filters.kind != empty.kind {
            return Err(AppError::Other(
                "saved filter has an incompatible search type".into(),
            ));
        }
        filters = stored.filters;
        project = stored.project;
    }
    if is_item_search(&filters) {
        if let Some(value) = filters.visibility.as_mut() {
            let visibility = value.trim().to_ascii_lowercase();
            if !matches!(visibility.as_str(), "public" | "private") {
                return Err(AppError::Usage(
                    "--visibility requires public or private".into(),
                ));
            }
            *value = visibility;
        }
        if let Some(value) = filters.language.as_mut() {
            let trimmed = value.trim();
            if trimmed.is_empty() || trimmed.len() > 255 || trimmed.chars().any(char::is_control) {
                return Err(AppError::Usage(
                    "--language requires 1-255 bytes without control characters".into(),
                ));
            }
            *value = trimmed.to_owned();
        }
    }
    if (filters.kind.as_deref() == Some("prs") || filters.include_prs)
        && (filters.interactions.is_some() || filters.reactions.is_some())
    {
        return Err(AppError::Usage(
            "--interactions and --reactions require issue-only search because pull request reaction data is unavailable".into(),
        ));
    }
    if let Some((selector, org)) = &mut project {
        let context = super::projects::ProjectContext::new(&ctx, org.as_deref()).await?;
        let project = super::projects::resolve_project(&context, selector).await?;
        filters.project = Some(project.id.to_string());
        *selector = format!("id:{}", project.id);
    }
    let persist = if let Some(name) = saved.and_then(|args| args.save_filter.as_deref()) {
        let path = saved_filters::path(&ctx, kind, name).await?;
        Some((
            path,
            SavedSearch {
                filters: filters.clone(),
                project,
            },
        ))
    } else {
        None
    };
    for (flag, slot) in [
        ("--author", &mut filters.author),
        ("--assignee", &mut filters.assignee),
        ("--review-requested", &mut filters.review_requested),
        ("--reviewed-by", &mut filters.reviewed_by),
        ("--mentions", &mut filters.mentions),
        ("--participant", &mut filters.participant),
        ("--commenter", &mut filters.commenter),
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
    let limit = limit.unwrap_or(DEFAULT_LIMIT).max(1);
    // Fetch whole pages and stop at `limit`: clamping a single page to 100
    // used to make `--limit 200` silently return 100 hits.
    let per_page = limit.min(SERVER_PER_PAGE);

    let gather = collect_global_hits(&ctx, &filters, limit, per_page);
    let (hits, envelope, total) = if needs_global_recheck(&filters) {
        tokio::time::timeout(std::time::Duration::from_secs(60), gather)
            .await
            .map_err(|_| AppError::Other("advanced search exceeded its time budget".into()))??
    } else {
        gather.await?
    };
    if let Some((path, data)) = persist {
        saved_filters::save(&path, &data)?;
    }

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

fn needs_global_recheck(filters: &SearchQuery) -> bool {
    needs_item_query_recheck(filters)
        || filters.project.is_some()
        || filters.no_project
        || filters.size.is_some()
        || ["project", "no-project", "no_project", "size"]
            .into_iter()
            .any(|key| has_qualifier(&filters.q, key))
}

fn needs_item_query_recheck(filters: &SearchQuery) -> bool {
    filters.include_prs
        || requests_item_visibility(filters)
        || (is_item_search(filters) && requests_repository_language(filters))
        || filters.team_mentions.is_some()
        || filters.interactions.is_some()
        || filters.reactions.is_some()
        || [
            "team-mentions",
            "team-mention",
            "team_mentions",
            "interactions",
            "reactions",
        ]
        .into_iter()
        .any(|key| has_qualifier(&filters.q, key))
}

fn is_item_search(filters: &SearchQuery) -> bool {
    matches!(
        filters.kind.as_deref(),
        Some("issue" | "issues" | "pr" | "prs" | "pull" | "pulls")
    )
}

fn requests_item_visibility(filters: &SearchQuery) -> bool {
    is_item_search(filters)
        && (filters.visibility.is_some() || has_qualifier(&filters.q, "visibility"))
}

fn requests_repository_language(filters: &SearchQuery) -> bool {
    filters.language.is_some() || has_qualifier(&filters.q, "language")
}

async fn collect_global_hits(
    ctx: &CommandContext,
    filters: &SearchQuery,
    limit: u64,
    per_page: u64,
) -> Result<(Vec<Value>, Option<Value>, u64), AppError> {
    let mut hits: Vec<Value> = Vec::new();
    let mut envelope = None;
    // Assigned on the first iteration, which always runs before the loop can
    // break, so the later read is definite.
    let mut total: u64;
    let mut page_no = 1u64;
    let guarded = needs_global_recheck(filters);
    let item_query = needs_item_query_recheck(filters);
    let mut checked = Vec::new();
    let mut identities = std::collections::HashSet::new();
    loop {
        let page = ctx.client.search().page(filters, page_no, per_page).await?;
        // A server predating these filters can silently ignore them.
        // Never print unfiltered or partially filtered results as a match.
        let item_kind = matches!(filters.kind.as_deref(), Some("issues") | Some("prs"));
        let repo_qualifier = |name: &str| has_qualifier(&filters.q, name);
        for (name, requested) in [
            ("include_prs", filters.include_prs),
            ("visibility", requests_item_visibility(filters)),
            ("topic", filters.topic.is_some() || repo_qualifier("topic")),
            ("repo_language", requests_repository_language(filters)),
            ("stars", filters.stars.is_some() || repo_qualifier("stars")),
            (
                "pr_assignee",
                filters.kind.as_deref() == Some("prs") && filters.assignee.is_some(),
            ),
            ("no_qualifier", repo_qualifier("no")),
            ("no_assignee", filters.no_assignee),
            ("no_label", filters.no_label),
            ("review_requested", filters.review_requested.is_some()),
            (
                "reviewed_by",
                filters.reviewed_by.is_some()
                    || repo_qualifier("reviewed-by")
                    || repo_qualifier("reviewed_by"),
            ),
            (
                "review_status",
                filters.review_status.is_some()
                    || repo_qualifier("review")
                    || repo_qualifier("review-status")
                    || repo_qualifier("review_status"),
            ),
            ("checks", filters.checks.is_some()),
            ("milestone", filters.milestone.is_some()),
            ("mentions", filters.mentions.is_some()),
            ("participant", filters.participant.is_some()),
            ("archived", item_kind && filters.archived.is_some()),
            ("owner", !filters.owners.is_empty()),
            ("issue_type", filters.issue_type.is_some()),
        ] {
            if requested
                && !page["applied_filters"]
                    .as_array()
                    .is_some_and(|keys| keys.iter().any(|key| key == name))
            {
                return Err(AppError::Other(format!(
                    "server did not confirm --{}; upgrade IronForge before using this filter",
                    match name {
                        "issue_type" => "type".into(),
                        "repo_language" => "language".into(),
                        _ => name.replace('_', "-"),
                    }
                )));
            }
        }
        confirm_filters(
            &page,
            &[
                ("project", filters.project.is_some()),
                ("no_project", filters.no_project),
                ("locked", filters.locked.is_some()),
                ("commenter", filters.commenter.is_some()),
                ("comments", filters.comments.is_some()),
                (
                    "team_mentions",
                    filters.team_mentions.is_some() || has_qualifier(&filters.q, "team-mention"),
                ),
                ("interactions", filters.interactions.is_some()),
                ("reactions", filters.reactions.is_some()),
                ("closed", filters.closed.is_some()),
                ("match", filters.match_fields.is_some()),
                ("license", filters.license.is_some()),
                ("forks", filters.forks.is_some()),
                ("topics", filters.topics.is_some()),
                ("size", filters.size.is_some()),
            ],
            &filters.q,
        )?;
        total = page["total"].as_u64().unwrap_or(0);
        let results = page["results"].as_array().ok_or_else(|| {
            AppError::Other("invalid search response: results must be an array".into())
        })?;
        if item_query {
            if page["page"].as_u64() != Some(page_no)
                || page["per_page"].as_u64() != Some(per_page)
                || page["total"].as_u64().is_none()
            {
                return Err(AppError::Other("invalid advanced search pagination".into()));
            }
            for row in results {
                let kind = row["result_type"].as_str();
                let allowed = match filters.kind.as_deref() {
                    Some("issue" | "issues") if filters.include_prs => {
                        matches!(kind, Some("issue" | "pull"))
                    }
                    Some("issue" | "issues") => kind == Some("issue"),
                    Some("pr" | "prs" | "pull" | "pulls") => kind == Some("pull"),
                    _ => matches!(kind, Some("issue" | "pull")),
                };
                let id = row["id"].as_i64().filter(|id| *id > 0);
                if !allowed
                    || !id.is_some_and(|id| {
                        identities.insert((kind.unwrap_or_default().to_owned(), id))
                    })
                    || filters.repo.as_ref().is_some_and(|repo| {
                        let actual = format!(
                            "{}/{}",
                            row["repo_owner"].as_str().unwrap_or_default(),
                            row["repo_name"].as_str().unwrap_or_default()
                        );
                        !actual.eq_ignore_ascii_case(repo)
                    })
                {
                    return Err(AppError::Other(
                        "invalid or duplicate advanced search result".into(),
                    ));
                }
            }
        }
        let received = results.len();
        if guarded {
            let expected = total.saturating_sub((page_no - 1) * per_page).min(per_page);
            if received as u64 != expected
                || checked
                    .first()
                    .is_some_and(|first: &Value| first["total"] != page["total"])
            {
                return Err(AppError::Other(
                    "advanced search changed during pagination; retry the whole search".into(),
                ));
            }
            checked.push(page.clone());
        }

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
    for (index, page) in checked.into_iter().enumerate() {
        let current = ctx
            .client
            .search()
            .page(filters, index as u64 + 1, per_page)
            .await?;
        if current != page {
            return Err(AppError::Other(
                "advanced search changed during recheck; retry the whole search".into(),
            ));
        }
    }
    hits.truncate(limit as usize);
    Ok((hits, envelope, total))
}

#[derive(serde::Deserialize, serde::Serialize)]
struct SavedSearch {
    filters: SearchQuery,
    project: Option<(String, Option<String>)>,
}

fn confirm_filters(page: &Value, flags: &[(&str, bool)], query: &str) -> Result<(), AppError> {
    for &(key, enabled) in flags {
        if (enabled || has_qualifier(query, key) || has_qualifier(query, &key.replace('_', "-")))
            && !page["applied_filters"]
                .as_array()
                .is_some_and(|keys| keys.iter().any(|value| value == key))
        {
            return Err(AppError::Other(format!(
                "server did not confirm --{}; upgrade IronForge before using this filter",
                key.replace('_', "-")
            )));
        }
    }
    Ok(())
}

fn commit_refinements(args: &CommitSearchRefinements) -> ifg_client::CommitRefinements {
    ifg_client::CommitRefinements {
        hash: args.hash.clone(),
        tree: args.tree.clone(),
        author_name: args.author_name.clone(),
        committer_name: args.committer_name.clone(),
        committer_email: args.committer_email.clone(),
        author_email: args.author_email.clone(),
        committer: args.committer.clone(),
        author_date: args.author_date.clone(),
        committer_date: args.committer_date.clone(),
        parent: args.parent.clone(),
        merge: args.merge.clone(),
    }
}

fn confirm_commit_filters(raw: &Value, query: &CommitSearchQuery) -> Result<(), AppError> {
    let enabled = query
        .refinements
        .params()
        .map(|(name, value)| (name, value.is_some()));
    confirm_filters(raw, &enabled, &query.q)
}

#[derive(Clone, Copy)]
enum MultiScope<'a> {
    Explicit(&'a [String]),
    Owner(&'a str),
}

enum MultiSearch<'a> {
    Code {
        query: &'a str,
        git_ref: Option<&'a str>,
        path: Option<&'a str>,
        language: Option<&'a str>,
        filename: Option<&'a str>,
        refinements: &'a CodeSearchRefinements,
    },
    Commits {
        query: &'a str,
        git_ref: Option<&'a str>,
        path: Option<&'a str>,
        author: Option<&'a str>,
        sort: Option<&'a str>,
        order: Option<&'a str>,
        refinements: &'a CommitSearchRefinements,
    },
}

/// Do not echo server response bodies from an incomplete multi-repo scan:
/// they can contain paths or excerpts after access has changed.
fn multi_error(error: ifg_client::Error) -> AppError {
    if let ifg_client::Error::Api {
        status,
        code,
        message,
        ..
    } = &error
    {
        let safe = [
            "the path parameter conflicts with the path: qualifier",
            "the author parameter conflicts with the author: qualifier",
            "the sort parameter conflicts with the sort: qualifier",
            "the order parameter conflicts with the order: qualifier",
            "path filter cannot be empty",
            "author filter cannot be empty",
            "sort filter cannot be empty",
            "order filter cannot be empty",
            "use --scope-repo instead of repository or owner qualifiers for scoped commit search",
            "Git search exceeds 32 MiB; narrow the file filters",
            "Git search exceeds 10000 tree entries; use the default branch index",
        ];
        let incomplete_history =
            *status == 409 && code.as_deref() == Some("SCOPED_HISTORY_INCOMPLETE");
        return AppError::Client(ifg_client::Error::Api {
            status: *status,
            code: code
                .as_deref()
                .filter(|code| {
                    matches!(*code, "UNAUTHORIZED" | "FORBIDDEN" | "NOT_FOUND")
                        || incomplete_history
                })
                .map(str::to_owned),
            message: if incomplete_history {
                "cross-repository commit history could not be read completely".into()
            } else if *status == 400 && safe.contains(&message.as_str()) {
                message.clone()
            } else {
                "cross-repository search failed; verify access, scope, ref and filters".into()
            },
            request_id: None,
            reason: None,
            hint: None,
            details: None,
        });
    }
    if matches!(&error, ifg_client::Error::Transport(_)) {
        AppError::Network(
            "cross-repository search network failure; retry the entire request".into(),
        )
    } else if matches!(&error, ifg_client::Error::Config(message) if message == "commit search response exceeded its byte budget")
    {
        AppError::Other("commit search response exceeded its byte budget".into())
    } else if matches!(&error, ifg_client::Error::Config(message) if message == "repository discovery response exceeded its byte budget")
    {
        AppError::Other("repository discovery response exceeded its byte budget".into())
    } else if matches!(&error, ifg_client::Error::Config(message) if message == "code search response exceeded its byte budget")
    {
        AppError::Other("code search response exceeded its byte budget".into())
    } else if matches!(&error, ifg_client::Error::Config(message) if message == "code filters and explicit refs require an updated IronForge server")
    {
        AppError::Other("server does not support bounded Git search; upgrade IronForge".into())
    } else {
        AppError::Other(
            "cross-repository search failed; verify access, scope, ref and filters before retrying"
                .into(),
        )
    }
}

/// The commit endpoint emits whole-second UTC dates. Their fixed-width UTC
/// representation also sorts dates before the Unix epoch correctly.
fn utc_commit_time(value: &Value) -> Option<&str> {
    let text = value.as_str()?;
    let stamp = text
        .strip_suffix("+00:00")
        .or_else(|| text.strip_suffix('Z'))?;
    let bytes = stamp.as_bytes();
    if bytes.len() != 19
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    if bytes
        .iter()
        .enumerate()
        .any(|(index, byte)| !matches!(index, 4 | 7 | 10 | 13 | 16) && !byte.is_ascii_digit())
    {
        return None;
    }
    Some(stamp)
}

/// The server accepts order in the search text as well as in `--order`.
/// Match its quote-aware token boundaries when merging the repository pages.
fn query_orders_ascending(query: &str) -> bool {
    let mut token = String::new();
    let mut quoted = false;
    for ch in query.chars().chain(std::iter::once(' ')) {
        match ch {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if let Some((key, value)) = token.split_once(':') {
                    if key.eq_ignore_ascii_case("order") && value.trim().eq_ignore_ascii_case("asc")
                    {
                        return true;
                    }
                }
                token.clear();
            }
            c => token.push(c),
        }
    }
    false
}

/// Bounded fan-out. All output is buffered until every repository has been
/// re-authorized.
async fn search_multi(
    cli: &Cli,
    scope: MultiScope<'_>,
    page: u32,
    limit: u64,
    query: MultiSearch<'_>,
) -> Result<(), AppError> {
    tokio::time::timeout(
        std::time::Duration::from_secs(60),
        search_multi_inner(cli, scope, page, limit, query),
    )
    .await
    .map_err(|_| {
        AppError::Network("cross-repository search exceeded its 60 second budget".into())
    })?
}

async fn search_multi_inner(
    cli: &Cli,
    scope: MultiScope<'_>,
    page: u32,
    limit: u64,
    query: MultiSearch<'_>,
) -> Result<(), AppError> {
    let owner = match scope {
        MultiScope::Owner(owner) => {
            if cli.repo.is_some() {
                return Err(AppError::Usage("--owner cannot be combined with -R".into()));
            }
            owner::validate(owner, &query)?;
            if u64::from(page).saturating_mul(limit) > owner::RESULT_WINDOW {
                return Err(AppError::Usage(
                    "owner search pages must fit within the first 100 results; decrease --page or --limit".into(),
                ));
            }
            Some(owner)
        }
        MultiScope::Explicit(repos) => {
            if cli.repo.is_some() || repos.len() > 8 {
                return Err(AppError::Usage(
                    "cross-repository search needs 1–8 --scope-repo values and cannot be combined with -R"
                        .into(),
                ));
            }
            if u64::from(page - 1).saturating_mul(limit) >= 800 {
                return Err(AppError::Usage(
                    "page exceeds the 800-result search budget".into(),
                ));
            }
            None
        }
    };
    if matches!(&query, MultiSearch::Code { query, .. } if query.trim().is_empty()) {
        return Err(AppError::Usage("ifg search code needs a query".into()));
    }

    let ctx = bootstrap(cli)?;
    let discovered = if let Some(name) = owner {
        Some(owner::repositories(&ctx, name).await?)
    } else {
        None
    };
    let mut repos: Vec<(RepoContext, Option<i64>)> = Vec::new();
    match scope {
        MultiScope::Explicit(scope) => {
            for name in scope {
                let repo = resolve_repo(Some(name), &ctx.host)?;
                if repos.iter().any(|(other, _)| {
                    other.owner.eq_ignore_ascii_case(&repo.owner)
                        && other.name.eq_ignore_ascii_case(&repo.name)
                }) {
                    return Err(AppError::Usage("duplicate --scope-repo scope".into()));
                }
                repos.push((repo, None));
            }
        }
        MultiScope::Owner(_) => {
            if let Some(repositories) = &discovered {
                repos.extend(repositories.iter().map(|(id, repo)| {
                    (
                        RepoContext {
                            owner: repo.owner.clone(),
                            name: repo.name.clone(),
                        },
                        Some(*id),
                    )
                }));
            }
        }
    }

    let max_bytes = if owner.is_some() {
        2 * 1024 * 1024
    } else {
        8 * 1024 * 1024
    };
    let keep = owner.map(|_| u64::from(page).saturating_mul(limit) as usize);
    let per_repo = keep.map_or(SERVER_PER_PAGE, |count| count as u64);
    let mut rows = Vec::<Value>::new();
    let mut total = 0u64;
    let mut truncated = false;
    let mut repo_ids = Vec::with_capacity(repos.len());
    for (repo, expected_id) in &repos {
        let identity = ctx
            .client
            .repos()
            .check_read_scoped(&repo.owner, &repo.name, max_bytes)
            .await
            .map_err(multi_error)?;
        if expected_id.is_some_and(|id| id != identity.id) {
            return Err(AppError::Other(
                "repository identity changed during owner search".into(),
            ));
        }
        if repo_ids.contains(&identity.id) {
            return Err(AppError::Usage(
                "duplicate repository in --scope-repo scope".into(),
            ));
        }
        repo_ids.push(identity.id);
    }
    for ((repo, _), repo_id) in repos.iter().zip(&repo_ids) {
        match &query {
            MultiSearch::Code {
                query,
                git_ref,
                path,
                language,
                filename,
                refinements,
            } => {
                let allow_empty = owner.is_some() && git_ref.is_none();
                let result = ctx
                    .client
                    .ai()
                    .search_code_filtered_bounded(
                        &repo.owner,
                        &repo.name,
                        &ifg_client::CodeSearchQuery {
                            q: (*query).to_string(),
                            git_ref: git_ref.map(str::to_owned),
                            limit: Some(per_repo),
                            offset: None,
                            allow_empty,
                        },
                        &ifg_client::CodeSearchFilters {
                            path: *path,
                            language: *language,
                            filename: *filename,
                            extension: refinements.extension.as_deref(),
                            size: refinements.size.as_deref(),
                            location: refinements.location.as_deref(),
                            git_tree: true,
                        },
                        max_bytes,
                    )
                    .await
                    .map_err(multi_error)?;
                if !result.scope_guarded || result.repository_id != Some(*repo_id) {
                    return Err(AppError::Other("server did not confirm the scoped repository identity; retry or upgrade IronForge".into()));
                }
                let count = result.total.ok_or_else(|| {
                    AppError::Other("server did not report code search total".into())
                })?;
                let hits = result
                    .results
                    .as_array()
                    .ok_or_else(|| AppError::Other("invalid code search response".into()))?;
                if hits.len() as u64 != count.min(per_repo) {
                    return Err(AppError::Other(
                        "server returned an invalid or oversized code search page".into(),
                    ));
                }
                if result.empty_repository {
                    if allow_empty && result.commit_sha.is_none() && count == 0 {
                        continue;
                    }
                    return Err(AppError::Other("invalid empty repository response".into()));
                }
                let sha = result
                    .commit_sha
                    .filter(|sha| valid_sha(sha))
                    .ok_or_else(|| {
                        AppError::Other(
                            "server did not confirm the searched commit; upgrade IronForge".into(),
                        )
                    })?;
                total = total.checked_add(count).ok_or_else(invalid_search_total)?;
                truncated |= owner.is_none() && count > per_repo;
                let mut paths = std::collections::HashSet::new();
                for mut hit in hits.iter().cloned() {
                    if !hit["file_path"]
                        .as_str()
                        .is_some_and(|path| !path.is_empty() && paths.insert(path.to_owned()))
                    {
                        return Err(AppError::Other(
                            "missing or duplicate path in code search page".into(),
                        ));
                    }
                    if hit["repo_id"].as_i64() != Some(*repo_id) {
                        return Err(AppError::Other(
                            "repository identity changed during scoped search".into(),
                        ));
                    }
                    let object = hit
                        .as_object_mut()
                        .ok_or_else(|| AppError::Other("invalid code search hit".into()))?;
                    object.insert("repository".into(), Value::String(repo.to_string()));
                    object.insert("commit_sha".into(), Value::String(sha.clone()));
                    rows.push(hit);
                }
            }
            MultiSearch::Commits {
                query,
                git_ref,
                path,
                author,
                sort,
                order,
                refinements,
            } => {
                let args = CommitSearchQuery {
                    q: (*query).to_string(),
                    git_ref: git_ref.map(str::to_owned),
                    path: path.map(str::to_owned),
                    author: author.map(str::to_owned),
                    sort: sort.map(str::to_owned),
                    order: order.map(str::to_owned),
                    limit: Some(per_repo),
                    offset: None,
                    bounded: true,
                    allow_empty: owner.is_some() && git_ref.is_none(),
                    refinements: commit_refinements(refinements),
                };
                let result = ctx
                    .client
                    .search()
                    .commits_bounded(&repo.owner, &repo.name, &args, max_bytes)
                    .await
                    .map_err(multi_error)?;
                confirm_commit_filters(&result, &args)?;
                if result["scan_bounded"].as_bool() != Some(true) {
                    return Err(AppError::Other(
                        "server did not confirm the commit scan budget; upgrade IronForge".into(),
                    ));
                }
                if result["scope_guarded"].as_bool() != Some(true) {
                    return Err(AppError::Other(
                        "server did not confirm guarded scoped search; upgrade IronForge".into(),
                    ));
                }
                if result["repository_id"].as_i64() != Some(*repo_id) {
                    return Err(AppError::Other("server did not confirm the scoped repository identity; retry or upgrade IronForge".into()));
                }
                let count = result["total"]
                    .as_u64()
                    .ok_or_else(|| AppError::Other("invalid commit search total".into()))?;
                let hits = result["commits"]
                    .as_array()
                    .ok_or_else(|| AppError::Other("invalid commit search response".into()))?;
                if hits.len() as u64 != count.min(per_repo) {
                    return Err(AppError::Other(
                        "server returned an invalid or oversized commit search page".into(),
                    ));
                }
                let scan_truncated = result["truncated"].as_bool().ok_or_else(|| {
                    AppError::Other("missing commit search truncation status".into())
                })?;
                if owner.is_some() {
                    if scan_truncated {
                        return Err(AppError::Other(
                            "owner commit search exceeded the history scan budget; select a narrower path or ref".into(),
                        ));
                    }
                    if result["empty_repository"].as_bool() == Some(true) {
                        if args.allow_empty && result["commit_sha"] == "" && count == 0 {
                            continue;
                        }
                        return Err(AppError::Other("invalid empty repository response".into()));
                    }
                    if !result["commit_sha"].as_str().is_some_and(valid_sha)
                        || result["limit"].as_u64() != Some(per_repo)
                        || result["offset"].as_u64() != Some(0)
                    {
                        return Err(AppError::Other(
                            "invalid owner commit search response".into(),
                        ));
                    }
                }
                total = total.checked_add(count).ok_or_else(invalid_search_total)?;
                truncated |= owner.is_none() && (count > per_repo || scan_truncated);
                let mut hashes = std::collections::HashSet::new();
                for mut hit in hits.iter().cloned() {
                    if !hit["sha"].as_str().is_some_and(|sha| {
                        valid_sha(sha) && hashes.insert(sha.to_ascii_lowercase())
                    }) {
                        return Err(AppError::Other(
                            "invalid commit identity in search response".into(),
                        ));
                    }
                    hit.as_object_mut()
                        .ok_or_else(|| AppError::Other("invalid commit search hit".into()))?
                        .insert("repository".into(), Value::String(repo.to_string()));
                    if owner.is_some() && utc_commit_time(&hit["date"]).is_none() {
                        return Err(AppError::Other(
                            "invalid commit date in search response".into(),
                        ));
                    }
                    hit["repository_id"] = Value::from(*repo_id);
                    rows.push(hit);
                }
            }
        }
        if let Some(keep) = keep {
            // Each server page already contains its repository's top K. No
            // discarded row can enter the global top K after more repos merge.
            sort_multi_rows(&mut rows, &query);
            rows.truncate(keep);
        }
    }
    for ((repo, _), repo_id) in repos.iter().zip(&repo_ids) {
        let identity = ctx
            .client
            .repos()
            .check_read_scoped(&repo.owner, &repo.name, max_bytes)
            .await
            .map_err(multi_error)?;
        if identity.id != *repo_id {
            return Err(AppError::Other(
                "repository identity changed during scoped search".into(),
            ));
        }
    }
    if let (Some(name), Some(original)) = (owner, discovered) {
        let current = owner::repositories(&ctx, name).await?;
        if !owner::same_scope(&original, &current) {
            return Err(AppError::Other(
                "readable repository scope changed during owner search; retry the search".into(),
            ));
        }
    }
    if matches!(query, MultiSearch::Commits { .. })
        && rows
            .iter()
            .any(|row| utc_commit_time(&row["date"]).is_none())
    {
        return Err(AppError::Other(
            "invalid commit date in search response".into(),
        ));
    }
    sort_multi_rows(&mut rows, &query);
    let offset = (u64::from(page - 1) * limit) as usize;
    let items: Vec<_> = rows.into_iter().skip(offset).take(limit as usize).collect();
    let value = serde_json::json!({"results": items, "total": total, "page": page, "per_page": limit, "truncated": truncated});
    if cli.structured() {
        if cli.items {
            show(cli, &value["results"]);
        } else {
            show(cli, &value);
        }
    } else {
        output::print_json(&value);
    }
    Ok(())
}

fn valid_sha(sha: &str) -> bool {
    matches!(sha.len(), 40 | 64) && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn invalid_search_total() -> AppError {
    AppError::Other("invalid cross-repository search total".into())
}

fn sort_multi_rows(rows: &mut [Value], query: &MultiSearch<'_>) {
    let ascending = match query {
        MultiSearch::Commits { query, order, .. } => order.map_or_else(
            || query_orders_ascending(query),
            |value| value.eq_ignore_ascii_case("asc"),
        ),
        MultiSearch::Code { .. } => false,
    };
    fn key<'a>(value: &'a Value, field: &str) -> &'a str {
        value[field].as_str().unwrap_or("")
    }
    rows.sort_by(|a, b| match query {
        MultiSearch::Code { .. } => (key(a, "repository"), key(a, "file_path"))
            .cmp(&(key(b, "repository"), key(b, "file_path"))),
        MultiSearch::Commits { .. } => {
            let cmp = utc_commit_time(&a["date"]).cmp(&utc_commit_time(&b["date"]));
            let cmp = if ascending { cmp } else { cmp.reverse() };
            cmp.then_with(|| {
                (key(a, "repository"), key(a, "sha")).cmp(&(key(b, "repository"), key(b, "sha")))
            })
        }
    });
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
    refinements: &CodeSearchRefinements,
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
        extension: refinements.extension.as_deref(),
        size: refinements.size.as_deref(),
        location: refinements.location.as_deref(),
    };
    let query_args = ifg_client::CodeSearchQuery {
        q: query.to_string(),
        git_ref: git_ref.map(str::to_string),
        limit: Some(limit),
        offset: None,
        ..Default::default()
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
        let file = hit["line"]
            .as_u64()
            .map_or_else(|| file.to_owned(), |line| format!("{file}:{line}"));
        match hit["language"].as_str() {
            Some(language) => output::line!("## {} ({language})", output::sanitize(&file)),
            None => output::line!("## {}", output::sanitize(&file)),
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
    refinements: &CommitSearchRefinements,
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
        bounded: false,
        allow_empty: false,
        refinements: commit_refinements(refinements),
    };
    let page = ctx
        .client
        .search()
        .commits(&repo.owner, &repo.name, &query_args)
        .await?;
    confirm_commit_filters(&page, &query_args)?;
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
    use super::{join_qualifier, multi_error, truncate, utc_commit_time};

    #[test]
    fn scoped_commit_times_sort_before_and_after_epoch() {
        let old = serde_json::json!("1969-12-31T23:59:59+00:00");
        let new = serde_json::json!("1970-01-01T00:00:00Z");
        assert!(utc_commit_time(&old) < utc_commit_time(&new));
        assert!(utc_commit_time(&serde_json::json!("2026-01-01T00:00:00+02:00")).is_none());
    }

    #[test]
    fn scoped_errors_keep_known_auth_codes_without_leaking_messages() {
        let error = multi_error(ifg_client::Error::Api {
            status: 400,
            code: Some("FORBIDDEN".into()),
            message: "private path".into(),
            request_id: None,
            reason: None,
            hint: None,
            details: None,
        });
        assert_eq!(error.exit_code(), 4);
        assert_eq!(error.json_report()["error"]["kind"], "auth");
        assert!(!error.to_string().contains("private path"));
        let error = multi_error(ifg_client::Error::Api {
            status: 400,
            code: None,
            message: "Git search exceeds 32 MiB; narrow the file filters".into(),
            request_id: None,
            reason: None,
            hint: None,
            details: None,
        });
        assert!(error.to_string().contains("32 MiB"));
    }

    #[test]
    fn incomplete_history_diagnostic_is_stable_and_redacted() {
        let error = multi_error(ifg_client::Error::Api {
            status: 409,
            code: Some("SCOPED_HISTORY_INCOMPLETE".to_owned()),
            message: "sensitive commit data".to_owned(),
            request_id: None,
            reason: None,
            hint: None,
            details: None,
        });
        let report = error.json_report();
        assert_eq!(report["error"]["kind"], "conflict");
        assert_eq!(report["error"]["http_status"], 409);
        assert_eq!(
            report["error"]["message"],
            "API error (HTTP 409): cross-repository commit history could not be read completely"
        );
    }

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
