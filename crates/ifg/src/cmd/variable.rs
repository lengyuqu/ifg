//! `ifg variable …`: organization, repository and environment CI variables.
//!
//! A variable is either repository-wide or scoped to one deployment
//! environment (`--environment`), or shared by an organization. Values of
//! Variables are visible via the management interface.

use serde_json::{json, Value};

use super::ci_scopes::{repository_scope, require_support, validate_target};
use super::dotenv::{batch_error_kind, import_entries, InputKind};
use super::{
    bootstrap, confirm, map_ci_not_found, normalize_environment, show, validate_ci_name,
    validate_variable_value,
};
use crate::cli::{Cli, VariableCommand};
use crate::context::resolve_repo;
use crate::error::AppError;
use crate::output;

pub async fn run(command: &VariableCommand, org: Option<&str>, cli: &Cli) -> Result<(), AppError> {
    let requested_environment = match command {
        VariableCommand::List { environment }
        | VariableCommand::Get { environment, .. }
        | VariableCommand::Set { environment, .. }
        | VariableCommand::Delete { environment, .. }
        | VariableCommand::Effective { environment } => environment.as_deref(),
    };
    validate_target(org, cli.repo.as_deref(), requested_environment)?;
    let environment = normalize_environment(requested_environment)?;
    let scope = match command {
        VariableCommand::Set { scope, .. } => repository_scope(org, scope)?,
        _ => None,
    };
    let batch = if let VariableCommand::Set {
        env_file: Some(path),
        ..
    } = command
    {
        Some(import_entries(path, InputKind::Variable)?)
    } else {
        None
    };
    match command {
        VariableCommand::Get { name, .. } | VariableCommand::Delete { name, .. } => {
            validate_ci_name("variable", name)?;
        }
        VariableCommand::Set {
            name: Some(name),
            value: Some(value),
            ..
        } => {
            validate_ci_name("variable", name)?;
            validate_variable_value(value)?;
        }
        VariableCommand::Effective { .. } if org.is_some() => {
            return Err(AppError::Usage(
                "variable effective requires a repository".into(),
            ));
        }
        _ => {}
    }
    let ctx = bootstrap(cli)?;
    let structured = cli.structured();
    let (variables, target) = if let Some(org) = org {
        (ctx.client.org_variables(org), format!("organization {org}"))
    } else {
        let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
        if matches!(command, VariableCommand::Effective { .. }) {
            require_support(&ctx.client, None, Some(&repo)).await?;
            let result = ctx
                .client
                .ci_effective_configuration(&repo.owner, &repo.name, environment.as_deref())
                .await?;
            if structured {
                show(cli, &result);
            } else {
                let entries = result.as_array().ok_or_else(|| {
                    AppError::Other("invalid effective CI configuration response".into())
                })?;
                let rows: Vec<_> = entries
                    .iter()
                    .map(|entry| {
                        vec![
                            text(entry, "name"),
                            text(entry, "kind"),
                            text(entry, "scope"),
                            text(entry, "effective"),
                        ]
                    })
                    .collect();
                output::print_table(&["NAME", "KIND", "SCOPE", "EFFECTIVE"], &rows);
            }
            return Ok(());
        }
        (
            ctx.client.variables(&repo.owner, &repo.name),
            repo.to_string(),
        )
    };
    let check_support = || async {
        if org.is_some() {
            require_support(&ctx.client, org, None).await?;
        }
        Ok::<_, AppError>(())
    };
    match command {
        VariableCommand::List { .. } => {
            check_support().await?;
            let entries = variables
                .list_raw(environment.as_deref())
                .await
                .map_err(|error| map_ci_not_found(error, "`ifg variable`", "CI variables"))?;
            if structured {
                show(cli, &entries);
                return Ok(());
            }
            let entries = entries
                .as_array()
                .ok_or_else(|| AppError::Other("invalid CI Variable list response".into()))?;
            if entries.is_empty() {
                output::line!("No CI variables in {target}.");
                return Ok(());
            }
            let rows: Vec<_> = entries
                .iter()
                .map(|variable| {
                    let scope = if org.is_some() {
                        text(&variable["scope"], "visibility")
                    } else {
                        scope_label(variable["environment"].as_str())
                    };
                    vec![
                        text(variable, "name"),
                        scope,
                        text(variable, "value"),
                        short_date(variable["updated_at"].as_str()),
                    ]
                })
                .collect();
            output::print_table(&["NAME", "SCOPE", "VALUE", "UPDATED"], &rows);
            Ok(())
        }
        VariableCommand::Get { name, .. } => {
            check_support().await?;
            let value = variables
                .get_raw(name, environment.as_deref())
                .await
                .map_err(|error| map_ci_not_found(error, "`ifg variable`", "CI variable"))?;
            if structured {
                show(cli, &value);
                return Ok(());
            }
            let rows = vec![
                vec!["name".into(), text(&value, "name")],
                vec![
                    "scope".into(),
                    if org.is_some() {
                        text(&value["scope"], "visibility")
                    } else {
                        scope_label(value["environment"].as_str())
                    },
                ],
                vec!["value".into(), text(&value, "value")],
                vec!["updated".into(), short_date(value["updated_at"].as_str())],
            ];
            output::print_table(&["FIELD", "VALUE"], &rows);
            Ok(())
        }
        VariableCommand::Set { name, value, .. } => {
            check_support().await?;
            if let Some(entries) = batch {
                let mut succeeded = Vec::new();
                let mut failed = Vec::new();
                for (key, input) in &entries {
                    match variables
                        .set_with_scope(key, input.expose(), environment.as_deref(), scope.as_ref())
                        .await
                    {
                        Ok(_) => {
                            succeeded.push(json!({"name":key}));
                            if !structured {
                                output::line!("Set variable {key} in {target}.");
                            }
                        }
                        Err(error) => {
                            let kind = batch_error_kind(&error);
                            failed
                                .push(json!({"name":key,"kind":kind,"http_status":error.status()}));
                            if !structured {
                                eprintln!("ifg: variable {key} failed ({kind})");
                            }
                        }
                    }
                }
                let complete = failed.is_empty();
                if structured {
                    show(
                        cli,
                        &json!({
                            "requested":entries.len(),"succeeded":succeeded,"failed":failed,"complete":complete,
                            "partial": !succeeded.is_empty() && !complete,
                            "retry":(!complete).then_some("retry failed names with the same target and scope")
                        }),
                    );
                }
                return if complete {
                    Ok(())
                } else {
                    Err(AppError::Other(format!(
                        "variable import incomplete: {} of {} failed",
                        failed.len(),
                        entries.len()
                    )))
                };
            }
            let (Some(name), Some(value)) = (name, value) else {
                return Err(AppError::Usage(
                    "provide NAME VALUE or --env-file FILE".into(),
                ));
            };
            let result = variables
                .set_with_scope(name, value, environment.as_deref(), scope.as_ref())
                .await
                .map_err(|error| map_ci_not_found(error, "`ifg variable set`", "CI variables"))?;
            if structured {
                show(cli, &result);
            } else {
                output::line!("Set variable {name} in {target}.");
            }
            Ok(())
        }
        VariableCommand::Delete { name, yes, .. } => {
            if !yes
                && !confirm(&format!(
                    "Delete variable {name} from {target}? Future jobs will no longer receive it."
                ))?
            {
                output::line!("Aborted.");
                return Ok(());
            }
            check_support().await?;
            variables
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
                output::line!("Deleted variable {name} from {target}.");
            }
            Ok(())
        }
        VariableCommand::Effective { .. } => {
            unreachable!("handled before selecting a variable endpoint")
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
