//! Preflight and report guarded release reference changes.

use ifg_client::{Release, Releases, UpdateReleaseOptions};
use serde_json::Value;

use crate::{cli::Cli, context::RepoContext, error::AppError, output};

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

pub(super) fn print_result(cli: &Cli, value: &Value) {
    match &cli.template {
        Some(template) => output::print_template(std::slice::from_ref(value), template),
        None => output::print_json(value),
    }
}

pub(super) async fn cleanup(
    cli: &Cli,
    repo: &RepoContext,
    releases: &Releases<'_>,
    release: &Release,
    yes: bool,
) -> Result<(), AppError> {
    let expected = releases.preview_cleanup_raw(release.id).await?;
    validate_snapshot(&expected, release)?;
    let tag = output::sanitize(&release.tag_name);
    let object = expected["tag"]["object_sha"].as_str();
    if !yes {
        let impact = match object {
            Some(sha) => {
                format!("Also delete Git tag {tag} at {sha} after the release is deleted.")
            }
            None => format!("Git tag {tag} is absent, so there is no tag to delete."),
        };
        let question = format!(
            "Delete release {tag} (ID {}) from {repo}? {impact}",
            release.id
        );
        if !super::confirm(&question)? {
            output::line!("Aborted.");
            return Ok(());
        }
    }
    let value = match releases.delete_and_cleanup_raw(release.id, &expected).await {
        Ok(value) => value,
        Err(error) => {
            if error.status().is_none_or(|status| status >= 500) {
                eprintln!("Release and tag outcomes are unconfirmed. Inspect release ID {} and the Git tag before taking further action.", release.id);
            }
            return Err(error.into());
        }
    };
    if value["release_deleted"] != true
        || value["release_id"] != release.id
        || value["tag_name"] != release.tag_name
        || value.get("expected_tag_object_sha") != Some(&expected["tag"]["object_sha"])
    {
        return Err(AppError::Other(format!(
            "server did not confirm release ID {} and its tag outcome; inspect both before taking further action",
            release.id
        )));
    }
    let status = value["tag_status"].as_str().unwrap_or("unconfirmed");
    if cli.structured() {
        print_result(cli, &value);
    } else {
        output::line!("Deleted release {}.", tag);
        match (status, object) {
            ("deleted", Some(sha)) => output::line!("Deleted Git tag {} at {}.", tag, sha),
            ("absent", None) => output::line!("Git tag {} was already absent.", tag),
            _ => {}
        }
    }
    match (status, object) {
        ("deleted", Some(_)) | ("absent", None) => Ok(()),
        _ => {
            let hint = value["hint"]
                .as_str()
                .unwrap_or("Inspect the Git tag and its object ID before any further action.");
            eprintln!(
                "Release ID {} was deleted. Git tag {} cleanup status is {}. {}",
                release.id,
                tag,
                output::sanitize(status),
                output::sanitize(hint)
            );
            let code = match status {
                "forbidden" => crate::error::EXIT_AUTH,
                _ => crate::error::EXIT_GENERAL,
            };
            Err(AppError::Exit(code))
        }
    }
}
