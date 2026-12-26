//! Locally persisted polling subscriptions. Cursors are per stable repository ID.
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{bootstrap, show};
use crate::cli::{Cli, EventSubscriptionCommand};
use crate::context::resolve_repo;
use crate::error::AppError;
use crate::output;

#[derive(Serialize, Deserialize)]
struct Subscription {
    version: u32,
    host: String,
    kinds: Vec<String>,
    #[serde(default)]
    pr: Option<i64>,
    #[serde(default)]
    run: Option<i64>,
    repos: Vec<Repository>,
}
#[derive(Serialize, Deserialize)]
struct Repository {
    owner: String,
    name: String,
    id: i64,
    cursor: i64,
    #[serde(default)]
    generation: Option<i64>,
    #[serde(default)]
    deleted_through: Option<i64>,
}

fn directory() -> Result<PathBuf, AppError> {
    let dir = crate::config::config_dir()
        .ok_or_else(|| AppError::Other("cannot locate config directory".into()))?
        .join("event-subscriptions");
    fs::create_dir_all(&dir).map_err(|e| AppError::Io(e.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
            .map_err(|e| AppError::Io(format!("cannot protect subscription directory: {e}")))?;
    }
    Ok(dir)
}
fn name_path(name: &str) -> Result<PathBuf, AppError> {
    if name.is_empty()
        || name.len() > 80
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    {
        return Err(AppError::Usage(
            "subscription name must use only letters, digits, '-' and '_' (maximum 80)".into(),
        ));
    }
    Ok(directory()?.join(format!("{name}.json")))
}
fn lock(name: &str) -> Result<File, AppError> {
    let path = name_path(name)?.with_extension("lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|e| AppError::Io(e.to_string()))?;
    file.try_lock()
        .map_err(|_| AppError::Other("subscription is already in use".into()))?;
    Ok(file)
}
fn load(name: &str) -> Result<Subscription, AppError> {
    let bytes = fs::read(name_path(name)?)
        .map_err(|e| AppError::Io(format!("cannot read subscription: {e}")))?;
    let subscription: Subscription = serde_json::from_slice(&bytes)
        .map_err(|e| AppError::Other(format!("invalid subscription: {e}")))?;
    if subscription.version != 1 || subscription.repos.is_empty() {
        return Err(AppError::Other("unsupported or empty subscription".into()));
    }
    Ok(subscription)
}
fn save(name: &str, subscription: &Subscription, create: bool) -> Result<(), AppError> {
    let path = name_path(name)?;
    let mut temp =
        tempfile::NamedTempFile::new_in(directory()?).map_err(|e| AppError::Io(e.to_string()))?;
    serde_json::to_writer(&mut temp, subscription).map_err(|e| AppError::Io(e.to_string()))?;
    temp.flush()
        .and_then(|_| temp.as_file().sync_all())
        .map_err(|e| AppError::Io(e.to_string()))?;
    if create {
        temp.persist_noclobber(path)
    } else {
        temp.persist(path)
    }
    .map_err(|e| AppError::Io(format!("cannot save subscription: {}", e.error)))?;
    Ok(())
}
fn safe_host(host: &str) -> Result<String, AppError> {
    let url = url::Url::parse(host).map_err(|_| AppError::Usage("invalid host URL".into()))?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(AppError::Usage(
            "subscription host URL must not contain credentials, query or fragment".into(),
        ));
    }
    Ok(url.as_str().trim_end_matches('/').to_string())
}
async fn id(ctx: &super::CommandContext, repo: &Repository) -> Result<i64, AppError> {
    let value = ctx
        .client
        .repos()
        .get_raw(&repo.owner, &repo.name)
        .await
        .map_err(|error| {
            if error.is_unauthorized() || error.is_forbidden() {
                AppError::Auth("repository access denied or revoked; subscription stopped".into())
            } else if error.is_not_found() {
                AppError::NotFound(
                    "repository unavailable, renamed, or access revoked; subscription stopped"
                        .into(),
                )
            } else {
                AppError::Client(error)
            }
        })?;
    value
        .get("id")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
        .ok_or_else(|| AppError::Other("server did not provide a stable repository id".into()))
}
fn check_id(expected: i64, actual: i64) -> Result<(), AppError> {
    if expected != actual {
        return Err(AppError::Other(
            "repository identity changed; subscription stopped to prevent reading a reused name"
                .into(),
        ));
    }
    Ok(())
}

fn matches_resource(event: &Value, pr: Option<i64>, run: Option<i64>) -> Result<bool, AppError> {
    let kind = event.get("type").and_then(Value::as_str).unwrap_or("");
    if let Some(number) = pr {
        if !kind.starts_with("pull_request") {
            return Ok(false);
        }
        let actual = event
            .pointer("/payload/pull_request/number")
            .or_else(|| event.pointer("/payload/number"))
            .and_then(Value::as_i64)
            .ok_or_else(|| {
                AppError::Other(
                    "PR event lacks its number; cannot apply resource filter safely".into(),
                )
            })?;
        return Ok(actual == number);
    }
    if let Some(id) = run {
        if !kind.starts_with("pipeline.") {
            return Ok(false);
        }
        let actual = event
            .pointer("/payload/pipeline/id")
            .and_then(Value::as_i64)
            .ok_or_else(|| {
                AppError::Other(
                    "pipeline event lacks its id; cannot apply resource filter safely".into(),
                )
            })?;
        return Ok(actual == id);
    }
    Ok(true)
}

pub async fn run(command: &EventSubscriptionCommand, cli: &Cli) -> Result<(), AppError> {
    match command {
        EventSubscriptionCommand::List => {
            let mut names = Vec::new();
            for entry in fs::read_dir(directory()?).map_err(|e| AppError::Io(e.to_string()))? {
                let path = entry.map_err(|e| AppError::Io(e.to_string()))?.path();
                if path.extension().is_some_and(|e| e == "json") {
                    if let Some(name) = path.file_stem().and_then(|s| s.to_str()) {
                        names.push(name.to_string());
                    }
                }
            }
            names.sort();
            if cli.structured() {
                show(cli, &json!(names));
            } else {
                for name in names {
                    output::line!("{name}");
                }
            }
            Ok(())
        }
        EventSubscriptionCommand::View { name } => {
            let _lock = lock(name)?;
            let sub = load(name)?;
            let value = serde_json::to_value(sub).map_err(|e| AppError::Other(e.to_string()))?;
            if cli.structured() {
                show(cli, &value);
            } else {
                output::line!(
                    "{}",
                    serde_json::to_string_pretty(&value).unwrap_or_default()
                );
            }
            Ok(())
        }
        EventSubscriptionCommand::Delete { name } => {
            let _lock = lock(name)?;
            fs::remove_file(name_path(name)?)
                .map_err(|e| AppError::Io(format!("cannot delete subscription: {e}")))?;
            if cli.structured() {
                show(cli, &json!({"deleted":true,"name":name}));
            } else {
                output::line!("Deleted subscription {name}.");
            }
            Ok(())
        }
        EventSubscriptionCommand::Create {
            name,
            repositories,
            kinds,
            pr,
            run,
        } => {
            super::events::validate_kinds(kinds)?;
            let _lock = lock(name)?;
            if name_path(name)?.exists() {
                return Err(AppError::Usage("subscription already exists".into()));
            }
            let ctx = bootstrap(cli)?;
            let mut sub = Subscription {
                version: 1,
                host: safe_host(&ctx.host.url)?,
                kinds: kinds.clone(),
                pr: *pr,
                run: *run,
                repos: Vec::new(),
            };
            for target in repositories {
                let parsed = resolve_repo(Some(target), &ctx.host)?;
                let mut repo = Repository {
                    owner: parsed.owner,
                    name: parsed.name,
                    id: 0,
                    cursor: 0,
                    generation: None,
                    deleted_through: None,
                };
                repo.id = id(&ctx, &repo).await?;
                if sub.repos.iter().any(|r| r.id == repo.id) {
                    return Err(AppError::Usage("duplicate repository".into()));
                }
                let response = ctx
                    .client
                    .events(&repo.owner, &repo.name)
                    .list(None, kinds, None)
                    .await?;
                repo.cursor = response
                    .get("next_cursor")
                    .and_then(Value::as_i64)
                    .filter(|n| *n >= 0)
                    .ok_or_else(|| AppError::Other("server did not provide a cursor".into()))?;
                match response.get("cursor_expired").and_then(Value::as_bool) {
                    Some(false) => {},
                    Some(true) => return Err(AppError::Other("event retention changed while creating the subscription; retry creation".into())),
                    None => return Err(AppError::Other("server does not report cursor expiry; cannot create a reliable subscription".into())),
                }
                repo.generation = Some(response.get("retention_generation").and_then(Value::as_i64).filter(|n| *n >= 0).ok_or_else(|| AppError::Other("server does not support retention generations; upgrade it before creating a reliable subscription".into()))?);
                repo.deleted_through = Some(response.get("retention_deleted_through_id").and_then(Value::as_i64).filter(|n| *n >= 0 && *n <= repo.cursor).ok_or_else(|| AppError::Other("server does not provide a valid retention watermark; upgrade it before creating a subscription".into()))?);
                check_id(repo.id, id(&ctx, &repo).await?)?;
                sub.repos.push(repo);
            }
            save(name, &sub, true)?;
            if cli.structured() {
                show(cli, &json!({"created":true,"name":name}));
            } else {
                output::line!("Created subscription {name}.");
            }
            Ok(())
        }
        EventSubscriptionCommand::Run {
            name,
            interval,
            max_events,
        } => {
            if *interval == 0 || *interval > 3600 {
                return Err(AppError::Usage(
                    "--interval must be between 1 and 3600 seconds".into(),
                ));
            }
            let _lock = lock(name)?;
            let mut sub = load(name)?;
            if sub
                .repos
                .iter()
                .any(|repo| repo.generation.is_none() || repo.deleted_through.is_none())
            {
                return Err(AppError::Other("subscription lacks retention generations or watermarks; recheck repository state and create a new subscription on an upgraded server".into()));
            }
            if sub.repos.iter().any(|repo| {
                repo.cursor < 0
                    || repo.generation.is_some_and(|v| v < 0)
                    || repo
                        .deleted_through
                        .is_some_and(|v| v < 0 || v > repo.cursor)
            }) {
                return Err(AppError::Other(
                    "subscription contains invalid retention state".into(),
                ));
            }
            let ctx = bootstrap(cli)?;
            if safe_host(&ctx.host.url)? != sub.host {
                return Err(AppError::Usage(
                    "selected host differs from subscription host".into(),
                ));
            }
            let fields = cli
                .output_fields
                .as_deref()
                .map(output::parse_fields)
                .transpose()
                .map_err(AppError::Usage)?;
            let mut count = 0u64;
            let mut cancel = Box::pin(tokio::signal::ctrl_c());
            loop {
                for index in 0..sub.repos.len() {
                    let repo = &sub.repos[index];
                    let result = async {
                        check_id(repo.id, id(&ctx, repo).await?)?;
                        let events = ctx.client.events(&repo.owner, &repo.name);
                        let generation = repo.generation.ok_or_else(|| {
                            AppError::Other("subscription lacks retention generation".into())
                        })?;
                        let deleted_through = repo.deleted_through.ok_or_else(|| {
                            AppError::Other("subscription lacks retention watermark".into())
                        })?;
                        let response = events
                            .list_with_generation(
                                repo.cursor,
                                &sub.kinds,
                                Some(100),
                                generation,
                                deleted_through,
                            )
                            .await?;
                        check_id(repo.id, id(&ctx, repo).await?)?;
                        Ok::<_, AppError>(response)
                    };
                    let response = tokio::select! { _ = &mut cancel => return Err(AppError::Exit(130)), result = result => result };
                    let response = match response {
                        Ok(value) => value,
                        Err(AppError::Client(error))
                            if matches!(error, ifg_client::Error::Transport(_))
                                || matches!(error.status(), Some(429) | Some(500..=599)) =>
                        {
                            eprintln!("ifg: subscription poll failed; retrying from saved cursor");
                            continue;
                        }
                        Err(error) => return Err(error),
                    };
                    match response.get("cursor_expired").and_then(Value::as_bool) {
                        Some(false) => {},
                        Some(true) => return Err(AppError::Other("subscription cursor may have expired; recheck repository state before creating a new subscription".into())),
                        None => return Err(AppError::Other("server does not report cursor expiry; subscription stopped".into())),
                    }
                    let old_generation = sub.repos[index].generation.ok_or_else(|| {
                        AppError::Other("subscription lacks retention generation".into())
                    })?;
                    let old_deleted = sub.repos[index].deleted_through.ok_or_else(|| {
                        AppError::Other("subscription lacks retention watermark".into())
                    })?;
                    let generation = response.get("retention_generation").and_then(Value::as_i64).filter(|value| *value >= old_generation).ok_or_else(|| AppError::Other("server did not confirm the subscription retention generation; no events were emitted".into()))?;
                    let deleted_through = response.get("retention_deleted_through_id").and_then(Value::as_i64).filter(|value| *value >= old_deleted && *value <= sub.repos[index].cursor && (generation != old_generation || *value == old_deleted)).ok_or_else(|| AppError::Other("server did not confirm a safe retention watermark; no events were emitted".into()))?;
                    let batch = response
                        .get("events")
                        .and_then(Value::as_array)
                        .ok_or_else(|| {
                            AppError::Other("event response lacks events array".into())
                        })?;
                    let old_cursor = sub.repos[index].cursor;
                    let mut previous = old_cursor;
                    for event in batch {
                        let event_id = event
                            .get("id")
                            .and_then(Value::as_i64)
                            .ok_or_else(|| AppError::Other("event id is missing".into()))?;
                        if event_id <= old_cursor || event_id == previous {
                            continue;
                        }
                        if event_id < previous {
                            return Err(AppError::Other("event ids are out of order".into()));
                        }
                        if event.pointer("/envelope/repo_id").and_then(Value::as_i64)
                            != Some(sub.repos[index].id)
                        {
                            return Err(AppError::Other("event lacks matching stable repository identity; cannot safely resume".into()));
                        }
                        previous = event_id;
                    }
                    let next = response
                        .get("next_cursor")
                        .and_then(Value::as_i64)
                        .filter(|next| *next >= previous)
                        .ok_or_else(|| {
                            AppError::Other("event response has invalid next_cursor".into())
                        })?;
                    if generation != old_generation || deleted_through != old_deleted {
                        sub.repos[index].generation = Some(generation);
                        sub.repos[index].deleted_through = Some(deleted_through);
                        save(name, &sub, false)?;
                    }
                    for event in batch {
                        if event["id"]
                            .as_i64()
                            .is_some_and(|id| id <= sub.repos[index].cursor)
                        {
                            continue;
                        }
                        let matches = matches_resource(event, sub.pr, sub.run)?;
                        if !matches {
                            sub.repos[index].cursor = event["id"].as_i64().unwrap();
                            save(name, &sub, false)?;
                            continue;
                        }
                        let wrapped = json!({"repository":format!("{}/{}",sub.repos[index].owner,sub.repos[index].name),"repository_id":sub.repos[index].id,"event":event});
                        let written = if cli.structured() {
                            output::write_stream_jsonl(&wrapped, fields.as_deref())?
                        } else {
                            output::write_stream_text(&format!(
                                "{}\n",
                                output::sanitize(&wrapped.to_string())
                            ))?
                        };
                        if !written {
                            return Ok(());
                        }
                        sub.repos[index].cursor = event["id"].as_i64().unwrap();
                        save(name, &sub, false)?;
                        count += 1;
                        if max_events.is_some_and(|max| count >= max) {
                            return Ok(());
                        }
                    }
                    if next > sub.repos[index].cursor {
                        sub.repos[index].cursor = next;
                        save(name, &sub, false)?;
                    }
                }
                tokio::select! { _ = &mut cancel => return Err(AppError::Exit(130)), _ = tokio::time::sleep(Duration::from_secs(*interval)) => {} }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_filters_require_matching_resource_identity() {
        let pr = json!({"type":"pull_request.review", "payload":{"number":4}});
        assert!(matches_resource(&pr, Some(4), None).unwrap());
        assert!(!matches_resource(&pr, Some(5), None).unwrap());
        assert!(matches_resource(
            &json!({"type":"pull_request.review", "payload":{}}),
            Some(4),
            None
        )
        .is_err());
        let run = json!({"type":"pipeline.completed", "payload":{"pipeline":{"id":9}}});
        assert!(matches_resource(&run, None, Some(9)).unwrap());
        assert!(!matches_resource(&run, Some(4), None).unwrap());
    }
}
