use ifg_client::{MergeStrategy, Pulls};
use serde_json::Value;

use crate::cli::Cli;
use crate::context::RepoContext;
use crate::error::AppError;

pub(super) struct Options<'a> {
    pub expected_head: &'a str,
    pub rebase: bool,
    pub maintainer_edit: bool,
    pub dry_run: bool,
}

pub(super) async fn run(
    pulls: &Pulls<'_>,
    cli: &Cli,
    repo: &RepoContext,
    number: i64,
    options: Options<'_>,
) -> Result<(), AppError> {
    let Options {
        expected_head,
        rebase,
        maintainer_edit,
        dry_run,
    } = options;
    let value = if rebase {
        rebase_branch(pulls, number, expected_head, dry_run, maintainer_edit).await
    } else {
        pulls
            .update_branch_raw(number, expected_head, dry_run)
            .await
            .map_err(AppError::from)
    }
    .inspect_err(|error| {
        if !cli.structured() {
            match error.reason() {
                Some("REF_ADVANCED" | "BASE_REF_ADVANCED") => {
                    eprintln!("rerun 'ifg pr readiness {number}' to read the current tips")
                }
                Some("MERGE_CONFLICTS") if !rebase => {
                    eprintln!("run 'ifg pr readiness {number}' to see the conflicting files")
                }
                _ => {}
            }
        }
    })?;
    if cli.structured() {
        super::show_value(cli, &value);
    } else {
        super::print_update_branch(repo, number, &value);
    }
    Ok(())
}

async fn rebase_branch(
    pulls: &Pulls<'_>,
    number: i64,
    expected_head: &str,
    dry_run: bool,
    maintainer_edit: bool,
) -> Result<Value, AppError> {
    let pr = pulls.get_raw(number).await?;
    if pr["supports_update_branch_rebase"] != true {
        return Err(AppError::Other("server does not support rebasing a PR source branch; upgrade IronForge to use --rebase".into()));
    }
    if maintainer_edit {
        check_maintainer_edit_capability(&pr)?;
    }
    let readiness = pulls
        .merge_readiness_raw(number, Some(MergeStrategy::Rebase), None)
        .await?;
    let base = readiness["base"]["sha"]
        .as_str()
        .filter(|sha| sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| {
            AppError::Other("could not confirm the current base commit for rebase".into())
        })?;
    let outcome = if maintainer_edit {
        pulls
            .rebase_with_maintainer_edit_raw(number, expected_head, base, dry_run)
            .await?
    } else {
        pulls
            .rebase_branch_raw(number, expected_head, base, dry_run)
            .await?
    };
    if outcome["strategy"] != "rebase"
        || outcome["dry_run"].as_bool() != Some(dry_run)
        || outcome["head_sha_before"].as_str() != Some(expected_head)
        || outcome["base_sha"].as_str() != Some(base)
        || (maintainer_edit && outcome["maintainer_edit"].as_bool() != Some(true))
    {
        return Err(AppError::Other(
            "server did not confirm the pinned rebase result; inspect the source branch before retrying".into(),
        ));
    }
    Ok(outcome)
}

fn check_maintainer_edit_capability(pr: &Value) -> Result<(), AppError> {
    if pr["supports_fork_maintainer_edit"] != true {
        return Err(AppError::Other(
            "server does not advertise fork maintainer editing; upgrade IronForge".into(),
        ));
    }
    Ok(())
}

pub(super) async fn set_maintainer_edit(
    pulls: &Pulls<'_>,
    cli: &Cli,
    number: i64,
    enabled: bool,
) -> Result<(), AppError> {
    let pr = pulls.get_raw(number).await?;
    check_maintainer_edit_capability(&pr)?;
    let version = pr["maintainer_edit_version"].as_i64().ok_or_else(|| {
        AppError::Other("server did not provide a version for maintainer editing".into())
    })?;
    let outcome = pulls
        .set_maintainer_edit_raw(number, enabled, version)
        .await?;
    if outcome["maintainer_can_modify"].as_bool() != Some(enabled)
        || outcome["maintainer_edit_version"].as_i64().is_none()
    {
        return Err(AppError::Other(
            "server did not confirm the fork editing setting; inspect the pull request".into(),
        ));
    }
    if cli.structured() {
        super::show_value(cli, &outcome);
    } else {
        crate::output::line!(
            "PR #{number} maintainer editing {}",
            if enabled { "enabled" } else { "disabled" }
        );
    }
    Ok(())
}
