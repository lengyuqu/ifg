//! `ifg variable …`: repository CI variables (ordinary configuration).
//!
//! A variable is either repository-wide or scoped to one deployment
//! environment (`--environment`). At job runtime an environment value
//! overrides the repository value, and a secret with the same name overrides
//! both. Values are shown because variables are not secrets.

use serde_json::{json, Value};

use super::{
    bootstrap, confirm, map_ci_not_found, normalize_environment, show, validate_ci_name,
    validate_variable_value,
};
use crate::cli::{Cli, VariableCommand};
use crate::context::resolve_repo;
use crate::error::AppError;
use crate::output;

pub async fn run(command: &VariableCommand, cli: &Cli) -> Result<(), AppError> {
    let ctx = bootstrap(cli)?;
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    let structured = cli.json || cli.template.is_some();
    match command {
        VariableCommand::List { environment } => {
            let environment = normalize_environment(environment.as_deref())?;
            let variables = ctx.client.variables(&repo.owner, &repo.name);
            if structured {
                let value = variables
                    .list_raw(environment.as_deref())
                    .await
                    .map_err(|error| map_ci_not_found(error, "`ifg variable`", "CI variables"))?;
                show(cli, &value);
                return Ok(());
            }
            let items = variables
                .list(environment.as_deref())
                .await
                .map_err(|error| map_ci_not_found(error, "`ifg variable`", "CI variables"))?;
            if items.is_empty() {
                output::line!("No CI variables in {repo}.");
                return Ok(());
            }
            let rows: Vec<Vec<String>> = items
                .iter()
                .map(|variable| {
                    vec![
                        variable.name.clone(),
                        scope_label(variable.environment.as_deref()),
                        variable.value.clone(),
                        short_date(variable.updated_at.as_deref()),
                    ]
                })
                .collect();
            output::print_table(&["NAME", "SCOPE", "VALUE", "UPDATED"], &rows);
            Ok(())
        }
        VariableCommand::Get { name, environment } => {
            validate_ci_name("variable", name)?;
            let environment = normalize_environment(environment.as_deref())?;
            let value = ctx
                .client
                .variables(&repo.owner, &repo.name)
                .get_raw(name, environment.as_deref())
                .await
                .map_err(|error| map_ci_not_found(error, "`ifg variable`", "CI variable"))?;
            if structured {
                show(cli, &value);
                return Ok(());
            }
            let rows = vec![
                vec!["name".into(), text(&value, "name")],
                vec!["scope".into(), scope_label(value["environment"].as_str())],
                vec!["value".into(), text(&value, "value")],
                vec!["updated".into(), short_date(value["updated_at"].as_str())],
            ];
            output::print_table(&["FIELD", "VALUE"], &rows);
            Ok(())
        }
        VariableCommand::Set {
            name,
            value,
            environment,
        } => {
            validate_ci_name("variable", name)?;
            validate_variable_value(value)?;
            let environment = normalize_environment(environment.as_deref())?;
            let result = ctx
                .client
                .variables(&repo.owner, &repo.name)
                .set_raw(name, value, environment.as_deref())
                .await
                .map_err(|error| map_ci_not_found(error, "`ifg variable set`", "CI variables"))?;
            if structured {
                show(cli, &result);
            } else {
                output::line!(
                    "Set variable {name} ({}) in {repo}.",
                    scope_label(environment.as_deref())
                );
            }
            Ok(())
        }
        VariableCommand::Delete {
            name,
            environment,
            yes,
        } => {
            validate_ci_name("variable", name)?;
            let environment = normalize_environment(environment.as_deref())?;
            if !yes
                && !confirm(&format!(
                "Delete variable {name} ({}) from {repo}? Future jobs will no longer receive it.",
                scope_label(environment.as_deref())
            ))? {
                output::line!("Aborted.");
                return Ok(());
            }
            ctx.client
                .variables(&repo.owner, &repo.name)
                .delete_raw(name, environment.as_deref())
                .await
                .map_err(|error| map_ci_not_found(error, "`ifg variable delete`", "CI variable"))?;
            if structured {
                let mut result = json!({"deleted": true, "name": name});
                if let Some(env) = &environment {
                    result["environment"] = json!(env);
                }
                show(cli, &result);
            } else {
                output::line!(
                    "Deleted variable {name} ({}).",
                    scope_label(environment.as_deref())
                );
            }
            Ok(())
        }
    }
}

fn scope_label(environment: Option<&str>) -> String {
    match environment {
        Some(env) if !env.is_empty() => env.to_string(),
        _ => "(repository)".to_string(),
    }
}

fn short_date(iso: Option<&str>) -> String {
    crate::output::human_time(iso)
}

fn text(value: &Value, key: &str) -> String {
    match value.get(key) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) | None => "—".into(),
        Some(other) => other.to_string(),
    }
}
