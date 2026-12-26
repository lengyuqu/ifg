//! `ifg issue attachment …` and `ifg pr attachment …` — attachments share the
//! same REST shape under `/issues/{number}/assets` and `/pulls/{number}/assets`.

use std::path::{Path, PathBuf};

use ifg_client::{Attachment, AttachmentTarget};

use crate::cli::{AttachmentCommand, Cli};
use crate::context::RepoContext;
use crate::error::AppError;
use crate::output;

/// Same extension allow-list as the server (`rg-core/src/attachment.rs`).
const ALLOWED_EXTENSIONS: &[&str] = &[
    "avif",
    "cpuprofile",
    "csv",
    "dmp",
    "docx",
    "fodg",
    "fodp",
    "fods",
    "fodt",
    "gif",
    "gz",
    "jpeg",
    "jpg",
    "json",
    "jsonc",
    "log",
    "md",
    "mov",
    "mp4",
    "odf",
    "odg",
    "odp",
    "ods",
    "odt",
    "patch",
    "pdf",
    "png",
    "pptx",
    "svg",
    "tgz",
    "txt",
    "webm",
    "webp",
    "xls",
    "xlsx",
    "zip",
];

pub(crate) fn validate_upload_name(name: &str) -> Result<String, AppError> {
    let name = name.trim();
    if name.is_empty() || name.len() > 255 || name.chars().any(char::is_control) {
        return Err(AppError::Usage(
            "attachment filename must be 1-255 printable characters".into(),
        ));
    }
    if name.contains('/') || name.contains('\\') || matches!(name, "." | "..") {
        return Err(AppError::Usage(
            "attachment filename must not contain a path".into(),
        ));
    }
    let extension = name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    if !ALLOWED_EXTENSIONS.contains(&extension.as_str()) {
        return Err(AppError::Usage(format!(
            "attachment file type '.{extension}' is not allowed"
        )));
    }
    Ok(name.to_string())
}

/// Filenames coming from the server are validated again before they become a
/// local path, so a hostile or corrupt response cannot escape the target dir.
fn safe_download_name(name: &str) -> Result<String, AppError> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.len() > 255
        || trimmed.chars().any(char::is_control)
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || matches!(trimmed, "." | "..")
    {
        return Err(AppError::Other(
            "server returned an unsafe attachment filename; refusing to write it".into(),
        ));
    }
    Ok(trimmed.to_string())
}

pub(crate) fn guess_content_type(name: &str) -> &'static str {
    let extension = name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "json" | "jsonc" => "application/json",
        "md" | "txt" | "log" | "patch" | "csv" => "text/plain",
        "zip" => "application/zip",
        "gz" | "tgz" => "application/gzip",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        _ => "application/octet-stream",
    }
}

/// A locally validated file ready for a multipart upload. The same checks are
/// used by `issue attachment upload` and the multi-file `issue create/comment --attach`
/// paths, all before any request is sent.
pub(crate) struct PreparedUpload {
    pub path: PathBuf,
    pub filename: String,
    pub content_type: &'static str,
}

pub(crate) async fn prepare_upload(
    path: &Path,
    name_override: Option<&str>,
) -> Result<PreparedUpload, AppError> {
    let metadata = tokio::fs::metadata(path)
        .await
        .map_err(|error| AppError::NotFound(format!("cannot read {}: {error}", path.display())))?;
    if !metadata.is_file() {
        return Err(AppError::Usage(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    let size = metadata.len();
    if size == 0 {
        return Err(AppError::Usage("attachment cannot be empty".into()));
    }
    if size > ifg_client::MAX_ATTACHMENT_SIZE {
        return Err(AppError::Usage(
            "attachment exceeds the 100 MiB file limit".into(),
        ));
    }
    let derived = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| AppError::Usage("file path has no usable filename; pass --name".into()))?;
    let filename = validate_upload_name(name_override.unwrap_or(derived))?;
    let content_type = guess_content_type(&filename);
    Ok(PreparedUpload {
        path: path.to_path_buf(),
        filename,
        content_type,
    })
}

pub(crate) async fn prepare_uploads(paths: &[String]) -> Result<Vec<PreparedUpload>, AppError> {
    let mut uploads = Vec::with_capacity(paths.len());
    for raw in paths {
        uploads.push(prepare_upload(Path::new(raw), None).await?);
    }
    Ok(uploads)
}

pub(crate) async fn run(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    default_target: AttachmentTarget,
    command: &AttachmentCommand,
) -> Result<(), AppError> {
    let (comment, review) = match command {
        AttachmentCommand::Resume { id, stdin } => {
            return super::recovery::batch::resume(
                ctx,
                cli,
                repo,
                default_target == AttachmentTarget::Issue,
                id,
                *stdin,
            )
            .await;
        }
        AttachmentCommand::List {
            comment, review_on, ..
        }
        | AttachmentCommand::Upload {
            comment, review_on, ..
        }
        | AttachmentCommand::Delete {
            comment, review_on, ..
        }
        | AttachmentCommand::View {
            comment, review_on, ..
        }
        | AttachmentCommand::Download {
            comment, review_on, ..
        } => (*comment, *review_on),
    };
    let target = match (default_target, comment, review) {
        (AttachmentTarget::Issue, _, Some(_)) => {
            return Err(AppError::Usage(
                "--review-on is only available for PR attachments".into(),
            ));
        }
        (AttachmentTarget::PullRequest, _, Some(pull_number)) => {
            let capabilities = ctx.client.repos().get_raw(&repo.owner, &repo.name).await?;
            if capabilities["supports_pr_review_attachments"] != true {
                return Err(AppError::Other("server does not support PR review attachments; upgrade IronForge before retrying".into()));
            }
            AttachmentTarget::PrReview { pull_number }
        }
        (AttachmentTarget::Issue, true, _) => AttachmentTarget::IssueComment,
        (AttachmentTarget::PullRequest, true, _) => AttachmentTarget::ReviewComment,
        _ => default_target,
    };
    let parent = match target {
        AttachmentTarget::Issue => "issue",
        AttachmentTarget::PullRequest => "pull request",
        AttachmentTarget::IssueComment => "issue comment",
        AttachmentTarget::ReviewComment => "PR review comment",
        AttachmentTarget::PrReview { .. } => "PR review",
    };
    let attachments = ctx.client.attachments(&repo.owner, &repo.name);
    match command {
        AttachmentCommand::Resume { .. } => unreachable!("handled before target resolution"),
        AttachmentCommand::List { number, .. } => {
            if cli.structured() {
                let value = attachments.list_raw(target, *number).await?;
                match &cli.template {
                    Some(template) => {
                        output::print_template(std::slice::from_ref(&value), template)
                    }
                    None => output::print_json(&value),
                }
                return Ok(());
            }
            let items = attachments.list(target, *number).await?;
            if items.is_empty() {
                output::line!("No attachments on {repo} {parent} #{number}.");
                return Ok(());
            }
            let rows: Vec<Vec<String>> = items
                .iter()
                .map(|item| {
                    vec![
                        item.id.to_string(),
                        output::sanitize(&item.name),
                        item.size.to_string(),
                        item.content_type.clone().unwrap_or_default(),
                        item.download_count.unwrap_or(0).to_string(),
                    ]
                })
                .collect();
            output::print_table(&["ID", "NAME", "SIZE", "TYPE", "DOWNLOADS"], &rows);
            Ok(())
        }
        AttachmentCommand::View {
            number,
            attachment_id,
            ..
        } => {
            let items = attachments.list_raw(target, *number).await?;
            let found = items
                .as_array()
                .and_then(|items| {
                    items
                        .iter()
                        .find(|item| item["id"].as_i64() == Some(*attachment_id))
                })
                .cloned()
                .ok_or_else(|| {
                    AppError::NotFound(format!(
                        "attachment {attachment_id} not found on {repo} {parent} #{number}"
                    ))
                })?;
            if cli.structured() {
                match &cli.template {
                    Some(template) => {
                        output::print_template(std::slice::from_ref(&found), template)
                    }
                    None => output::print_json(&found),
                }
            } else {
                let rows = vec![
                    vec!["id".into(), found["id"].to_string()],
                    vec![
                        "name".into(),
                        output::sanitize(found["name"].as_str().unwrap_or("")),
                    ],
                    vec!["size".into(), found["size"].to_string()],
                    vec![
                        "type".into(),
                        found["content_type"].as_str().unwrap_or("").to_string(),
                    ],
                    vec!["downloads".into(), found["download_count"].to_string()],
                    vec![
                        "created".into(),
                        found["created_at"].as_str().unwrap_or("").to_string(),
                    ],
                ];
                output::print_table(&["FIELD", "VALUE"], &rows);
            }
            Ok(())
        }
        AttachmentCommand::Upload {
            number, file, name, ..
        } => {
            let prepared = prepare_upload(Path::new(file), name.as_deref()).await?;
            let content_type = prepared.content_type;
            let value = attachments
                .upload_file_raw(
                    target,
                    *number,
                    &prepared.path,
                    &prepared.filename,
                    content_type,
                )
                .await?;
            if cli.structured() {
                match &cli.template {
                    Some(template) => {
                        output::print_template(std::slice::from_ref(&value), template)
                    }
                    None => output::print_json(&value),
                }
                return Ok(());
            }
            let uploaded: Attachment = serde_json::from_value(value).map_err(|error| {
                AppError::Other(format!("could not decode uploaded attachment: {error}"))
            })?;
            output::line!(
                "Uploaded {} (id {}, {} bytes, {})",
                output::sanitize(&uploaded.name),
                uploaded.id,
                uploaded.size,
                uploaded.content_type.as_deref().unwrap_or(content_type)
            );
            Ok(())
        }
        AttachmentCommand::Delete {
            number,
            attachment_id,
            yes,
            ..
        } => {
            if !yes
                && !super::confirm(&format!(
                    "Delete attachment {attachment_id} from {repo} {parent} #{number}?"
                ))?
            {
                output::line!("Aborted.");
                return Ok(());
            }
            attachments.delete(target, *number, *attachment_id).await?;
            if cli.structured() {
                super::show(cli, &serde_json::json!({"deleted":true,"id":attachment_id}));
            } else {
                output::line!("Deleted attachment {attachment_id} from {repo} {parent} #{number}.");
            }
            Ok(())
        }
        AttachmentCommand::Download {
            number,
            attachment_id,
            output: target_path,
            clobber,
            ..
        } => {
            let items = attachments.list(target, *number).await?;
            let attachment = items
                .into_iter()
                .find(|item| item.id == *attachment_id)
                .ok_or_else(|| {
                    AppError::NotFound(format!(
                        "attachment {attachment_id} not found on {repo} {parent} #{number}"
                    ))
                })?;
            let safe_name = safe_download_name(&attachment.name)?;
            let destination = resolve_destination(target_path.as_deref(), &safe_name)?;
            if destination.exists() && !*clobber {
                return Err(AppError::Usage(format!(
                    "{} already exists; pass --clobber to overwrite",
                    destination.display()
                )));
            }
            if destination.is_dir() {
                return Err(AppError::Usage(format!(
                    "{} is a directory; pass a file path",
                    destination.display()
                )));
            }
            let parent = destination.parent().filter(|p| !p.as_os_str().is_empty());
            if let Some(parent) = parent {
                if !parent.is_dir() {
                    return Err(AppError::Usage(format!(
                        "parent directory {} does not exist",
                        parent.display()
                    )));
                }
            }
            let response = attachments
                .download(target, *number, *attachment_id)
                .await?;
            let expected_size = attachment.size.max(0) as u64;
            let written = write_download(response, &destination, *clobber).await?;
            if written != expected_size {
                return Err(AppError::Other(format!(
                    "downloaded size {written} does not match attachment size {expected_size}"
                )));
            }
            if cli.structured() {
                let value = serde_json::json!({
                    "id": attachment.id,
                    "name": attachment.name,
                    "size": written,
                    "path": destination.display().to_string(),
                });
                match &cli.template {
                    Some(template) => {
                        output::print_template(std::slice::from_ref(&value), template)
                    }
                    None => output::print_json(&value),
                }
                return Ok(());
            }
            output::line!(
                "Downloaded {} ({written} bytes) to {}",
                output::sanitize(&attachment.name),
                destination.display()
            );
            Ok(())
        }
    }
}

fn resolve_destination(output: Option<&str>, safe_name: &str) -> Result<PathBuf, AppError> {
    let Some(output) = output else {
        let cwd = std::env::current_dir()
            .map_err(|error| AppError::Io(format!("cannot read current directory: {error}")))?;
        return Ok(cwd.join(safe_name));
    };
    let path = PathBuf::from(output);
    if path.is_dir() {
        Ok(path.join(safe_name))
    } else {
        Ok(path)
    }
}

/// Stream to a fresh file. Without `--clobber` the final path is opened with
/// `create_new` so an existing file is never overwritten; with `--clobber` a
/// temporary sibling is written first and renamed on success.
async fn write_download(
    mut response: reqwest::Response,
    destination: &Path,
    clobber: bool,
) -> Result<u64, AppError> {
    use tokio::io::AsyncWriteExt;

    let (write_path, final_path) = if clobber {
        let parent = destination
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let temp = parent.join(format!(
            ".ifg-attachment-{}-{}.part",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        (temp, Some(destination))
    } else {
        (destination.to_path_buf(), None)
    };
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&write_path)
        .await
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                AppError::Usage(format!(
                    "{} already exists; pass --clobber to overwrite",
                    destination.display()
                ))
            } else {
                AppError::Io(format!("cannot create {}: {error}", write_path.display()))
            }
        })?;
    let mut total = 0u64;
    let result: Result<(), AppError> = async {
        while let Some(chunk) = response.chunk().await.map_err(ifg_client::Error::from)? {
            total += chunk.len() as u64;
            file.write_all(&chunk)
                .await
                .map_err(|error| AppError::Io(format!("write failed: {error}")))?;
        }
        file.flush()
            .await
            .map_err(|error| AppError::Io(format!("flush failed: {error}")))?;
        Ok(())
    }
    .await;
    drop(file);
    if let Err(error) = result {
        let _ = tokio::fs::remove_file(&write_path).await;
        return Err(error);
    }
    if let Some(final_path) = final_path {
        tokio::fs::rename(&write_path, &final_path)
            .await
            .map_err(|error| {
                AppError::Io(format!(
                    "cannot move download into {}: {error}",
                    final_path.display()
                ))
            })?;
    }
    Ok(total)
}

/// Used by tests of the size/type validators.
#[cfg(test)]
mod tests {
    use super::{safe_download_name, validate_upload_name};

    #[test]
    fn rejects_paths_and_disallowed_types() {
        assert!(validate_upload_name("../x.txt").is_err());
        assert!(validate_upload_name("x.exe").is_err());
        assert!(validate_upload_name("").is_err());
        assert_eq!(
            validate_upload_name("evidence.TXT").unwrap(),
            "evidence.TXT"
        );
        assert!(safe_download_name("../evil.txt").is_err());
        assert!(safe_download_name("a/b.txt").is_err());
        assert_eq!(safe_download_name("ok.txt").unwrap(), "ok.txt");
    }
}
