use super::resolve_milestone_filter;
use crate::cmd::CommandContext;
use crate::context::RepoContext;
use crate::error::AppError;
use crate::web;

pub(super) async fn open(
    ctx: &CommandContext,
    repo: &RepoContext,
    state: Option<&str>,
    label: Option<&str>,
    assignee: Option<&str>,
    milestone: &Option<String>,
    search: Option<&str>,
) -> Result<(), AppError> {
    web::validate_list_state(state, &["open", "closed", "all"])?;
    let label = single_label(label)?;
    let assignee = match assignee {
        Some(raw) => Some(crate::cmd::resolve_username(ctx, raw).await?),
        None => None,
    };
    let milestone = resolve_milestone_filter(ctx, repo, milestone).await?;
    let label_id = match label {
        Some(name) => Some(
            ctx.client
                .labels(&repo.owner, &repo.name)
                .list()
                .collect()
                .await?
                .into_iter()
                .find(|label| label.name == name)
                .ok_or_else(|| AppError::Usage(format!("no label {name:?} in {repo}")))?
                .id
                .to_string(),
        ),
        None => None,
    };
    let url = format!("{}/issues", web::repo_url(&ctx.host.url, repo));
    let pairs = [
        ("state", state),
        ("q", search),
        ("label_id", label_id.as_deref()),
        ("assignee", assignee.as_deref()),
        ("milestone", milestone.as_deref()),
    ];
    web::open_with_query(
        url,
        pairs
            .into_iter()
            .filter_map(|(key, value)| value.map(|value| (key, value))),
    )
}

fn single_label(label: Option<&str>) -> Result<Option<&str>, AppError> {
    let mut labels = label
        .into_iter()
        .flat_map(|raw| raw.split(','))
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let first = labels.next();
    if labels.any(|name| Some(name) != first) {
        return Err(AppError::Usage(
            "--web supports filtering the issue list by a single label".into(),
        ));
    }
    Ok(first)
}
