//! Personal and organization cross-repository projects and their items.
//!
//! Every typed request has a `*_raw` twin returning the server's JSON value for
//! `--json` / `--jsonl` output, so unknown server fields survive unchanged.
//! Personal and organization projects reference issues and pull requests by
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

/// A project row with post-visibility item totals.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Project {
    pub id: i64,
    pub owner_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organization_id: Option<i64>,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub readme: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<String>,
    /// `open` or `closed`.
    pub state: String,
    #[serde(default)]
    pub is_template: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted_at: Option<String>,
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
    /// Exact decimal strings for number fields, plain strings for other fields.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub field_values: std::collections::BTreeMap<String, String>,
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
    pub search: Option<String>,
    /// `open`, `closed` or `all`.
    pub state: Option<String>,
    pub page: Option<u64>,
    pub per_page: Option<u64>,
}

impl ListProjectsOptions {
    pub(crate) fn to_query(&self) -> String {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        if let Some(search) = &self.search {
            query.append_pair("search", search);
        }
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
    pub search: Option<String>,
    /// Server-side combination of item predicates with matching counts.
    /// Explicit AND, OR, prefix negation and numeric conditions require
    /// the server capability `project_item_boolean_query`.
    pub query: Option<String>,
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

// Let the server validate the syntax. Here only match tokens that need
// negotiation, ignoring operators that occur inside quoted or escaped values.
fn needs_boolean_query(query: &str) -> bool {
    let needs_capability = |token: &str| {
        matches!(token, "OR" | "AND") || token.starts_with('-') || token.starts_with("field:")
    };
    let mut start = 0;
    let mut quote = None;
    let mut escaped = false;
    for (offset, ch) in query.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match (quote, ch) {
            (_, '\\') => escaped = true,
            (Some(delimiter), ch) if ch == delimiter => quote = None,
            (None, '"' | '\'') => quote = Some(ch),
            (None, ch) if ch.is_whitespace() => {
                if needs_capability(&query[start..offset]) {
                    return true;
                }
                start = offset + ch.len_utf8();
            }
            _ => {}
        }
    }
    needs_capability(&query[start..])
}

impl ListProjectItemsOptions {
    fn to_query(&self) -> String {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        if let Some(value) = &self.query {
            query.append_pair("query", value);
        }
        if let Some(search) = &self.search {
            query.append_pair("search", search);
        }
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
    /// Omit to leave unchanged or send null to clear.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub readme: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visibility: Option<String>,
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

/// Accessor for project endpoints in one namespace.
#[derive(Clone, Copy)]
pub struct Projects<'a> {
    client: &'a Client,
    organization_id: Option<i64>,
}

impl Client {
    /// Personal cross-repository project endpoints.
    pub fn projects(&self) -> Projects<'_> {
        Projects {
            client: self,
            organization_id: None,
        }
    }
}

impl<'a> Projects<'a> {
    /// Discover the project API capabilities using project read scope.
    pub async fn capabilities(&self, organization: Option<&str>) -> Result<Value, Error> {
        let mut path = "projects/capabilities/organization".to_owned();
        if let Some(organization) = organization {
            let query = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("organization", organization)
                .finish();
            path.push('?');
            path.push_str(&query);
        }
        match self.client.send(crate::Method::GET, &path, None).await {
            // Older releases serve the SPA for an unregistered GET route.
            Err(Error::Decode { body_snippet, .. })
                if body_snippet
                    .trim_start()
                    .to_ascii_lowercase()
                    .starts_with("<!doctype html") =>
            {
                Ok(serde_json::json!({}))
            }
            result => result,
        }
    }

    pub(crate) async fn require_capability(
        &self,
        capability: &str,
        operation: &str,
    ) -> Result<(), Error> {
        match self.capabilities(None).await {
            Ok(caps) if caps[capability] == true => Ok(()),
            Ok(_) | Err(Error::Api { status: 404, .. }) => Err(Error::Config(format!(
                "server does not support {operation}; upgrade IronForge"
            ))),
            Err(error) => Err(error),
        }
    }

    /// Resolve an organization name to a stable ID before issuing scoped requests.
    pub async fn for_organization(&self, name: &str) -> Result<Projects<'a>, Error> {
        let result = self.capabilities(Some(name)).await;
        let unsupported = || {
            Error::Config(
                "server does not advertise organization projects; upgrade IronForge".into(),
            )
        };
        let value = match result {
            Err(error)
                if error.is_not_found() && error.code() != Some("ORGANIZATION_NOT_FOUND") =>
            {
                return Err(unsupported());
            }
            result => result?,
        };
        if value["organization_projects"].as_bool() != Some(true) {
            return Err(unsupported());
        }
        let id = value["organization_id"]
            .as_i64()
            .filter(|id| *id > 0)
            .ok_or_else(|| Error::Config("server did not confirm the organization ID".into()))?;
        Ok(Self {
            client: self.client,
            organization_id: Some(id),
        })
    }

    /// Find the caller's project links to an Issue or PR by stable object ID.
    pub async fn object_links(&self, kind: &str, object_id: i64) -> Result<Value, Error> {
        if !matches!(kind, "issue" | "pr") || object_id <= 0 {
            return Err(Error::Config("invalid project link source".into()));
        }
        self.send(
            crate::Method::GET,
            &format!("projects/links/{kind}/{object_id}"),
            None,
        )
        .await
    }

    /// List a project's assigned and inherited roles.
    pub async fn roles(&self, project_id: i64) -> Result<Value, Error> {
        self.send(
            crate::Method::GET,
            &format!("projects/{project_id}/roles"),
            None,
        )
        .await
    }

    /// Set a current organization member's project role.
    pub async fn set_role(
        &self,
        project_id: i64,
        member: &str,
        role: &str,
        expected_version: i64,
    ) -> Result<Value, Error> {
        let member = crate::path_segment(member);
        let path = format!("projects/{project_id}/roles/{member}");
        let body = serde_json::json!({"role": role, "expected_version": expected_version});
        self.send(crate::Method::PUT, &path, Some(&body)).await
    }

    /// Remove a current organization member's explicit grant.
    pub async fn remove_role(
        &self,
        project_id: i64,
        member: &str,
        expected_version: i64,
    ) -> Result<Value, Error> {
        let member = crate::path_segment(member);
        let path =
            format!("projects/{project_id}/roles/{member}?expected_version={expected_version}");
        self.send(crate::Method::DELETE, &path, None).await
    }

    /// Reuse a previously resolved stable organization ID. Each request still
    /// performs the server's current authorization and scope checks.
    pub fn with_organization_id(&self, organization_id: Option<i64>) -> Self {
        Self {
            client: self.client,
            organization_id,
        }
    }

    pub fn organization_id(&self) -> Option<i64> {
        self.organization_id
    }

    fn scoped_path(&self, path: &str) -> String {
        match self.organization_id {
            Some(id) => {
                let separator = if path.contains('?') { '&' } else { '?' };
                format!("{path}{separator}organization_id={id}")
            }
            None => path.to_owned(),
        }
    }

    pub(crate) async fn send<T: serde::de::DeserializeOwned>(
        &self,
        method: crate::Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<T, Error> {
        self.client
            .send(method, &self.scoped_path(path), body)
            .await
    }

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
        let page: Value = self
            .send(crate::Method::GET, &self.list_path(opts), None)
            .await?;
        let data = page["data"]
            .as_array()
            .ok_or_else(|| Error::Config("server did not return a scoped project list".into()))?;
        for project in data {
            self.check_organization(project)?;
        }
        Ok(page)
    }

    /// Typed twin of [`Projects::list_raw`] (one page).
    pub async fn list(&self, opts: &ListProjectsOptions) -> Result<ProjectsPage, Error> {
        let raw = self.list_raw(opts).await?;
        from_raw(raw)
    }

    /// Walk every page of the caller's projects with the given state filter.
    pub async fn list_all(&self, state: Option<&str>) -> Result<Vec<Project>, Error> {
        let mut all = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut total = None;
        let mut page = 1u64;
        loop {
            let opts = ListProjectsOptions {
                search: None,
                state: state.map(str::to_string),
                page: Some(page),
                per_page: Some(100),
            };
            let current: ProjectsPage = self.list(&opts).await?;
            // Name resolution must not use an incomplete or repeated page.
            let count = all.len() as u64 + current.data.len() as u64;
            if current.pagination.page != page
                || total.is_some_and(|n| n != current.pagination.total)
                || count > current.pagination.total
                || current.pagination.has_next != (count < current.pagination.total)
                || current.pagination.has_next != (page < current.pagination.total_pages)
                || (current.data.is_empty() && (page > 1 || current.pagination.total > 0))
                || current.data.iter().any(|project| !seen.insert(project.id))
            {
                return Err(Error::Config(
                    "project list changed or returned an incomplete page; retry the lookup".into(),
                ));
            }
            total = Some(current.pagination.total);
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
        let project = self
            .send(crate::Method::POST, &self.base(), Some(&body))
            .await?;
        self.check_organization(&project)?;
        Ok(project)
    }

    /// Typed twin of [`Projects::create_raw`].
    pub async fn create(&self, name: &str, description: Option<&str>) -> Result<Project, Error> {
        from_raw(self.create_raw(name, description).await?)
    }

    /// `GET /projects/{id}`.
    pub async fn get_raw(&self, project_id: i64) -> Result<Value, Error> {
        let project: Value = self
            .send(crate::Method::GET, &self.project_path(project_id), None)
            .await?;
        if project.get("id").and_then(Value::as_i64) != Some(project_id) {
            return Err(Error::Config(
                "server returned a different project ID".into(),
            ));
        }
        self.check_organization(&project)?;
        Ok(project)
    }

    pub(crate) fn check_organization(&self, project: &Value) -> Result<(), Error> {
        let actual = &project["organization_id"];
        match self.organization_id {
            Some(id) if actual.as_i64() != Some(id) => Err(Error::Config(
                "server returned a project outside the selected organization".into(),
            )),
            None if !actual.is_null() => Err(Error::Config(
                "server returned a project outside the selected personal namespace".into(),
            )),
            _ => Ok(()),
        }
    }

    /// Typed twin of [`Projects::get_raw`].
    pub async fn get(&self, project_id: i64) -> Result<Project, Error> {
        from_raw(self.get_raw(project_id).await?)
    }

    /// `PATCH /projects/{id}`.
    pub async fn update_raw(
        &self,
        project_id: i64,
        opts: &UpdateProjectOptions,
    ) -> Result<Value, Error> {
        if opts.readme.is_some() || opts.visibility.is_some() {
            self.require_capability(
                "project_presentation",
                "project README and visibility edits",
            )
            .await?;
        }
        let body = to_body(opts)?;
        self.send(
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
        from_raw(self.update_raw(project_id, opts).await?)
    }

    /// `POST /projects/{id}/close`.
    pub async fn close_raw(&self, project_id: i64, expected_version: i64) -> Result<Value, Error> {
        let body = to_body(&VersionBody { expected_version })?;
        self.send(
            crate::Method::POST,
            &format!("{}/close", self.project_path(project_id)),
            Some(&body),
        )
        .await
    }

    /// Typed twin of [`Projects::close_raw`].
    pub async fn close(&self, project_id: i64, expected_version: i64) -> Result<Project, Error> {
        self.send(
            crate::Method::POST,
            &format!("{}/close", self.project_path(project_id)),
            Some(&to_body(&VersionBody { expected_version })?),
        )
        .await
    }

    /// `POST /projects/{id}/reopen`.
    pub async fn reopen_raw(&self, project_id: i64, expected_version: i64) -> Result<Value, Error> {
        let body = to_body(&VersionBody { expected_version })?;
        self.send(
            crate::Method::POST,
            &format!("{}/reopen", self.project_path(project_id)),
            Some(&body),
        )
        .await
    }

    /// Typed twin of [`Projects::reopen_raw`].
    pub async fn reopen(&self, project_id: i64, expected_version: i64) -> Result<Project, Error> {
        self.send(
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
        if let Some(query) = &opts.query {
            let (capability, operation) = if needs_boolean_query(query) {
                (
                    "project_item_boolean_query",
                    "boolean or numeric project item queries",
                )
            } else {
                ("project_item_query", "project item queries")
            };
            self.require_capability(capability, operation).await?;
        }
        self.send(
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
        from_raw(self.items_raw(project_id, opts).await?)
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
        self.send(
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
        self.send(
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
        self.send(
            crate::Method::POST,
            &self.items_path(project_id),
            Some(&to_body(item)?),
        )
        .await
    }

    /// `GET /projects/{id}/items/{item_id}`.
    pub async fn item_raw(&self, project_id: i64, item_id: i64) -> Result<Value, Error> {
        self.send(
            crate::Method::GET,
            &self.item_path(project_id, item_id),
            None,
        )
        .await
    }

    /// Typed twin of [`Projects::item_raw`].
    pub async fn item(&self, project_id: i64, item_id: i64) -> Result<ProjectItem, Error> {
        self.send(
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
        self.send(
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
        self.send(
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
        self.send(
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
        let bytes = self
            .client
            .raw(crate::Method::DELETE, &self.scoped_path(&path), None)
            .await?;
        crate::error::json_or_null(&bytes)?;
        Ok(())
    }
}

fn from_raw<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, Error> {
    serde_json::from_value(value).map_err(|source| Error::Decode {
        body_snippet: String::new(),
        source,
    })
}
