//! Preflight and report guarded release reference changes.

use ifg_client::{Release, Releases, UpdateReleaseOptions};
use serde_json::Value;

use crate::{context::RepoContext, error::AppError};

pub(super) async fn require_support(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    flag: &str,
) -> Result<(), AppError> {
    let info = ctx.client.repos().get_raw(&repo.owner, &repo.name).await?;
    if info["supports_release_ref_changes"] != true {
        return Err(AppError::Other(format!(
            "this server does not advertise guarded release reference changes; upgrade IronForge before using {flag}"
        )));
    }
    Ok(())
}

fn full_sha(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn validate_snapshot(expected: &Value, release: &Release) -> Result<(), AppError> {
    let valid_tag = expected.get("tag").is_some_and(|tag| {
        tag.is_null()
            || ["object_sha", "commit_sha"]
                .iter()
                .all(|key| tag[*key].as_str().is_some_and(full_sha))
    });
    if expected["repo_id"] != release.repo_id
        || expected["release_id"] != release.id
        || expected["tag_name"] != release.tag_name
        || expected["target_commitish"] != release.target_commitish
        || expected["is_draft"] != release.is_draft
        || !valid_tag
    {
        return Err(AppError::Other(
            "release changed or the server returned an invalid reference preview; inspect the release before trying again".into(),
        ));
    }
    Ok(())
}

pub(super) async fn edit_target(
    releases: &Releases<'_>,
    release: &Release,
    target: &str,
    options: &UpdateReleaseOptions,
) -> Result<Value, AppError> {
    let preview = releases.preview_target_raw(release.id, target).await?;
    let expected = &preview["expected"];
    validate_snapshot(expected, release)?;
    let commit = preview["commit_sha"]
        .as_str()
        .filter(|sha| full_sha(sha))
        .ok_or_else(|| AppError::Other("target preview did not include a full commit ID".into()))?;
    let value = releases
        .edit_target_raw(release.id, target, commit, expected, options)
        .await?;
    if value["id"] != release.id
        || value["repo_id"] != release.repo_id
        || value["tag_name"] != release.tag_name
        || value["target_commitish"] != commit
    {
        return Err(AppError::Other(
            "server did not confirm the intended release target; inspect the release before trying again".into(),
        ));
    }
    Ok(value)
}
