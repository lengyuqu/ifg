//! `ifg release download`: resolve a release (explicit tag or latest stable),
//! select assets by pattern, stream to an exclusive temporary file, verify
//! SHA-256 and atomically publish only after verification. Failures never
//! clobber an existing file and leave no temporary residue.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use super::release::{glob_match, local_filename, release_id};
use crate::context::RepoContext;
use crate::error::AppError;
use crate::output;

pub(super) struct DownloadOptions {
    pub asset_id: Option<i64>,
    pub patterns: Vec<String>,
    pub dir: Option<String>,
    pub output: Option<String>,
    pub skip_existing: bool,
    pub archive: Option<String>,
    pub clobber: bool,
    pub timeout_secs: Option<u64>,
}

struct ReleaseInfo {
    id: i64,
    tag_name: String,
    target_commitish: String,
}

struct AssetInfo {
    id: i64,
    filename: String,
    release_id: Option<i64>,
    size: u64,
    sha256: Option<String>,
}

pub(super) async fn run(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    tag: Option<&str>,
    options: &DownloadOptions,
) -> Result<(), AppError> {
    // Validate option combinations before any request or local write.
    if options.clobber && options.skip_existing {
        return Err(AppError::Usage(
            "--clobber and --skip-existing are mutually exclusive".into(),
        ));
    }
    if options.archive.is_some() && !options.patterns.is_empty() {
        return Err(AppError::Usage(
            "--archive cannot be combined with --pattern".into(),
        ));
    }
    if options.output.is_some() && options.dir.is_some() {
        return Err(AppError::Usage(
            "--output and --dir are mutually exclusive".into(),
        ));
    }
    if options.timeout_secs == Some(0) {
        return Err(AppError::Usage(
            "--timeout must be at least 1 second".into(),
        ));
    }

    let client = ctx.client.clone();
    let release = resolve_release(ctx, repo, tag).await?;
    if let Some(format) = options.archive.as_deref() {
        return download_archive(ctx, &client, repo, &release, format, options).await;
    }
    download_assets(ctx, &client, repo, &release, options).await
}

fn timeout_duration(options: &DownloadOptions) -> Option<Duration> {
    options.timeout_secs.map(Duration::from_secs)
}

async fn download_response_with_timeout<F>(
    future: F,
    timeout: Option<Duration>,
) -> Result<reqwest::Response, AppError>
where
    F: Future<Output = Result<reqwest::Response, ifg_client::Error>>,
{
    match timeout {
        Some(limit) => match tokio::time::timeout(limit, future).await {
            Ok(result) => result.map_err(AppError::from),
            Err(_) => Err(AppError::Other(format!(
                "download timed out after {}s waiting for the response",
                limit.as_secs()
            ))),
        },
        None => future.await.map_err(AppError::from),
    }
}

async fn resolve_release(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    tag: Option<&str>,
) -> Result<ReleaseInfo, AppError> {
    let releases = ctx.client.releases(&repo.owner, &repo.name);
    let value = match tag {
        Some(tag) => {
            let release = releases.find_by_tag(tag).await?.ok_or_else(|| {
                AppError::NotFound(format!(
                    "release '{tag}' not found in {repo} (tags are matched exactly)"
                ))
            })?;
            // Re-read raw fields? Typed Release already carries the identity.
            return Ok(ReleaseInfo {
                id: release.id,
                tag_name: release.tag_name,
                target_commitish: release.target_commitish,
            });
        }
        None => super::release::resolve_stable_release_raw(ctx, repo).await?,
    };
    Ok(ReleaseInfo {
        id: release_id(&value)?,
        target_commitish: value
            .get("target_commitish")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        tag_name: value
            .get("tag_name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    })
}

fn parse_assets(value: &Value) -> Result<Vec<AssetInfo>, AppError> {
    let items = value
        .as_array()
        .ok_or_else(|| AppError::Other("release assets response is not an array".into()))?;
    let mut assets = Vec::with_capacity(items.len());
    for item in items {
        let id = item
            .get("id")
            .and_then(Value::as_i64)
            .ok_or_else(|| AppError::Other("asset record lacks a numeric id".into()))?;
        let filename = item
            .get("filename")
            .and_then(Value::as_str)
            .ok_or_else(|| AppError::Other(format!("asset {id} lacks a filename")))?;
        let size = item
            .get("size")
            .and_then(Value::as_u64)
            .ok_or_else(|| AppError::Other(format!("asset {id} lacks a valid byte size")))?;
        let sha256 = item
            .get("sha256")
            .and_then(Value::as_str)
            .map(str::to_string);
        assets.push(AssetInfo {
            id,
            filename: filename.to_string(),
            release_id: item["release_id"].as_i64(),
            size,
            sha256,
        });
    }
    Ok(assets)
}

async fn fetch_assets(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    release: &ReleaseInfo,
) -> Result<Vec<AssetInfo>, AppError> {
    let value = ctx
        .client
        .releases(&repo.owner, &repo.name)
        .assets_raw(release.id)
        .await?;
    parse_assets(&value)
}

async fn download_assets(
    ctx: &super::CommandContext,
    client: &ifg_client::Client,
    repo: &RepoContext,
    release: &ReleaseInfo,
    options: &DownloadOptions,
) -> Result<(), AppError> {
    let assets = fetch_assets(ctx, repo, release).await?;
    if let Some(id) = options.asset_id {
        if !assets
            .iter()
            .any(|a| a.id == id && a.release_id == Some(release.id))
        {
            return Err(AppError::NotFound(format!(
                "asset {id} not found in release {}",
                release.tag_name
            )));
        }
    }
    let mut selected: Vec<&AssetInfo> = assets
        .iter()
        .filter(|asset| {
            options
                .asset_id
                .is_none_or(|id| asset.id == id && asset.release_id == Some(release.id))
        })
        .filter(|asset| {
            options.patterns.is_empty()
                || options
                    .patterns
                    .iter()
                    .any(|pattern| glob_match(pattern, &asset.filename))
        })
        .collect();
    // Keep server order; reject duplicate names before touching the network.
    if selected.is_empty() {
        let patterns = if options.patterns.is_empty() {
            "*".to_string()
        } else {
            options.patterns.join(", ")
        };
        return Err(AppError::Other(format!(
            "no assets matching {patterns} in release {}",
            release.tag_name
        )));
    }
    let mut names = std::collections::HashMap::<String, Vec<i64>>::new();
    for asset in &selected {
        let key = if cfg!(windows) {
            asset.filename.to_ascii_lowercase()
        } else {
            asset.filename.clone()
        };
        names.entry(key).or_default().push(asset.id);
    }
    if let Some((_, ids)) = names.iter().find(|(_, ids)| ids.len() > 1) {
        let ids: Vec<String> = ids.iter().map(i64::to_string).collect();
        return Err(AppError::Other(format!(
            "release {} has {} assets with the same filename; refusing an ambiguous download (ids {})",
            release.tag_name,
            ids.len(),
            ids.join(", ")
        )));
    }

    let output_stdout = options.output.as_deref() == Some("-");
    if let Some(output) = &options.output {
        if selected.len() != 1 {
            return Err(AppError::Usage(format!(
                "--output requires exactly one selected asset (matched {}); use --pattern to narrow the selection",
                selected.len()
            )));
        }
        let _ = output;
        selected.truncate(1);
    }

    // Validate server-supplied names and every target path before downloads.
    let dir = if let Some(dir) = &options.dir {
        Some(prepare_directory(Path::new(dir)).map_err(|error| {
            AppError::Io(format!("cannot use download directory {dir}: {error}"))
        })?)
    } else if options.output.is_some() {
        None
    } else {
        // Preserve the original bare filename in default download messages.
        Some(PathBuf::new())
    };

    struct Planned<'a> {
        asset: &'a AssetInfo,
        target: PathBuf,
        skip: bool,
        stdout: bool,
    }
    let mut planned = Vec::with_capacity(selected.len());
    for asset in selected {
        let safe_name = local_filename(&asset.filename)?;
        if output_stdout {
            planned.push(Planned {
                asset,
                target: PathBuf::new(),
                skip: false,
                stdout: true,
            });
            continue;
        }
        let target = match &options.output {
            Some(output) => {
                let path = PathBuf::from(output);
                validate_output_target(&path)?;
                path
            }
            None => dir.as_ref().expect("dir set").join(&safe_name),
        };
        let exists = std::fs::symlink_metadata(&target).ok();
        if let Some(metadata) = &exists {
            if options.skip_existing {
                planned.push(Planned {
                    asset,
                    target,
                    skip: true,
                    stdout: false,
                });
                continue;
            }
            if metadata.file_type().is_symlink() {
                return Err(AppError::Other(format!(
                    "refusing to replace symlink {}",
                    target.display()
                )));
            }
            if metadata.is_dir() {
                return Err(AppError::Other(format!(
                    "{} is a directory; choose a file path",
                    target.display()
                )));
            }
            if !options.clobber {
                return Err(AppError::Other(format!(
                    "{} already exists; pass --clobber to overwrite or --skip-existing to keep it",
                    target.display()
                )));
            }
        }
        planned.push(Planned {
            asset,
            target,
            skip: false,
            stdout: false,
        });
    }

    let mut failures: Vec<String> = Vec::new();
    let total = planned.len();
    for plan in planned {
        if plan.skip {
            if output_stdout {
                eprintln!("Skipped {} (already exists)", plan.asset.filename);
            } else {
                output::line!("Skipped {} (already exists)", plan.target.display());
            }
            continue;
        }
        let result = if plan.stdout {
            download_asset_to_stdout(client, repo, plan.asset, timeout_duration(options)).await
        } else {
            download_asset_to_path(
                client,
                repo,
                plan.asset,
                &plan.target,
                options.clobber,
                timeout_duration(options),
            )
            .await
        };
        match result {
            Ok(()) => {
                if !plan.stdout {
                    output::line!(
                        "Downloaded {} ({} bytes)",
                        plan.target.display(),
                        plan.asset.size
                    );
                }
            }
            Err(error) => failures.push(format!("{}: {error}", plan.asset.filename)),
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(AppError::Other(format!(
            "{} of {total} downloads failed: {}",
            failures.len(),
            failures.join("; ")
        )))
    }
}

fn prepare_directory(path: &Path) -> Result<PathBuf, std::io::Error> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "is a symlink",
                ));
            }
            if !metadata.is_dir() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "is not a directory",
                ));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(path)?;
        }
        Err(error) => return Err(error),
    }
    Ok(path.to_path_buf())
}

fn validate_output_target(path: &Path) -> Result<(), AppError> {
    if path.as_os_str().is_empty() {
        return Err(AppError::Usage("--output path cannot be empty".into()));
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        let metadata = std::fs::metadata(parent).map_err(|error| {
            AppError::Io(format!(
                "--output directory {} is not accessible: {error}",
                parent.display()
            ))
        })?;
        if !metadata.is_dir() {
            return Err(AppError::Usage(format!(
                "--output parent {} is not a directory",
                parent.display()
            )));
        }
    }
    if let Ok(metadata) = std::fs::symlink_metadata(path) {
        if metadata.is_dir() {
            return Err(AppError::Usage(format!(
                "--output {} is a directory",
                path.display()
            )));
        }
    }
    Ok(())
}

// Stage beside the destination so finalization stays on the same filesystem.
// Path::parent returns an empty path for a bare filename.
fn destination_parent(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

async fn download_asset_to_path(
    client: &ifg_client::Client,
    repo: &RepoContext,
    asset: &AssetInfo,
    target: &Path,
    clobber: bool,
    timeout: Option<Duration>,
) -> Result<(), AppError> {
    let response = download_response_with_timeout(
        client.releases(&repo.owner, &repo.name).download(asset.id),
        timeout,
    )
    .await?;
    let expected = expected_checksum(&response, asset)?;
    let parent = destination_parent(target);
    let temp = tempfile::Builder::new()
        .prefix(".ifg-download-")
        .suffix(".part")
        .tempfile_in(parent)
        .map_err(|e| {
            AppError::Io(format!(
                "could not create a temporary file in {}: {e}",
                parent.display()
            ))
        })?;
    let written = stream_to_temp(response, &temp, asset, expected.as_deref(), timeout).await?;
    if written != asset.size {
        return Err(AppError::Other(format!(
            "size mismatch for {}: expected {} bytes, got {written}; the partial file was deleted",
            asset.filename, asset.size
        )));
    }
    // Refuse to replace a symlink even with --clobber; keep the original.
    if let Ok(metadata) = std::fs::symlink_metadata(target) {
        if metadata.file_type().is_symlink() {
            return Err(AppError::Other(format!(
                "refusing to replace symlink {}",
                target.display()
            )));
        }
        if metadata.is_dir() {
            return Err(AppError::Other(format!(
                "{} is a directory",
                target.display()
            )));
        }
    }
    let persisted = if clobber {
        temp.persist(target)
    } else {
        temp.persist_noclobber(target)
    };
    persisted.map_err(|error| {
        if error.error.kind() == std::io::ErrorKind::AlreadyExists {
            AppError::Other(format!(
                "{} already exists; pass --clobber to overwrite",
                target.display()
            ))
        } else {
            AppError::Io(format!(
                "could not finalize {}: {}",
                target.display(),
                error.error
            ))
        }
    })?;
    Ok(())
}

async fn download_asset_to_stdout(
    client: &ifg_client::Client,
    repo: &RepoContext,
    asset: &AssetInfo,
    timeout: Option<Duration>,
) -> Result<(), AppError> {
    let response = download_response_with_timeout(
        client.releases(&repo.owner, &repo.name).download(asset.id),
        timeout,
    )
    .await?;
    let expected = expected_checksum(&response, asset)?;
    let temp = tempfile::Builder::new()
        .prefix(".ifg-download-")
        .suffix(".part")
        .tempfile()
        .map_err(|e| AppError::Io(format!("could not create a temporary file: {e}")))?;
    let written = stream_to_temp(response, &temp, asset, expected.as_deref(), timeout).await?;
    if written != asset.size {
        return Err(AppError::Other(format!(
            "size mismatch for {}: expected {} bytes, got {written}; the partial file was deleted",
            asset.filename, asset.size
        )));
    }
    if !output::write_stream_file(temp.as_file())? {
        return Ok(());
    }
    eprintln!(
        "Downloaded {} ({} bytes) to stdout",
        asset.filename, written
    );
    Ok(())
}

/// Compare the response header with the manifest record when both exist; a
/// disagreement means the manifest changed under us and is refused.
fn expected_checksum(
    response: &reqwest::Response,
    asset: &AssetInfo,
) -> Result<Option<String>, AppError> {
    let header = response
        .headers()
        .get("x-checksum-sha256")
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    match (&header, &asset.sha256) {
        (Some(header), Some(recorded)) if !header.eq_ignore_ascii_case(recorded.trim()) => {
            Err(AppError::Other(format!(
                "SHA-256 sources disagree for {}: manifest {}, response {}",
                asset.filename, recorded, header
            )))
        }
        (Some(header), _) => Ok(Some(header.clone())),
        (None, Some(recorded)) => Ok(Some(recorded.trim().to_string())),
        (None, None) => Ok(None),
    }
}

async fn stream_to_temp(
    response: reqwest::Response,
    temp: &tempfile::NamedTempFile,
    asset: &AssetInfo,
    expected: Option<&str>,
    timeout: Option<Duration>,
) -> Result<u64, AppError> {
    let mut file = tokio::fs::File::from_std(
        temp.reopen()
            .map_err(|e| AppError::Io(format!("could not reopen the temporary file: {e}")))?,
    );
    let mut hasher = Sha256::new();
    let mut stream = response.bytes_stream();
    let mut written: u64 = 0;
    let mut failure: Option<AppError> = None;
    loop {
        let next = match timeout {
            Some(limit) => match tokio::time::timeout(limit, stream.next()).await {
                Ok(item) => item,
                Err(_) => {
                    failure = Some(AppError::Other(format!(
                        "download timed out after {}s with no data",
                        limit.as_secs()
                    )));
                    break;
                }
            },
            None => stream.next().await,
        };
        let Some(chunk) = next else { break };
        match chunk {
            Ok(chunk) => {
                hasher.update(&chunk);
                written += chunk.len() as u64;
                if let Err(error) = file.write_all(&chunk).await {
                    failure = Some(AppError::Io(format!("write failed: {error}")));
                    break;
                }
            }
            Err(error) => {
                let timeout = error.is_timeout();
                failure = Some(AppError::Other(format!(
                    "download {}: {error}",
                    if timeout { "timed out" } else { "interrupted" }
                )));
                break;
            }
        }
    }
    let flush_error = match file.flush().await {
        Ok(()) => None,
        Err(error) => Some(AppError::Io(format!("write failed: {error}"))),
    };
    drop(file);
    if let Some(error) = failure {
        return Err(error);
    }
    if let Some(error) = flush_error {
        return Err(error);
    }
    let actual = format!("{:x}", hasher.finalize());
    match expected {
        Some(expected) if expected.eq_ignore_ascii_case(&actual) => {}
        Some(expected) => {
            return Err(AppError::Other(format!(
                "SHA-256 mismatch for {}: expected {expected}, got {actual}; the partial file was deleted",
                asset.filename
            )));
        }
        None => {
            eprintln!(
                "ifg: warning: no checksum recorded for {}; skipping verification",
                asset.filename
            );
        }
    }
    Ok(written)
}

async fn download_archive(
    ctx: &super::CommandContext,
    client: &ifg_client::Client,
    _repo: &RepoContext,
    release: &ReleaseInfo,
    format: &str,
    options: &DownloadOptions,
) -> Result<(), AppError> {
    let archive_name = format!("source.{format}");
    let timeout = timeout_duration(options);
    let release_client = client.releases(&_repo.owner, &_repo.name);
    let request = release_client.download_release_archive(release.id, &archive_name);
    let response = match timeout {
        Some(limit) => match tokio::time::timeout(limit, request).await {
            Ok(result) => result,
            Err(_) => {
                return Err(AppError::Other(format!(
                    "download timed out after {}s waiting for the response",
                    limit.as_secs()
                )))
            }
        },
        None => request.await,
    }
    .map_err(|error| {
        if error.is_not_found() {
            AppError::NotFound(format!(
                "release source archives are not available on this server \
                 (GET /repos/{}/{}/releases/{{id}}/archive/{{archive}} returned 404; \
                 upgrade IronForge): {error}",
                _repo.owner, _repo.name
            ))
        } else {
            AppError::from(error)
        }
    })?;
    let commit_sha = response
        .headers()
        .get("x-commit-sha")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AppError::Other(format!(
                "release archive response lacks x-commit-sha; refusing an archive that is not tied to the resolved target commit of {}",
                release.tag_name
            ))
        })?
        .to_string();
    if !super::release_verify::is_commit_sha(&commit_sha) {
        return Err(AppError::Other(format!(
            "release archive returned an invalid x-commit-sha value for {}",
            release.tag_name
        )));
    }

    // Compare immutable targets before opening a file or streaming to stdout.
    // Older releases may still store a branch name instead of a commit.
    if super::release_verify::is_commit_sha(&release.target_commitish)
        && !release.target_commitish.eq_ignore_ascii_case(&commit_sha)
    {
        return Err(AppError::Other(format!(
            "release archive commit mismatch for {}: expected {}, got {commit_sha}",
            release.tag_name, release.target_commitish
        )));
    }

    let output_stdout = options.output.as_deref() == Some("-");
    let target = if output_stdout {
        None
    } else if let Some(output) = &options.output {
        let path = PathBuf::from(output);
        validate_output_target(&path)?;
        Some(path)
    } else {
        let dir = if let Some(dir) = &options.dir {
            prepare_directory(Path::new(dir)).map_err(|error| {
                AppError::Io(format!("cannot use download directory {dir}: {error}"))
            })?
        } else {
            PathBuf::from(".")
        };
        let server_name = response
            .headers()
            .get(reqwest::header::CONTENT_DISPOSITION)
            .and_then(|value| value.to_str().ok())
            .and_then(parse_disposition_filename)
            .unwrap_or_else(|| {
                format!(
                    "{}-{}.{}",
                    _repo.name,
                    commit_sha.chars().take(7).collect::<String>(),
                    format
                )
            });
        let safe_name = local_filename(&server_name)?;
        Some(dir.join(safe_name))
    };

    if let Some(target) = &target {
        if let Ok(metadata) = std::fs::symlink_metadata(target) {
            if options.skip_existing {
                output::line!("Skipped {} (already exists)", target.display());
                return Ok(());
            }
            if metadata.file_type().is_symlink() {
                return Err(AppError::Other(format!(
                    "refusing to replace symlink {}",
                    target.display()
                )));
            }
            if metadata.is_dir() {
                return Err(AppError::Other(format!(
                    "{} is a directory",
                    target.display()
                )));
            }
            if !options.clobber {
                return Err(AppError::Other(format!(
                    "{} already exists; pass --clobber to overwrite or --skip-existing to keep it",
                    target.display()
                )));
            }
        }
    }

    let temp_dir = target
        .as_deref()
        .map(|path| destination_parent(path).to_owned())
        .unwrap_or_else(std::env::temp_dir);
    let temp = tempfile::Builder::new()
        .prefix(".ifg-download-")
        .suffix(".part")
        .tempfile_in(&temp_dir)
        .map_err(|e| {
            AppError::Io(format!(
                "could not create a temporary file in {}: {e}",
                temp_dir.display()
            ))
        })?;
    let mut file = tokio::fs::File::from_std(
        temp.reopen()
            .map_err(|e| AppError::Io(format!("could not reopen the temporary file: {e}")))?,
    );
    let mut hasher = Sha256::new();
    let mut stream = response.bytes_stream();
    let mut written: u64 = 0;
    let mut failure: Option<AppError> = None;
    loop {
        let next = match timeout {
            Some(limit) => match tokio::time::timeout(limit, stream.next()).await {
                Ok(item) => item,
                Err(_) => {
                    failure = Some(AppError::Other(format!(
                        "download timed out after {}s with no data",
                        limit.as_secs()
                    )));
                    break;
                }
            },
            None => stream.next().await,
        };
        let Some(chunk) = next else { break };
        match chunk {
            Ok(chunk) => {
                hasher.update(&chunk);
                written += chunk.len() as u64;
                if let Err(error) = file.write_all(&chunk).await {
                    failure = Some(AppError::Io(format!("write failed: {error}")));
                    break;
                }
            }
            Err(error) => {
                failure = Some(AppError::Other(format!(
                    "archive download {}: {error}",
                    if error.is_timeout() {
                        "timed out"
                    } else {
                        "interrupted"
                    }
                )));
                break;
            }
        }
    }
    let flush_error = match file.flush().await {
        Ok(()) => None,
        Err(error) => Some(AppError::Io(format!("write failed: {error}"))),
    };
    drop(file);
    if let Some(error) = failure {
        return Err(error);
    }
    if let Some(error) = flush_error {
        return Err(error);
    }
    let digest = format!("{:x}", hasher.finalize());
    if let Some(target) = &target {
        let persisted = if options.clobber {
            temp.persist(target)
        } else {
            temp.persist_noclobber(target)
        };
        persisted.map_err(|error| {
            if error.error.kind() == std::io::ErrorKind::AlreadyExists {
                AppError::Other(format!(
                    "{} already exists; pass --clobber to overwrite",
                    target.display()
                ))
            } else {
                AppError::Io(format!(
                    "could not finalize {}: {}",
                    target.display(),
                    error.error
                ))
            }
        })?;
        output::line!(
            "Downloaded {} ({written} bytes, commit {commit_sha}, sha256 {digest})",
            target.display()
        );
    } else {
        if !output::write_stream_file(temp.as_file())? {
            return Ok(());
        }
        eprintln!("Downloaded source archive ({written} bytes, commit {commit_sha}) to stdout");
    }
    let _ = ctx;
    Ok(())
}

fn parse_disposition_filename(value: &str) -> Option<String> {
    for part in value.split(';') {
        let part = part.trim();
        if let Some(rest) = part.strip_prefix("filename=") {
            let rest = rest.trim().trim_matches('"');
            if !rest.is_empty() {
                return Some(rest.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::parse_disposition_filename;

    #[test]
    fn parses_quoted_disposition_filename() {
        assert_eq!(
            parse_disposition_filename("attachment; filename=\"demo-abc1234.zip\""),
            Some("demo-abc1234.zip".into())
        );
        assert_eq!(parse_disposition_filename("attachment"), None);
    }
}
