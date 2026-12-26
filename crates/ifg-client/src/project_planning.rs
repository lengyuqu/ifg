//! Planning and draft endpoints for cross-repository projects.

use serde_json::Value;

use crate::{Error, Method, Projects};

/// Project schema collections that use the project version for writes.
#[derive(Clone, Copy)]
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
}
