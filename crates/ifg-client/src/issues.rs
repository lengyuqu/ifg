//! `issues` resource group (also used by PR comments where the API matches).
//! DTOs mirror the server's flattened issue model + enrichments
//! (`author`, `assignees`); `labels` is a JSON-encoded string server-side.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::Error;
use crate::http::Client;
use crate::pagination::Paginator;
use crate::repos::{repo_path, to_body};

/// Issue view. The server stores `labels` as a JSON-encoded string
/// (`"[\"bug\"]"`); parse it with [`Issue::label_list`].
#[derive(Debug, Clone, Deserialize)]
pub struct Issue {
    pub id: i64,
    pub repo_id: i64,
    pub number: i64,
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    /// `open` / `closed`.
    pub state: String,
    #[serde(default)]
    pub issue_type: Option<String>,
    pub author_id: i64,
    #[serde(default)]
    pub labels: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub assignees: Vec<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub closed_at: Option<String>,
    /// Pinned to the top of the repository issue list.
    #[serde(default)]
    pub is_pinned: bool,
    /// Locked conversations only accept comments from users with write access.
    #[serde(default)]
    pub is_locked: bool,
    #[serde(default)]
    pub lock_reason: Option<String>,
    /// First repository the issue was transferred from.
    #[serde(default)]
    pub original_repo_id: Option<i64>,
    /// Issue number in the original repository.
    #[serde(default)]
    pub original_number: Option<i64>,
    /// Milestone title enriched by the server when the issue has one.
    #[serde(default)]
    pub milestone_title: Option<String>,
}

impl Issue {
    /// `labels` decoded into plain strings (`[]` when absent or malformed).
    pub fn label_list(&self) -> Vec<String> {
        self.labels
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_default()
    }
}

/// `GET /repos/{owner}/{name}/issues` filters (server `ListQuery`).
#[derive(Debug, Default, Clone)]
pub struct IssueListFilter {
    /// `open` / `closed` / `all`.
    pub state: Option<String>,
    pub issue_type: Option<String>,
    /// Comma-separated label names.
    pub labels: Option<String>,
    /// Assignee username.
    pub assignee: Option<String>,
    /// Author username.
    pub author: Option<String>,
    /// Milestone id, `none` (no milestone) or `*` (any milestone).
    pub milestone: Option<String>,
    /// Case-insensitive text match on title and body.
    pub q: Option<String>,
}

impl IssueListFilter {
    fn to_query(&self) -> String {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        if let Some(state) = &self.state {
            query.append_pair("state", state);
        }
        if let Some(value) = &self.issue_type {
            query.append_pair("issue_type", value);
        }
        if let Some(labels) = &self.labels {
            query.append_pair("labels", labels);
        }
        if let Some(assignee) = &self.assignee {
            query.append_pair("assignee", assignee);
        }
        if let Some(author) = &self.author {
            query.append_pair("author", author);
        }
        if let Some(milestone) = &self.milestone {
            query.append_pair("milestone", milestone);
        }
        if let Some(q) = &self.q {
            query.append_pair("q", q);
        }
        query.finish()
    }
}

/// `POST …/issues` request body.
#[derive(Debug, Default, Serialize)]
pub struct CreateIssueOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue_type: Option<String>,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignees: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub milestone_id: Option<i64>,
    /// Same-repository parent issue number.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<i64>,
    /// Issues whose parent becomes the new issue.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub children: Option<Vec<i64>>,
    /// Issues blocked by the new issue.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocks: Option<Vec<i64>>,
    /// Issues that block the new issue.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked_by: Option<Vec<i64>>,
}

/// `PATCH …/issues/{number}` request body — close, reopen and edit.
#[derive(Debug, Default, Serialize, Clone)]
pub struct UpdateIssueOptions {
    /// Set or clear the issue type. Absent keeps the current value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue_type: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// `open` / `closed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// Replace the label set. An empty array clears all labels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<String>>,
    /// Incrementally add labels by name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub add_labels: Option<Vec<String>>,
    /// Incrementally remove labels by name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remove_labels: Option<Vec<String>>,
    /// Replace the full assignee set by username; empty clears all assignees.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignees: Option<Vec<String>>,
    /// Incrementally add assignees by username.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub add_assignees: Option<Vec<String>>,
    /// Incrementally remove assignees by username.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remove_assignees: Option<Vec<String>>,
    /// Assign a user by id (legacy single-assignee field; `Some(None)` clears).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignee_id: Option<Option<i64>>,
    /// Attach a milestone by id; `Some(None)` clears the milestone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub milestone_id: Option<Option<i64>>,
    /// Optimistic concurrency token from a previous issue response.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_updated_at: Option<String>,
    /// Set/replace (`Some(Some(n))`) or clear (`Some(None)`) the parent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<Option<i64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub add_children: Option<Vec<i64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remove_children: Option<Vec<i64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub add_blocked_by: Option<Vec<i64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remove_blocked_by: Option<Vec<i64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub add_blocks: Option<Vec<i64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remove_blocks: Option<Vec<i64>>,
}

/// Issue comment (plain JSON array endpoint, not paginated).
#[derive(Debug, Clone, Deserialize)]
pub struct Comment {
    pub id: i64,
    pub issue_id: i64,
    pub author_id: i64,
    pub body: String,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
}

/// `POST …/issues/{number}/transfer` request body.
#[derive(Debug, Clone, Serialize)]
pub struct TransferIssueOptions {
    pub new_owner: String,
    pub repo_name: String,
}

/// `POST …/issues/{number}/develop` request body.
#[derive(Debug, Default, Clone, Serialize)]
pub struct DevelopIssueOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

/// Branch linked to an issue through `issue develop`.
#[derive(Debug, Clone, Deserialize)]
pub struct IssueBranch {
    pub name: String,
    /// Current OWNER/REPO of the branch, when supplied by the server.
    #[serde(default)]
    pub branch_repo: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
}

/// Response of `GET …/issues/{number}/branches`.
#[derive(Debug, Clone, Deserialize)]
pub struct IssueBranches {
    #[serde(default)]
    pub branches: Vec<IssueBranch>,
}

/// Accessor for issue endpoints of one repository.
pub struct Issues<'a> {
    client: &'a Client,
    owner: String,
    repo: String,
}

impl Client {
    /// Issue endpoints of `owner/repo`.
    pub fn issues(&self, owner: &str, repo: &str) -> Issues<'_> {
        Issues {
            client: self,
            owner: owner.to_string(),
            repo: repo.to_string(),
        }
    }
}

/// Repository-local relationships. Dependencies point from the blocked
/// issue to its blocker, using issue numbers rather than database IDs.
#[derive(Debug, Clone, Copy)]
pub enum RelationChange {
    SetParent(i64),
    ClearParent,
    AddDependency(i64),
    RemoveDependency(i64),
}

impl Issues<'_> {
    /// `GET …/issue_templates` — raw array of discovered issue templates.
    pub async fn templates_raw(&self) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::GET,
                &format!("{}/issue_templates", repo_path(&self.owner, &self.repo)),
                None,
            )
            .await
    }

    fn issues_path(&self) -> String {
        format!("{}/issues", repo_path(&self.owner, &self.repo))
    }

    /// Read the parent, children and both directions of blocking edges.
    pub async fn relations(&self, number: i64) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::GET,
                &format!("{}/relations", self.issue_path(number)),
                None,
            )
            .await
    }

    /// Apply one change and return the server's updated relationship view.
    pub async fn change_relation(
        &self,
        number: i64,
        change: RelationChange,
        expected: Option<&str>,
    ) -> Result<Value, Error> {
        use crate::Method;
        use serde_json::json;
        let (method, suffix, body) = match change {
            RelationChange::SetParent(parent) => {
                (Method::PUT, "parent".into(), Some(json!({"parent":parent})))
            }
            RelationChange::ClearParent => (Method::DELETE, "parent".into(), None),
            RelationChange::AddDependency(blocker) => (
                Method::POST,
                "dependencies".into(),
                Some(json!({"depends_on":blocker})),
            ),
            RelationChange::RemoveDependency(blocker) => {
                (Method::DELETE, format!("dependencies/{blocker}"), None)
            }
        };
        let mut path = format!("{}/{suffix}", self.issue_path(number));
        if let Some(token) = expected {
            path.push('?');
            path.push_str(
                &url::form_urlencoded::Serializer::new(String::new())
                    .append_pair("expected_updated_at", token)
                    .finish(),
            );
        }
        self.client.send(method, &path, body.as_ref()).await
    }

    fn issue_path(&self, number: i64) -> String {
        format!("{}/issues/{number}", repo_path(&self.owner, &self.repo))
    }

    /// Atomically close an issue with a reason and optional comment.
    pub async fn close_with_metadata_raw(&self, number: i64, body: &Value) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/close", self.issue_path(number)),
                Some(body),
            )
            .await
    }

    fn comments_path(&self, number: i64) -> String {
        format!("{}/comments", self.issue_path(number))
    }

    fn comment_path(&self, comment_id: i64) -> String {
        format!(
            "{}/issues/comments/{comment_id}",
            repo_path(&self.owner, &self.repo)
        )
    }

    /// List issues with filters (paginated).
    pub fn list(&self, filter: &IssueListFilter) -> Paginator<Issue> {
        let query = filter.to_query();
        let path = if query.is_empty() {
            self.issues_path()
        } else {
            format!("{}?{query}", self.issues_path())
        };
        self.client.paginate(&path)
    }

    /// Raw JSON twin of [`Issues::list`].
    pub fn list_raw(&self, filter: &IssueListFilter) -> Paginator<Value> {
        let query = filter.to_query();
        let path = if query.is_empty() {
            self.issues_path()
        } else {
            format!("{}?{query}", self.issues_path())
        };
        self.client.paginate(&path)
    }

    /// List deleted issues. The server requires repository admin permission.
    pub fn deleted_raw(&self) -> Paginator<Value> {
        self.client
            .paginate(format!("{}/deleted", self.issues_path()))
    }

    /// Resolve the current issue coordinate, including a soft-deleted row.
    pub async fn lifecycle_raw(&self, number: i64) -> Result<Value, Error> {
        let path = format!("{}/lifecycle", self.issue_path(number));
        self.client.send(crate::Method::GET, &path, None).await
    }

    /// Change only the issue whose stable ID and version were reviewed.
    pub async fn set_lifecycle_raw(
        &self,
        number: i64,
        issue_id: i64,
        updated_at: &str,
        deleted: bool,
    ) -> Result<Value, Error> {
        let path = format!("{}/lifecycle", self.issue_path(number));
        let body = serde_json::json!({
            "expected_issue_id": issue_id,
            "expected_updated_at": updated_at,
            "deleted": deleted,
        });
        self.client
            .send(crate::Method::PUT, &path, Some(&body))
            .await
    }

    /// `GET …/issues/{number}`.
    pub async fn get(&self, number: i64) -> Result<Issue, Error> {
        self.client
            .send(crate::Method::GET, &self.issue_path(number), None)
            .await
    }

    /// Raw JSON twin of [`Issues::get`].
    pub async fn get_raw(&self, number: i64) -> Result<Value, Error> {
        self.client
            .send(crate::Method::GET, &self.issue_path(number), None)
            .await
    }

    /// `POST …/issues`.
    pub async fn create(&self, options: &CreateIssueOptions) -> Result<Issue, Error> {
        self.client
            .send(
                crate::Method::POST,
                &self.issues_path(),
                Some(&to_body(options)?),
            )
            .await
    }

    /// Raw JSON twin of [`Issues::create`].
    pub async fn create_raw(&self, options: &CreateIssueOptions) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &self.issues_path(),
                Some(&to_body(options)?),
            )
            .await
    }

    /// `PATCH …/issues/{number}` — close/reopen/edit.
    pub async fn update(&self, number: i64, options: &UpdateIssueOptions) -> Result<Issue, Error> {
        self.client
            .send(
                crate::Method::PATCH,
                &self.issue_path(number),
                Some(&to_body(options)?),
            )
            .await
    }

    /// Raw JSON twin of [`Issues::update`].
    pub async fn update_raw(
        &self,
        number: i64,
        options: &UpdateIssueOptions,
    ) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::PATCH,
                &self.issue_path(number),
                Some(&to_body(options)?),
            )
            .await
    }

    /// `GET …/issues/{number}/comments` — plain array.
    pub async fn comments(&self, number: i64) -> Result<Vec<Comment>, Error> {
        self.client
            .send(crate::Method::GET, &self.comments_path(number), None)
            .await
    }

    /// Raw JSON twin of [`Issues::comments`].
    pub async fn comments_raw(&self, number: i64) -> Result<Value, Error> {
        self.client
            .send(crate::Method::GET, &self.comments_path(number), None)
            .await
    }

    /// `POST …/issues/{number}/comments`.
    pub async fn add_comment(&self, number: i64, body: &str) -> Result<Comment, Error> {
        self.client
            .send(
                crate::Method::POST,
                &self.comments_path(number),
                Some(&serde_json::json!({ "body": body })),
            )
            .await
    }

    /// Raw JSON twin of [`Issues::add_comment`].
    pub async fn add_comment_raw(&self, number: i64, body: &str) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &self.comments_path(number),
                Some(&serde_json::json!({ "body": body })),
            )
            .await
    }

    /// `PATCH …/issues/comments/{comment_id}` — edit an own comment.
    pub async fn update_comment(&self, comment_id: i64, body: &str) -> Result<Comment, Error> {
        self.client
            .send(
                crate::Method::PATCH,
                &self.comment_path(comment_id),
                Some(&serde_json::json!({ "body": body })),
            )
            .await
    }

    /// Raw JSON twin of [`Issues::update_comment`].
    pub async fn update_comment_raw(&self, comment_id: i64, body: &str) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::PATCH,
                &self.comment_path(comment_id),
                Some(&serde_json::json!({ "body": body })),
            )
            .await
    }

    /// `DELETE …/issues/comments/{comment_id}` — delete an own comment.
    pub async fn delete_comment(&self, comment_id: i64) -> Result<Value, Error> {
        let bytes = self
            .client
            .raw(crate::Method::DELETE, &self.comment_path(comment_id), None)
            .await?;
        crate::error::json_or_null(&bytes)
    }

    /// `POST …/issues/{number}/pin`.
    pub async fn pin(&self, number: i64) -> Result<Issue, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/pin", self.issue_path(number)),
                None,
            )
            .await
    }

    /// Raw JSON twin of [`Issues::pin`].
    pub async fn pin_raw(&self, number: i64) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/pin", self.issue_path(number)),
                None,
            )
            .await
    }

    /// `POST …/issues/{number}/unpin`.
    pub async fn unpin(&self, number: i64) -> Result<Issue, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/unpin", self.issue_path(number)),
                None,
            )
            .await
    }

    /// Raw JSON twin of [`Issues::unpin`].
    pub async fn unpin_raw(&self, number: i64) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/unpin", self.issue_path(number)),
                None,
            )
            .await
    }

    /// `POST …/issues/{number}/lock`.
    pub async fn lock(&self, number: i64) -> Result<Issue, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/lock", self.issue_path(number)),
                None,
            )
            .await
    }

    /// Raw JSON twin of [`Issues::lock`].
    pub async fn lock_raw(&self, number: i64) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/lock", self.issue_path(number)),
                None,
            )
            .await
    }

    /// `POST …/issues/{number}/unlock`.
    pub async fn unlock(&self, number: i64) -> Result<Issue, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/unlock", self.issue_path(number)),
                None,
            )
            .await
    }

    /// Raw JSON twin of [`Issues::unlock`].
    pub async fn unlock_raw(&self, number: i64) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/unlock", self.issue_path(number)),
                None,
            )
            .await
    }

    /// `POST …/issues/{number}/transfer`.
    pub async fn transfer(
        &self,
        number: i64,
        options: &TransferIssueOptions,
    ) -> Result<Issue, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/transfer", self.issue_path(number)),
                Some(&to_body(options)?),
            )
            .await
    }

    /// Raw JSON twin of [`Issues::transfer`].
    pub async fn transfer_raw(
        &self,
        number: i64,
        options: &TransferIssueOptions,
    ) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/transfer", self.issue_path(number)),
                Some(&to_body(options)?),
            )
            .await
    }

    /// `GET …/issues/{number}/branches` — branches linked by `issue develop`.
    pub async fn develop_list(&self, number: i64) -> Result<IssueBranches, Error> {
        self.client
            .send(
                crate::Method::GET,
                &format!("{}/branches", self.issue_path(number)),
                None,
            )
            .await
    }

    /// Raw JSON twin of [`Issues::develop_list`].
    pub async fn develop_list_raw(&self, number: i64) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::GET,
                &format!("{}/branches", self.issue_path(number)),
                None,
            )
            .await
    }

    /// Create and link a branch in an explicitly selected repository on the same host.
    ///
    /// Verify support on the issue repository before sending the mutation. An
    /// older server would otherwise ignore the target and create a local branch.
    pub async fn develop_in_repo(
        &self,
        number: i64,
        options: &DevelopIssueOptions,
        branch_repo: &str,
    ) -> Result<Value, Error> {
        let capability = self.client.repos().get_raw(&self.owner, &self.repo).await?;
        if capability["supports_issue_branch_repo"] != true {
            return Err(Error::Config(
                "server does not support issue develop --branch-repo; upgrade IronForge. No branch was requested."
                    .into(),
            ));
        }
        let mut body = to_body(options)?;
        body["branch_repo"] = Value::from(branch_repo);
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/develop", self.issue_path(number)),
                Some(&body),
            )
            .await
    }

    /// `POST …/issues/{number}/develop` — create and link a branch.
    pub async fn develop(
        &self,
        number: i64,
        options: &DevelopIssueOptions,
    ) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/develop", self.issue_path(number)),
                Some(&to_body(options)?),
            )
            .await
    }
}
