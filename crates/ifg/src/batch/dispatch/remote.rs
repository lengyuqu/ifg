use std::collections::BTreeSet;
use std::future::Future;
use std::time::Duration;

use ifg_client::{collab_segment, ApiRequest, Client, Collaboration, Method, SessionCredentials};
use serde_json::{json, Value};

use super::input::{object_id, Repository};
use super::{json_digest, Failure};

const MAX_PAGES: usize = 32;
const READ_DEADLINE: Duration = Duration::from_secs(15);

pub(super) struct Remote<'a>(pub &'a Client);

impl Remote<'_> {
    pub fn collab(&self, repo: &Repository) -> Collaboration<'_> {
        let (owner, name) = repo.parts();
        self.0.collaboration(owner, name)
    }

    async fn api(&self, path: String) -> Result<Value, Failure> {
        let request = ApiRequest {
            method: Method::GET,
            path,
            body: None,
            headers: Vec::new(),
        };
        let result = tokio::time::timeout(READ_DEADLINE, self.0.send_api(&request))
            .await
            .map_err(|_| Failure::Unavailable)?
            .map_err(Failure::read)?;
        serde_json::from_slice(&result.body).map_err(|_| Failure::Unavailable)
    }

    pub async fn get(&self, repo: &Repository, path: &str) -> Result<Value, Failure> {
        timed_read(self.collab(repo).request(Method::GET, path, None, None)).await
    }

    pub async fn account(&self) -> Result<i64, Failure> {
        let row = self.api("users/me".into()).await?;
        positive(&row["id"])
    }

    pub async fn check_repo(
        &self,
        repo: &Repository,
        account: i64,
        groups: bool,
        rules: bool,
    ) -> Result<(), Failure> {
        let (owner, name) = repo.parts();
        let row = self
            .api(format!(
                "repos/{}/{}",
                collab_segment(owner),
                collab_segment(name)
            ))
            .await?;
        if row["id"] != repo.id || row["name"] != name {
            return Err(Failure::Mismatch);
        }
        if row
            .get("viewer_can_write")
            .is_some_and(|value| value != true)
        {
            return Err(Failure::Denied);
        }
        // Newer repository responses carry the same actor ID as users/me.
        if row
            .get("recovery_actor_id")
            .is_some_and(|value| value != account)
        {
            return Err(Failure::Denied);
        }
        let caps = self.get(repo, "capabilities").await.map_err(|error| {
            if error == Failure::NotFound {
                Failure::Unsupported
            } else {
                error
            }
        })?;
        if caps["repo"] != repo.name
            || caps["caller"]["repo_collab_read"] != true
            || caps["caller"]["repo_write"] != true
        {
            return Err(Failure::Denied);
        }
        let contract = caps["contract_version"]
            .as_str()
            .and_then(|version| version.split_once('.'));
        let required = if groups {
            ["groups", "sessions"]
        } else {
            ["templates", "sessions"]
        };
        let has = |name| {
            caps["capabilities"].as_array().is_some_and(|entries| {
                entries.iter().any(|entry| {
                    entry["name"] == name
                        && entry["status"] == "stable"
                        && entry["version"]
                            .as_str()
                            .and_then(|version| version.split_once('.'))
                            .is_some_and(|(major, minor)| {
                                major == "1" && minor.parse::<u32>().is_ok()
                            })
                })
            })
        };
        if !contract.is_some_and(|(major, minor)| major == "1" && minor.parse::<u32>().is_ok())
            || !required.into_iter().all(has)
            || (rules && !has("rules"))
        {
            return Err(Failure::Unsupported);
        }
        Ok(())
    }

    /// Listing sessions is read-only. The mutation endpoint independently
    /// authenticates the secret, verifies ownership, and rechecks permissions.
    pub async fn live_session(
        &self,
        repo: &Repository,
        session: &SessionCredentials,
    ) -> Result<(), Failure> {
        self.live_id(repo, &session.id).await
    }

    pub async fn live_id(&self, repo: &Repository, id: &str) -> Result<(), Failure> {
        let mut path = "sessions?limit=100".to_string();
        let mut seen = BTreeSet::new();
        for _ in 0..MAX_PAGES {
            let page = self.get(repo, &path).await?;
            let entries = page["items"].as_array().ok_or(Failure::Unavailable)?;
            if let Some(entry) = entries.iter().find(|entry| entry["id"] == id) {
                return if matches!(entry["state"].as_str(), Some("online" | "offline")) {
                    Ok(())
                } else {
                    Err(Failure::Session)
                };
            }
            let Some(cursor) = cursor(&page, &mut seen)? else {
                return Err(Failure::Session);
            };
            path = format!("sessions?limit=100&cursor={}", collab_segment(cursor));
        }
        Err(Failure::Unavailable)
    }

    pub async fn rules(
        &self,
        repo: &Repository,
        reference: &str,
    ) -> Result<(String, String), Failure> {
        let row = self
            .get(repo, &format!("rules?ref={}", collab_segment(reference)))
            .await?;
        let commit = row["resolved_commit"]
            .as_str()
            .filter(|oid| crate::batch::observe::records::full_oid(oid))
            .ok_or(Failure::Mismatch)?;
        if row["truncated"] != false
            || !row["entries"].is_array()
            || !row["skipped"].is_array()
            || row["manifest"]["status"] == "invalid"
            || !row["discovery_version"].is_u64()
        {
            return Err(Failure::Mismatch);
        }
        let mut entries = row["entries"].clone();
        for entry in entries.as_array_mut().expect("validated array") {
            entry
                .as_object_mut()
                .ok_or(Failure::Mismatch)?
                .remove("read_url");
        }
        let digest = json_digest(&json!([
            row["discovery_version"],
            row["manifest"],
            entries,
            row["skipped"]
        ]));
        Ok((commit.into(), digest))
    }

    pub async fn read_group(
        &self,
        repo: &Repository,
        id: &str,
    ) -> Result<(Value, Vec<Value>), Failure> {
        let collab = self.collab(repo);
        let group = timed_read(collab.get_group(id, Some(100))).await?;
        if group["id"] != id || group["anchor_repo_id"] != repo.id {
            return Err(Failure::Mismatch);
        }
        let version = positive(&group["version"])?;
        let mut rows = Vec::new();
        let mut page = group["links"].clone();
        let mut cursors = BTreeSet::new();
        for _ in 0..MAX_PAGES {
            rows.extend(
                page["items"]
                    .as_array()
                    .ok_or(Failure::Mismatch)?
                    .iter()
                    .cloned(),
            );
            let next = cursor(&page, &mut cursors)?;
            if page["has_more"] != next.is_some() {
                return Err(Failure::Mismatch);
            }
            let Some(next) = next else {
                // Pagination spans multiple reads. A changed CAS counter
                // invalidates the entire view even when visible rows match.
                if !cursors.is_empty() {
                    let last = timed_read(collab.get_group(id, Some(1))).await?;
                    if last["id"] != id || last["version"] != version {
                        return Err(Failure::GroupChanged);
                    }
                }
                return Ok((group, rows));
            };
            page = timed_read(collab.group_links(id, Some(100), Some(next))).await?;
        }
        Err(Failure::Unavailable)
    }
}

pub(super) fn positive(value: &Value) -> Result<i64, Failure> {
    value
        .as_i64()
        .filter(|number| *number > 0)
        .ok_or(Failure::Mismatch)
}

pub(super) fn response_id(value: &Value) -> Result<String, Failure> {
    value["id"]
        .as_str()
        .filter(|id| object_id(id))
        .map(str::to_owned)
        .ok_or(Failure::Mismatch)
}

pub(super) fn cursor<'a>(
    page: &'a Value,
    seen: &mut BTreeSet<String>,
) -> Result<Option<&'a str>, Failure> {
    match page.get("next_cursor") {
        Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if !value.is_empty() && seen.insert(value.clone()) => {
            Ok(Some(value))
        }
        _ => Err(Failure::Mismatch),
    }
}

pub(super) async fn timed_read(
    future: impl Future<Output = Result<Value, ifg_client::Error>>,
) -> Result<Value, Failure> {
    tokio::time::timeout(READ_DEADLINE, future)
        .await
        .map_err(|_| Failure::Unavailable)?
        .map_err(Failure::read)
}

pub(super) async fn timed_write(
    future: impl Future<Output = Result<Value, ifg_client::Error>>,
) -> Result<Value, Failure> {
    tokio::time::timeout(READ_DEADLINE, future)
        .await
        .map_err(|_| Failure::Unknown)?
        .map_err(Failure::write)
}
