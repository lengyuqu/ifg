//! Repository file browsing, raw file reads and template content viewing.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::CommandContext;
use crate::cli::{Cli, RepoTemplateViewCommand};
use crate::context::{resolve_repo, RepoContext};
use crate::error::AppError;
use crate::output;

/// Report an absent route on an older server (404/405 without an API error
/// envelope) or an HTML fallback response as an explicit unsupported feature
/// instead of a generic decode/not-found failure.
pub(crate) fn content_error(error: ifg_client::Error, capability: &str) -> AppError {
    match &error {
        ifg_client::Error::Api {
            status: 404 | 405,
            code: None,
            ..
        } => AppError::Other(format!(
            "server does not support {capability}; it is older than this ifg — upgrade IronForge"
        )),
        ifg_client::Error::Decode { body_snippet, .. } if looks_like_html(body_snippet) => {
            AppError::Other(format!(
                "server returned HTML instead of API JSON for {capability}; the route may be missing on this server — upgrade IronForge"
            ))
        }
        _ => AppError::Client(error),
    }
}

fn looks_like_html(snippet: &str) -> bool {
    let trimmed = snippet.trim_start();
    trimmed.starts_with('<')
        && (trimmed.starts_with("<!") || trimmed.starts_with("<html") || trimmed.starts_with('<'))
}

fn validate_ref(git_ref: Option<&str>) -> Result<Option<&str>, AppError> {
    match git_ref {
        Some(raw) if raw.trim().is_empty() => {
            Err(AppError::Usage("--ref must not be empty".into()))
        }
        Some(raw) if raw.chars().any(char::is_control) => Err(AppError::Usage(
            "--ref must not contain control characters".into(),
        )),
        other => Ok(other),
    }
}

fn validate_path(path: &str) -> Result<(), AppError> {
    if path.contains('\0') || path.chars().any(|ch| ch.is_control()) {
        return Err(AppError::Usage(
            "repository path must not contain control characters".into(),
        ));
    }
    Ok(())
}

pub(crate) async fn view_branch(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    branch: &str,
    web: bool,
) -> Result<(), AppError> {
    let branch = branch.strip_prefix("refs/heads/").unwrap_or(branch);
    validate_ref(Some(branch))?;
    let repos = ctx.client.repos();
    let branches = repos.list_branches(&repo.owner, &repo.name).await?;
    if !branches
        .iter()
        .any(|value| crate::git::matches_branch_ref(value, branch))
    {
        return Err(AppError::NotFound(format!(
            "{repo} has no branch '{}'",
            output::sanitize(branch)
        )));
    }
    let git_ref = format!("refs/heads/{branch}");
    let url = crate::web::repo_ref_url(&ctx.host.url, repo, &git_ref);
    if web {
        return crate::web::open(&url);
    }
    let mut value = repos.get_raw(&repo.owner, &repo.name).await?;
    let tree = repos
        .tree_raw(&repo.owner, &repo.name, Some(&git_ref), None)
        .await
        .map_err(|error| content_error(error, "branch tree reading"))?;
    let entries = tree["entries"]
        .as_array()
        .ok_or_else(|| AppError::Other("invalid branch tree: entries must be an array".into()))?;
    let readme_entry = entries
        .iter()
        .filter_map(|entry| {
            let path = entry["path"].as_str()?;
            (entry["kind"] == "blob"
                && path
                    .split('.')
                    .next()
                    .is_some_and(|stem| stem.eq_ignore_ascii_case("readme")))
            .then_some((path, entry["sha"].as_str()))
        })
        .min_by_key(|(path, _)| !path.eq_ignore_ascii_case("README.md"));
    let readme = if let Some((path, expected_sha)) = readme_entry {
        let blob = repos
            .blob_raw(&repo.owner, &repo.name, path, Some(&git_ref))
            .await?;
        let blob = ifg_client::decode_repo_blob(&blob)
            .map_err(|error| AppError::Other(format!("cannot read branch README: {error}")))?;
        if expected_sha.is_some_and(|expected| expected != blob.sha) {
            return Err(AppError::Other(
                "branch README changed while reading; run repo view again".into(),
            ));
        }
        if blob.is_binary {
            return Err(AppError::Other("branch README is binary".into()));
        }
        Some(
            String::from_utf8(blob.bytes)
                .map_err(|_| AppError::Other("branch README is not valid UTF-8".into()))?,
        )
    } else {
        None
    };
    let fields = value
        .as_object_mut()
        .ok_or_else(|| AppError::Other("invalid repository details".into()))?;
    fields.insert("branch".into(), serde_json::json!(branch));
    fields.insert("url".into(), serde_json::json!(url));
    fields.insert(
        "readme_path".into(),
        serde_json::json!(readme_entry.map(|(path, _)| path)),
    );
    fields.insert("readme".into(), serde_json::json!(readme));
    if cli.structured() {
        super::show(cli, &value);
    } else {
        output::line!("{repo} · {}", output::sanitize(branch));
        output::line!("{url}");
        if let Some(description) = value["description"].as_str() {
            output::print_document(&output::sanitize(description));
        }
        if let Some(readme) = readme {
            output::line!();
            output::print_document(&output::sanitize(&readme));
        }
    }
    Ok(())
}

pub(crate) async fn read_dir(
    ctx: &CommandContext,
    cli: &Cli,
    path: Option<&str>,
    git_ref: Option<&str>,
) -> Result<(), AppError> {
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    let git_ref = validate_ref(git_ref)?;
    let sub_path = path.unwrap_or("");
    validate_path(sub_path)?;
    let value = ctx
        .client
        .repos()
        .tree_raw(&repo.owner, &repo.name, git_ref, Some(sub_path))
        .await
        .map_err(|error| content_error(error, "repository directory reading"))?;
    for key in ["truncated", "is_truncated"] {
        if value.get(key).and_then(Value::as_bool) == Some(true) {
            return Err(AppError::Other(
                "server returned a truncated directory listing; refusing to present it as complete"
                    .into(),
            ));
        }
    }
    if value.get("complete").and_then(Value::as_bool) == Some(false) {
        return Err(AppError::Other(
            "server returned an incomplete directory listing; refusing to present it as complete"
                .into(),
        ));
    }
    let entries = value
        .get("entries")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            AppError::Other("invalid directory response: entries must be an array".into())
        })?;
    if cli.structured() {
        super::show(cli, &Value::Array(entries.clone()));
        return Ok(());
    }
    if entries.is_empty() {
        output::line!("No entries.");
        return Ok(());
    }
    let rows: Vec<Vec<String>> = entries
        .iter()
        .map(|entry| {
            let path = output::sanitize(entry["path"].as_str().unwrap_or(""));
            let kind = output::sanitize(entry["kind"].as_str().unwrap_or(""));
            let size = entry["size"]
                .as_i64()
                .map(|size| size.to_string())
                .unwrap_or_else(|| "—".into());
            let sha = output::sanitize(entry["sha"].as_str().unwrap_or(""));
            vec![path, kind, size, sha]
        })
        .collect();
    output::print_table(&["PATH", "TYPE", "SIZE", "SHA"], &rows);
    Ok(())
}

fn preflight_output(output_path: Option<&str>, clobber: bool) -> Result<Option<PathBuf>, AppError> {
    let Some(raw) = output_path else {
        if clobber {
            return Err(AppError::Usage("--clobber requires --output FILE".into()));
        }
        return Ok(None);
    };
    if raw.is_empty() {
        return Err(AppError::Usage("--output path must not be empty".into()));
    }
    if raw.chars().any(|ch| ch.is_control()) {
        return Err(AppError::Usage(
            "--output path must not contain control characters".into(),
        ));
    }
    let path = PathBuf::from(raw);
    let shown = output::sanitize(raw);
    if path.is_dir() {
        return Err(AppError::Usage(format!(
            "output path is a directory: {shown}"
        )));
    }
    if path.exists() && !clobber {
        return Err(AppError::Usage(format!(
            "output file already exists: {shown}; pass --clobber to overwrite"
        )));
    }
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        if !parent.exists() {
            return Err(AppError::Usage(format!(
                "output directory does not exist: {}",
                output::sanitize(&parent.to_string_lossy())
            )));
        }
        if !parent.is_dir() {
            return Err(AppError::Usage(format!(
                "output parent is not a directory: {}",
                output::sanitize(&parent.to_string_lossy())
            )));
        }
    }
    Ok(Some(path))
}

fn write_output(path: &Path, bytes: &[u8], clobber: bool) -> Result<(), AppError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut temp = tempfile::Builder::new()
        .prefix(".ifg-download-")
        .tempfile_in(parent)
        .map_err(|error| {
            AppError::Io(format!(
                "cannot create a temporary file in {}: {error}",
                output::sanitize(&parent.to_string_lossy())
            ))
        })?;
    temp.write_all(bytes)
        .and_then(|_| temp.as_file_mut().flush())
        .map_err(|error| {
            AppError::Io(format!(
                "cannot write {}: {error}",
                output::sanitize(&path.to_string_lossy())
            ))
        })?;
    let persist = if clobber {
        temp.persist(path).map(|_| ())
    } else {
        temp.persist_noclobber(path).map(|_| ())
    };
    persist.map_err(|error| {
        if error.error.kind() == std::io::ErrorKind::AlreadyExists {
            AppError::Usage(format!(
                "output file already exists: {}; pass --clobber to overwrite",
                output::sanitize(&path.to_string_lossy())
            ))
        } else {
            AppError::Io(format!(
                "cannot write {}: {}",
                output::sanitize(&path.to_string_lossy()),
                error.error
            ))
        }
    })
}

pub(crate) async fn read_file(
    ctx: &CommandContext,
    cli: &Cli,
    path: &str,
    git_ref: Option<&str>,
    output_path: Option<&str>,
    clobber: bool,
) -> Result<(), AppError> {
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    let git_ref = validate_ref(git_ref)?;
    if path.is_empty() {
        return Err(AppError::Usage("file path must not be empty".into()));
    }
    validate_path(path)?;
    // Validate local output conflicts before sending a request.
    let output_path = preflight_output(output_path, clobber)?;

    let blob = ctx
        .client
        .repos()
        .blob_raw(&repo.owner, &repo.name, path, git_ref)
        .await
        .map_err(|error| content_error(error, "repository file reading"))?;
    let decoded = ifg_client::decode_repo_blob(&blob)
        .map_err(|message| AppError::Other(format!("cannot read {path}: {message}")))?;

    if let Some(target) = output_path {
        write_output(&target, &decoded.bytes, clobber)?;
        if cli.structured() {
            let mut report = blob.clone();
            report["output"] = Value::String(target.to_string_lossy().into_owned());
            super::show(cli, &report);
        } else {
            output::line!(
                "Wrote {} bytes to {}.",
                decoded.size,
                output::sanitize(&target.to_string_lossy())
            );
        }
        return Ok(());
    }

    if cli.structured() {
        super::show(cli, &blob);
        return Ok(());
    }

    if std::io::stdout().is_terminal() {
        if decoded.is_binary {
            return Err(AppError::Usage(format!(
                "{path} is a binary file ({} bytes); use --output FILE or redirect stdout",
                decoded.size
            )));
        }
        let text = String::from_utf8(decoded.bytes).map_err(|_| {
            AppError::Other(format!(
                "{path} was reported as text but is not valid UTF-8; use --output FILE"
            ))
        })?;
        let clean = output::sanitize(&text);
        output::print_bytes(clean.as_bytes());
    } else {
        // Redirected/piped stdout carries the exact file bytes, no newline added.
        output::print_bytes(&decoded.bytes);
    }
    Ok(())
}

pub(crate) async fn template_view(
    ctx: &CommandContext,
    cli: &Cli,
    kind: &str,
    command: &RepoTemplateViewCommand,
) -> Result<(), AppError> {
    let repos = ctx.client.repos();
    match command {
        RepoTemplateViewCommand::List => {
            let value = repos
                .template_options_raw(kind)
                .await
                .map_err(|error| content_error(error, "repository templates"))?;
            if cli.structured() {
                super::show(cli, &value);
                return Ok(());
            }
            let items = value["data"].as_array().cloned().unwrap_or_default();
            if items.is_empty() {
                output::line!("No templates.");
                return Ok(());
            }
            let rows: Vec<Vec<String>> = items
                .iter()
                .map(|item| {
                    vec![
                        output::sanitize(item["key"].as_str().unwrap_or("")),
                        output::sanitize(item["name"].as_str().unwrap_or("")),
                        output::sanitize(item["description"].as_str().unwrap_or("")),
                    ]
                })
                .collect();
            output::print_table(&["KEY", "NAME", "DESCRIPTION"], &rows);
        }
        RepoTemplateViewCommand::View { key } => {
            if key.is_empty() || key.chars().any(char::is_control) {
                return Err(AppError::Usage(
                    "template key must not be empty or contain control characters".into(),
                ));
            }
            let value = repos
                .template_content_raw(kind, key)
                .await
                .map_err(|error| content_error(error, "repository template content"))?;
            if cli.structured() {
                super::show(cli, &value);
                return Ok(());
            }
            let content = value
                .get("content")
                .and_then(Value::as_str)
                .ok_or_else(|| AppError::Other("template response lacks content".into()))?;
            output::print_document(content);
        }
    }
    Ok(())
}
