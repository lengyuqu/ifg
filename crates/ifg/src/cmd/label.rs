//! `ifg label …` — repository labels. Names are the user-facing identity:
//! edit/delete resolve the name to the id first.

use ifg_client::{Label, LabelOptions, LabelPatch};
use serde_json::{json, Value};

use crate::cli::{Cli, LabelCommand, LabelSort, ListOrder};
use crate::cmd::bootstrap;
use crate::context::{resolve_repo, RepoContext};
use crate::error::AppError;
use crate::output;

pub async fn run(command: &LabelCommand, cli: &Cli) -> Result<(), AppError> {
    let ctx = bootstrap(cli)?;
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    match command {
        LabelCommand::List {
            search,
            sort,
            order,
            limit,
        } => list(&ctx, cli, &repo, search.as_deref(), *sort, *order, *limit).await,
        LabelCommand::Create {
            name,
            color,
            description,
        } => create(&ctx, cli, &repo, name, color.clone(), description.clone()).await,
        LabelCommand::Edit {
            name,
            new_name,
            color,
            description,
        } => {
            edit(
                &ctx,
                cli,
                &repo,
                name,
                new_name.clone(),
                color.clone(),
                description.clone(),
            )
            .await
        }
        LabelCommand::Delete { name, yes } => delete(&ctx, &repo, name, *yes).await,
        LabelCommand::Clone {
            source,
            overwrite,
            dry_run,
        } => clone_labels(&ctx, cli, &repo, source, *overwrite, *dry_run).await,
    }
}

/// Parse `OWNER/REPO` or a repository name under the target's owner.
fn parse_source(raw: &str, target_owner: &str) -> Result<(String, String), AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return Err(AppError::Usage(format!(
            "invalid source repository '{raw}'; use OWNER/REPO or REPO"
        )));
    }
    if let Some((owner, name)) = trimmed.split_once('/') {
        if owner.is_empty() || name.is_empty() || name.contains('/') {
            return Err(AppError::Usage(format!(
                "invalid source repository '{raw}'; use OWNER/REPO or REPO"
            )));
        }
        return Ok((owner.to_string(), name.to_string()));
    }
    Ok((target_owner.to_string(), trimmed.to_string()))
}

async fn clone_labels(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    source: &str,
    overwrite: bool,
    dry_run: bool,
) -> Result<(), AppError> {
    let (source_owner, source_name) = parse_source(source, &repo.owner)?;
    if source_owner == repo.owner && source_name == repo.name {
        return Err(AppError::Usage(
            "source and target repository are the same; pass the source as the positional argument and the target with -R"
                .into(),
        ));
    }
    let source_labels: Vec<Label> = ctx
        .client
        .labels(&source_owner, &source_name)
        .list()
        .collect()
        .await?;
    let target_labels: Vec<Label> = ctx
        .client
        .labels(&repo.owner, &repo.name)
        .list()
        .collect()
        .await?;
    let target = ctx.client.labels(&repo.owner, &repo.name);

    let mut results: Vec<Value> = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    let mut failures = 0usize;
    for source_label in &source_labels {
        let name = source_label.name.clone();
        let existing = target_labels.iter().find(|label| label.name == name);
        let action_result: Result<(String, Option<i64>), AppError> = match existing {
            Some(existing) => {
                if !overwrite {
                    Ok(("skipped".to_string(), Some(existing.id)))
                } else if existing.color == source_label.color
                    && existing.description == source_label.description
                {
                    Ok(("unchanged".to_string(), Some(existing.id)))
                } else if dry_run {
                    Ok(("updated".to_string(), Some(existing.id)))
                } else {
                    let patch = LabelPatch {
                        name: None,
                        color: Some(
                            source_label
                                .color
                                .clone()
                                .unwrap_or_else(|| "ededed".into()),
                        ),
                        // Some(source description) mirrors the source exactly,
                        // including clearing a target description via JSON null.
                        description: Some(source_label.description.clone()),
                    };
                    target
                        .update_patch(existing.id, &patch)
                        .await
                        .map(|label| ("updated".to_string(), Some(label.id)))
                        .map_err(AppError::Client)
                }
            }
            None if dry_run => Ok(("created".to_string(), None)),
            None => {
                let options = LabelOptions {
                    name: name.clone(),
                    color: Some(
                        source_label
                            .color
                            .clone()
                            .unwrap_or_else(|| "ededed".into()),
                    ),
                    description: source_label.description.clone(),
                };
                target
                    .create(&options)
                    .await
                    .map(|label| ("created".to_string(), Some(label.id)))
                    .map_err(AppError::Client)
            }
        };
        match action_result {
            Ok((action, id)) => {
                if dry_run {
                    lines.push(match action.as_str() {
                        "created" => format!("Would create label '{name}'"),
                        "updated" => format!("Would update label '{name}'"),
                        "skipped" => format!("Would skip existing label '{name}' (exists)"),
                        other => format!("Would {other} label '{name}'"),
                    });
                } else {
                    lines.push(match action.as_str() {
                        "created" => format!("Created label '{name}'"),
                        "updated" => format!("Updated label '{name}'"),
                        "unchanged" => format!("Unchanged label '{name}'"),
                        _other => format!("Skipped existing label '{name}' (exists)"),
                    });
                }
                let mut item = json!({"name": name, "action": action, "dry_run": dry_run});
                if let Some(id) = id {
                    item["id"] = json!(id);
                }
                results.push(item);
            }
            Err(error) => {
                failures += 1;
                lines.push(format!("Failed label '{name}': {error}"));
                let report = error.json_report();
                results.push(json!({
                    "name": name,
                    "action": "failed",
                    "dry_run": dry_run,
                    "error": report["error"],
                }));
            }
        }
    }

    if cli.structured() {
        match &cli.template {
            Some(template) => output::print_template(&results, template),
            None => output::print_json(&Value::Array(results)),
        }
    } else if source_labels.is_empty() {
        output::line!("No labels to clone from {source_owner}/{source_name}.");
    } else {
        for line in &lines {
            output::line!("{line}");
        }
    }
    if failures > 0 {
        return Err(AppError::Other(format!(
            "{failures} of {} label(s) failed to clone",
            source_labels.len()
        )));
    }
    Ok(())
}

async fn list(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    search: Option<&str>,
    sort: Option<LabelSort>,
    order: Option<ListOrder>,
    limit: Option<u64>,
) -> Result<(), AppError> {
    let query = search.map(|s| s.trim().to_lowercase());
    if query.as_deref() == Some("") {
        return Err(AppError::Usage("--search must not be empty".into()));
    }
    let labels = ctx.client.labels(&repo.owner, &repo.name);
    let mut items = labels.list_raw().collect().await?;
    if let Some(query) = query {
        items.retain(|item| {
            ["name", "description"].iter().any(|k| {
                item[*k]
                    .as_str()
                    .is_some_and(|s| s.to_lowercase().contains(&query))
            })
        });
    }
    if sort.is_some() || order.is_some() {
        let sort = sort.unwrap_or(LabelSort::Created);
        let order = order.unwrap_or(ListOrder::Asc);
        match sort {
            LabelSort::Created => super::list_sort::by_time(&mut items, "created_at", order)?,
            LabelSort::Name => super::list_sort::by_field(&mut items, "name", order, |v| {
                Some(v.as_str()?.to_lowercase())
            })?,
        }
    }
    if let Some(n) = limit {
        items.truncate(usize::try_from(n).unwrap_or(usize::MAX));
    }
    if cli.structured() {
        match &cli.template {
            Some(template) => output::print_template(&items, template),
            None => output::print_json(&serde_json::Value::Array(items)),
        }
        return Ok(());
    }
    let typed: Vec<Label> = serde_json::from_value(Value::Array(items))
        .map_err(|e| AppError::Other(format!("invalid label list: {e}")))?;
    let rows: Vec<Vec<String>> = typed
        .iter()
        .map(|label| {
            vec![
                label.name.clone(),
                label.color.clone().unwrap_or_default(),
                label.description.clone().unwrap_or_default(),
            ]
        })
        .collect();
    if rows.is_empty() {
        output::line!("No labels in {repo}.");
        return Ok(());
    }
    output::print_table(&["NAME", "COLOR", "DESCRIPTION"], &rows);
    Ok(())
}

async fn create(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    name: &str,
    color: Option<String>,
    description: Option<String>,
) -> Result<(), AppError> {
    let options = ifg_client::LabelOptions {
        name: name.to_string(),
        color,
        description,
    };
    let labels = ctx.client.labels(&repo.owner, &repo.name);
    if cli.structured() {
        let value = labels.create_raw(&options).await?;
        match &cli.template {
            Some(template) => output::print_template(std::slice::from_ref(&value), template),
            None => output::print_json(&value),
        }
        return Ok(());
    }
    let label = labels.create(&options).await?;
    output::line!(
        "Created label {} ({})",
        label.name,
        label.color.unwrap_or_default()
    );
    Ok(())
}

async fn edit(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    name: &str,
    new_name: Option<String>,
    color: Option<String>,
    description: Option<String>,
) -> Result<(), AppError> {
    let labels = ctx.client.labels(&repo.owner, &repo.name);
    let existing = find(&labels, name).await?;
    let options = ifg_client::LabelOptions {
        name: new_name.unwrap_or_else(|| existing.name.clone()),
        color: color.or(existing.color.clone()),
        description: description.or(existing.description.clone()),
    };
    if cli.structured() {
        let value = labels.update_raw(existing.id, &options).await?;
        match &cli.template {
            Some(template) => output::print_template(std::slice::from_ref(&value), template),
            None => output::print_json(&value),
        }
        return Ok(());
    }
    let updated = labels.update(existing.id, &options).await?;
    output::line!(
        "Updated label {} ({})",
        updated.name,
        updated.color.unwrap_or_default()
    );
    Ok(())
}

async fn delete(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    name: &str,
    yes: bool,
) -> Result<(), AppError> {
    let labels = ctx.client.labels(&repo.owner, &repo.name);
    let existing = find(&labels, name).await?;
    if !yes && !super::confirm(&format!("Delete label '{}' from {repo}?", existing.name))? {
        output::line!("Aborted.");
        return Ok(());
    }
    labels.delete(existing.id).await?;
    output::line!("Deleted label {}.", existing.name);
    Ok(())
}

/// Resolve a label name to the row (names are unique per repository).
async fn find(labels: &ifg_client::Labels<'_>, name: &str) -> Result<ifg_client::Label, AppError> {
    labels
        .list()
        .collect()
        .await?
        .into_iter()
        .find(|label| label.name == name)
        .ok_or_else(|| {
            AppError::Usage(format!(
                "no label '{name}' in this repository; run `ifg label list`"
            ))
        })
}
