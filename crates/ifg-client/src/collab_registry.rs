//! Typed helpers for the collaboration template, coordination group,
//! health and live-search endpoints.
//!
//! They are thin wrappers over [`Collaboration::request`]: the server's JSON
//! is returned unchanged (`Value`), credentials stay in the same headers and
//! session credentials are still only attached when the caller passes them.

use serde_json::Value;

use crate::collab::{segment, Collaboration};
use crate::{Error, Method, SessionCredentials};

fn with_query(path: &str, params: &[(&str, Option<String>)]) -> String {
    let mut encoded = url::form_urlencoded::Serializer::new(String::new());
    for (key, value) in params {
        if let Some(value) = value {
            encoded.append_pair(key, value);
        }
    }
    let query = encoded.finish();
    if query.is_empty() {
        path.to_string()
    } else {
        format!("{path}?{query}")
    }
}

impl Collaboration<'_> {
    /// `GET …/collaboration/templates`.
    pub async fn list_templates(
        &self,
        limit: Option<u64>,
        cursor: Option<&str>,
    ) -> Result<Value, Error> {
        let path = with_query(
            "templates",
            &[
                ("limit", limit.map(|n| n.to_string())),
                ("cursor", cursor.map(str::to_string)),
            ],
        );
        self.request(Method::GET, &path, None, None).await
    }

    /// `GET …/collaboration/templates/{id}?version=`.
    pub async fn get_template(&self, id: &str, version: Option<i64>) -> Result<Value, Error> {
        let path = with_query(
            &format!("templates/{}", segment(id)),
            &[("version", version.map(|n| n.to_string()))],
        );
        self.request(Method::GET, &path, None, None).await
    }

    /// `POST …/collaboration/templates` (repository admin).
    pub async fn create_template(&self, body: &Value) -> Result<Value, Error> {
        self.request(Method::POST, "templates", Some(body), None)
            .await
    }

    /// `POST …/collaboration/templates/{id}/versions` (repository admin).
    pub async fn new_template_version(&self, id: &str, body: &Value) -> Result<Value, Error> {
        self.request(
            Method::POST,
            &format!("templates/{}/versions", segment(id)),
            Some(body),
            None,
        )
        .await
    }

    /// `POST …/collaboration/tasks/from-template`. The route requires the
    /// acting session's credentials.
    pub async fn create_task_from_template(
        &self,
        body: &Value,
        session: &SessionCredentials,
    ) -> Result<Value, Error> {
        self.request(
            Method::POST,
            "tasks/from-template",
            Some(body),
            Some(session),
        )
        .await
    }

    /// `GET …/collaboration/tasks/{id}/template`.
    pub async fn task_template(&self, task_id: &str) -> Result<Value, Error> {
        self.request(
            Method::GET,
            &format!("tasks/{}/template", segment(task_id)),
            None,
            None,
        )
        .await
    }

    /// `GET …/collaboration/groups`: one page of group summaries at this anchor.
    pub async fn list_groups(
        &self,
        limit: Option<u64>,
        cursor: Option<&str>,
    ) -> Result<Value, Error> {
        let path = with_query(
            "groups",
            &[
                ("limit", limit.map(|n| n.to_string())),
                ("cursor", cursor.map(str::to_string)),
            ],
        );
        self.request(Method::GET, &path, None, None).await
    }

    /// `POST …/collaboration/groups`.
    pub async fn create_group(
        &self,
        body: &Value,
        session: Option<&SessionCredentials>,
    ) -> Result<Value, Error> {
        self.request(Method::POST, "groups", Some(body), session)
            .await
    }

    /// `GET …/collaboration/groups/{id}?limit=`.
    pub async fn get_group(&self, id: &str, limit: Option<u64>) -> Result<Value, Error> {
        let path = with_query(
            &format!("groups/{}", segment(id)),
            &[("limit", limit.map(|n| n.to_string()))],
        );
        self.request(Method::GET, &path, None, None).await
    }

    /// `GET …/collaboration/groups/{id}/links`.
    pub async fn group_links(
        &self,
        id: &str,
        limit: Option<u64>,
        cursor: Option<&str>,
    ) -> Result<Value, Error> {
        let path = with_query(
            &format!("groups/{}/links", segment(id)),
            &[
                ("limit", limit.map(|n| n.to_string())),
                ("cursor", cursor.map(str::to_string)),
            ],
        );
        self.request(Method::GET, &path, None, None).await
    }

    /// `POST …/collaboration/groups/{id}/links`.
    pub async fn add_group_link(
        &self,
        id: &str,
        body: &Value,
        session: Option<&SessionCredentials>,
    ) -> Result<Value, Error> {
        self.request(
            Method::POST,
            &format!("groups/{}/links", segment(id)),
            Some(body),
            session,
        )
        .await
    }

    /// `DELETE …/collaboration/groups/{id}/links/{link_id}` (the request
    /// body carries the idempotency key and expected group version).
    pub async fn remove_group_link(
        &self,
        id: &str,
        link_id: &str,
        body: &Value,
        session: Option<&SessionCredentials>,
    ) -> Result<Value, Error> {
        self.request(
            Method::DELETE,
            &format!("groups/{}/links/{}", segment(id), segment(link_id)),
            Some(body),
            session,
        )
        .await
    }

    /// `GET …/collaboration/health`.
    pub async fn health(
        &self,
        from: Option<&str>,
        to: Option<&str>,
        metrics: Option<&str>,
    ) -> Result<Value, Error> {
        let path = with_query(
            "health",
            &[
                ("from", from.map(str::to_string)),
                ("to", to.map(str::to_string)),
                ("metrics", metrics.map(str::to_string)),
            ],
        );
        self.request(Method::GET, &path, None, None).await
    }

    /// `GET …/collaboration/health/tasks`.
    pub async fn health_tasks(
        &self,
        metric: &str,
        from: Option<&str>,
        to: Option<&str>,
        limit: Option<u64>,
        cursor: Option<&str>,
    ) -> Result<Value, Error> {
        let path = with_query(
            "health/tasks",
            &[
                ("metric", Some(metric.to_string())),
                ("from", from.map(str::to_string)),
                ("to", to.map(str::to_string)),
                ("limit", limit.map(|n| n.to_string())),
                ("cursor", cursor.map(str::to_string)),
            ],
        );
        self.request(Method::GET, &path, None, None).await
    }

    /// `POST …/collaboration/health/baseline`.
    pub async fn health_baseline(&self) -> Result<Value, Error> {
        self.request(Method::POST, "health/baseline", None, None)
            .await
    }

    /// `GET …/collaboration/search`.
    pub async fn search(
        &self,
        kind: &str,
        q: &str,
        limit: Option<u64>,
        cursor: Option<&str>,
    ) -> Result<Value, Error> {
        let path = with_query(
            "search",
            &[
                ("kind", Some(kind.to_string())),
                ("q", Some(q.to_string())),
                ("limit", limit.map(|n| n.to_string())),
                ("cursor", cursor.map(str::to_string)),
            ],
        );
        self.request(Method::GET, &path, None, None).await
    }
}
