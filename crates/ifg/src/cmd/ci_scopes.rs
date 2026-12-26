use ifg_client::{CiRepositoryScope, Client};

use crate::cli::CiRepositoryScopeArgs;
use crate::error::AppError;

pub(super) fn repository_scope(
    org: Option<&str>,
    args: &CiRepositoryScopeArgs,
) -> Result<Option<CiRepositoryScope>, AppError> {
    let mut repository_ids = args.repository_id.clone();
    repository_ids.sort_unstable();
    repository_ids.dedup();
    if repository_ids.len() > 1000 {
        return Err(AppError::Usage(
            "select at most 1000 distinct repository IDs".into(),
        ));
    }
    match (org, args.visibility.as_deref(), repository_ids.is_empty()) {
        (None, None, true) => Ok(None),
        (None, _, _) => Err(AppError::Usage(
            "--visibility and --repository-id require --org".into(),
        )),
        (Some(_), Some("all"), true) => Ok(Some(CiRepositoryScope::All)),
        (Some(_), Some("private"), true) => Ok(Some(CiRepositoryScope::Private)),
        (Some(_), Some("selected"), false) => {
            Ok(Some(CiRepositoryScope::Selected { repository_ids }))
        }
        (Some(_), Some("selected"), true) => Err(AppError::Usage(
            "--visibility selected requires at least one --repository-id".into(),
        )),
        (Some(_), Some(_), false) => Err(AppError::Usage(
            "--repository-id requires --visibility selected".into(),
        )),
        _ => Err(AppError::Usage(
            "organization writes require --visibility all, private, or selected".into(),
        )),
    }
}

pub(super) fn validate_target(
    org: Option<&str>,
    repo: Option<&str>,
    environment: Option<&str>,
) -> Result<(), AppError> {
    if let Some(org) = org {
        if repo.is_some() || environment.is_some() {
            return Err(AppError::Usage(
                "--org conflicts with -R and --environment".into(),
            ));
        }
        if org.is_empty()
            || org.len() > 39
            || !org
                .chars()
                .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-'))
        {
            return Err(AppError::Usage(
                "--org requires a valid organization name".into(),
            ));
        }
    }
    Ok(())
}

pub(super) async fn require_support(
    client: &Client,
    org: Option<&str>,
    repo: Option<&crate::context::RepoContext>,
) -> Result<(), AppError> {
    let capabilities = match (org, repo) {
        (Some(org), None) => client.orgs().get_raw(org).await,
        (None, Some(repo)) => client.repos().get_raw(&repo.owner, &repo.name).await,
        _ => return Err(AppError::Usage("choose one CI configuration target".into())),
    }
    .map_err(|error| {
        super::map_unavailable(error, "scoped CI configuration", "CI configuration target")
    })?;
    if capabilities["supports_ci_scopes"] != true {
        return Err(AppError::NotFound(
            "the server does not advertise scoped CI configuration; upgrade IronForge".into(),
        ));
    }
    Ok(())
}
