//! Collect a confirmed repository query before rendering any output.

use std::collections::HashSet;
use std::time::Duration;

use serde_json::Value;

use super::CommandContext;
use crate::{context::RepoContext, error::AppError};

pub(super) async fn collect(
    ctx: &CommandContext,
    repo: &RepoContext,
    pulls: bool,
    limit: u64,
    filters: &[(&str, &str)],
) -> Result<Vec<Value>, AppError> {
    tokio::time::timeout(
        Duration::from_secs(60),
        collect_pages(ctx, repo, pulls, limit, filters),
    )
    .await
    .map_err(|_| AppError::Other("advanced list query exceeded its time budget".into()))?
}

async fn collect_pages(
    ctx: &CommandContext,
    repo: &RepoContext,
    pulls: bool,
    limit: u64,
    filters: &[(&str, &str)],
) -> Result<Vec<Value>, AppError> {
    let per_page = limit.clamp(1, 100);
    let request = |page| {
        ctx.client.advanced_item_list_page(
            (&repo.owner, &repo.name),
            pulls,
            filters,
            page,
            per_page,
        )
    };
    let mut items = Vec::new();
    let mut ids = HashSet::new();
    let mut pages: Vec<Value> = Vec::new();
    let mut page_no = 1u64;
    loop {
        let page = request(page_no).await.map_err(list_error)?;
        if !page["applied_filters"]
            .as_array()
            .is_some_and(|items| items.iter().any(|name| name == "advanced_query_v1"))
        {
            return Err(AppError::Other(
                "server did not confirm the advanced query; upgrade IronForge to use --query or --mention".into(),
            ));
        }
        let meta = &page["pagination"];
        let total = meta["total"].as_u64().ok_or_else(invalid_page)?;
        let data = page["data"].as_array().ok_or_else(invalid_page)?;
        let repo_id = page["repository_id"]
            .as_i64()
            .filter(|id| *id > 0)
            .ok_or_else(invalid_page)?;
        let available = total.saturating_sub((page_no - 1) * per_page);
        let has_next = available > per_page;
        if meta["page"].as_u64() != Some(page_no)
            || meta["per_page"].as_u64() != Some(per_page)
            || meta["has_next"].as_bool() != Some(has_next)
            || data.len() as u64 != available.min(per_page)
            || pages.first().is_some_and(|first| {
                first["repository_id"] != repo_id || first["pagination"]["total"] != total
            })
        {
            return Err(invalid_page());
        }
        for row in data {
            if row["repo_id"] != repo_id
                || !row["id"]
                    .as_i64()
                    .is_some_and(|id| id > 0 && ids.insert(id))
            {
                return Err(invalid_page());
            }
        }
        items.extend(data.iter().cloned());
        pages.push(page);
        if !has_next || items.len() as u64 >= limit {
            break;
        }
        page_no += 1;
    }

    for (index, prior) in pages.into_iter().enumerate() {
        if request(index as u64 + 1).await.map_err(list_error)? != prior {
            return Err(AppError::Other(
                "advanced list changed during recheck; retry the whole list".into(),
            ));
        }
    }
    items.truncate(limit as usize);
    Ok(items)
}

fn invalid_page() -> AppError {
    AppError::Other("invalid or changed advanced list page; retry the whole list".into())
}

fn list_error(error: ifg_client::Error) -> AppError {
    match error {
        ifg_client::Error::Decode { .. } => {
            AppError::Other("invalid advanced list JSON response".into())
        }
        error => error.into(),
    }
}
