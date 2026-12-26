//! Personal cross-repository projects (`/projects`) and their items.
//!
//! Every typed request has a `*_raw` twin returning the server's JSON value for
//! `--json` / `--jsonl` output, so unknown server fields survive unchanged.
//! A project is owner-private; items reference issues and pull requests by
//! stable repository id + object id, and the server filters them by current
//! source visibility and the token's repository allow-list on every request.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::Error;
use crate::http::Client;
use crate::pagination::PaginationMeta;
use crate::repos::to_body;

/// Visible item totals per built-in status.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct ProjectStatusCounts {
    pub todo: u64,
    pub in_progress: u64,
    pub done: u64,
}

impl ProjectStatusCounts {
    pub fn total(&self) -> u64 {
        self.todo + self.in_progress + self.done
    }
}

/// A personal project row with post-visibility item totals.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Project {
    pub id: i64,
    pub owner_id: i64,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    /// `open` or `closed`.
    pub state: String,
    pub version: i64,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub item_count: u64,
    #[serde(default)]
    pub status_counts: ProjectStatusCounts,
}

/// One page of the caller's projects.
#[derive(Debug, Clone, Deserialize)]
pub struct ProjectsPage {
    pub data: Vec<Project>,
    pub pagination: PaginationMeta,
}

/// A project item resolved against its live source object.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ProjectItem {
    pub id: i64,
    pub project_id: i64,
    pub source_repo_id: i64,
    pub repo_owner: String,
    pub repo_name: String,
    /// `issue` or `pr`.
    pub object_type: String,
    pub object_id: i64,
    pub number: i64,
    pub title: String,
    pub object_state: String,
    /// `todo`, `in_progress` or `done`.
    pub status: String,
    #[serde(default)]
    pub note: Option<String>,
    /// Archive flag when supported by the server.
    #[serde(default)]
    pub archived: bool,
    pub version: i64,
    pub created_by: i64,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
}

/// One page of visible project items plus project-wide visible totals.
#[derive(Debug, Clone, Deserialize)]
pub struct ProjectItemsPage {
    pub data: Vec<ProjectItem>,
    pub pagination: PaginationMeta,
    #[serde(default)]
    pub item_count: u64,
    #[serde(default)]
    pub status_counts: ProjectStatusCounts,
}

/// Filters and pagination for `GET /projects`.
#[derive(Debug, Clone, Default)]
pub struct ListProjectsOptions {
    /// `open`, `closed` or `all`.
    pub state: Option<String>,
    pub page: Option<u64>,
    pub per_page: Option<u64>,
}

impl ListProjectsOptions {
    fn to_query(&self) -> String {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        if let Some(state) = self.state.as_deref().filter(|value| !value.is_empty()) {
            query.append_pair("state", state);
        }
        if let Some(page) = self.page {
            query.append_pair("page", &page.to_string());
        }
        if let Some(per_page) = self.per_page {
            query.append_pair("per_page", &per_page.to_string());
        }
        query.finish()
    }
}

/// Filters and pagination for `GET /projects/{id}/items`.
#[derive(Debug, Clone, Default)]
pub struct ListProjectItemsOptions {
    pub status: Option<String>,
    pub object_type: Option<String>,
    /// Current `owner/name` of a source repository.
    pub repo: Option<String>,
    pub assignee: Option<String>,
    pub label: Option<String>,
    pub object_state: Option<String>,
    pub archived: Option<bool>,
    pub page: Option<u64>,
    pub per_page: Option<u64>,
}

impl ListProjectItemsOptions {
    fn to_query(&self) -> String {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        if let Some(status) = self.status.as_deref().filter(|value| !value.is_empty()) {
            query.append_pair("status", status);
        }
        if let Some(kind) = self
            .object_type
            .as_deref()
            .filter(|value| !value.is_empty())
        {
            query.append_pair("type", kind);
        }
        if let Some(repo) = self.repo.as_deref().filter(|value| !value.is_empty()) {
            query.append_pair("repo", repo);
        }
        if let Some(value) = &self.assignee {
            query.append_pair("assignee", value);
        }
        if let Some(value) = &self.label {
            query.append_pair("label", value);
        }
        if let Some(value) = &self.object_state {
            query.append_pair("object_state", value);
        }
        if let Some(value) = self.archived {
            query.append_pair("archived", if value { "true" } else { "false" });
        }
        if let Some(page) = self.page {
            query.append_pair("page", &page.to_string());
        }
        if let Some(per_page) = self.per_page {
            query.append_pair("per_page", &per_page.to_string());
        }
        query.finish()
    }
}

/// `PATCH /projects/{id}` body. `description: Some(None)` serializes `null`
/// (clear it); `None` omits the field.
#[derive(Debug, Default, Serialize)]
pub struct UpdateProjectOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<Option<String>>,
    pub expected_version: i64,
}

/// `POST /projects/{id}/items` body.
#[derive(Debug, Clone, Serialize)]
pub struct AddProjectItem {
    /// Source repository as `owner/name`.
    pub repo: String,
    #[serde(rename = "type")]
    pub object_type: String,
    pub number: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// `PATCH /projects/{id}/items/{item_id}` body. `note: Some(None)` clears it.
#[derive(Debug, Default, Serialize)]
pub struct UpdateProjectItemOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<Option<String>>,
    pub expected_version: i64,
}

#[derive(Serialize)]
struct CreateProjectBody<'a> {
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<&'a str>,
}

#[derive(Serialize)]
struct VersionBody {
    expected_version: i64,
}

/// Accessor for the personal project endpoints.
pub struct Projects<'a> {
    client: &'a Client,
}

impl Client {
    /// Personal cross-repository project endpoints.
    pub fn projects(&self) -> Projects<'_> {
        Projects { client: self }
    }
}

impl Projects<'_> {
    fn base(&self) -> String {
        "projects".to_string()
    }

    fn project_path(&self, project_id: i64) -> String {
        format!("{}/{project_id}", self.base())
    }

    fn items_path(&self, project_id: i64) -> String {
        format!("{}/{project_id}/items", self.base())
    }

    fn item_path(&self, project_id: i64, item_id: i64) -> String {
        format!("{}/{project_id}/items/{item_id}", self.base())
    }

    fn list_path(&self, opts: &ListProjectsOptions) -> String {
        let query = opts.to_query();
        if query.is_empty() {
            self.base()
        } else {
            format!("{}?{query}", self.base())
        }
    }

    fn items_list_path(&self, project_id: i64, opts: &ListProjectItemsOptions) -> String {
        let query = opts.to_query();
        if query.is_empty() {
            self.items_path(project_id)
        } else {
            format!("{}?{query}", self.items_path(project_id))
        }
    }

    /// `GET /projects`.
    pub async fn list_raw(&self, opts: &ListProjectsOptions) -> Result<Value, Error> {
        self.client
            .send(crate::Method::GET, &self.list_path(opts), None)
            .await
    }

    /// Typed twin of [`Projects::list_raw`] (one page).
    pub async fn list(&self, opts: &ListProjectsOptions) -> Result<ProjectsPage, Error> {
        self.client
            .send(crate::Method::GET, &self.list_path(opts), None)
            .await
    }

    /// Walk every page of the caller's projects with the given state filter.
    pub async fn list_all(&self, state: Option<&str>) -> Result<Vec<Project>, Error> {
        let mut all = Vec::new();
        let mut page = 1u64;
        loop {
            let opts = ListProjectsOptions {
                state: state.map(str::to_string),
                page: Some(page),
                per_page: Some(100),
            };
            let current: ProjectsPage = self.list(&opts).await?;
            all.extend(current.data);
            if !current.pagination.has_next {
                break;
            }
            page += 1;
        }
        Ok(all)
    }

    /// `POST /projects`.
    pub async fn create_raw(&self, name: &str, description: Option<&str>) -> Result<Value, Error> {
        let body = to_body(&CreateProjectBody { name, description })?;
        self.client
            .send(crate::Method::POST, &self.base(), Some(&body))
            .await
    }

    /// Typed twin of [`Projects::create_raw`].
    pub async fn create(&self, name: &str, description: Option<&str>) -> Result<Project, Error> {
        self.client
            .send(
                crate::Method::POST,
                &self.base(),
                Some(&to_body(&CreateProjectBody { name, description })?),
            )
            .await
    }

    /// `GET /projects/{id}`.
    pub async fn get_raw(&self, project_id: i64) -> Result<Value, Error> {
        self.client
            .send(crate::Method::GET, &self.project_path(project_id), None)
            .await
    }

    /// Typed twin of [`Projects::get_raw`].
    pub async fn get(&self, project_id: i64) -> Result<Project, Error> {
        self.client
            .send(crate::Method::GET, &self.project_path(project_id), None)
            .await
    }

    /// `PATCH /projects/{id}`.
    pub async fn update_raw(
        &self,
        project_id: i64,
        opts: &UpdateProjectOptions,
    ) -> Result<Value, Error> {
        let body = to_body(opts)?;
        self.client
            .send(
                crate::Method::PATCH,
                &self.project_path(project_id),
                Some(&body),
            )
            .await
    }

    /// Typed twin of [`Projects::update_raw`].
    pub async fn update(
        &self,
        project_id: i64,
        opts: &UpdateProjectOptions,
    ) -> Result<Project, Error> {
        self.client
            .send(
                crate::Method::PATCH,
                &self.project_path(project_id),
                Some(&to_body(opts)?),
            )
            .await
    }

    /// `POST /projects/{id}/close`.
    pub async fn close_raw(&self, project_id: i64, expected_version: i64) -> Result<Value, Error> {
        let body = to_body(&VersionBody { expected_version })?;
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/close", self.project_path(project_id)),
                Some(&body),
            )
            .await
    }

    /// Typed twin of [`Projects::close_raw`].
    pub async fn close(&self, project_id: i64, expected_version: i64) -> Result<Project, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/close", self.project_path(project_id)),
                Some(&to_body(&VersionBody { expected_version })?),
            )
            .await
    }

    /// `POST /projects/{id}/reopen`.
    pub async fn reopen_raw(&self, project_id: i64, expected_version: i64) -> Result<Value, Error> {
        let body = to_body(&VersionBody { expected_version })?;
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/reopen", self.project_path(project_id)),
                Some(&body),
            )
            .await
    }

    /// Typed twin of [`Projects::reopen_raw`].
    pub async fn reopen(&self, project_id: i64, expected_version: i64) -> Result<Project, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/reopen", self.project_path(project_id)),
                Some(&to_body(&VersionBody { expected_version })?),
            )
            .await
    }

    /// `GET /projects/{id}/items`.
    pub async fn items_raw(
        &self,
        project_id: i64,
        opts: &ListProjectItemsOptions,
    ) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::GET,
                &self.items_list_path(project_id, opts),
                None,
            )
            .await
    }

    /// Typed twin of [`Projects::items_raw`] (one page).
    pub async fn items(
        &self,
        project_id: i64,
        opts: &ListProjectItemsOptions,
    ) -> Result<ProjectItemsPage, Error> {
        self.client
            .send(
                crate::Method::GET,
                &self.items_list_path(project_id, opts),
                None,
            )
            .await
    }

    /// `POST /projects/{id}/items`.
    /// Add only if the supplied number still refers to the expected object.
    /// Callers must first verify the server advertises stable item writes.
    pub async fn add_item_with_identity_raw(
        &self,
        project_id: i64,
        item: &AddProjectItem,
        expected_object_id: i64,
    ) -> Result<Value, Error> {
        let mut body = to_body(item)?;
        body["expected_object_id"] = serde_json::json!(expected_object_id);
        self.client
            .send(
                crate::Method::POST,
                &self.items_path(project_id),
                Some(&body),
            )
            .await
    }

    /// `POST /projects/{id}/items`.
    pub async fn add_item_raw(
        &self,
        project_id: i64,
        item: &AddProjectItem,
    ) -> Result<Value, Error> {
        let body = to_body(item)?;
        self.client
            .send(
                crate::Method::POST,
                &self.items_path(project_id),
                Some(&body),
            )
            .await
    }

    /// Typed twin of [`Projects::add_item_raw`].
    pub async fn add_item(
        &self,
        project_id: i64,
        item: &AddProjectItem,
    ) -> Result<ProjectItem, Error> {
        self.client
            .send(
                crate::Method::POST,
                &self.items_path(project_id),
                Some(&to_body(item)?),
            )
            .await
    }

    /// `GET /projects/{id}/items/{item_id}`.
    pub async fn item_raw(&self, project_id: i64, item_id: i64) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::GET,
                &self.item_path(project_id, item_id),
                None,
            )
            .await
    }

    /// Typed twin of [`Projects::item_raw`].
    pub async fn item(&self, project_id: i64, item_id: i64) -> Result<ProjectItem, Error> {
        self.client
            .send(
                crate::Method::GET,
                &self.item_path(project_id, item_id),
                None,
            )
            .await
    }

    /// `PATCH /projects/{id}/items/{item_id}`.
    pub async fn set_item_archived_raw(
        &self,
        project_id: i64,
        item_id: i64,
        expected_version: i64,
        archived: bool,
    ) -> Result<Value, Error> {
        let body = serde_json::json!({"expected_version": expected_version, "archived": archived});
        self.client
            .send(
                crate::Method::PATCH,
                &self.item_path(project_id, item_id),
                Some(&body),
            )
            .await
    }

    /// `PATCH /projects/{id}/items/{item_id}`.
    pub async fn update_item_raw(
        &self,
        project_id: i64,
        item_id: i64,
        opts: &UpdateProjectItemOptions,
    ) -> Result<Value, Error> {
        let body = to_body(opts)?;
        self.client
            .send(
                crate::Method::PATCH,
                &self.item_path(project_id, item_id),
                Some(&body),
            )
            .await
    }

    /// Typed twin of [`Projects::update_item_raw`].
    pub async fn update_item(
        &self,
        project_id: i64,
        item_id: i64,
        opts: &UpdateProjectItemOptions,
    ) -> Result<ProjectItem, Error> {
        self.client
            .send(
                crate::Method::PATCH,
                &self.item_path(project_id, item_id),
                Some(&to_body(opts)?),
            )
            .await
    }

    /// `DELETE /projects/{id}/items/{item_id}?expected_version=N`.
    pub async fn remove_item(
        &self,
        project_id: i64,
        item_id: i64,
        expected_version: i64,
    ) -> Result<(), Error> {
        let path = format!(
            "{}?expected_version={expected_version}",
            self.item_path(project_id, item_id)
        );
        let bytes = self.client.raw(crate::Method::DELETE, &path, None).await?;
        crate::error::json_or_null(&bytes)?;
        Ok(())
    }
}
