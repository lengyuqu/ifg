//! Project associations, templates and recoverable deletion.

use serde_json::{json, Value};

use crate::{Error, ListProjectsOptions, Method, Projects};

#[derive(Debug, Clone, Copy)]
pub enum ProjectLinkKind {
    Repository,
    Team,
}

impl ProjectLinkKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Repository => "repository",
            Self::Team => "team",
        }
    }
}

impl Projects<'_> {
    /// Old servers may silently ignore template filters and draft copy options.
    pub async fn require_lifecycle(&self) -> Result<(), Error> {
        let unsupported = || {
            Error::Config("server does not advertise project_lifecycle; upgrade IronForge".into())
        };
        match self.capabilities(None).await {
            Ok(caps) if caps["project_lifecycle"] == true => Ok(()),
            Ok(_) => Err(unsupported()),
            Err(error) if error.is_not_found() => Err(unsupported()),
            Err(error) => Err(error),
        }
    }

    /// List visible templates. Check server capability before calling.
    pub async fn templates_raw(&self, opts: &ListProjectsOptions) -> Result<Value, Error> {
        self.lifecycle_page(&format!("projects?templates=true&{}", opts.to_query()))
            .await
    }

    /// List recoverable projects, optionally selecting a single stable ID.
    pub async fn deleted_raw(
        &self,
        id: Option<i64>,
        page: u64,
        per_page: u64,
    ) -> Result<Value, Error> {
        let mut path = format!("projects/deleted?page={page}&per_page={per_page}");
        if let Some(id) = id {
            path.push_str(&format!("&id={id}"));
        }
        self.lifecycle_page(&path).await
    }

    async fn lifecycle_page(&self, path: &str) -> Result<Value, Error> {
        let page: Value = self.send(Method::GET, path, None).await?;
        let data = page["data"]
            .as_array()
            .ok_or_else(|| Error::Config("server did not return a project list".into()))?;
        for project in data {
            self.check_organization(project)?;
        }
        Ok(page)
    }

    /// List explicit project associations after server-side visibility checks.
    pub async fn links(&self, id: i64) -> Result<Value, Error> {
        self.send(Method::GET, &format!("projects/{id}/links"), None)
            .await
    }

    /// Associate a repository or a same-organization team with the project.
    pub async fn set_link(
        &self,
        id: i64,
        kind: ProjectLinkKind,
        target: &str,
        linked: bool,
    ) -> Result<Value, Error> {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("kind", kind.as_str())
            .append_pair("target", target)
            .finish();
        let path = format!("projects/{id}/links?{query}");
        let method = if linked { Method::PUT } else { Method::DELETE };
        self.send(method, &path, None).await
    }

    /// Set or clear the template marker at the version last read.
    pub async fn set_template(
        &self,
        id: i64,
        is_template: bool,
        expected_version: i64,
    ) -> Result<Value, Error> {
        let body = json!({"is_template": is_template, "expected_version": expected_version});
        self.lifecycle_write(Method::PUT, &format!("projects/{id}/template"), Some(&body))
            .await
    }

    /// Move the project to the recycle bin at the version last read.
    pub async fn delete_project(&self, id: i64, expected_version: i64) -> Result<Value, Error> {
        self.lifecycle_write(
            Method::DELETE,
            &format!("projects/{id}?expected_version={expected_version}"),
            None,
        )
        .await
    }

    /// Restore a recoverable project at the version last read.
    pub async fn restore_project(&self, id: i64, expected_version: i64) -> Result<Value, Error> {
        let body = json!({"expected_version": expected_version});
        self.lifecycle_write(Method::POST, &format!("projects/{id}/restore"), Some(&body))
            .await
    }

    async fn lifecycle_write(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, Error> {
        let project = self.send(method, path, body).await?;
        self.check_organization(&project)?;
        Ok(project)
    }
}
