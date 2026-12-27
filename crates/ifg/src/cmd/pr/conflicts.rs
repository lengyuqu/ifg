use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use futures_util::{stream, StreamExt};
use serde_json::{json, Value};

use crate::cmd::CommandContext;
use crate::context::RepoContext;
use crate::error::AppError;

const CONCURRENCY: usize = 4;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(12);
const BATCH_TIMEOUT: Duration = Duration::from_secs(25);

#[derive(Clone, Eq, Ord, PartialEq, PartialOrd)]
struct PullKey {
    owner: String,
    repo: String,
    number: i64,
}

impl PullKey {
    fn from_item(item: &Value, scope: Option<&RepoContext>) -> Option<Self> {
        let (owner, repo) = match scope {
            Some(repo) => (repo.owner.as_str(), repo.name.as_str()),
            None => (item["owner"].as_str()?, item["repo"].as_str()?),
        };
        let number = item["number"].as_i64()?;
        (number > 0 && !owner.is_empty() && !repo.is_empty()).then(|| Self {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            number,
        })
    }
}

fn unavailable(reason: &str) -> Value {
    json!({"state":"unavailable", "reason":reason, "strategy":null, "checks":"undetermined"})
}

fn summarize(report: &Value, number: i64) -> Value {
    let Some(strategy @ ("merge" | "squash" | "rebase")) = report["strategy"].as_str() else {
        return unavailable("INVALID_READINESS_RESPONSE");
    };
    if report["number"].as_i64() != Some(number) {
        return unavailable("INVALID_READINESS_RESPONSE");
    }
    let merge = &report["merge"];
    let (state, reason) = match merge["state"].as_str() {
        Some("clean" | "conflicts") if strategy == "rebase" => {
            ("undetermined", json!("REBASE_REPLAY_NOT_SIMULATED"))
        }
        Some(state @ ("clean" | "conflicts" | "unavailable")) => (state, merge["reason"].clone()),
        Some("unsupported") => ("undetermined", merge["reason"].clone()),
        _ => return unavailable("INVALID_READINESS_RESPONSE"),
    };
    let gates = report["gates"].as_array();
    let check_gate =
        gates.and_then(|gates| gates.iter().find(|gate| gate["gate"] == "status_checks"));
    let mut checks = match check_gate.and_then(|gate| gate["result"].as_str()) {
        Some("PASS") => "passed",
        Some("FAIL") => "not_passed",
        Some("NOT_APPLICABLE") => "not_required",
        Some("WARN") if report["required_checks"]["source"] == "none" => "not_required",
        None if report["branch_protection"]["protected"] == false => "not_required",
        _ => "undetermined",
    };
    let mut checks_reason = check_gate.and_then(|gate| gate["code"].as_str());
    if checks != "not_required"
        && gates.is_some_and(|gates| {
            gates
                .iter()
                .any(|gate| gate["code"] == "HEAD_SHA_STALE" && gate["result"] == "FAIL")
        })
    {
        checks = "undetermined";
        checks_reason = Some("HEAD_SHA_STALE");
    }
    json!({
        "state": state,
        "reason": reason,
        "strategy": strategy,
        "tree_state": merge["state"],
        "checks": checks,
        "checks_reason": checks_reason,
    })
}

async fn fetch(client: &ifg_client::Client, key: &PullKey) -> Value {
    let pulls = client.pulls(&key.owner, &key.repo);
    // Omitting the strategy lets the target repository resolve its live default.
    match tokio::time::timeout(
        REQUEST_TIMEOUT,
        pulls.merge_readiness_raw(key.number, None, None),
    )
    .await
    {
        Ok(Ok(report)) => summarize(&report, key.number),
        Ok(Err(error)) => match error.status() {
            Some(401 | 403) => unavailable("READINESS_FORBIDDEN"),
            Some(404 | 405) => unavailable("READINESS_NOT_FOUND"),
            _ => unavailable("READINESS_REQUEST_FAILED"),
        },
        Err(_) => unavailable("READINESS_TIMEOUT"),
    }
}

pub(in crate::cmd) async fn enrich<'a>(
    ctx: &CommandContext,
    scope: Option<&RepoContext>,
    groups: impl IntoIterator<Item = &'a mut [Value]>,
) -> bool {
    let groups: Vec<_> = groups.into_iter().collect();
    let keys: BTreeSet<_> = groups
        .iter()
        .flat_map(|group| {
            group
                .iter()
                .filter_map(|item| PullKey::from_item(item, scope))
        })
        .collect();
    let mut reports = BTreeMap::new();
    let client = ctx.client.clone().without_retries();
    let _ = tokio::time::timeout(BATCH_TIMEOUT, async {
        let client = &client;
        let mut pending = stream::iter(keys)
            .map(|key| async move {
                let report = fetch(client, &key).await;
                (key, report)
            })
            .buffer_unordered(CONCURRENCY);
        while let Some((key, report)) = pending.next().await {
            reports.insert(key, report);
        }
    })
    .await;

    let mut complete = true;
    for item in groups.into_iter().flatten() {
        let report = match PullKey::from_item(item, scope) {
            Some(key) => reports
                .get(&key)
                .cloned()
                .unwrap_or_else(|| unavailable("READINESS_BATCH_TIMEOUT")),
            None => unavailable("INVALID_PULL_IDENTITY"),
        };
        complete &= matches!(report["state"].as_str(), Some("clean" | "conflicts"))
            && report["checks"] != "undetermined";
        if let Some(object) = item.as_object_mut() {
            object.insert("conflict_status".into(), report);
        }
    }
    complete
}

pub(in crate::cmd) fn suffix(item: &Value) -> String {
    let report = &item["conflict_status"];
    let tree = match report["state"].as_str() {
        Some("clean") => "no conflicts",
        Some("conflicts") => "conflicts",
        Some("undetermined") => "conflicts undetermined",
        Some("unavailable") => "conflict status unavailable",
        _ => return String::new(),
    };
    let reason = match report["reason"].as_str() {
        Some(reason) if !matches!(tree, "no conflicts" | "conflicts") => {
            format!(" ({})", crate::output::sanitize(reason))
        }
        _ => String::new(),
    };
    let checks = match report["checks"].as_str() {
        Some("not_passed") => "; required checks not passed",
        Some("undetermined") => "; required checks undetermined",
        _ => "",
    };
    format!("  [{tree}{reason}{checks}]")
}

pub(in crate::cmd) fn finish(complete: Option<bool>) -> Result<(), AppError> {
    if complete == Some(false) {
        return Err(AppError::Other(
            "conflict status is incomplete; see the per-PR results".into(),
        ));
    }
    Ok(())
}
