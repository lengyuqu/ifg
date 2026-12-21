//! `ifg release …` (design doc §4.6): list/view/create/upload/download.
//! Downloads stream to a `.part` file, hash SHA-256 while writing, and only
//! rename on a matching checksum.

use std::path::Path;

use futures_util::StreamExt;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::bootstrap;
use crate::cli::{Cli, ReleaseCommand};
use crate::context::{resolve_repo, RepoContext};
use crate::error::AppError;
use crate::output;

const DEFAULT_LIMIT: u64 = 30;

pub async fn run(command: &ReleaseCommand, cli: &Cli) -> Result<(), AppError> {
    let ctx = bootstrap(cli)?;
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    match command {
        ReleaseCommand::List { limit } => list(&ctx, cli, &repo, *limit).await,
        ReleaseCommand::View { tag, web } => {
            if *web {
                return crate::web::open(&crate::web::release_url(&ctx.host.url, &repo, tag));
            }
            view(&ctx, cli, &repo, tag).await
        }
        ReleaseCommand::Create {
            tag,
            title,
            notes,
            notes_file,
            draft,
            prerelease,
            generate_notes,
            notes_start_tag,
            verify_tag,
            files,
        } => {
            create(
                &ctx,
                cli,
                &repo,
                tag,
                title.clone(),
                notes.clone(),
                notes_file.clone(),
                *draft,
                *prerelease,
                *generate_notes,
                notes_start_tag.clone(),
                *verify_tag,
                files,
            )
            .await
        }
        ReleaseCommand::Edit {
            tag,
            title,
            notes,
            notes_file,
            draft,
            prerelease,
        } => {
            edit(
                &ctx,
                cli,
                &repo,
                tag,
                title.clone(),
                notes.clone(),
                notes_file.clone(),
                *draft,
                *prerelease,
            )
            .await
        }
        ReleaseCommand::Delete { tag, yes } => delete(&ctx, &repo, tag, *yes).await,
        ReleaseCommand::DeleteAsset { tag, filename, yes } => {
            delete_asset(&ctx, cli, &repo, tag, filename, *yes).await
        }
        ReleaseCommand::Upload { tag, files } => upload(&ctx, &repo, tag, files).await,
        ReleaseCommand::Download {
            tag,
            pattern,
            clobber,
        } => download(&ctx, &repo, tag, pattern, *clobber).await,
    }
}

async fn list(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    limit: Option<u64>,
) -> Result<(), AppError> {
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    if cli.json || cli.template.is_some() {
        let items: Vec<Value> = ctx
            .client
            .releases(&repo.owner, &repo.name)
            .list_raw()
            .limit(limit)
            .collect()
            .await?;
        match &cli.template {
            Some(template) => output::print_template(&items, template),
            None => output::print_json(&Value::Array(items)),
        }
        return Ok(());
    }
    let releases = ctx
        .client
        .releases(&repo.owner, &repo.name)
        .list()
        .limit(limit)
        .collect()
        .await?;
    let rows: Vec<Vec<String>> = releases
        .iter()
        .map(|release| {
            vec![
                release.tag_name.clone(),
                release.title.clone(),
                yes_no(release.is_draft),
                yes_no(release.is_prerelease),
                short_date(release.created_at.as_deref()),
            ]
        })
        .collect();
    if rows.is_empty() {
        output::line!("No releases in {repo}.");
        return Ok(());
    }
    output::print_table(&["TAG", "TITLE", "DRAFT", "PRE", "CREATED"], &rows);
    Ok(())
}

async fn view(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    tag: &str,
) -> Result<(), AppError> {
    let releases = ctx.client.releases(&repo.owner, &repo.name);
    let release = releases
        .find_by_tag(tag)
        .await?
        .ok_or_else(|| not_found(tag))?;
    if cli.json || cli.template.is_some() {
        let mut value = releases.get_raw(release.id).await?;
        value["assets"] = releases.assets_raw(release.id).await?;
        match &cli.template {
            Some(template) => output::print_template(std::slice::from_ref(&value), template),
            None => output::print_json(&value),
        }
        return Ok(());
    }
    let assets = releases.assets(release.id).await?;
    let rows = vec![
        vec!["tag".into(), release.tag_name.clone()],
        vec!["title".into(), release.title.clone()],
        vec!["target".into(), release.target_commitish.clone()],
        vec!["draft".into(), release.is_draft.to_string()],
        vec!["prerelease".into(), release.is_prerelease.to_string()],
        vec!["created".into(), short_date(release.created_at.as_deref())],
        vec!["notes".into(), release.body.clone().unwrap_or_default()],
    ];
    output::print_table(&["FIELD", "VALUE"], &rows);

    if !assets.is_empty() {
        output::line!();
        let rows: Vec<Vec<String>> = assets
            .iter()
            .map(|asset| {
                vec![
                    asset.filename.clone(),
                    asset.size.to_string(),
                    asset.content_type.clone(),
                    asset
                        .sha256
                        .clone()
                        .map(|mut s| {
                            s.truncate(12);
                            s
                        })
                        .unwrap_or_else(|| "—".into()),
                ]
            })
            .collect();
        output::print_table(&["ASSET", "SIZE", "TYPE", "SHA-256"], &rows);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn create(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    tag: &str,
    title: Option<String>,
    notes: Option<String>,
    notes_file: Option<String>,
    draft: bool,
    prerelease: bool,
    generate_notes: bool,
    notes_start_tag: Option<String>,
    verify_tag: bool,
    files: &[String],
) -> Result<(), AppError> {
    if notes_start_tag.is_some() && !generate_notes {
        return Err(AppError::Usage(
            "--notes-start-tag requires --generate-notes".into(),
        ));
    }
    let manual = match (notes, notes_file) {
        (Some(_), Some(_)) => {
            return Err(AppError::Usage(
                "-n and --notes-file are mutually exclusive".into(),
            ))
        }
        (Some(notes), None) => Some(notes),
        (None, Some(file)) => {
            Some(std::fs::read_to_string(&file).map_err(|e| read_error(&file, &e))?)
        }
        (None, None) => None,
    };

    // Every validation and read-only lookup happens before the first write:
    // tag existence (--verify-tag), then generated notes, then attachments.
    if verify_tag {
        let tags = ctx
            .client
            .repos()
            .list_tags(&repo.owner, &repo.name)
            .await?;
        if !tags.iter().any(|existing| existing == tag) {
            return Err(AppError::NotFound(format!(
                "tag '{tag}' does not exist in {repo}; --verify-tag refuses to create a release"
            )));
        }
    }

    let body = if generate_notes {
        let options = ifg_client::GenerateNotesOptions {
            tag_name: tag.to_string(),
            target_commitish: None,
            previous_tag_name: notes_start_tag.clone(),
        };
        let generated = ctx
            .client
            .releases(&repo.owner, &repo.name)
            .generate_notes(&options)
            .await
            .map_err(|error| {
                if error.is_not_found() {
                    let detail = error.to_string();
                    if let Some(start) = &notes_start_tag {
                        if detail.contains("tag '") || detail.contains("not found in repository") {
                            return AppError::NotFound(format!(
                                "--notes-start-tag: tag '{start}' does not exist in {repo}: {detail}"
                            ));
                        }
                    }
                    AppError::NotFound(format!(
                        "this server does not support generated release notes \
                         (POST /repos/{}/{}/releases/generate-notes returned 404); \
                         upgrade IronForge or pass -n/--notes: {detail}",
                        repo.owner, repo.name
                    ))
                } else {
                    AppError::Client(error)
                }
            })?;
        let generated_body = generated.body;
        match manual {
            Some(manual) if !manual.trim().is_empty() => {
                Some(format!("{}\n\n{}", manual.trim_end(), generated_body))
            }
            Some(manual) => Some(manual),
            None => Some(generated_body),
        }
    } else {
        manual
    };

    let options = ifg_client::CreateReleaseOptions {
        tag_name: tag.to_string(),
        title: title.unwrap_or_else(|| tag.to_string()),
        body,
        target_commitish: None,
        is_draft: Some(draft),
        is_prerelease: Some(prerelease),
    };
    // Open every attachment before publishing the release. Upload directly
    // from these handles so a later path lookup cannot invalidate the check.
    let mut attachments = Vec::with_capacity(files.len());
    for file in files {
        let path = Path::new(file);
        attachments.push((path, open_attachment(path).await?));
    }
    let releases = ctx.client.releases(&repo.owner, &repo.name);
    if cli.json || cli.template.is_some() {
        let mut value = releases.create_raw(&options).await?;
        if !attachments.is_empty() {
            let id = value["id"].as_i64().ok_or_else(|| {
                AppError::Other("created release response lacks id; cannot upload assets".into())
            })?;
            // Creation has already succeeded if an upload fails. Keep that
            // fact on stderr while reserving stdout for a complete result.
            eprintln!(
                "Created release {} ({id}); uploading assets",
                output::sanitize(tag)
            );
            let mut assets = Vec::with_capacity(attachments.len());
            for (path, file) in attachments {
                let content_type = guess_content_type(path);
                assets.push(
                    releases
                        .upload_open_file_raw(id, path, &content_type, file)
                        .await?,
                );
            }
            value["assets"] = Value::Array(assets);
        }
        match &cli.template {
            Some(template) => output::print_template(std::slice::from_ref(&value), template),
            None => output::print_json(&value),
        }
        return Ok(());
    }
    let release = releases.create(&options).await?;
    output::line!("Created release {} ({})", release.tag_name, release.id);

    for (path, file) in attachments {
        upload_file(&releases, release.id, path, file).await?;
    }
    Ok(())
}

async fn upload(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    tag: &str,
    files: &[String],
) -> Result<(), AppError> {
    if files.is_empty() {
        return Err(AppError::Usage(
            "no files given; usage: ifg release upload <tag> <files…>".into(),
        ));
    }
    let releases = ctx.client.releases(&repo.owner, &repo.name);
    let release = releases
        .find_by_tag(tag)
        .await?
        .ok_or_else(|| not_found(tag))?;
    for file in files {
        let path = Path::new(file);
        upload_file(&releases, release.id, path, open_attachment(path).await?).await?;
    }
    Ok(())
}

async fn upload_file(
    releases: &ifg_client::Releases<'_>,
    release_id: i64,
    path: &Path,
    file: tokio::fs::File,
) -> Result<(), AppError> {
    let content_type = guess_content_type(path);
    let value = releases
        .upload_open_file_raw(release_id, path, &content_type, file)
        .await?;
    let asset: ifg_client::Asset = serde_json::from_value(value)
        .map_err(|e| AppError::Other(format!("could not decode uploaded asset: {e}")))?;
    output::line!(
        "Uploaded {} ({} bytes, {})",
        asset.filename,
        asset.size,
        content_type
    );
    Ok(())
}

async fn open_attachment(path: &Path) -> Result<tokio::fs::File, AppError> {
    if !path.is_file() {
        return Err(AppError::Usage(format!("{} is not a file", path.display())));
    }
    tokio::fs::File::open(path)
        .await
        .map_err(|error| read_error(&path.display().to_string(), &error))
}

async fn download(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    tag: &str,
    pattern: &Option<String>,
    clobber: bool,
) -> Result<(), AppError> {
    let releases = ctx.client.releases(&repo.owner, &repo.name);
    let release = releases
        .find_by_tag(tag)
        .await?
        .ok_or_else(|| not_found(tag))?;
    let assets = releases.assets(release.id).await?;
    let selected: Vec<&ifg_client::Asset> = assets
        .iter()
        .filter(|asset| {
            pattern
                .as_deref()
                .is_none_or(|p| glob_match(p, &asset.filename))
        })
        .collect();
    if selected.is_empty() {
        return Err(AppError::Other(format!(
            "no assets matching {} in release {tag}",
            pattern.clone().unwrap_or_else(|| "*".into())
        )));
    }
    // Validate every target before downloading anything, so a bad name or
    // an existing file fails fast instead of half-way through.
    let mut targets = Vec::with_capacity(selected.len());
    for asset in selected {
        let target = local_filename(&asset.filename)?;
        if !clobber && std::path::Path::new(&target).exists() {
            return Err(AppError::Other(format!(
                "{target} already exists; pass --clobber to overwrite"
            )));
        }
        targets.push((asset, target));
    }
    for (asset, target) in targets {
        download_asset(ctx, repo, asset, &target, clobber).await?;
    }
    Ok(())
}

/// Stream the asset to an exclusive temporary file, hash while writing, verify
/// against `x-checksum-sha256` (or the recorded asset digest), then rename
/// (§4.5).
///
/// The temporary name is random and created with `O_CREAT|O_EXCL`, so a
/// planted `<name>.part` symlink cannot redirect the write, and two concurrent
/// downloads of the same asset cannot collide.
async fn download_asset(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    asset: &ifg_client::Asset,
    target: &str,
    clobber: bool,
) -> Result<(), AppError> {
    use tokio::io::AsyncWriteExt;

    let response = ctx
        .client
        .releases(&repo.owner, &repo.name)
        .download(asset.id)
        .await?;
    let expected = response
        .headers()
        .get("x-checksum-sha256")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
        .or_else(|| asset.sha256.clone());

    let final_path = std::path::PathBuf::from(target);
    let dir = final_path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let temp = tempfile::Builder::new()
        .prefix(".ifg-download-")
        .suffix(".part")
        .tempfile_in(&dir)
        .map_err(|e| {
            AppError::Io(format!(
                "could not create a temporary file in {}: {e}",
                dir.display()
            ))
        })?;
    let mut file = tokio::fs::File::from_std(
        temp.reopen()
            .map_err(|e| AppError::Io(format!("could not reopen the temporary file: {e}")))?,
    );
    let mut hasher = Sha256::new();
    let mut stream = response.bytes_stream();
    let mut size: u64 = 0;
    // Every failure below returns early; dropping `temp` removes the partial
    // file, so a retry never sees a stale `.part`.
    let mut write_error: Option<AppError> = None;
    while let Some(chunk) = stream.next().await {
        match chunk {
            Ok(chunk) => {
                hasher.update(&chunk);
                size += chunk.len() as u64;
                if let Err(e) = file.write_all(&chunk).await {
                    write_error = Some(AppError::Io(format!("write failed: {e}")));
                    break;
                }
            }
            Err(e) => {
                write_error = Some(AppError::Other(format!("download interrupted: {e}")));
                break;
            }
        }
    }
    let flush_error = file.flush().await.err();
    drop(file);
    if let Some(error) = write_error {
        return Err(error);
    }
    if let Some(error) = flush_error {
        return Err(AppError::Io(format!("write failed: {error}")));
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

    // `--clobber` was checked before the download started; `persist_noclobber`
    // also closes the window where the file appears in between.
    let persisted = if clobber {
        temp.persist(&final_path)
    } else {
        temp.persist_noclobber(&final_path)
    };
    persisted.map_err(|error| {
        if error.error.kind() == std::io::ErrorKind::AlreadyExists {
            AppError::Other(format!(
                "{} already exists; pass --clobber to overwrite",
                final_path.display()
            ))
        } else {
            AppError::Io(format!(
                "could not finalize {}: {}",
                final_path.display(),
                error.error
            ))
        }
    })?;
    output::line!("Downloaded {target} ({size} bytes)");
    Ok(())
}

/// The local name for a server-supplied asset filename. The server stores
/// filenames verbatim, so a name like `../../.zshrc` or `/etc/x` must never
/// reach the filesystem as a path: only a plain file name in the current
/// directory is accepted.
fn local_filename(server_name: &str) -> Result<String, AppError> {
    let reject = || {
        AppError::Other(format!(
            "refusing to download asset with unsafe filename {server_name:?}"
        ))
    };
    if server_name.contains(['/', '\\', '\0']) {
        return Err(reject());
    }
    let mut components = std::path::Path::new(server_name).components();
    match (components.next(), components.next()) {
        (Some(std::path::Component::Normal(name)), None) => {
            name.to_str().map(str::to_string).ok_or_else(reject)
        }
        _ => Err(reject()),
    }
}

/// A notes file the user pointed at could not be read; exit code 1.
fn read_error(path: &str, error: &std::io::Error) -> AppError {
    AppError::Io(format!("could not read {path}: {error}"))
}

fn not_found(tag: &str) -> AppError {
    AppError::NotFound(format!(
        "release '{tag}' not found (releases are matched by tag, newest first)"
    ))
}

fn yes_no(flag: bool) -> String {
    if flag {
        "yes".into()
    } else {
        "no".into()
    }
}

fn short_date(iso: Option<&str>) -> String {
    crate::output::human_time(iso)
}

/// Tiny glob: `*` matches any run of characters; everything else literal.
/// Greedy two-pointer match: O(pattern × text) worst case, no exponential
/// backtracking on patterns like `*a*a*a*b`.
fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0, 0);
    // Position after the most recent `*`, and the text index it last matched.
    let (mut star, mut retry) = (None, 0);
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '*' || pattern[p] == text[t]) {
            if pattern[p] == '*' {
                star = Some(p);
                p += 1;
                retry = t;
            } else {
                p += 1;
                t += 1;
            }
        } else if let Some(s) = star {
            p = s + 1;
            retry += 1;
            t = retry;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

fn guess_content_type(path: &std::path::Path) -> String {
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
    {
        Some(ext) => match ext.as_str() {
            "gz" => "application/gzip".into(),
            "zip" => "application/zip".into(),
            "tar" => "application/x-tar".into(),
            "json" => "application/json".into(),
            "txt" | "md" => "text/plain".into(),
            "sha256" | "sha256sums" => "text/plain".into(),
            "deb" => "application/vnd.debian.binary-package".into(),
            "rpm" => "application/x-rpm".into(),
            _ => "application/octet-stream".into(),
        },
        None => "application/octet-stream".into(),
    }
}

/// `release edit <tag>`: patch the fields that were given.
#[allow(clippy::too_many_arguments)]
async fn edit(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    tag: &str,
    title: Option<String>,
    notes: Option<String>,
    notes_file: Option<String>,
    draft: Option<bool>,
    prerelease: Option<bool>,
) -> Result<(), AppError> {
    let body = match (notes, notes_file) {
        (Some(_), Some(_)) => {
            return Err(AppError::Usage(
                "-n and --notes-file are mutually exclusive".into(),
            ))
        }
        (Some(notes), None) => Some(notes),
        (None, Some(file)) => {
            Some(std::fs::read_to_string(&file).map_err(|e| read_error(&file, &e))?)
        }
        (None, None) => None,
    };
    if title.is_none() && body.is_none() && draft.is_none() && prerelease.is_none() {
        return Err(AppError::Usage(
            "nothing to edit: pass --title, -n/--notes-file, --draft or --prerelease".into(),
        ));
    }
    let releases = ctx.client.releases(&repo.owner, &repo.name);
    let release = releases
        .get_by_tag(tag)
        .await?
        .ok_or_else(|| not_found(tag))?;
    let options = ifg_client::UpdateReleaseOptions {
        title,
        body,
        is_draft: draft,
        is_prerelease: prerelease,
    };
    if cli.json || cli.template.is_some() {
        let value = releases.update_raw(release.id, &options).await?;
        match &cli.template {
            Some(template) => output::print_template(std::slice::from_ref(&value), template),
            None => output::print_json(&value),
        }
        return Ok(());
    }
    let updated = releases.update(release.id, &options).await?;
    output::line!("Updated release {} ({}).", updated.tag_name, updated.title);
    Ok(())
}

/// `release delete <tag>`.
async fn delete(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    tag: &str,
    yes: bool,
) -> Result<(), AppError> {
    let releases = ctx.client.releases(&repo.owner, &repo.name);
    let release = releases
        .get_by_tag(tag)
        .await?
        .ok_or_else(|| not_found(tag))?;
    if !yes {
        // --no-input refuses before prompting; don't spend a request on a
        // count that will never be shown. A failed lookup must not block the
        // confirmation either — it is informational only.
        let asset_count = if crate::input::enabled() {
            None
        } else {
            releases
                .assets(release.id)
                .await
                .ok()
                .map(|assets| assets.len())
        };
        let question = match asset_count {
            Some(count) => format!(
                "Delete release {} ({count} assets) from {repo}?",
                release.tag_name
            ),
            None => format!("Delete release {} from {repo}?", release.tag_name),
        };
        if !super::confirm(&question)? {
            output::line!("Aborted.");
            return Ok(());
        }
    }
    releases.delete(release.id).await?;
    output::line!("Deleted release {}.", release.tag_name);
    Ok(())
}

/// `release delete-asset <tag> <filename>`.
async fn delete_asset(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    tag: &str,
    filename: &str,
    yes: bool,
) -> Result<(), AppError> {
    if filename.trim().is_empty() {
        return Err(AppError::Usage("asset filename cannot be empty".into()));
    }
    let releases = ctx.client.releases(&repo.owner, &repo.name);
    let release = releases
        .get_by_tag(tag)
        .await?
        .ok_or_else(|| not_found(tag))?;
    let assets = releases.assets(release.id).await?;
    let matching: Vec<&ifg_client::Asset> = assets
        .iter()
        .filter(|asset| asset.filename == filename)
        .collect();
    let asset = match matching.as_slice() {
        [] => {
            return Err(AppError::NotFound(format!(
                "asset '{filename}' not found in release '{}' in {repo}",
                release.tag_name
            )))
        }
        [asset] => *asset,
        many => {
            let ids: Vec<String> = many.iter().map(|asset| asset.id.to_string()).collect();
            return Err(AppError::Other(format!(
                "release '{}' has {} assets named '{filename}' (ids {}); refusing an ambiguous delete",
                release.tag_name,
                many.len(),
                ids.join(", ")
            )));
        }
    };
    if !yes
        && !super::confirm(&format!(
            "Delete asset '{}' ({}) from release {} in {repo}?",
            output::sanitize(&asset.filename),
            asset.id,
            output::sanitize(&release.tag_name)
        ))?
    {
        output::line!("Aborted.");
        return Ok(());
    }
    releases.delete_asset(asset.id).await.map_err(|error| {
        if error.is_not_found() {
            AppError::NotFound(format!(
                "asset '{}' was not found when deleting (it may have been deleted concurrently, \
                     or the server predates release delete-asset; upgrade IronForge): {error}",
                output::sanitize(&asset.filename)
            ))
        } else {
            AppError::Client(error)
        }
    })?;
    let result = serde_json::json!({
        "deleted": true,
        "asset_id": asset.id,
        "filename": asset.filename,
        "tag_name": release.tag_name,
    });
    if cli.json || cli.template.is_some() {
        match &cli.template {
            Some(template) => output::print_template(std::slice::from_ref(&result), template),
            None => output::print_json(&result),
        }
        return Ok(());
    }
    output::line!(
        "Deleted asset {} from release {}.",
        output::sanitize(&asset.filename),
        output::sanitize(&release.tag_name)
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_matches_wildcards_and_literals() {
        assert!(glob_match("ifg-*", "ifg-0.1.0.tar.gz"));
        assert!(glob_match("*.tar.gz", "ifg-0.1.0.tar.gz"));
        assert!(glob_match("SHA256SUMS", "SHA256SUMS"));
        assert!(!glob_match("ifg-*", "other.txt"));
        assert!(glob_match("*", "anything"));
        assert!(!glob_match("*a*a*a*b", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaac"));
        assert!(glob_match("a*b*c", "abbbc"));
    }

    #[test]
    fn plain_asset_names_are_kept() {
        assert_eq!(
            local_filename("ifg-0.1.0.tar.gz").unwrap(),
            "ifg-0.1.0.tar.gz"
        );
        assert_eq!(local_filename("SHA256SUMS").unwrap(), "SHA256SUMS");
        assert_eq!(local_filename(".hidden").unwrap(), ".hidden");
    }

    #[test]
    fn traversal_and_absolute_asset_names_are_rejected() {
        for name in [
            "../evil",
            "../../.zshrc",
            "/etc/passwd",
            "dir/file",
            "..\\evil",
            "..",
            ".",
            "",
            "a\0b",
        ] {
            assert!(local_filename(name).is_err(), "{name:?} must be rejected");
        }
    }

    #[test]
    fn content_types_are_guessed() {
        assert_eq!(
            guess_content_type(std::path::Path::new("a.tar.gz")),
            "application/gzip"
        );
        assert_eq!(
            guess_content_type(std::path::Path::new("a.json")),
            "application/json"
        );
        assert_eq!(
            guess_content_type(std::path::Path::new("a.bin")),
            "application/octet-stream"
        );
    }
}
