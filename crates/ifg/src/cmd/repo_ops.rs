//! Repository-level operations that are not plain lifecycle commands:
//! stars, watches, transfers, mirrors, and autolinks.

use std::io::IsTerminal;

use ifg_client::Error as ClientError;
use serde_json::{json, Value};

use super::repo::{capability_hint, http_clone_url};
use super::{confirm, read_input, show, CommandContext};
use crate::cli::{Cli, RepoAutolinkCommand, RepoMirrorCommand, RepoPushMirrorCommand};
use crate::context::{resolve_repo, RepoContext};
use crate::error::AppError;
use crate::output;

const DEFAULT_SOCIAL_LIMIT: u64 = 30;

fn not_found_or_unsupported(error: ClientError, capability: &str, missing: String) -> AppError {
    match &error {
        ClientError::Api {
            status: 404,
            code: Some(_),
            ..
        } => AppError::NotFound(missing),
        _ => capability_hint(error, capability),
    }
}

pub async fn star(ctx: &CommandContext, cli: &Cli, repo: &RepoContext) -> Result<(), AppError> {
    let repos = ctx.client.repos();
    let starred = repos
        .starred(&repo.owner, &repo.name)
        .await
        .map_err(|error| capability_hint(error, "repository stars"))?;
    let value = if starred {
        json!({ "starred": true })
    } else {
        repos
            .star_raw(&repo.owner, &repo.name)
            .await
            .map_err(|error| capability_hint(error, "repository stars"))?
    };
    if value["starred"] != true {
        return Err(AppError::Other(
            "server did not confirm the star; check repository state before retrying".into(),
        ));
    }
    if cli.structured() {
        show(cli, &value);
    } else if starred {
        output::line!("Already starred {repo}.");
    } else {
        output::line!("Starred {repo}.");
    }
    Ok(())
}

pub async fn unstar(ctx: &CommandContext, cli: &Cli, repo: &RepoContext) -> Result<(), AppError> {
    let value = ctx
        .client
        .repos()
        .unstar_raw(&repo.owner, &repo.name)
        .await
        .map_err(|error| capability_hint(error, "repository stars"))?;
    if cli.structured() {
        show(cli, &value);
    } else {
        output::line!("Removed star from {repo}.");
    }
    Ok(())
}

pub async fn watch(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    state: &str,
) -> Result<(), AppError> {
    let value = ctx
        .client
        .repos()
        .set_watch_raw(&repo.owner, &repo.name, state)
        .await
        .map_err(|error| capability_hint(error, "repository watch"))?;
    if cli.structured() {
        show(cli, &value);
    } else {
        output::line!("Watch state for {repo}: {state}.");
    }
    Ok(())
}

pub async fn unwatch(ctx: &CommandContext, cli: &Cli, repo: &RepoContext) -> Result<(), AppError> {
    let value = ctx
        .client
        .repos()
        .unwatch_raw(&repo.owner, &repo.name)
        .await
        .map_err(|error| capability_hint(error, "repository watch"))?;
    if cli.structured() {
        show(cli, &value);
    } else {
        output::line!("Stopped watching {repo}.");
    }
    Ok(())
}

pub async fn stargazers(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    limit: Option<u64>,
) -> Result<(), AppError> {
    let items = ctx
        .client
        .repos()
        .stargazers_raw(&repo.owner, &repo.name)
        .limit(limit.unwrap_or(DEFAULT_SOCIAL_LIMIT))
        .collect()
        .await
        .map_err(|error| capability_hint(error, "repository stargazers"))?;
    print_people(cli, "stargazers", repo, &items)
}

pub async fn watchers(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    limit: Option<u64>,
) -> Result<(), AppError> {
    let items = ctx
        .client
        .repos()
        .watchers_raw(&repo.owner, &repo.name)
        .limit(limit.unwrap_or(DEFAULT_SOCIAL_LIMIT))
        .collect()
        .await
        .map_err(|error| capability_hint(error, "repository watchers"))?;
    print_people(cli, "watchers", repo, &items)
}

fn print_people(
    cli: &Cli,
    kind: &str,
    repo: &RepoContext,
    items: &[Value],
) -> Result<(), AppError> {
    if cli.structured() {
        show(cli, &Value::Array(items.to_vec()));
        return Ok(());
    }
    if items.is_empty() {
        output::line!("No {kind} for {repo}.");
        return Ok(());
    }
    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|item| {
            let name = item["username"]
                .as_str()
                .map(output::sanitize)
                .or_else(|| item["user_id"].as_i64().map(|id| format!("#{id}")))
                .unwrap_or_else(|| "?".into());
            let id = item["user_id"]
                .as_i64()
                .map(|id| id.to_string())
                .unwrap_or_default();
            let created = item["created_at"]
                .as_str()
                .map(|v| output::human_time(Some(v)))
                .unwrap_or_default();
            vec![name, id, created]
        })
        .collect();
    output::print_table(&["USER", "USER ID", "SINCE"], &rows);
    Ok(())
}

pub async fn transfer(
    ctx: &CommandContext,
    cli: &Cli,
    new_owner: &str,
    yes: bool,
) -> Result<(), AppError> {
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    let new_owner = new_owner.trim();
    if new_owner.is_empty()
        || new_owner.contains('/')
        || new_owner
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(AppError::Usage(
            "provide a destination owner name without slashes or whitespace".into(),
        ));
    }
    if new_owner == repo.owner {
        return Err(AppError::Usage(
            "the destination owner is the current owner".into(),
        ));
    }
    let target = format!("{new_owner}/{}", repo.name);
    if !yes
        && !confirm(&format!(
            "Transfer {repo} to {target}? Repository URLs and settings version change; existing clones keep the old URL until their remotes are updated."
        ))?
    {
        output::line!("Aborted.");
        return Ok(());
    }
    let value = ctx
        .client
        .repos()
        .transfer_raw(&repo.owner, &repo.name, new_owner)
        .await
        .map_err(|error| capability_hint(error, "repository transfer"))?;
    if cli.structured() {
        show(cli, &value);
        return Ok(());
    }
    output::line!("Transferred {repo} to {target}.");
    let old_url = http_clone_url(&ctx.host.url, &repo);
    let new_repo = RepoContext {
        owner: new_owner.to_string(),
        name: repo.name.clone(),
    };
    let new_url = http_clone_url(&ctx.host.url, &new_repo);
    output::line!("Existing clones still point at the old URL ({old_url}); update their remotes:");
    let matching = local_remotes_for(&repo);
    if matching.is_empty() {
        output::line!("  git remote set-url origin {new_url}");
    } else {
        for name in matching {
            output::line!("  git remote set-url {} {new_url}", output::sanitize(&name));
        }
    }
    Ok(())
}

/// Names of local Git remotes in the current checkout that point at `repo`.
fn local_remotes_for(repo: &RepoContext) -> Vec<String> {
    let Ok(output) = crate::git::command().args(["remote", "-v"]).output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let suffix = format!("/{}/{}", repo.owner, repo.name);
    let mut names = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let mut parts = line.split_whitespace();
        let Some(name) = parts.next() else { continue };
        let Some(url) = parts.next() else { continue };
        let url = url.trim_end_matches('/');
        let points_here = url.ends_with(&format!("{suffix}.git"))
            || url.ends_with(&suffix)
            || url.ends_with(&format!("/git/{}", suffix));
        if points_here && !names.iter().any(|existing| existing == name) {
            names.push(name.to_string());
        }
    }
    names
}

fn validate_remote_url(url: &str) -> Result<(), AppError> {
    if url.is_empty() || url.trim() != url {
        return Err(AppError::Usage(
            "provide a mirror URL without surrounding whitespace".into(),
        ));
    }
    let parsed = url::Url::parse(url)
        .map_err(|_| AppError::Usage("the mirror URL is not a valid absolute URL".into()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(AppError::Usage(
            "the mirror URL must use http or https".into(),
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(AppError::Usage(
            "the mirror URL must not embed credentials; use --username and --password-file/--password-stdin"
                .into(),
        ));
    }
    if parsed.host_str().is_none() {
        return Err(AppError::Usage("the mirror URL must include a host".into()));
    }
    Ok(())
}

/// Read a mirror password without accepting it as a command argument or echo.
fn read_password(file: Option<&str>, stdin_flag: bool) -> Result<String, AppError> {
    let source = match (file, stdin_flag) {
        (Some(file), _) => Some(file),
        (None, true) => Some("-"),
        (None, false) => None,
    };
    let raw = if let Some(source) = source {
        read_input(source, "mirror password")?
    } else if crate::input::enabled() {
        return Err(AppError::Usage(
            "mirror password must come from --password-file FILE (use - for stdin) or --password-stdin; --no-input forbids the hidden prompt"
                .into(),
        ));
    } else if std::io::stdin().is_terminal() {
        rpassword::prompt_password("Upstream password/token (input hidden): ")
            .map_err(|_| AppError::Other("could not read mirror password".into()))?
    } else {
        read_input("-", "mirror password")?
    };
    let value = raw.trim_end_matches(['\r', '\n']);
    if value.is_empty() {
        return Err(AppError::Usage("the mirror password is empty".into()));
    }
    if value.len() > 65_536 {
        return Err(AppError::Usage("the mirror password is too long".into()));
    }
    Ok(value.to_string())
}

/// Never display stored credential columns even if an older server includes
/// them in a mirror response.
fn sanitize_mirror(mut value: Value) -> Value {
    if let Some(object) = value.as_object_mut() {
        let had_password =
            object.contains_key("password_encrypted") || object.contains_key("password");
        object.remove("password_encrypted");
        object.remove("password");
        if had_password && !object.contains_key("has_password") {
            object.insert("has_password".to_string(), Value::Bool(true));
        }
    }
    value
}

fn mirror_human(value: &Value) {
    let url = value["url"]
        .as_str()
        .map(output::sanitize)
        .unwrap_or_default();
    let status = value["status"]
        .as_str()
        .map(output::sanitize)
        .unwrap_or_default();
    let interval = value["sync_interval_seconds"].as_i64().unwrap_or_default();
    let rows = vec![
        vec!["url".to_string(), url],
        vec![
            "username".to_string(),
            output::sanitize(value["username"].as_str().unwrap_or("—")),
        ],
        vec!["interval".to_string(), format!("{interval}s")],
        vec!["status".to_string(), status],
        vec![
            "last sync".to_string(),
            value["last_sync_at"]
                .as_str()
                .map(|v| output::human_time(Some(v)))
                .unwrap_or_else(|| "never".into()),
        ],
        vec![
            "last error".to_string(),
            output::sanitize(value["last_sync_error"].as_str().unwrap_or("—")),
        ],
    ];
    output::print_table(&["FIELD", "VALUE"], &rows);
}

pub async fn mirror(
    ctx: &CommandContext,
    cli: &Cli,
    command: &RepoMirrorCommand,
) -> Result<(), AppError> {
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    let repos = ctx.client.repos();
    match command {
        RepoMirrorCommand::Status => {
            let value = repos
                .get_mirror_raw(&repo.owner, &repo.name)
                .await
                .map_err(|error| {
                    not_found_or_unsupported(
                        error,
                        "pull mirrors",
                        format!("no pull mirror configured for {repo}"),
                    )
                })?;
            let value = sanitize_mirror(value);
            if cli.structured() {
                show(cli, &value);
            } else {
                mirror_human(&value);
            }
        }
        RepoMirrorCommand::Set {
            url,
            username,
            password_file,
            password_stdin,
            interval,
            status,
        } => {
            if let Some(url) = url {
                validate_remote_url(url)?;
            }
            if let Some(username) = username {
                if username.trim().is_empty() || username.chars().any(char::is_control) {
                    return Err(AppError::Usage("invalid mirror username".into()));
                }
            }
            if status.is_some()
                && url.is_none()
                && username.is_none()
                && password_file.is_none()
                && !*password_stdin
                && interval.is_none()
            {
                // Status-only update is valid on an existing mirror; the GET below decides.
            }
            if url.is_none()
                && username.is_none()
                && password_file.is_none()
                && !*password_stdin
                && interval.is_none()
                && status.is_none()
            {
                return Err(AppError::Usage(
                    "provide at least one mirror setting to change".into(),
                ));
            }
            let password = if password_file.is_some() || *password_stdin {
                Some(read_password(password_file.as_deref(), *password_stdin)?)
            } else {
                None
            };
            let existing = match repos.get_mirror_raw(&repo.owner, &repo.name).await {
                Ok(value) => Some(value),
                Err(error) => match &error {
                    ClientError::Api {
                        status: 404,
                        code: Some(_),
                        ..
                    } => None,
                    _ => {
                        return Err(capability_hint(error, "pull mirrors"));
                    }
                },
            };
            let value = if existing.is_some() {
                let mut body = serde_json::Map::new();
                if let Some(url) = url {
                    body.insert("url".into(), json!(url));
                }
                if let Some(username) = username {
                    body.insert("username".into(), json!(username));
                }
                if let Some(password) = password {
                    body.insert("password".into(), json!(password));
                }
                if let Some(interval) = interval {
                    body.insert("sync_interval_seconds".into(), json!(interval));
                }
                if let Some(status) = status {
                    body.insert("status".into(), json!(status));
                }
                if body.is_empty() {
                    return Err(AppError::Usage(
                        "provide at least one mirror setting to change".into(),
                    ));
                }
                repos
                    .update_mirror_raw(&repo.owner, &repo.name, &Value::Object(body))
                    .await
                    .map_err(|error| capability_hint(error, "pull mirrors"))?
            } else {
                let Some(url) = url else {
                    return Err(AppError::Usage(
                        "provide --url when configuring a new pull mirror".into(),
                    ));
                };
                if status.as_deref().is_some_and(|state| state != "active") {
                    return Err(AppError::Usage(
                        "--status paused is only supported when updating an existing mirror".into(),
                    ));
                }
                let mut body = serde_json::Map::new();
                body.insert("url".into(), json!(url));
                if let Some(username) = username {
                    body.insert("username".into(), json!(username));
                }
                if let Some(password) = password {
                    body.insert("password".into(), json!(password));
                }
                if let Some(interval) = interval {
                    body.insert("sync_interval_seconds".into(), json!(interval));
                }
                repos
                    .create_mirror_raw(&repo.owner, &repo.name, &Value::Object(body))
                    .await
                    .map_err(|error| capability_hint(error, "pull mirrors"))?
            };
            let value = sanitize_mirror(value);
            if cli.structured() {
                show(cli, &value);
            } else {
                output::line!("Configured pull mirror for {repo}.");
                mirror_human(&value);
            }
        }
        RepoMirrorCommand::Sync => {
            let value = repos
                .sync_mirror_raw(&repo.owner, &repo.name)
                .await
                .map_err(|error| {
                    not_found_or_unsupported(
                        error,
                        "pull mirrors",
                        format!("no pull mirror configured for {repo}"),
                    )
                })?;
            if cli.structured() {
                show(cli, &value);
            } else {
                output::line!("Triggered pull mirror sync for {repo}.");
            }
        }
        RepoMirrorCommand::Delete { yes } => {
            if !yes && !confirm(&format!("Delete the pull mirror configuration for {repo}?"))? {
                output::line!("Aborted.");
                return Ok(());
            }
            repos
                .delete_mirror_raw(&repo.owner, &repo.name)
                .await
                .map_err(|error| {
                    not_found_or_unsupported(
                        error,
                        "pull mirrors",
                        format!("no pull mirror configured for {repo}"),
                    )
                })?;
            let value = json!({ "deleted": true });
            if cli.structured() {
                show(cli, &value);
            } else {
                output::line!("Deleted pull mirror configuration for {repo}.");
            }
        }
    }
    Ok(())
}

fn push_mirror_human(value: &Value) {
    let rows = vec![
        vec![
            "url".to_string(),
            value["url"]
                .as_str()
                .map(output::sanitize)
                .unwrap_or_default(),
        ],
        vec![
            "push tags".to_string(),
            value["push_tags"].as_bool().unwrap_or(false).to_string(),
        ],
        vec![
            "trigger mode".to_string(),
            output::sanitize(value["trigger_mode"].as_str().unwrap_or("—")),
        ],
        vec![
            "status".to_string(),
            output::sanitize(value["status"].as_str().unwrap_or("—")),
        ],
        vec![
            "last push".to_string(),
            value["last_push_at"]
                .as_str()
                .map(|v| output::human_time(Some(v)))
                .unwrap_or_else(|| "never".into()),
        ],
        vec![
            "last error".to_string(),
            output::sanitize(value["last_push_error"].as_str().unwrap_or("—")),
        ],
    ];
    output::print_table(&["FIELD", "VALUE"], &rows);
}

pub async fn push_mirror(
    ctx: &CommandContext,
    cli: &Cli,
    command: &RepoPushMirrorCommand,
) -> Result<(), AppError> {
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    let repos = ctx.client.repos();
    match command {
        RepoPushMirrorCommand::Status => {
            let value = repos
                .get_push_mirror_raw(&repo.owner, &repo.name)
                .await
                .map_err(|error| {
                    not_found_or_unsupported(
                        error,
                        "push mirrors",
                        format!("no push mirror configured for {repo}"),
                    )
                })?;
            if cli.structured() {
                show(cli, &value);
            } else {
                push_mirror_human(&value);
            }
        }
        RepoPushMirrorCommand::Set {
            url,
            push_tags,
            trigger_mode,
            status,
        } => {
            if let Some(url) = url {
                validate_remote_url(url)?;
            }
            if url.is_none() && push_tags.is_none() && trigger_mode.is_none() && status.is_none() {
                return Err(AppError::Usage(
                    "provide at least one push mirror setting to change".into(),
                ));
            }
            let value = if url.is_none() && push_tags.is_none() && trigger_mode.is_none() {
                // Pause/resume without reconfiguring the URL.
                let existing = repos
                    .get_push_mirror_raw(&repo.owner, &repo.name)
                    .await
                    .map_err(|error| {
                        not_found_or_unsupported(
                            error,
                            "push mirrors",
                            format!("no push mirror configured for {repo}"),
                        )
                    })?;
                let _ = existing;
                let value = repos
                    .update_push_mirror_raw(&repo.owner, &repo.name, &json!({ "status": status }))
                    .await
                    .map_err(|error| capability_hint(error, "push mirrors"))?;
                value
            } else {
                let mut body = serde_json::Map::new();
                if let Some(url) = url {
                    body.insert("url".into(), json!(url));
                }
                if let Some(push_tags) = push_tags {
                    body.insert("push_tags".into(), json!(push_tags));
                }
                if let Some(trigger_mode) = trigger_mode {
                    body.insert("trigger_mode".into(), json!(trigger_mode));
                }
                let value = repos
                    .create_push_mirror_raw(&repo.owner, &repo.name, &Value::Object(body))
                    .await
                    .map_err(|error| capability_hint(error, "push mirrors"))?;
                if let Some(status) = status {
                    repos
                        .update_push_mirror_raw(
                            &repo.owner,
                            &repo.name,
                            &json!({ "status": status }),
                        )
                        .await
                        .map_err(|error| {
                            let error = capability_hint(error, "push mirrors");
                            AppError::Other(format!(
                                "push mirror configuration was saved, but changing its status to {status} failed: {error}"
                            ))
                        })?
                } else {
                    value
                }
            };
            if cli.structured() {
                show(cli, &value);
            } else {
                output::line!("Configured push mirror for {repo}.");
                push_mirror_human(&value);
            }
        }
        RepoPushMirrorCommand::Sync => {
            let value = repos
                .sync_push_mirror_raw(&repo.owner, &repo.name)
                .await
                .map_err(|error| {
                    not_found_or_unsupported(
                        error,
                        "push mirrors",
                        format!("no push mirror configured for {repo}"),
                    )
                })?;
            if cli.structured() {
                show(cli, &value);
            } else {
                output::line!("Triggered push mirror sync for {repo}.");
            }
        }
        RepoPushMirrorCommand::Delete { yes } => {
            if !yes && !confirm(&format!("Delete the push mirror configuration for {repo}?"))? {
                output::line!("Aborted.");
                return Ok(());
            }
            repos
                .delete_push_mirror_raw(&repo.owner, &repo.name)
                .await
                .map_err(|error| {
                    not_found_or_unsupported(
                        error,
                        "push mirrors",
                        format!("no push mirror configured for {repo}"),
                    )
                })?;
            let value = json!({ "deleted": true });
            if cli.structured() {
                show(cli, &value);
            } else {
                output::line!("Deleted push mirror configuration for {repo}.");
            }
        }
    }
    Ok(())
}

fn validate_autolink_input(prefix: Option<&str>, template: Option<&str>) -> Result<(), AppError> {
    if let Some(prefix) = prefix {
        let prefix = prefix.trim();
        if prefix.is_empty() || prefix.len() > 50 {
            return Err(AppError::Usage(
                "key prefix must be 1-50 characters long".into(),
            ));
        }
        if !prefix
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            || !prefix.starts_with(|c: char| c.is_ascii_alphanumeric())
        {
            return Err(AppError::Usage(
                "key prefix may contain only ASCII letters, digits, '-' or '_' and must start with a letter or digit"
                    .into(),
            ));
        }
    }
    if let Some(template) = template {
        let template = template.trim();
        if template.is_empty()
            || template.len() > 2048
            || template
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(AppError::Usage(
                "url_template must be 1-2048 characters without whitespace or control characters"
                    .into(),
            ));
        }
        if !template.starts_with("http://") && !template.starts_with("https://") {
            return Err(AppError::Usage(
                "url_template must be an absolute http:// or https:// URL".into(),
            ));
        }
        if !template.contains("{number}") {
            return Err(AppError::Usage(
                "url_template must contain the {number} placeholder".into(),
            ));
        }
        let sample = template.replace("{number}", "123");
        if sample.contains(['{', '}']) {
            return Err(AppError::Usage(
                "url_template may only use the {number} placeholder".into(),
            ));
        }
        let authority = sample
            .strip_prefix("https://")
            .or_else(|| sample.strip_prefix("http://"))
            .unwrap_or_default()
            .split(['/', '?', '#'])
            .next()
            .unwrap_or_default();
        if authority.is_empty() || authority.contains('@') {
            return Err(AppError::Usage(
                "url_template must include a host and no credentials".into(),
            ));
        }
    }
    Ok(())
}

pub async fn autolink(
    ctx: &CommandContext,
    cli: &Cli,
    command: &RepoAutolinkCommand,
) -> Result<(), AppError> {
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    let repos = ctx.client.repos();
    match command {
        RepoAutolinkCommand::List => {
            let value = repos
                .list_autolinks_raw(&repo.owner, &repo.name)
                .await
                .map_err(|error| capability_hint(error, "repository autolinks"))?;
            if cli.structured() {
                show(cli, &value);
            } else {
                let items = value.as_array().cloned().unwrap_or_default();
                if items.is_empty() {
                    output::line!("No autolinks configured for {repo}.");
                } else {
                    let rows: Vec<Vec<String>> = items
                        .iter()
                        .map(|item| {
                            vec![
                                item["id"]
                                    .as_i64()
                                    .map(|id| id.to_string())
                                    .unwrap_or_default(),
                                output::sanitize(item["key_prefix"].as_str().unwrap_or("")),
                                output::sanitize(item["url_template"].as_str().unwrap_or("")),
                                item["is_alphanumeric"]
                                    .as_bool()
                                    .unwrap_or(false)
                                    .to_string(),
                            ]
                        })
                        .collect();
                    output::print_table(&["ID", "PREFIX", "URL TEMPLATE", "ALPHANUMERIC"], &rows);
                }
            }
        }
        RepoAutolinkCommand::View { id } => {
            let value = repos
                .get_autolink_raw(&repo.owner, &repo.name, *id)
                .await
                .map_err(|error| capability_hint(error, "repository autolinks"))?;
            if cli.structured() {
                show(cli, &value);
            } else {
                autolink_human(&value);
            }
        }
        RepoAutolinkCommand::Add {
            key_prefix,
            url_template,
            alphanumeric,
            dry_run,
            yes,
        } => {
            validate_autolink_input(Some(key_prefix), Some(url_template))?;
            if !*dry_run
                && !*yes
                && !confirm(&format!(
                    "Add autolink {} -> {} to {repo}?",
                    output::sanitize(key_prefix.trim()),
                    output::sanitize(url_template.trim())
                ))?
            {
                output::line!("Aborted.");
                return Ok(());
            }
            let mut body = json!({
                "key_prefix": key_prefix.trim(),
                "url_template": url_template.trim(),
                "is_alphanumeric": *alphanumeric,
            });
            if *dry_run {
                body["dry_run"] = json!(true);
                let preview = repos
                    .create_autolink_raw(&repo.owner, &repo.name, &body)
                    .await
                    .map_err(|error| capability_hint(error, "repository autolinks"))?;
                show_autolink_preview(cli, &preview, "add");
                return Ok(());
            }
            // Validate and check duplicates through the server's dry run before writing.
            let mut check = body.clone();
            check["dry_run"] = json!(true);
            let preview = repos
                .create_autolink_raw(&repo.owner, &repo.name, &check)
                .await
                .map_err(|error| capability_hint(error, "repository autolinks"))?;
            let _ = preview;
            let value = repos
                .create_autolink_raw(&repo.owner, &repo.name, &body)
                .await
                .map_err(|error| capability_hint(error, "repository autolinks"))?;
            if cli.structured() {
                show(cli, &value);
            } else {
                output::line!(
                    "Added autolink {} (id {}).",
                    output::sanitize(value["key_prefix"].as_str().unwrap_or(key_prefix)),
                    value["id"].as_i64().unwrap_or_default()
                );
            }
        }
        RepoAutolinkCommand::Edit {
            id,
            key_prefix,
            url_template,
            alphanumeric,
            dry_run,
            yes,
        } => {
            if key_prefix.is_none() && url_template.is_none() && alphanumeric.is_none() {
                return Err(AppError::Usage(
                    "provide at least one field to change".into(),
                ));
            }
            validate_autolink_input(key_prefix.as_deref(), url_template.as_deref())?;
            if !*dry_run && !*yes && !confirm(&format!("Update autolink {id} in {repo}?"))? {
                output::line!("Aborted.");
                return Ok(());
            }
            let mut body = serde_json::Map::new();
            if let Some(prefix) = key_prefix {
                body.insert("key_prefix".into(), json!(prefix.trim()));
            }
            if let Some(template) = url_template {
                body.insert("url_template".into(), json!(template.trim()));
            }
            if let Some(alphanumeric) = alphanumeric {
                body.insert("is_alphanumeric".into(), json!(alphanumeric));
            }
            if *dry_run {
                body.insert("dry_run".into(), json!(true));
                let preview = repos
                    .update_autolink_raw(&repo.owner, &repo.name, *id, &Value::Object(body))
                    .await
                    .map_err(|error| capability_hint(error, "repository autolinks"))?;
                show_autolink_preview(cli, &preview, "update");
                return Ok(());
            }
            // Validate the update against the current rules before the real write.
            let mut check = body.clone();
            check.insert("dry_run".into(), json!(true));
            repos
                .update_autolink_raw(&repo.owner, &repo.name, *id, &Value::Object(check))
                .await
                .map_err(|error| capability_hint(error, "repository autolinks"))?;
            let value = repos
                .update_autolink_raw(&repo.owner, &repo.name, *id, &Value::Object(body))
                .await
                .map_err(|error| capability_hint(error, "repository autolinks"))?;
            if cli.structured() {
                show(cli, &value);
            } else {
                output::line!("Updated autolink {id} in {repo}.");
            }
        }
        RepoAutolinkCommand::Delete { id, dry_run, yes } => {
            if !*dry_run && !*yes && !confirm(&format!("Delete autolink {id} from {repo}?"))? {
                output::line!("Aborted.");
                return Ok(());
            }
            if *dry_run {
                let preview = repos
                    .delete_autolink_raw(&repo.owner, &repo.name, *id, true)
                    .await
                    .map_err(|error| capability_hint(error, "repository autolinks"))?;
                show_autolink_preview(cli, &preview, "delete");
                return Ok(());
            }
            // Resolve the rule first so a missing ID is reported without a write;
            // the dry-run delete performs the same lookup on the server.
            let preview = repos
                .delete_autolink_raw(&repo.owner, &repo.name, *id, true)
                .await
                .map_err(|error| capability_hint(error, "repository autolinks"))?;
            let _ = preview;
            let value = repos
                .delete_autolink_raw(&repo.owner, &repo.name, *id, false)
                .await
                .map_err(|error| capability_hint(error, "repository autolinks"))?;
            if cli.structured() {
                show(cli, &value);
            } else {
                output::line!("Deleted autolink {id} from {repo}.");
            }
        }
    }
    Ok(())
}

fn autolink_human(value: &Value) {
    let rows = vec![
        vec![
            "id".to_string(),
            value["id"].as_i64().unwrap_or_default().to_string(),
        ],
        vec![
            "key prefix".to_string(),
            output::sanitize(value["key_prefix"].as_str().unwrap_or("")),
        ],
        vec![
            "url template".to_string(),
            output::sanitize(value["url_template"].as_str().unwrap_or("")),
        ],
        vec![
            "alphanumeric".to_string(),
            value["is_alphanumeric"]
                .as_bool()
                .unwrap_or(false)
                .to_string(),
        ],
    ];
    output::print_table(&["FIELD", "VALUE"], &rows);
}

fn show_autolink_preview(cli: &Cli, preview: &Value, action: &str) {
    if cli.structured() {
        show(cli, preview);
        return;
    }
    let rule = preview
        .get("would_create")
        .or_else(|| preview.get("would_update"))
        .or_else(|| preview.get("would_delete"));
    output::line!("Dry run: nothing was written. The server would {action} this autolink:");
    if let Some(rule) = rule {
        autolink_human(rule);
    } else {
        output::print_json(preview);
    }
}
