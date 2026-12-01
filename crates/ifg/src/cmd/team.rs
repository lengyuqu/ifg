//! Teams, membership and repository access within an organization.

use ifg_client::{path_segment, Client, Method};
use serde_json::{json, Value};

use crate::cli::{Cli, TeamCommand, TeamTarget};
use crate::error::AppError;
use crate::output;

use super::{confirm, show};

pub(crate) async fn run(client: &Client, command: &TeamCommand, cli: &Cli) -> Result<(), AppError> {
    match command {
        TeamCommand::List { org } => {
            let rows: Vec<Value> = client.send(Method::GET, &teams_path(org)?, None).await?;
            show_rows(
                cli,
                rows,
                &["ID", "NAME", "PERMISSION"],
                &["id", "name", "permission"],
                "No teams.",
            );
        }
        TeamCommand::View { team } => {
            let value: Value = client.send(Method::GET, &team_path(team)?, None).await?;
            if cli.json || cli.template.is_some() {
                show(cli, &value);
            } else {
                let rows = ["id", "name", "permission", "description"]
                    .iter()
                    .map(|key| vec![key.to_string(), cell(&value, key)])
                    .collect::<Vec<_>>();
                output::print_table(&["FIELD", "VALUE"], &rows);
            }
        }
        TeamCommand::Create {
            org,
            name,
            description,
            permission,
        } => {
            let mut body = json!({"name": name});
            if let Some(description) = description {
                body["description"] = json!(description);
            }
            if let Some(permission) = permission {
                body["permission"] = json!(permission);
            }
            let value: Value = client
                .send(Method::POST, &teams_path(org)?, Some(&body))
                .await?;
            if cli.json || cli.template.is_some() {
                show(cli, &value);
            } else {
                output::line!(
                    "Created team {} (id {}).",
                    output::sanitize(name),
                    value["id"]
                );
            }
        }
        TeamCommand::Delete { team, yes } => {
            if !*yes
                && !confirm(&format!(
                    "Delete team {} in {}?",
                    team.id,
                    output::sanitize(&team.org)
                ))?
            {
                eprintln!("Aborted.");
                return Ok(());
            }
            client.raw(Method::DELETE, &team_path(team)?, None).await?;
            if cli.json || cli.template.is_some() {
                show(cli, &json!({"team_id": team.id, "deleted": true}));
            } else {
                output::line!("Deleted team {}.", team.id);
            }
        }
        TeamCommand::Members { team } => {
            let rows: Vec<Value> = client
                .send(Method::GET, &format!("{}/members", team_path(team)?), None)
                .await?;
            show_rows(
                cli,
                rows,
                &["USER ID", "ROLE"],
                &["user_id", "role"],
                "No team members.",
            );
        }
        TeamCommand::AddMember {
            team,
            username,
            role,
        } => {
            let path = format!("{}/members", team_path(team)?);
            let user = client.users().get(username).await?;
            let mut body = json!({"user_id": user.id});
            if let Some(role) = role {
                body["role"] = json!(role);
            }
            let value: Value = client.send(Method::POST, &path, Some(&body)).await?;
            if cli.json || cli.template.is_some() {
                show(cli, &value);
            } else {
                output::line!("Added {} to team {}.", output::sanitize(username), team.id);
            }
        }
        TeamCommand::RemoveMember {
            team,
            username,
            yes,
        } => {
            if !*yes
                && !confirm(&format!(
                    "Remove {} from team {}?",
                    output::sanitize(username),
                    team.id
                ))?
            {
                eprintln!("Aborted.");
                return Ok(());
            }
            let path = format!("{}/members", team_path(team)?);
            let user = client.users().get(username).await?;
            client
                .raw(Method::DELETE, &format!("{path}/{}", user.id), None)
                .await?;
            if cli.json || cli.template.is_some() {
                show(
                    cli,
                    &json!({"team_id": team.id, "user_id": user.id, "removed": true}),
                );
            } else {
                output::line!(
                    "Removed {} from team {}.",
                    output::sanitize(username),
                    team.id
                );
            }
        }
        TeamCommand::Repos { team } => {
            let value = client
                .send(
                    Method::GET,
                    &format!("{}/repositories", team_path(team)?),
                    None,
                )
                .await?;
            show_repos(cli, &value)?;
        }
        TeamCommand::SetRepos {
            team,
            repo_ids,
            all_repos,
            yes,
        } => {
            let selection = if *all_repos {
                "all repositories".to_string()
            } else {
                format!("{} selected repositories", repo_ids.len())
            };
            if !*yes
                && !confirm(&format!(
                    "Replace access for team {} with {selection}?",
                    team.id
                ))?
            {
                eprintln!("Aborted.");
                return Ok(());
            }
            let body = json!({"repo_ids": repo_ids});
            let value = client
                .send(
                    Method::PUT,
                    &format!("{}/repositories", team_path(team)?),
                    Some(&body),
                )
                .await?;
            show_repos(cli, &value)?;
        }
    }
    Ok(())
}

fn teams_path(org: &str) -> Result<String, AppError> {
    if org.is_empty() || matches!(org, "." | "..") {
        return Err(AppError::Usage("provide an organization name".into()));
    }
    Ok(format!("orgs/{}/teams", path_segment(org)))
}

fn team_path(team: &TeamTarget) -> Result<String, AppError> {
    Ok(format!("{}/{}", teams_path(&team.org)?, team.id))
}

fn cell(value: &Value, key: &str) -> String {
    match &value[key] {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        entry => entry.to_string(),
    }
}

fn show_rows(cli: &Cli, rows: Vec<Value>, headers: &[&str], keys: &[&str], empty: &str) {
    if cli.json || cli.template.is_some() {
        show(cli, &Value::Array(rows));
    } else if rows.is_empty() {
        output::line!("{empty}");
    } else {
        let rows = rows
            .iter()
            .map(|row| keys.iter().map(|key| cell(row, key)).collect())
            .collect::<Vec<_>>();
        output::print_table(headers, &rows);
    }
}

fn show_repos(cli: &Cli, value: &Value) -> Result<(), AppError> {
    let ids = value["repo_ids"]
        .as_array()
        .ok_or_else(|| AppError::Other("server did not return a team repository list".into()))?;
    if cli.json || cli.template.is_some() {
        show(cli, value);
    } else if ids.is_empty() {
        output::line!("All repositories in the organization.");
    } else {
        for id in ids {
            output::line!("{id}");
        }
    }
    Ok(())
}
