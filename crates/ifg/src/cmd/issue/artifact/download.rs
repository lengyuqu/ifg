//! Export an issue document without opening links or interpreting its contents.
use std::collections::HashSet;
use std::fs;
use std::io::{self, ErrorKind, Write};
use std::path::Path;

use ifg_client::{sanitize, IssueArtifacts};
use serde_json::{json, Value};

use super::{print_rows, safe_inline, valid_url, validate_title, MAX_BODY_BYTES};
use crate::cli::{Cli, IssueArtifactDownload};
use crate::error::AppError;
use crate::output;

pub(super) fn validate(cli: &Cli, options: &IssueArtifactDownload) -> Result<(), AppError> {
    if (options.output.is_some() || options.version.is_some()) && options.artifact_ids.len() != 1 {
        return Err(AppError::Usage(
            "--output and --version each require exactly one artifact ID".into(),
        ));
    }
    if options.artifact_ids.iter().collect::<HashSet<_>>().len() != options.artifact_ids.len() {
        return Err(AppError::Usage("artifact IDs must be unique".into()));
    }
    if options.output.as_deref() == Some(Path::new("-"))
        && (cli.structured() || options.clobber || options.skip_existing)
    {
        return Err(AppError::Usage(
            "--output - cannot be combined with structured output or overwrite options".into(),
        ));
    }
    for path in options.output.iter().chain(&options.dir) {
        if !path
            .to_str()
            .is_some_and(|path| !path.is_empty() && safe_inline(path))
        {
            return Err(AppError::Usage(
                "destination must be a valid UTF-8 path without control characters".into(),
            ));
        }
    }
    if options
        .output
        .as_ref()
        .is_some_and(|path| path.file_name().is_none())
    {
        return Err(AppError::Usage("--output requires a file path".into()));
    }
    Ok(())
}

pub(super) async fn run(
    cli: &Cli,
    artifacts: &IssueArtifacts<'_>,
    options: &IssueArtifactDownload,
) -> Result<(), AppError> {
    let targets = if options.artifact_ids.is_empty() {
        let mut ids = HashSet::new();
        artifacts
            .list()
            .collect()
            .await?
            .iter()
            .map(|row| {
                let id = positive_field(row, "id")?;
                if !ids.insert(id) {
                    return Err(AppError::Other(format!(
                        "server listed artifact #{id} more than once"
                    )));
                }
                Ok((id, Some(positive_field(row, "version")?)))
            })
            .collect::<Result<Vec<_>, AppError>>()?
    } else {
        options
            .artifact_ids
            .iter()
            .map(|id| (*id, options.version))
            .collect()
    };
    let total = targets.len();
    if let Some(dir) = options.dir.as_ref().filter(|_| total > 0) {
        fs::create_dir_all(dir).map_err(|error| path_error(dir, error))?;
    }

    let mut failed = 0;
    let mut rows = Vec::new();
    for (id, version) in targets {
        match download_one(artifacts, options, id, version).await {
            Ok(Some(row)) if cli.structured() => rows.push(row),
            Ok(Some(row)) => output::line!(
                "{} {}",
                if row["status"] == "skipped" {
                    "Skipped"
                } else {
                    "Downloaded"
                },
                sanitize(row["path"].as_str().unwrap_or_default())
            ),
            Ok(None) => {}
            Err(error) if total == 1 => return Err(error),
            Err(error) => {
                eprintln!("ifg: artifact #{id}: {}", sanitize(&error.to_string()));
                failed += 1;
            }
        }
    }
    if cli.structured() {
        print_rows(cli, rows);
    }
    if failed > 0 {
        return Err(AppError::Other(format!(
            "failed to download {failed} of {total} artifacts"
        )));
    }
    Ok(())
}

async fn download_one(
    artifacts: &IssueArtifacts<'_>,
    options: &IssueArtifactDownload,
    id: i64,
    version: Option<i64>,
) -> Result<Option<Value>, AppError> {
    let row = artifacts.get(id, version).await?;
    let actual_version = positive_field(&row, "version")?;
    if row["id"] != id
        || version.is_some_and(|wanted| wanted != actual_version)
        || row["deleted"] == true
    {
        return Err(AppError::Other(format!(
            "server returned the wrong revision of artifact #{id}"
        )));
    }
    let invalid = || {
        AppError::Other(format!(
            "server returned invalid content for artifact #{id}"
        ))
    };
    let title =
        validate_title(row["title"].as_str().ok_or_else(invalid)?).map_err(|_| invalid())?;
    let (content, extension) = match row["kind"].as_str() {
        Some("text" | "markdown") => {
            let body = row["body"]
                .as_str()
                .filter(|body| {
                    !body.trim().is_empty()
                        && body.len() <= MAX_BODY_BYTES
                        && sanitize(body) == *body
                })
                .ok_or_else(invalid)?;
            (
                body,
                if row["kind"] == "markdown" {
                    "md"
                } else {
                    "txt"
                },
            )
        }
        Some("link") => (
            row["url"]
                .as_str()
                .filter(|url| valid_url(url))
                .ok_or_else(invalid)?,
            "url",
        ),
        _ => return Err(invalid()),
    };
    if options.output.as_deref() == Some(Path::new("-")) {
        let mut stdout = io::stdout().lock();
        stdout
            .write_all(content.as_bytes())
            .and_then(|_| stdout.flush())
            .map_err(|error| AppError::Io(error.to_string()))?;
        return Ok(None);
    }
    let path = options.output.clone().unwrap_or_else(|| {
        options
            .dir
            .as_deref()
            .unwrap_or_else(|| Path::new("."))
            .join(filename(id, title, extension))
    });
    let shortcut;
    let bytes = if extension == "url" {
        shortcut = format!("[InternetShortcut]\r\nURL={content}\r\n");
        shortcut.as_bytes()
    } else {
        content.as_bytes()
    };
    let status = save(&path, bytes, options.clobber, options.skip_existing)?;
    Ok(Some(
        json!({ "id": id, "version": actual_version, "path": path, "status": status }),
    ))
}

fn positive_field(row: &Value, field: &str) -> Result<i64, AppError> {
    row[field]
        .as_i64()
        .filter(|value| *value > 0)
        .ok_or_else(|| AppError::Other(format!("server artifact is missing a positive {field}")))
}

fn filename(id: i64, title: &str, extension: &str) -> String {
    let mut slug = String::new();
    for ch in title.chars() {
        if slug.len() + ch.len_utf8() > 140 {
            break;
        }
        if ch.is_alphanumeric() || ch == '_' {
            slug.push(ch);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-');
    let slug = if slug.is_empty() { "artifact" } else { slug };
    format!("{id}-{slug}.{extension}")
}

fn save(path: &Path, bytes: &[u8], clobber: bool, skip: bool) -> Result<&'static str, AppError> {
    if existing_file(path)? {
        if skip {
            return Ok("skipped");
        }
        if !clobber {
            return Err(already_exists(path));
        }
    }
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut temporary = tempfile::Builder::new()
        .prefix(".ifg-artifact-")
        .tempfile_in(parent)
        .map_err(|error| path_error(path, error))?;
    temporary
        .write_all(bytes)
        .map_err(|error| path_error(path, error))?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|error| path_error(path, error))?;
    let published = if clobber {
        existing_file(path)?;
        temporary.persist(path)
    } else {
        temporary.persist_noclobber(path)
    };
    match published {
        Ok(_) => Ok("downloaded"),
        Err(error) if error.error.kind() == ErrorKind::AlreadyExists => {
            if skip && existing_file(path)? {
                Ok("skipped")
            } else {
                Err(already_exists(path))
            }
        }
        Err(error) => Err(path_error(path, error.error)),
    }
}

fn existing_file(path: &Path) -> Result<bool, AppError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(true),
        Ok(_) => Err(AppError::Io(format!(
            "destination is not a regular file: {}",
            path.display()
        ))),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(path_error(path, error)),
    }
}

fn already_exists(path: &Path) -> AppError {
    AppError::Io(format!(
        "{} already exists. Use --clobber or --skip-existing",
        path.display()
    ))
}

fn path_error(path: &Path, error: io::Error) -> AppError {
    AppError::Io(format!("{}: {error}", path.display()))
}
