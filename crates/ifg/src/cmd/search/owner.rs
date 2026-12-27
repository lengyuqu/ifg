use std::collections::{BTreeMap, HashSet};

use crate::context::{resolve_repo, RepoContext};

use super::{has_qualifier, multi_error, AppError, CommandContext, MultiSearch, SERVER_PER_PAGE};

pub(super) const MAX_REPOSITORIES: u64 = 128;
pub(super) const RESULT_WINDOW: u64 = 100;
const MAX_LIST_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

pub(super) fn validate(owner: &str, query: &MultiSearch<'_>) -> Result<(), AppError> {
    if owner.is_empty()
        || !owner
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '-' | '_'))
    {
        return Err(AppError::Usage(
            "--owner requires one IronForge username or organization name".into(),
        ));
    }
    if let MultiSearch::Commits { query, .. } = query {
        if ["repo", "repository", "owner", "org"]
            .iter()
            .any(|qualifier| has_qualifier(query, qualifier))
        {
            return Err(AppError::Usage(
                "--owner conflicts with repository and owner qualifiers in the commit query".into(),
            ));
        }
    }
    Ok(())
}

pub(super) async fn repositories(
    ctx: &CommandContext,
    owner: &str,
) -> Result<BTreeMap<i64, RepoContext>, AppError> {
    let invalid_page =
        || AppError::Other("server returned an inconsistent owner repository page".into());
    let mut repos = BTreeMap::new();
    let mut names = HashSet::new();
    let mut expected_total = None;
    let pages = MAX_REPOSITORIES.div_ceil(SERVER_PER_PAGE);
    for page in 1..=pages {
        let raw = ctx
            .client
            .search()
            .owner_repositories_page(owner, page, SERVER_PER_PAGE, MAX_LIST_RESPONSE_BYTES)
            .await
            .map_err(multi_error)?;
        if !raw["applied_filters"]
            .as_array()
            .is_some_and(|filters| filters.iter().any(|filter| filter == "owner"))
        {
            return Err(AppError::Other(
                "server did not confirm owner repository discovery; upgrade IronForge".into(),
            ));
        }
        let total = raw["total"].as_u64().ok_or_else(invalid_page)?;
        if total > MAX_REPOSITORIES {
            return Err(AppError::Usage(format!(
                "owner search is limited to {MAX_REPOSITORIES} readable repositories; select repositories with --scope-repo"
            )));
        }
        if raw["page"].as_u64() != Some(page)
            || raw["per_page"].as_u64() != Some(SERVER_PER_PAGE)
            || expected_total.is_some_and(|previous| previous != total)
        {
            return Err(invalid_page());
        }
        let rows = raw["results"].as_array().ok_or_else(invalid_page)?;
        if rows.len() as u64
            != total
                .saturating_sub(repos.len() as u64)
                .min(SERVER_PER_PAGE)
        {
            return Err(invalid_page());
        }
        for row in rows {
            let id = row["id"]
                .as_i64()
                .filter(|id| *id > 0)
                .ok_or_else(invalid_page)?;
            let namespace = row["repo_owner"]
                .as_str()
                .filter(|namespace| namespace.eq_ignore_ascii_case(owner))
                .ok_or_else(invalid_page)?;
            let name = row["repo_name"].as_str().ok_or_else(invalid_page)?;
            let repo = resolve_repo(Some(&format!("{namespace}/{name}")), &ctx.host)
                .map_err(|_| invalid_page())?;
            if row["result_type"] != "repo"
                || !names.insert(repo.to_string().to_ascii_lowercase())
                || repos.insert(id, repo).is_some()
            {
                return Err(invalid_page());
            }
        }
        if repos.len() as u64 == total {
            return Ok(repos);
        }
        expected_total = Some(total);
    }
    Err(invalid_page())
}

pub(super) fn same_scope(
    original: &BTreeMap<i64, RepoContext>,
    current: &BTreeMap<i64, RepoContext>,
) -> bool {
    original.len() == current.len()
        && original.iter().all(|(id, repo)| {
            current
                .get(id)
                .is_some_and(|now| now.owner == repo.owner && now.name == repo.name)
        })
}
