use serde_json::Value;

use crate::cli::Cli;
use crate::cmd::CommandContext;
use crate::context::RepoContext;
use crate::error::AppError;
use crate::output;

pub(super) async fn run(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    target: &str,
    id: i64,
    reason: &str,
    yes: bool,
) -> Result<(), AppError> {
    let reason = reason.trim();
    if reason.is_empty() {
        return Err(AppError::Usage("dismissal reason must not be empty".into()));
    }
    let number = super::resolve::resolve_number(ctx, repo, Some(target)).await?;
    let pulls = ctx.client.pulls(&repo.owner, &repo.name);
    let review = pulls.get_review_raw(number, id).await?;
    let reviewer_id = review["reviewer_id"]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or_else(|| AppError::Other("review response lacks reviewer identity".into()))?;
    let pr_id = review["pr_id"].as_i64().filter(|id| *id > 0);
    let repo_id = review["repo_id"].as_i64().filter(|id| *id > 0);
    if review["id"] != id || pr_id.is_none() || repo_id.is_none() {
        return Err(AppError::Other(
            "review response does not identify the requested review".into(),
        ));
    }
    let verdict = match review["action"].as_str() {
        Some("approve") => "approval",
        Some("request_changes") => "request for changes",
        _ => {
            return Err(AppError::Usage(
                "only approvals and requests for changes can be dismissed".into(),
            ))
        }
    };
    if !yes
        && !super::super::confirm(&format!(
            "Dismiss {verdict} #{id} by user {reviewer_id} on {repo}#{number}?"
        ))?
    {
        output::line!("Aborted.");
        return Ok(());
    }
    let result = pulls.dismiss_review_raw(number, id, reason).await?;
    if result["action"] != "dismiss"
        || result["pr_id"].as_i64() != pr_id
        || result["repo_id"].as_i64() != repo_id
        || result["body"] != reason
        || !result["id"]
            .as_i64()
            .is_some_and(|dismissal| dismissal > 0 && dismissal != id)
    {
        return Err(AppError::Other(format!(
            "dismissal of review #{id} was not confirmed. Inspect the PR timeline before retrying"
        )));
    }
    if cli.structured() {
        super::show_value(cli, &result);
    } else {
        output::line!("Recorded dismissal of review #{id} on {repo}#{number}.");
    }
    if verdict == "approval" {
        verify_approval_gate(&pulls, number, &review, reviewer_id).await?;
    }
    Ok(())
}

async fn verify_approval_gate(
    pulls: &ifg_client::Pulls<'_>,
    number: i64,
    review: &Value,
    reviewer_id: i64,
) -> Result<(), AppError> {
    let id = &review["id"];
    let unverified = || {
        AppError::Other(format!(
        "dismissal of review #{id} was recorded, but the required approvals could not be verified; inspect `ifg pr readiness {number}`"
    ))
    };
    let report = pulls
        .merge_readiness_raw(number, None, None)
        .await
        .map_err(|_| unverified())?;
    if report["branch_protection"]["protected"] == false {
        return Ok(());
    }
    let gate = report["gates"]
        .as_array()
        .and_then(|gates| gates.iter().find(|gate| gate["gate"] == "reviews"))
        .ok_or_else(unverified)?;
    if gate["result"] == "NOT_APPLICABLE" {
        return Ok(());
    }
    let observed = &gate["observed"];
    let approvers = observed["approved_by"].as_array().ok_or_else(unverified)?;
    if observed["for_commit"] != review["commit_id"]
        || !approvers.iter().any(|approver| approver == reviewer_id)
    {
        return Ok(());
    }
    // Another approval from the same reviewer can legitimately still count
    // when the dismissed decision is historical.
    let reviews = pulls.reviews_raw(number).await.map_err(|_| unverified())?;
    let newest = reviews
        .as_array()
        .and_then(|reviews| {
            reviews.iter().rev().find(|review| {
                review["reviewer_id"] == reviewer_id
                    && matches!(
                        review["action"].as_str(),
                        Some("approve" | "request_changes")
                    )
            })
        })
        .ok_or_else(unverified)?;
    if newest["id"] == *id {
        return Err(AppError::Other(format!(
            "dismissal of review #{id} was recorded, but IronForge still counts the approval toward the merge requirement"
        )));
    }
    Ok(())
}
