//! Resolve requested columns in the selected project's field definitions.

use ifg_client::PlanningCollection;
use serde::Deserialize;

use super::{clean, planning, ProjectContext};
use crate::error::AppError;

#[derive(Clone, Debug, Deserialize)]
pub(super) struct Column {
    pub key: String,
    pub name: String,
}

pub(super) async fn resolve(
    ctx: &ProjectContext<'_>,
    project_id: i64,
    names: &[String],
    ids: &[String],
) -> Result<Vec<Column>, AppError> {
    if names.is_empty() && ids.is_empty() {
        return Ok(Vec::new());
    }
    planning::require(ctx.client, "project_planning").await?;
    let mut definitions: Vec<Column> = super::parse(
        ctx.client
            .planning_definitions(project_id, PlanningCollection::Fields)
            .await?,
        "project fields",
    )?;
    definitions.push(Column {
        key: "status".into(),
        name: "Status".into(),
    });
    resolve_columns(&definitions, names, ids)
}

fn resolve_columns(
    definitions: &[Column],
    names: &[String],
    ids: &[String],
) -> Result<Vec<Column>, AppError> {
    let mut columns: Vec<Column> = Vec::new();
    for (selector, by_id) in names
        .iter()
        .map(|name| (name, false))
        .chain(ids.iter().map(|id| (id, true)))
    {
        let matches: Vec<&Column> = definitions
            .iter()
            .filter(|field| if by_id { &field.key } else { &field.name } == selector)
            .collect();
        let field = match matches.as_slice() {
            [field] => *field,
            [] => {
                return Err(AppError::Usage(format!(
                    "unknown project field '{}'; use projects field list for exact names and keys",
                    clean(selector, 80)
                )));
            }
            many => {
                let keys = many
                    .iter()
                    .map(|field| clean(&field.key, 64))
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(AppError::Usage(format!(
                    "project field '{}' is ambiguous; use --field-id with one of {keys}",
                    clean(selector, 80)
                )));
            }
        };
        // Status is already in the default table.
        if field.key != "status" && columns.iter().all(|column| column.key != field.key) {
            columns.push(field.clone());
        }
    }
    Ok(columns)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_names_and_keys_resolve_without_guessing() {
        let fields = [
            Column {
                key: "status".into(),
                name: "Status".into(),
            },
            Column {
                key: "priority".into(),
                name: "Release Priority".into(),
            },
            Column {
                key: "legacy_priority".into(),
                name: "Release Priority".into(),
            },
            Column {
                key: "team".into(),
                name: "Owning Team".into(),
            },
        ];
        let resolved = resolve_columns(
            &fields,
            &["Owning Team".into()],
            &["priority".into(), "team".into(), "status".into()],
        )
        .unwrap();
        assert_eq!(
            resolved
                .iter()
                .map(|field| field.key.as_str())
                .collect::<Vec<_>>(),
            ["team", "priority"]
        );
        for name in ["Release Priority", "owning team", "priority"] {
            assert!(resolve_columns(&fields, &[name.into()], &[]).is_err());
        }
        assert!(resolve_columns(&fields, &[], &["unknown".into()]).is_err());
    }
}
