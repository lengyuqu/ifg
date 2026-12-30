//! A dispatch receipt proves creation, not permanent task ownership.
//! Only accept a different owner after a complete, repository-scoped read
//! of the task's takeover chain. Never reassign a task during replay.
use std::collections::BTreeSet;

use ifg_client::collab_segment;
use serde_json::Value;

use super::super::input::{object_id, Repository};
use super::super::remote::{cursor, Remote};
use super::Failure;

pub(super) async fn verify(
    remote: &Remote<'_>,
    repo: &Repository,
    task: &Value,
    expected: &str,
    current: &str,
) -> Result<(), Failure> {
    let id = task["id"].as_str().ok_or(Failure::Mismatch)?;
    let version = task["version"].as_u64().ok_or(Failure::Mismatch)?;
    let base = format!("tasks/{}/takeovers?limit=100", collab_segment(id));
    let mut path = base.clone();
    let mut seen = BTreeSet::new();
    let mut owner = expected.to_owned();
    let mut previous = 1;
    for _ in 0..32 {
        let page = remote.get(repo, &path).await?;
        let rows = page["items"]
            .as_array()
            .filter(|v| !v.is_empty() && v.len() <= 100)
            .ok_or(Failure::Mismatch)?;
        for row in rows {
            let from = row["previous_task_version"]
                .as_u64()
                .ok_or(Failure::Mismatch)?;
            let to = row["new_task_version"].as_u64().ok_or(Failure::Mismatch)?;
            let next = row["to_session_id"]
                .as_str()
                .filter(|s| object_id(s))
                .ok_or(Failure::Mismatch)?;
            if row["task_id"] != id
                || row["from_session_id"] != owner
                || !matches!(row["outcome"].as_str(), Some("claimed" | "reassigned"))
                || from < previous
                || from.checked_add(1) != Some(to)
                || to > version
            {
                return Err(Failure::Mismatch);
            }
            owner = next.to_owned();
            previous = to;
        }
        match cursor(&page, &mut seen)? {
            Some(next) => path = format!("{base}&cursor={}", collab_segment(next)),
            None if owner == current => {
                let latest = remote
                    .get(repo, &format!("tasks/{}", collab_segment(id)))
                    .await?;
                return if latest["id"] == id
                    && latest["version"] == version
                    && latest["owner_session_id"] == current
                {
                    Ok(())
                } else {
                    Err(Failure::Mismatch)
                };
            }
            None => return Err(Failure::Mismatch),
        }
    }
    Err(Failure::Unavailable)
}
