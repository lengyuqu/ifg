//! `pulls` resource group. `pr checkout` is deliberately absent (M3; needs
//! `refs/pull/<n>/head` or a fetch workaround, design doc §7.2).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::Error;
use crate::http::Client;
use crate::pagination::Paginator;
use crate::repos::{repo_path, to_body};

/// Pull request view. `state` is `open` / `merged` / `closed`.
#[derive(Debug, Clone, Deserialize)]
pub struct PullRequest {
    #[serde(default)]
    pub lock_reason: Option<String>,
    #[serde(default)]
    pub discussion_locked: bool,
    pub id: i64,
    pub repo_id: i64,
    pub number: i64,
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    pub state: String,
    #[serde(default)]
    pub is_draft: bool,
    pub author_id: i64,
    pub head_branch: String,
    pub base_branch: String,
    #[serde(default)]
    pub head_sha: Option<String>,
    #[serde(default)]
    pub merge_commit_sha: Option<String>,
    /// Fork PRs point at another repo; `None` means same-repo.
    #[serde(default)]
    pub head_repo_id: Option<i64>,
    /// Fork head repository namespace/name (enriched by the server on PR
    /// detail; absent for same-repo PRs and older servers).
    #[serde(default)]
    pub head_repo_owner: Option<String>,
    #[serde(default)]
    pub head_repo_name: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub merged_at: Option<String>,
    #[serde(default)]
    pub closed_at: Option<String>,
}

impl PullRequest {
    /// `head -> base` display form.
    pub fn branch_label(&self) -> String {
        format!("{} -> {}", self.head_branch, self.base_branch)
    }
}

/// `POST …/pulls` request body. `head` supports `owner:branch` for fork PRs.
#[derive(Debug, Default, Serialize)]
pub struct CreatePrOptions {
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    pub head: String,
    pub base: String,
    #[serde(default)]
    pub draft: bool,
    /// Attach a milestone by id; the server checks it belongs to the repository.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub milestone_id: Option<i64>,
    /// Preview only: nothing is created and no pull ref is published.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dry_run: bool,
}

/// Partial PR update; omitted fields remain unchanged.
#[derive(Debug, Default, Serialize)]
pub struct UpdatePrOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draft: Option<bool>,
    /// Tri-state milestone: absent = untouched, `Some(None)` = JSON null
    /// (clear), `Some(Some(id))` = set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub milestone_id: Option<Option<i64>>,
    /// New base branch of an open pull request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
}

/// Filter for pull-request listings. Each set field is sent to the server as
/// a query parameter and applied before pagination; older servers that do not
/// confirm the filters get the same filters applied locally across all pages
/// (assignee cannot be evaluated locally and is refused instead).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PullListFilter {
    /// Author username (or `@me`).
    pub author: Option<String>,
    /// Resolved author id, used only when filtering locally against an older
    /// server.
    pub author_id: Option<i64>,
    pub base: Option<String>,
    pub head: Option<String>,
    pub draft: Option<bool>,
    pub labels: Vec<String>,
    /// Case-insensitive literal substring of title or body.
    pub search: Option<String>,
    /// Assignee username (or `@me`).
    pub assignee: Option<String>,
}

impl PullListFilter {
    pub fn is_empty(&self) -> bool {
        self.author.is_none()
            && self.base.is_none()
            && self.head.is_none()
            && self.draft.is_none()
            && self.labels.is_empty()
            && self.search.is_none()
            && self.assignee.is_none()
    }

    fn requested_keys(&self) -> Vec<&'static str> {
        let mut keys = Vec::new();
        if self.author.is_some() {
            keys.push("author");
        }
        if self.base.is_some() {
            keys.push("base");
        }
        if self.head.is_some() {
            keys.push("head");
        }
        if self.draft.is_some() {
            keys.push("draft");
        }
        if !self.labels.is_empty() {
            keys.push("label");
        }
        if self.search.is_some() {
            keys.push("q");
        }
        if self.assignee.is_some() {
            keys.push("assignee");
        }
        keys
    }

    fn query(&self, state: Option<&str>) -> String {
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        if let Some(state) = state {
            serializer.append_pair("state", state);
        }
        if let Some(author) = &self.author {
            serializer.append_pair("author", author);
        }
        if let Some(base) = &self.base {
            serializer.append_pair("base", base);
        }
        if let Some(head) = &self.head {
            serializer.append_pair("head", head);
        }
        if let Some(draft) = self.draft {
            serializer.append_pair("draft", if draft { "true" } else { "false" });
        }
        for label in &self.labels {
            serializer.append_pair("label", label);
        }
        if let Some(search) = &self.search {
            serializer.append_pair("q", search);
        }
        if let Some(assignee) = &self.assignee {
            serializer.append_pair("assignee", assignee);
        }
        serializer.finish()
    }
}

fn pr_has_label(labels: &Value, wanted: &str) -> bool {
    match labels {
        Value::Array(items) => items
            .iter()
            .any(|item| item.as_str() == Some(wanted) || item["name"].as_str() == Some(wanted)),
        Value::String(raw) => serde_json::from_str::<Vec<Value>>(raw).map_or_else(
            |_| raw.split(',').any(|item| item.trim() == wanted),
            |items| pr_has_label(&Value::Array(items), wanted),
        ),
        _ => false,
    }
}

fn local_matches(pr: &Value, filter: &PullListFilter, keys: &[&str]) -> bool {
    for key in keys {
        let ok = match *key {
            "author" => filter
                .author_id
                .is_some_and(|id| pr["author_id"].as_i64() == Some(id)),
            "base" => filter
                .base
                .as_deref()
                .is_some_and(|base| pr["base_branch"].as_str() == Some(base)),
            "head" => filter
                .head
                .as_deref()
                .is_some_and(|head| pr["head_branch"].as_str() == Some(head)),
            "draft" => filter
                .draft
                .is_some_and(|draft| pr["is_draft"].as_bool().unwrap_or(false) == draft),
            "label" => filter
                .labels
                .iter()
                .all(|label| pr_has_label(&pr["labels"], label)),
            "q" => filter.search.as_ref().is_some_and(|needle| {
                let needle = needle.to_lowercase();
                ["title", "body"].iter().any(|field| {
                    pr[*field]
                        .as_str()
                        .is_some_and(|text| text.to_lowercase().contains(&needle))
                })
            }),
            _ => false,
        };
        if !ok {
            return false;
        }
    }
    true
}

/// Merge strategy (`merge` / `squash` / `rebase`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeStrategy {
    Merge,
    Squash,
    Rebase,
}

impl MergeStrategy {
    pub fn as_str(self) -> &'static str {
        match self {
            MergeStrategy::Merge => "merge",
            MergeStrategy::Squash => "squash",
            MergeStrategy::Rebase => "rebase",
        }
    }
}

fn merge_request_body(strategy: Option<MergeStrategy>, expected_head_sha: Option<&str>) -> Value {
    let mut body = serde_json::json!({
        "strategy": strategy.unwrap_or(MergeStrategy::Merge).as_str(),
    });
    if strategy.is_none() {
        // Older servers still require a strategy string and ignore the extra flag.
        body["use_repository_default"] = Value::Bool(true);
    }
    if let Some(sha) = expected_head_sha {
        body["expected_head_sha"] = Value::String(sha.to_string());
    }
    body
}

/// `POST …/pulls/{number}/merge` response.
#[derive(Debug, Clone, Deserialize)]
pub struct MergeOutcome {
    #[serde(default)]
    pub merge_commit_sha: Option<String>,
    #[serde(default)]
    pub strategy: Option<String>,
}

/// Review action for `POST …/pulls/{number}/reviews`.
#[derive(Debug, Clone, Copy)]
pub enum ReviewAction {
    Comment,
    Approve,
    RequestChanges,
}

impl ReviewAction {
    pub fn as_str(self) -> &'static str {
        match self {
            ReviewAction::Comment => "comment",
            ReviewAction::Approve => "approve",
            ReviewAction::RequestChanges => "request_changes",
        }
    }
}

/// `POST …/pulls/{number}/comments` request body: an inline review comment,
/// a reply (`reply_to_id`) or a suggestion (`suggestion` replacing the range).
#[derive(Debug, Default, Serialize)]
pub struct CreateReviewCommentOptions {
    pub path: String,
    pub body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_line: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub side: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_side: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_id: Option<i64>,
}

/// Accessor for pull-request endpoints of one repository.
/// An inline review comment on a pull request.
#[derive(Debug, Clone, Deserialize)]
pub struct ReviewComment {
    pub id: i64,
    pub pr_id: i64,
    pub review_id: i64,
    #[serde(default)]
    pub author_id: Option<i64>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub line: Option<i64>,
    #[serde(default)]
    pub side: Option<String>,
    pub body: String,
    #[serde(default)]
    pub created_at: Option<String>,
}

/// Extract one page of items and whether more pages follow. Older servers
/// answer with a plain array instead of the paginated `{data, pagination}`
/// object; that is a single complete page.
fn page_data_and_next(value: &Value) -> Result<(Vec<Value>, bool), Error> {
    if let Some(items) = value.as_array() {
        return Ok((items.clone(), false));
    }
    let data = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            Error::Config("invalid pull request list response: data must be an array".into())
        })?
        .clone();
    let has_next = value
        .pointer("/pagination/has_next")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok((data, has_next))
}

pub struct Pulls<'a> {
    client: &'a Client,
    owner: String,
    repo: String,
}

impl Client {
    /// Pull-request endpoints of `owner/repo`.
    pub fn pulls(&self, owner: &str, repo: &str) -> Pulls<'_> {
        Pulls {
            client: self,
            owner: owner.to_string(),
            repo: repo.to_string(),
        }
    }
}

impl Pulls<'_> {
    fn pulls_path(&self) -> String {
        format!("{}/pulls", repo_path(&self.owner, &self.repo))
    }

    fn pull_path(&self, number: i64) -> String {
        format!("{}/pulls/{number}", repo_path(&self.owner, &self.repo))
    }

    /// Default PR template on the repository default branch. A 204 maps to null.
    pub async fn template_raw(&self) -> Result<Value, Error> {
        let route = format!(
            "{}/pull_request_template",
            repo_path(&self.owner, &self.repo)
        );
        let bytes = self.client.raw(crate::Method::GET, &route, None).await?;
        crate::error::json_or_null(&bytes)
    }

    pub async fn update_raw(&self, number: i64, options: &UpdatePrOptions) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::PATCH,
                &self.pull_path(number),
                Some(&to_body(options)?),
            )
            .await
    }

    /// Lock or unlock a pull request discussion on a supporting server.
    pub async fn set_discussion_lock_raw(&self, number: i64, locked: bool) -> Result<Value, Error> {
        self.client
            .send(
                if locked {
                    crate::Method::PUT
                } else {
                    crate::Method::DELETE
                },
                &format!("{}/lock", self.pull_path(number)),
                None,
            )
            .await
    }

    pub async fn close_with_comment_raw(
        &self,
        number: i64,
        expected_updated_at: &str,
        expected_snapshot: &Value,
        comment: &str,
    ) -> Result<Value, Error> {
        self.client.send(crate::Method::POST, &format!("{}/close", self.pull_path(number)), Some(&serde_json::json!({"expected_updated_at":expected_updated_at,"expected_snapshot":expected_snapshot,"comment":comment}))).await
    }

    pub async fn reviewers(&self, number: i64) -> Result<Value, Error> {
        self.list_reviewers(number, false).await
    }

    /// Include team requests where supported. Older servers return the personal requests.
    pub async fn reviewers_with_teams(&self, number: i64) -> Result<Value, Error> {
        self.list_reviewers(number, true).await
    }

    async fn list_reviewers(&self, number: i64, include_teams: bool) -> Result<Value, Error> {
        let query = if include_teams {
            "?include_teams=true"
        } else {
            ""
        };
        self.client
            .send(
                crate::Method::GET,
                &format!("{}/reviewers{query}", self.pull_path(number)),
                None,
            )
            .await
    }

    pub async fn reviews_raw(&self, number: i64) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::GET,
                &format!("{}/reviews", self.pull_path(number)),
                None,
            )
            .await
    }

    /// Read a review only if it belongs to this repository and pull request.
    pub async fn get_review_raw(&self, number: i64, review_id: i64) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::GET,
                &format!("{}/reviews/{review_id}", self.pull_path(number)),
                None,
            )
            .await
    }

    /// Dismiss the specified review and record the reason in the PR timeline.
    pub async fn dismiss_review_raw(
        &self,
        number: i64,
        review_id: i64,
        reason: &str,
    ) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/reviews/{review_id}/dismiss", self.pull_path(number)),
                Some(&serde_json::json!({"message": reason})),
            )
            .await
    }

    pub async fn request_reviewer(&self, number: i64, username: &str) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/reviewers", self.pull_path(number)),
                Some(&serde_json::json!({"username": username})),
            )
            .await
    }

    pub async fn remove_reviewer(&self, number: i64, username: &str) -> Result<(), Error> {
        let bytes = self
            .client
            .raw(
                crate::Method::DELETE,
                &format!(
                    "{}/reviewers/{}",
                    self.pull_path(number),
                    crate::collab_segment(username)
                ),
                None,
            )
            .await?;
        crate::error::json_or_null(&bytes)?;
        Ok(())
    }

    pub async fn request_team_reviewer(
        &self,
        number: i64,
        organization: &str,
        team: &str,
    ) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/team-reviewers", self.pull_path(number)),
                Some(&serde_json::json!({ "organization": organization, "team": team })),
            )
            .await
    }

    pub async fn remove_team_reviewer(
        &self,
        number: i64,
        organization: &str,
        team: &str,
    ) -> Result<(), Error> {
        let bytes = self
            .client
            .raw(
                crate::Method::DELETE,
                &format!(
                    "{}/team-reviewers/{}/{}",
                    self.pull_path(number),
                    crate::collab_segment(organization),
                    crate::collab_segment(team),
                ),
                None,
            )
            .await?;
        crate::error::json_or_null(&bytes)?;
        Ok(())
    }

    fn list_path(&self, state: Option<&str>) -> String {
        match state {
            Some(state) => format!("{}?{}", self.pulls_path(), state_query(state)),
            None => self.pulls_path(),
        }
    }

    /// List pull requests, optionally filtered by state (paginated).
    pub fn list(&self, state: Option<&str>) -> Paginator<PullRequest> {
        self.client.paginate(self.list_path(state))
    }

    /// Raw JSON twin of [`Pulls::list`].
    pub fn list_raw(&self, state: Option<&str>) -> Paginator<Value> {
        self.client.paginate(self.list_path(state))
    }

    /// Filtered pull-request listing. Filters are sent to the server and are
    /// expected to run before pagination; the response must confirm each
    /// requested key in `applied_filters`. A server that ignores the query
    /// keys gets the client-side filters applied across every page instead
    /// (and the returned flag is `false` so the caller can say so). An
    /// unconfirmed `assignee` filter cannot be evaluated client-side and is
    /// reported as an error rather than dropped.
    pub async fn list_filtered_raw(
        &self,
        state: Option<&str>,
        filter: &PullListFilter,
        limit: u64,
    ) -> Result<(Vec<Value>, bool), Error> {
        let requested = filter.requested_keys();
        let filter_query = filter.query(state);
        let base = self.pulls_path();
        let per_page = if limit > 0 {
            limit.min(crate::pagination::PER_PAGE)
        } else {
            crate::pagination::PER_PAGE
        };
        let fetch_page = |page: u64| {
            let route = if filter_query.is_empty() {
                format!("{base}?page={page}&per_page={per_page}")
            } else {
                format!("{base}?{filter_query}&page={page}&per_page={per_page}")
            };
            let client = &self.client;
            async move {
                let bytes = client.raw(crate::Method::GET, &route, None).await?;
                let value: Value =
                    serde_json::from_slice(&bytes).map_err(|source| Error::Decode {
                        body_snippet: crate::error::snippet(&bytes),
                        source,
                    })?;
                Ok::<Value, Error>(value)
            }
        };
        let first = fetch_page(1).await?;
        let applied = first
            .get("applied_filters")
            .and_then(Value::as_array)
            .map(|keys| {
                keys.iter()
                    .filter_map(Value::as_str)
                    .collect::<std::collections::HashSet<_>>()
            });
        let unconfirmed: Vec<&'static str> = requested
            .iter()
            .copied()
            .filter(|key| !applied.as_ref().is_some_and(|set| set.contains(key)))
            .collect();
        if unconfirmed.is_empty() {
            let mut items = Vec::new();
            let mut value = first;
            let mut page = 1u64;
            loop {
                let (data, has_next) = page_data_and_next(&value)?;
                items.extend(data);
                if limit > 0 && items.len() as u64 >= limit {
                    break;
                }
                if !has_next || items.is_empty() {
                    break;
                }
                page += 1;
                value = fetch_page(page).await?;
            }
            items.truncate(limit as usize);
            return Ok((items, true));
        }
        if unconfirmed.contains(&"assignee") {
            return Err(Error::Config(
                "server did not confirm the assignee filter; upgrade IronForge before filtering pull requests by assignee (the filter was not applied and no rows were returned as matches)"
                    .into(),
            ));
        }
        if unconfirmed.contains(&"author") && filter.author_id.is_none() {
            return Err(Error::Config(
                "server does not filter pull requests by author and the author id is unknown; resolve the username before filtering"
                    .into(),
            ));
        }
        let mut items = Vec::new();
        let mut value = first;
        let mut page = 1u64;
        loop {
            let (data, has_next) = page_data_and_next(&value)?;
            items.extend(
                data.iter()
                    .filter(|pr| local_matches(pr, filter, &unconfirmed))
                    .cloned(),
            );
            if !has_next || data.is_empty() {
                break;
            }
            page += 1;
            value = fetch_page(page).await?;
        }
        items.truncate(limit as usize);
        Ok((items, false))
    }

    /// `GET …/pulls/compare?base=…&head=…` — branch comparison with revision
    /// ids (`base_sha`, `head_sha`). Used to read a branch tip without writing.
    pub async fn compare_raw(&self, base: &str, head: &str) -> Result<Value, Error> {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        query.append_pair("base", base);
        query.append_pair("head", head);
        self.client
            .send(
                crate::Method::GET,
                &format!("{}/compare?{}", self.pulls_path(), query.finish()),
                None,
            )
            .await
    }

    /// Labels currently applied to the pull request.
    pub async fn list_labels_raw(&self, number: i64) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::GET,
                &format!("{}/labels", self.pull_path(number)),
                None,
            )
            .await
    }

    /// Add labels incrementally.
    pub async fn add_labels_raw(&self, number: i64, labels: &[String]) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/labels", self.pull_path(number)),
                Some(&serde_json::json!({ "labels": labels })),
            )
            .await
    }

    /// Remove one label incrementally.
    pub async fn remove_label_raw(&self, number: i64, label: &str) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::DELETE,
                &format!(
                    "{}/labels/{}",
                    self.pull_path(number),
                    crate::collab_segment(label)
                ),
                None,
            )
            .await
    }

    /// Assignees currently assigned to the pull request.
    pub async fn list_assignees_raw(&self, number: i64) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::GET,
                &format!("{}/assignees", self.pull_path(number)),
                None,
            )
            .await
    }

    /// Add assignees incrementally.
    pub async fn add_assignees_raw(
        &self,
        number: i64,
        assignees: &[String],
    ) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/assignees", self.pull_path(number)),
                Some(&serde_json::json!({ "assignees": assignees })),
            )
            .await
    }

    /// Remove one assignee incrementally.
    pub async fn remove_assignee_raw(&self, number: i64, username: &str) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::DELETE,
                &format!(
                    "{}/assignees/{}",
                    self.pull_path(number),
                    crate::collab_segment(username)
                ),
                None,
            )
            .await
    }

    /// Edit a general PR comment (a review with `action = "comment"`).
    pub async fn update_comment_raw(
        &self,
        number: i64,
        review_id: i64,
        body: &str,
    ) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::PATCH,
                &format!("{}/reviews/{review_id}", self.pull_path(number)),
                Some(&serde_json::json!({ "body": body })),
            )
            .await
    }

    /// Delete a general PR comment.
    pub async fn delete_comment(&self, number: i64, review_id: i64) -> Result<(), Error> {
        self.client
            .raw(
                crate::Method::DELETE,
                &format!("{}/reviews/{review_id}", self.pull_path(number)),
                None,
            )
            .await?;
        Ok(())
    }

    /// Legacy timeline (a flat array of events).
    pub async fn timeline_raw(&self, number: i64) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::GET,
                &format!("{}/timeline", self.pull_path(number)),
                None,
            )
            .await
    }

    /// One page of the timeline in the paginated object form.
    pub async fn timeline_page_raw(
        &self,
        number: i64,
        offset: u64,
        limit: u64,
    ) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::GET,
                &format!(
                    "{}/timeline?paginated=true&offset={offset}&limit={limit}",
                    self.pull_path(number)
                ),
                None,
            )
            .await
    }

    /// One page of the PR's commits; pass the previous page's `base_sha:head_sha`
    /// as `snapshot` so changed revisions are refused instead of mixed.
    pub async fn commits_page_raw(
        &self,
        number: i64,
        offset: u64,
        limit: u64,
        snapshot: Option<&str>,
    ) -> Result<Value, Error> {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        query.append_pair("offset", &offset.to_string());
        query.append_pair("limit", &limit.to_string());
        if let Some(snapshot) = snapshot {
            query.append_pair("snapshot", snapshot);
        }
        self.client
            .send(
                crate::Method::GET,
                &format!("{}/commits?{}", self.pull_path(number), query.finish()),
                None,
            )
            .await
    }

    /// All open review requests for the authenticated user in this repository.
    pub fn review_requests_raw(&self) -> Paginator<Value> {
        self.client.paginate(format!(
            "{}/review-requests",
            repo_path(&self.owner, &self.repo)
        ))
    }

    /// `GET …/pulls/{number}`.
    pub async fn get(&self, number: i64) -> Result<PullRequest, Error> {
        self.client
            .send(crate::Method::GET, &self.pull_path(number), None)
            .await
    }

    /// Raw JSON twin of [`Pulls::get`].
    pub async fn get_raw(&self, number: i64) -> Result<Value, Error> {
        self.client
            .send(crate::Method::GET, &self.pull_path(number), None)
            .await
    }

    /// `POST …/pulls`.
    pub async fn create(&self, options: &CreatePrOptions) -> Result<PullRequest, Error> {
        self.client
            .send(
                crate::Method::POST,
                &self.pulls_path(),
                Some(&to_body(options)?),
            )
            .await
    }

    /// Raw JSON twin of [`Pulls::create`].
    pub async fn create_raw(&self, options: &CreatePrOptions) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &self.pulls_path(),
                Some(&to_body(options)?),
            )
            .await
    }

    /// `GET …/pulls/{number}/diff` — plain text.
    pub async fn diff(&self, number: i64) -> Result<String, Error> {
        let bytes = self
            .client
            .raw(
                crate::Method::GET,
                &format!("{}/diff", self.pull_path(number)),
                None,
            )
            .await?;
        Ok(String::from_utf8_lossy(&bytes).to_string())
    }

    /// `POST …/pulls/{number}/merge`.
    pub async fn merge(&self, number: i64, strategy: MergeStrategy) -> Result<MergeOutcome, Error> {
        self.merge_with_expected_head(number, strategy, None).await
    }

    /// Raw JSON twin of [`Pulls::merge`].
    pub async fn merge_raw(&self, number: i64, strategy: MergeStrategy) -> Result<Value, Error> {
        self.merge_with_expected_head_raw(number, strategy, None)
            .await
    }

    /// `POST …/pulls/{number}/merge` guarded by `expected_head_sha`. The
    /// server merges nothing and answers 409 `REF_ADVANCED` when the head
    /// branch no longer points at that commit. `None` sends the same body as
    /// [`Pulls::merge`]. The SHA must be the full, lower-case commit SHA.
    pub async fn merge_with_expected_head(
        &self,
        number: i64,
        strategy: MergeStrategy,
        expected_head_sha: Option<&str>,
    ) -> Result<MergeOutcome, Error> {
        let value: Value = self
            .merge_with_expected_head_raw(number, strategy, expected_head_sha)
            .await?;
        serde_json::from_value(value).map_err(|source| Error::Decode {
            body_snippet: "merge response".to_string(),
            source,
        })
    }

    /// Raw JSON twin of [`Pulls::merge_with_expected_head`].
    pub async fn merge_with_expected_head_raw(
        &self,
        number: i64,
        strategy: MergeStrategy,
        expected_head_sha: Option<&str>,
    ) -> Result<Value, Error> {
        self.merge_with_message_raw(number, strategy, expected_head_sha, None, None)
            .await
    }

    /// Merge or squash immediately with a custom commit subject or body.
    /// Verify that the server advertises `supports_merge_message` first.
    pub async fn merge_with_message_raw(
        &self,
        number: i64,
        strategy: MergeStrategy,
        expected_head_sha: Option<&str>,
        subject: Option<&str>,
        message_body: Option<&str>,
    ) -> Result<Value, Error> {
        self.merge_with_method_raw(
            number,
            Some(strategy),
            expected_head_sha,
            subject,
            message_body,
        )
        .await
    }

    /// As with an explicit strategy, the server validates the chosen method.
    /// With no strategy, use the repository default whenever available.
    pub async fn merge_with_method_raw(
        &self,
        number: i64,
        strategy: Option<MergeStrategy>,
        expected_head_sha: Option<&str>,
        subject: Option<&str>,
        message_body: Option<&str>,
    ) -> Result<Value, Error> {
        let mut body = merge_request_body(strategy, expected_head_sha);
        if let Some(subject) = subject {
            body["subject"] = Value::String(subject.to_string());
        }
        if let Some(text) = message_body {
            body["body"] = Value::String(text.to_string());
        }
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/merge", self.pull_path(number)),
                Some(&body),
            )
            .await
    }

    /// `GET …/pulls/{number}/merge-readiness`: what stands between the pull
    /// request and a merge (conflicts, protection gates, required checks).
    /// Read-only. Omitting `strategy` selects the repository's default method;
    /// `conflicts_after` continues a cut conflict list after that path.
    pub async fn merge_readiness_raw(
        &self,
        number: i64,
        strategy: Option<MergeStrategy>,
        conflicts_after: Option<&str>,
    ) -> Result<Value, Error> {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        if let Some(strategy) = strategy {
            query.append_pair("strategy", strategy.as_str());
        }
        if let Some(path) = conflicts_after {
            query.append_pair("conflicts_after", path);
        }
        let query = query.finish();
        let mut path = format!("{}/merge-readiness", self.pull_path(number));
        if !query.is_empty() {
            path.push('?');
            path.push_str(&query);
        }
        self.client.send(crate::Method::GET, &path, None).await
    }

    /// `POST …/pulls/{number}/update-branch`: merge the base branch into the
    /// head branch, built from exactly `expected_head_sha` (409 `REF_ADVANCED`
    /// when the head moved, `MERGE_CONFLICTS` when the base does not merge).
    pub async fn update_branch_raw(
        &self,
        number: i64,
        expected_head_sha: &str,
        dry_run: bool,
    ) -> Result<Value, Error> {
        let mut body = serde_json::json!({ "expected_head_sha": expected_head_sha });
        if dry_run {
            body["dry_run"] = Value::Bool(true);
        }
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/update-branch", self.pull_path(number)),
                Some(&body),
            )
            .await
    }

    /// Rebase the source branch onto a fixed base. Verify that the server
    /// advertises `supports_update_branch_rebase` before using this method.
    pub async fn rebase_branch_raw(
        &self,
        number: i64,
        expected_head_sha: &str,
        expected_base_sha: &str,
        dry_run: bool,
    ) -> Result<Value, Error> {
        self.rebase_branch(number, expected_head_sha, expected_base_sha, dry_run, false)
            .await
    }

    /// Rebase using an explicit fork grant. Requires supports_fork_maintainer_edit.
    pub async fn rebase_with_maintainer_edit_raw(
        &self,
        number: i64,
        expected_head_sha: &str,
        expected_base_sha: &str,
        dry_run: bool,
    ) -> Result<Value, Error> {
        self.rebase_branch(number, expected_head_sha, expected_base_sha, dry_run, true)
            .await
    }

    async fn rebase_branch(
        &self,
        number: i64,
        expected_head_sha: &str,
        expected_base_sha: &str,
        dry_run: bool,
        maintainer_edit: bool,
    ) -> Result<Value, Error> {
        let mut body = serde_json::json!({
            "strategy": "rebase",
            "expected_head_sha": expected_head_sha,
            "expected_base_sha": expected_base_sha,
            "dry_run": dry_run,
        });
        if maintainer_edit {
            body["maintainer_edit"] = Value::Bool(true);
        }
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/update-branch", self.pull_path(number)),
                Some(&body),
            )
            .await
    }

    /// Set the fork maintainer grant on a pull request with an observed version.
    pub async fn set_maintainer_edit_raw(
        &self,
        number: i64,
        enabled: bool,
        expected_version: i64,
    ) -> Result<Value, Error> {
        let body = serde_json::json!({"enabled": enabled, "expected_version": expected_version});
        self.client
            .send(
                crate::Method::PATCH,
                &format!("{}/maintainer-edit", self.pull_path(number)),
                Some(&body),
            )
            .await
    }

    /// `DELETE …/pulls/{number}/auto-merge` — turn auto-merge off again.
    pub async fn disable_auto_merge_raw(&self, number: i64) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::DELETE,
                &format!("{}/auto-merge", self.pull_path(number)),
                None,
            )
            .await
    }

    /// `GET …/merge-queue` — repository merge queue entries in order.
    pub async fn merge_queue_raw(&self) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::GET,
                &format!("{}/merge-queue", repo_path(&self.owner, &self.repo)),
                None,
            )
            .await
    }

    /// `PUT …/pulls/{number}/merge-queue` — enqueue a pull request. The server
    /// answers with the queue entry and the processing result; merging itself
    /// happens asynchronously.
    pub async fn enqueue_merge_queue_raw(
        &self,
        number: i64,
        strategy: MergeStrategy,
    ) -> Result<Value, Error> {
        self.enqueue_merge_queue_with_expected_head_raw(number, strategy, None)
            .await
    }

    /// Enqueue a pull request, optionally bound to the reviewed head commit.
    pub async fn enqueue_merge_queue_with_expected_head_raw(
        &self,
        number: i64,
        strategy: MergeStrategy,
        expected_head_sha: Option<&str>,
    ) -> Result<Value, Error> {
        self.enqueue_merge_queue_with_method_raw(number, Some(strategy), expected_head_sha)
            .await
    }

    /// Use the repository default when a merge strategy is omitted.
    pub async fn enqueue_merge_queue_with_method_raw(
        &self,
        number: i64,
        strategy: Option<MergeStrategy>,
        expected_head_sha: Option<&str>,
    ) -> Result<Value, Error> {
        let body = merge_request_body(strategy, expected_head_sha);
        self.client
            .send(
                crate::Method::PUT,
                &format!("{}/merge-queue", self.pull_path(number)),
                Some(&body),
            )
            .await
    }

    /// `DELETE …/pulls/{number}/merge-queue` — remove a pull request from the
    /// queue. The server answers 204; a PR that is not queued is 404, which is
    /// surfaced as an error rather than treated as success.
    pub async fn remove_from_merge_queue(&self, number: i64) -> Result<(), Error> {
        self.client
            .raw(
                crate::Method::DELETE,
                &format!("{}/merge-queue", self.pull_path(number)),
                None,
            )
            .await?;
        Ok(())
    }

    /// `POST …/pulls/{number}/comments` — inline review comment, reply or
    /// suggestion.
    pub async fn create_comment_raw(
        &self,
        number: i64,
        options: &CreateReviewCommentOptions,
    ) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/{number}/comments", self.pulls_path()),
                Some(&to_body(options)?),
            )
            .await
    }

    /// `PATCH …/pulls/{number}/comments/{id}/resolution` — resolve (`true`)
    /// or reopen (`false`) the thread containing the comment.
    pub async fn set_thread_resolution_raw(
        &self,
        number: i64,
        comment_id: i64,
        resolved: bool,
    ) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::PATCH,
                &format!(
                    "{}/{number}/comments/{comment_id}/resolution",
                    self.pulls_path()
                ),
                Some(&serde_json::json!({ "resolved": resolved })),
            )
            .await
    }

    /// `POST …/pulls/{number}/comments/{id}/suggestion/apply` — apply one
    /// suggestion as a commit on the PR head.
    pub async fn apply_suggestion_raw(&self, number: i64, comment_id: i64) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!(
                    "{}/{number}/comments/{comment_id}/suggestion/apply",
                    self.pulls_path()
                ),
                None,
            )
            .await
    }

    /// `POST …/pulls/{number}/suggestions/apply` for one or more suggestions.
    pub async fn apply_suggestions_raw(
        &self,
        number: i64,
        comment_ids: &[i64],
    ) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/{number}/suggestions/apply", self.pulls_path()),
                Some(&serde_json::json!({ "comment_ids": comment_ids })),
            )
            .await
    }

    /// `POST …/pulls/{number}/suggestions/preview`: runs the same validations
    /// as apply and returns the files that would change without committing.
    /// Older servers answer 404 (or the SPA HTML), never applying anything.
    pub async fn preview_suggestions_raw(
        &self,
        number: i64,
        comment_ids: &[i64],
    ) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/{number}/suggestions/preview", self.pulls_path()),
                Some(&serde_json::json!({ "comment_ids": comment_ids })),
            )
            .await
    }

    /// `PUT …/pulls/{number}/auto-merge` — enable auto-merge for when the
    /// required checks pass.
    pub async fn enable_auto_merge(
        &self,
        number: i64,
        strategy: MergeStrategy,
    ) -> Result<Value, Error> {
        self.enable_auto_merge_with_expected_head(number, strategy, None)
            .await
    }

    /// Enable auto-merge, optionally bound to the reviewed head commit.
    pub async fn enable_auto_merge_with_expected_head(
        &self,
        number: i64,
        strategy: MergeStrategy,
        expected_head_sha: Option<&str>,
    ) -> Result<Value, Error> {
        self.enable_auto_merge_with_method(number, Some(strategy), expected_head_sha)
            .await
    }

    /// Use the repository default when a merge strategy is omitted.
    pub async fn enable_auto_merge_with_method(
        &self,
        number: i64,
        strategy: Option<MergeStrategy>,
        expected_head_sha: Option<&str>,
    ) -> Result<Value, Error> {
        let body = merge_request_body(strategy, expected_head_sha);
        self.client
            .send(
                crate::Method::PUT,
                &format!("{}/auto-merge", self.pull_path(number)),
                Some(&body),
            )
            .await
    }

    /// `GET …/pulls/{number}/comments` — inline review comments (plain array).
    pub async fn comments(&self, number: i64) -> Result<Vec<ReviewComment>, Error> {
        self.client
            .send(
                crate::Method::GET,
                &format!("{}/{number}/comments", self.pulls_path()),
                None,
            )
            .await
    }

    /// Raw JSON twin of [`Pulls::comments`].
    pub async fn comments_raw(&self, number: i64) -> Result<Value, Error> {
        let bytes = self
            .client
            .raw(
                crate::Method::GET,
                &format!("{}/{number}/comments", self.pulls_path()),
                None,
            )
            .await?;
        serde_json::from_slice(&bytes).map_err(|source| Error::Decode {
            body_snippet: crate::error::snippet(&bytes),
            source,
        })
    }

    /// `POST …/pulls/{number}/reviews`. The response shape varies by action,
    /// so only the raw JSON twin exists.
    pub async fn review_raw(
        &self,
        number: i64,
        action: ReviewAction,
        body: Option<&str>,
    ) -> Result<Value, Error> {
        let mut payload = serde_json::json!({ "action": action.as_str() });
        if let Some(body) = body {
            payload["body"] = Value::String(body.to_string());
        }
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/reviews", self.pull_path(number)),
                Some(&payload),
            )
            .await
    }
}

/// Form-encode a state filter: an unencoded `&` would inject extra query
/// parameters into the paginator's request.
fn state_query(state: &str) -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("state", state);
    query.finish()
}

#[cfg(test)]
mod tests {
    use super::state_query;

    #[test]
    fn list_state_is_form_encoded() {
        assert_eq!(state_query("open"), "state=open");
        assert_eq!(state_query("open&page=1"), "state=open%26page%3D1");
    }
}
