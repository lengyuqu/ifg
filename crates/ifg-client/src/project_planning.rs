//! Planning and draft endpoints for cross-repository projects.

use serde_json::{json, Value};

use crate::{Error, Method, Projects};

/// Project schema collections that use the project version for writes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PlanningCollection {
    Fields,
    Iterations,
}

impl PlanningCollection {
    fn segment(self) -> &'static str {
        match self {
            Self::Fields => "fields",
            Self::Iterations => "iterations",
        }
    }
}

impl Projects<'_> {
    /// Read field or iteration definitions.
    pub async fn planning_definitions(
        &self,
        project_id: i64,
        collection: PlanningCollection,
    ) -> Result<Value, Error> {
        let path = format!("projects/{project_id}/{}", collection.segment());
        self.send(Method::GET, &path, None).await
    }

    /// Create a field or iteration definition.
    pub async fn create_planning_definition(
        &self,
        project_id: i64,
        collection: PlanningCollection,
        body: &Value,
    ) -> Result<Value, Error> {
        if collection == PlanningCollection::Fields && body["kind"] == "number" {
            self.require_capability("project_number_fields", "number project fields")
                .await?;
        }
        let path = format!("projects/{project_id}/{}", collection.segment());
        self.send(Method::POST, &path, Some(body)).await
    }

    /// Edit a field or iteration definition with the previously read project version.
    pub async fn update_planning_definition(
        &self,
        project_id: i64,
        collection: PlanningCollection,
        key: &str,
        body: &Value,
    ) -> Result<Value, Error> {
        let key = crate::path_segment(key);
        let path = format!("projects/{project_id}/{}/{key}", collection.segment());
        self.send(Method::PATCH, &path, Some(body)).await
    }

    /// Remove a field or iteration definition with the previously read project version.
    pub async fn remove_planning_definition(
        &self,
        project_id: i64,
        collection: PlanningCollection,
        key: &str,
        expected_version: i64,
    ) -> Result<Value, Error> {
        let key = crate::path_segment(key);
        let path = format!(
            "projects/{project_id}/{}/{key}?expected_version={expected_version}",
            collection.segment()
        );
        self.send(Method::DELETE, &path, None).await
    }

    /// Change custom field values or iteration assignment on a source item.
    pub async fn update_item_planning(
        &self,
        project_id: i64,
        item_id: i64,
        body: &Value,
    ) -> Result<Value, Error> {
        let path = format!("projects/{project_id}/items/{item_id}/planning");
        self.send(Method::PATCH, &path, Some(body)).await
    }

    /// List drafts visible to the current actor and token.
    pub async fn drafts(&self, project_id: i64, include_converted: bool) -> Result<Value, Error> {
        let path = format!("projects/{project_id}/drafts?include_converted={include_converted}");
        self.send(Method::GET, &path, None).await
    }

    /// Read a draft without resolving a repository.
    pub async fn draft(&self, project_id: i64, draft_id: i64) -> Result<Value, Error> {
        let path = format!("projects/{project_id}/drafts/{draft_id}");
        self.send(Method::GET, &path, None).await
    }

    /// Add a draft with an optional body.
    pub async fn create_draft(
        &self,
        project_id: i64,
        title: &str,
        body: Option<&str>,
    ) -> Result<Value, Error> {
        let path = format!("projects/{project_id}/drafts");
        self.send(
            Method::POST,
            &path,
            Some(&json!({"title": title, "body": body})),
        )
        .await
    }

    /// Edit or archive a draft with the previously read draft version.
    pub async fn update_draft(
        &self,
        project_id: i64,
        draft_id: i64,
        body: &Value,
    ) -> Result<Value, Error> {
        let path = format!("projects/{project_id}/drafts/{draft_id}");
        self.send(Method::PATCH, &path, Some(body)).await
    }

    /// Convert a draft to an issue, or return the result of an earlier conversion.
    pub async fn convert_draft(
        &self,
        project_id: i64,
        draft_id: i64,
        repo: &str,
        expected_version: i64,
    ) -> Result<Value, Error> {
        let path = format!("projects/{project_id}/drafts/{draft_id}/convert");
        let body = json!({"repo": repo, "expected_version": expected_version});
        self.send(Method::POST, &path, Some(&body)).await
    }

    /// Create a new project from the source project's field and iteration definitions.
    pub async fn copy_structure(
        &self,
        source_id: i64,
        source_organization_id: Option<i64>,
        name: &str,
        description: Option<&str>,
    ) -> Result<Value, Error> {
        self.copy_from(source_id, source_organization_id, name, description, false)
            .await
    }

    /// Copy definitions and unconverted drafts after verifying server support.
    pub async fn copy_with_drafts(
        &self,
        source_id: i64,
        source_organization_id: Option<i64>,
        name: &str,
        description: Option<&str>,
    ) -> Result<Value, Error> {
        self.require_lifecycle().await?;
        self.copy_from(source_id, source_organization_id, name, description, true)
            .await
    }

    async fn copy_from(
        &self,
        source_id: i64,
        source_organization_id: Option<i64>,
        name: &str,
        description: Option<&str>,
        drafts: bool,
    ) -> Result<Value, Error> {
        let mut body = json!({
            "source_project_id": source_id,
            "source_organization_id": source_organization_id,
            "name": name,
            "description": description
        });
        if drafts {
            body["drafts"] = json!(true);
        }
        let project = self
            .send(Method::POST, "projects/copy", Some(&body))
            .await?;
        self.check_organization(&project)?;
        Ok(project)
    }
}
