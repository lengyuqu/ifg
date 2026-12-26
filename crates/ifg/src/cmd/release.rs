//! `ifg release …` (design doc §4.6): list/view/create/edit/upload/delete,
//! plus downloads and verification in sibling modules.

use std::path::Path;

use serde_json::{json, Value};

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
        ReleaseCommand::List {
            limit,
            exclude_drafts,
            exclude_pre_releases,
            order,
        } => {
            list(
                &ctx,
                cli,
                &repo,
                *limit,
                *exclude_drafts,
                *exclude_pre_releases,
                order.as_deref().unwrap_or("desc"),
            )
            .await
        }
        ReleaseCommand::View { tag, web } => {
            if *web {
                match tag.as_deref() {
                    Some(tag) => {
                        crate::web::open(&crate::web::release_url(&ctx.host.url, &repo, tag))
                    }
                    None => {
                        let release = resolve_stable_release_raw(&ctx, &repo).await?;
                        let tag =
                            release
                                .get("tag_name")
                                .and_then(Value::as_str)
                                .ok_or_else(|| {
                                    AppError::Other("release response lacks tag_name".into())
                                })?;
                        crate::web::open(&crate::web::release_url(&ctx.host.url, &repo, tag))
                    }
                }
            } else {
                view(&ctx, cli, &repo, tag.as_deref()).await
            }
        }
        ReleaseCommand::Create {
            tag,
            title,
            notes,
            notes_file,
            target,
            draft,
            prerelease,
            latest,
            generate_notes,
            notes_start_tag,
            notes_from_tag,
            fail_on_no_commits,
            verify_tag,
            files,
        } => {
            create(
                &ctx,
                cli,
                &repo,
                CreateRequest {
                    tag,
                    title: title.clone(),
                    notes: notes.clone(),
                    notes_file: notes_file.clone(),
                    target: target.clone(),
                    draft: *draft,
                    prerelease: *prerelease,
                    latest: *latest,
                    generate_notes: *generate_notes,
                    notes_start_tag: notes_start_tag.clone(),
                    notes_from_tag: *notes_from_tag,
                    fail_on_no_commits: *fail_on_no_commits,
                    verify_tag: *verify_tag,
                    files,
                },
            )
            .await
        }
        ReleaseCommand::Edit {
            tag,
            target,
            title,
            notes,
            notes_file,
            draft,
            prerelease,
            latest,
        } => {
            edit(
                &ctx,
                cli,
                &repo,
                tag,
                target.as_deref(),
                title.clone(),
                notes.clone(),
                notes_file.clone(),
                *draft,
                *prerelease,
                *latest,
            )
            .await
        }
        ReleaseCommand::Delete {
            tag,
            yes,
            cleanup_tag,
        } => delete(&ctx, cli, &repo, tag, *yes, *cleanup_tag).await,
        ReleaseCommand::DeleteAsset {
            tag,
            filename,
            asset_id,
            yes,
        } => delete_asset(&ctx, cli, &repo, tag, filename.as_deref(), *asset_id, *yes).await,
        ReleaseCommand::Upload {
            tag,
            files,
            clobber,
        } => upload(&ctx, &repo, tag, files, *clobber).await,
        ReleaseCommand::Download {
            tag,
            pattern,
            asset_id,
            dir,
            output,
            skip_existing,
            archive,
            clobber,
            timeout,
        } => {
            let options = super::release_download::DownloadOptions {
                patterns: pattern.clone(),
                asset_id: *asset_id,
                dir: dir.clone(),
                output: output.clone(),
                skip_existing: *skip_existing,
                archive: archive.clone(),
                clobber: *clobber,
                timeout_secs: *timeout,
            };
            super::release_download::run(&ctx, &repo, tag.as_deref(), &options).await
        }
        ReleaseCommand::Verify {
            tag,
            remote,
            attestation,
            require_attestation,
            trust_file,
            require_provenance,
            provenance_trust_file,
        } => {
            let options = super::release_verify::VerifyOptions {
                remote: *remote,
                attestation: *attestation || *require_attestation,
                require_attestation: *require_attestation,
                trust_file: trust_file.clone(),
                require_provenance: *require_provenance,
                provenance_trust_file: provenance_trust_file.clone(),
            };
            super::release_verify::run_verify(&ctx, cli, &repo, tag.as_deref(), &options).await
        }
        ReleaseCommand::VerifyAsset {
            tag,
            args,
            asset_id,
            attestation,
            require_attestation,
            trust_file,
            require_provenance,
            provenance_trust_file,
        } => {
            let options = super::release_verify::VerifyOptions {
                remote: false,
                attestation: *attestation || *require_attestation,
                require_attestation: *require_attestation,
                trust_file: trust_file.clone(),
                require_provenance: *require_provenance,
                provenance_trust_file: provenance_trust_file.clone(),
            };
            super::release_verify::run_verify_asset(
                &ctx,
                cli,
                &repo,
                tag.as_deref(),
                args,
                *asset_id,
                &options,
            )
            .await
        }
        ReleaseCommand::Manifest {
            tag,
            output,
            tbs_output,
        } => {
            super::release_manifest::run_manifest(
                &ctx,
                cli,
                &repo,
                tag.as_deref(),
                output.as_deref(),
                tbs_output.as_deref(),
            )
            .await
        }
        ReleaseCommand::Attest {
            tag,
            manifest,
            public_key,
            public_key_file,
            signature_file,
        } => {
            super::release_attestation::run_attest(
                &ctx,
                cli,
                &repo,
                tag,
                manifest,
                public_key.as_deref(),
                public_key_file.as_deref(),
                signature_file,
            )
            .await
        }
        ReleaseCommand::Attestations { tag } => {
            super::release_attestation::run_attestations(&ctx, cli, &repo, tag.as_deref()).await
        }
        ReleaseCommand::Provenance { tag, asset_id } => {
            super::release_provenance::show_asset(&ctx, cli, &repo, tag.as_deref(), *asset_id).await
        }
        ReleaseCommand::BindProvenance {
            tag,
            asset_id,
            artifact_id,
        } => super::release_provenance::bind(&ctx, cli, &repo, tag, *asset_id, *artifact_id).await,
    }
}

/// Stable releases exclude drafts and pre-releases.
pub(super) fn is_stable_release(value: &Value) -> bool {
    !value
        .get("is_draft")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        && !value
            .get("is_prerelease")
            .and_then(Value::as_bool)
            .unwrap_or(false)
}

/// Order by instant, then by id for equal timestamps. RFC 3339 strings may
/// use different UTC offsets or omit a zero fractional part.
fn release_sort_key(value: &Value) -> (Option<std::time::SystemTime>, i64) {
    let created = ["created_at", "updated_at"].into_iter().find_map(|field| {
        value
            .get(field)?
            .as_str()
            .and_then(crate::time::parse_rfc3339)
    });
    let id = value.get("id").and_then(Value::as_i64).unwrap_or(0);
    (created, id)
}

/// Fetch every page of releases as raw JSON so selection, filtering and
/// sorting see the complete listing.
pub(super) async fn all_releases_raw(
    ctx: &super::CommandContext,
    repo: &RepoContext,
) -> Result<Vec<Value>, AppError> {
    ctx.client
        .releases(&repo.owner, &repo.name)
        .list_raw()
        .collect()
        .await
        .map_err(AppError::from)
}

/// Default stable release: the explicit `is_latest` marker when one is set on
/// a published stable release; otherwise the newest published stable release
/// across all pages with the deterministic `(created_at, id)` tie-break.
fn default_stable(items: &[Value]) -> Option<&Value> {
    items
        .iter()
        .filter(|item| is_stable_release(item))
        .max_by_key(|item| (value_bool(item, "is_latest"), release_sort_key(item)))
}

pub(super) async fn resolve_stable_release_raw(
    ctx: &super::CommandContext,
    repo: &RepoContext,
) -> Result<Value, AppError> {
    let items = all_releases_raw(ctx, repo).await?;
    default_stable(&items).cloned().ok_or_else(|| AppError::NotFound(format!(
        "no published stable release in {repo}; only drafts or pre-releases exist (pass an explicit tag)"
    )))
}

async fn list(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    limit: Option<u64>,
    exclude_drafts: bool,
    exclude_pre_releases: bool,
    order: &str,
) -> Result<(), AppError> {
    let limit = limit.unwrap_or(DEFAULT_LIMIT) as usize;
    let mut items = all_releases_raw(ctx, repo).await?;
    if exclude_drafts {
        items.retain(|item| {
            !item
                .get("is_draft")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        });
    }
    if exclude_pre_releases {
        items.retain(|item| {
            !item
                .get("is_prerelease")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        });
    }
    items.sort_by_cached_key(release_sort_key);
    if order != "asc" {
        items.reverse();
    }
    // Compute before truncation. A hidden pin must not cause another row to
    // appear as the default and structured output must remain server-shaped.
    let default_id = if cli.structured() {
        None
    } else {
        default_stable(&items).and_then(|release| release["id"].as_i64())
    };
    items.truncate(limit);
    if cli.structured() {
        match &cli.template {
            Some(template) => output::print_template(&items, template),
            None => output::print_json(&Value::Array(items)),
        }
        return Ok(());
    }
    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|release| {
            vec![
                value_str(release, "tag_name"),
                value_str(release, "title"),
                yes_no(value_bool(release, "is_draft")),
                yes_no(value_bool(release, "is_prerelease")),
                if default_id.is_some() && release["id"].as_i64() == default_id {
                    if value_bool(release, "is_latest") {
                        "explicit"
                    } else {
                        "auto"
                    }
                } else {
                    ""
                }
                .into(),
                short_date(release.get("created_at").and_then(Value::as_str)),
            ]
        })
        .collect();
    if rows.is_empty() {
        output::line!("No releases in {repo}.");
        return Ok(());
    }
    output::print_table(
        &["TAG", "TITLE", "DRAFT", "PRE", "DEFAULT", "CREATED"],
        &rows,
    );
    Ok(())
}

fn value_str(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn value_bool(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(false)
}

async fn view(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    tag: Option<&str>,
) -> Result<(), AppError> {
    let releases = ctx.client.releases(&repo.owner, &repo.name);
    match tag {
        Some(tag) => {
            let release = releases
                .find_by_tag(tag)
                .await?
                .ok_or_else(|| not_found(tag))?;
            if cli.structured() {
                let mut value = releases.get_raw(release.id).await?;
                value["assets"] = releases.assets_raw(release.id).await?;
                match &cli.template {
                    Some(template) => {
                        output::print_template(std::slice::from_ref(&value), template)
                    }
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
                            asset.id.to_string(),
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
                output::print_table(&["ID", "ASSET", "SIZE", "TYPE", "SHA-256"], &rows);
            }
            Ok(())
        }
        None => {
            let release = resolve_stable_release_raw(ctx, repo).await?;
            let id = release_id(&release)?;
            if cli.structured() {
                let mut value = release;
                value["assets"] = releases.assets_raw(id).await?;
                match &cli.template {
                    Some(template) => {
                        output::print_template(std::slice::from_ref(&value), template)
                    }
                    None => output::print_json(&value),
                }
                return Ok(());
            }
            let assets = releases.assets_raw(id).await?;
            let rows = vec![
                vec!["tag".into(), value_str(&release, "tag_name")],
                vec!["title".into(), value_str(&release, "title")],
                vec!["target".into(), value_str(&release, "target_commitish")],
                vec!["draft".into(), value_bool(&release, "is_draft").to_string()],
                vec![
                    "prerelease".into(),
                    value_bool(&release, "is_prerelease").to_string(),
                ],
                vec![
                    "created".into(),
                    short_date(release.get("created_at").and_then(Value::as_str)),
                ],
                vec!["notes".into(), value_str(&release, "body")],
            ];
            output::print_table(&["FIELD", "VALUE"], &rows);
            if let Some(assets) = assets.as_array().filter(|items| !items.is_empty()) {
                output::line!();
                let rows: Vec<Vec<String>> = assets
                    .iter()
                    .map(|asset| {
                        vec![
                            asset["id"].to_string(),
                            value_str(asset, "filename"),
                            asset
                                .get("size")
                                .and_then(Value::as_i64)
                                .map(|size| size.to_string())
                                .unwrap_or_default(),
                            value_str(asset, "content_type"),
                            asset
                                .get("sha256")
                                .and_then(Value::as_str)
                                .map(|sha| sha.chars().take(12).collect())
                                .unwrap_or_else(|| "—".into()),
                        ]
                    })
                    .collect();
                output::print_table(&["ID", "ASSET", "SIZE", "TYPE", "SHA-256"], &rows);
            }
            Ok(())
        }
    }
}

pub(super) fn release_id(value: &Value) -> Result<i64, AppError> {
    value
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| AppError::Other("release response lacks a numeric id".into()))
}

struct CreateRequest<'a> {
    tag: &'a str,
    title: Option<String>,
    notes: Option<String>,
    notes_file: Option<String>,
    target: Option<String>,
    draft: bool,
    prerelease: bool,
    latest: bool,
    generate_notes: bool,
    notes_start_tag: Option<String>,
    notes_from_tag: bool,
    fail_on_no_commits: bool,
    verify_tag: bool,
    files: &'a [String],
}

async fn create(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    request: CreateRequest<'_>,
) -> Result<(), AppError> {
    let CreateRequest {
        tag,
        title,
        notes,
        notes_file,
        mut target,
        draft,
        prerelease,
        latest,
        generate_notes,
        notes_start_tag,
        notes_from_tag,
        fail_on_no_commits,
        verify_tag,
        files,
    } = request;
    if latest && (draft || prerelease) {
        return Err(AppError::Usage(
            "--latest cannot be combined with --draft or --prerelease".into(),
        ));
    }
    if notes_start_tag.is_some() && !generate_notes {
        return Err(AppError::Usage(
            "--notes-start-tag requires --generate-notes".into(),
        ));
    }
    if notes_from_tag {
        if notes.is_some() || notes_file.is_some() {
            return Err(AppError::Usage(
                "-n/--notes-file and --notes-from-tag are mutually exclusive".into(),
            ));
        }
        if generate_notes {
            return Err(AppError::Usage(
                "--notes-from-tag and --generate-notes are mutually exclusive".into(),
            ));
        }
    }
    let mut manual = match (notes, notes_file) {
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

    let releases = ctx.client.releases(&repo.owner, &repo.name);
    // Every validation and read-only lookup happens before the first write:
    // tag existence (--verify-tag), notes source, generated notes, commit
    // count check, then attachments.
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

    // Resolve once so generated notes and the release refer to the same
    // commit even when the default branch has advanced beyond the tag.
    if notes_from_tag || (verify_tag && target.is_none()) {
        let source = match releases.tag_source_raw(tag).await {
            Ok(source) => Some(source),
            Err(error) if error.is_not_found() && !notes_from_tag => {
                // Older servers expose the tags list but no tag-source endpoint.
                // We already confirmed the tag above. Never substitute HEAD.
                target = Some(format!("refs/tags/{tag}"));
                None
            }
            Err(error) if error.is_not_found() => {
                return Err(AppError::NotFound(format!(
                    "tag '{tag}' has no readable source for --notes-from-tag: the tag does not exist, \
                     or this server does not support GET /repos/{}/{}/git/tags/{{tag}} (upgrade IronForge): {error}",
                    repo.owner, repo.name
                )));
            }
            Err(error) => return Err(AppError::Client(error)),
        };
        if let Some(source) = source {
            if target.is_none() {
                let commit = source["commit_sha"].as_str().unwrap_or_default();
                if source["tag"].as_str() != Some(tag)
                    || !super::release_verify::is_commit_sha(commit)
                {
                    return Err(AppError::Other(format!(
                        "invalid tag source for '{tag}': expected an exact tag and commit SHA"
                    )));
                }
                target = Some(commit.to_owned());
            }
            if notes_from_tag {
                let message = source["message"].as_str().unwrap_or_default().trim_end();
                if message.trim().is_empty() {
                    return Err(AppError::Other(format!(
                        "tag '{tag}' has no annotation or commit message for --notes-from-tag"
                    )));
                }
                manual = Some(message.to_owned());
            }
        }
    }

    let mut generated_count: Option<usize> = None;
    let body = if generate_notes {
        let options = ifg_client::GenerateNotesOptions {
            tag_name: tag.to_string(),
            target_commitish: target.clone(),
            previous_tag_name: notes_start_tag.clone(),
        };
        let generated = request_generated_notes(ctx, repo, &options).await?;
        generated_count = Some(generated.commit_count);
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

    if fail_on_no_commits {
        let existing = all_releases_raw(ctx, repo).await?;
        let has_previous = existing.iter().any(|release| {
            !value_bool(release, "is_draft")
                && release.get("tag_name").and_then(Value::as_str) != Some(tag)
        });
        if has_previous {
            let count = match generated_count {
                Some(count) => count,
                None => {
                    let options = ifg_client::GenerateNotesOptions {
                        tag_name: tag.to_string(),
                        target_commitish: target.clone(),
                        previous_tag_name: None,
                    };
                    let generated = request_generated_notes(ctx, repo, &options).await?;
                    generated.commit_count
                }
            };
            if count == 0 {
                return Err(AppError::Other(format!(
                    "no new commits since the previous release for {tag}; refusing to create (--fail-on-no-commits)"
                )));
            }
        }
    }

    let options = ifg_client::CreateReleaseOptions {
        tag_name: tag.to_string(),
        title: title.unwrap_or_else(|| tag.to_string()),
        body,
        target_commitish: target,
        is_draft: Some(draft),
        is_prerelease: Some(prerelease),
        is_latest: latest.then_some(true),
    };
    // Open every attachment before publishing the release. Upload directly
    // from these handles so a later path lookup cannot invalidate the check.
    let attachments = prepare_uploads(files).await?;
    if latest {
        require_latest(ctx, repo).await?;
    }
    if cli.structured() {
        let mut value = releases.create_raw(&options).await?;
        if latest && value.get("is_latest").and_then(Value::as_bool) != Some(true) {
            return Err(AppError::Other(
                "server ignored explicit latest on release create; upgrade IronForge (the release was created without an explicit default marker)".into(),
            ));
        }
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
            value["assets"] = Value::Array(send_uploads(&releases, id, attachments, false).await?);
        }
        match &cli.template {
            Some(template) => output::print_template(std::slice::from_ref(&value), template),
            None => output::print_json(&value),
        }
        return Ok(());
    }
    let release = releases.create(&options).await?;
    if latest && !release.is_latest {
        return Err(AppError::Other(
            "server ignored explicit latest on release create; upgrade IronForge (the release was created without an explicit default marker)".into(),
        ));
    }
    output::line!("Created release {} ({})", release.tag_name, release.id);

    send_uploads(&releases, release.id, attachments, true).await?;
    Ok(())
}

async fn request_generated_notes(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    options: &ifg_client::GenerateNotesOptions,
) -> Result<ifg_client::GeneratedNotes, AppError> {
    ctx.client
        .releases(&repo.owner, &repo.name)
        .generate_notes(options)
        .await
        .map_err(|error| {
            if error.is_not_found() {
                let detail = error.to_string();
                if let Some(start) = &options.previous_tag_name {
                    if detail.contains("tag '")
                        || detail.contains("refs/tags/")
                        || detail.contains("not found in repository")
                    {
                        return AppError::NotFound(format!(
                            "--notes-start-tag: tag '{start}' does not exist in {repo}: {detail}"
                        ));
                    }
                }
                if detail.contains("ref '")
                    || detail.contains("commit '")
                    || detail.contains("tag '")
                {
                    return AppError::NotFound(format!(
                        "cannot resolve the release notes range in {repo}: {detail}"
                    ));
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
        })
}

struct Upload<'a> {
    path: &'a Path,
    name: &'a str,
    file: tokio::fs::File,
    expected: Option<i64>,
}

async fn prepare_uploads(files: &[String]) -> Result<Vec<Upload<'_>>, AppError> {
    let mut names = std::collections::HashSet::new();
    let mut uploads = Vec::with_capacity(files.len());
    for raw in files {
        let path = Path::new(raw);
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| AppError::Usage("missing asset filename".into()))?;
        if name.len() > 255 || local_filename(name).is_err() {
            return Err(AppError::Usage(format!("invalid asset filename {name:?}")));
        }
        if !names.insert(name) {
            return Err(AppError::Usage(format!(
                "duplicate asset filename {name:?} in upload batch"
            )));
        }
        let file = open_attachment(path).await?;
        let meta = file.metadata().await.map_err(|e| read_error(raw, &e))?;
        if !meta.is_file() || meta.len() > 512 * 1024 * 1024 {
            return Err(AppError::Usage(format!(
                "{name:?} must be a regular file of at most 512 MiB"
            )));
        }
        uploads.push(Upload {
            path,
            name,
            file,
            expected: None,
        });
    }
    Ok(uploads)
}

async fn upload(
    ctx: &super::CommandContext,
    repo: &RepoContext,
    tag: &str,
    files: &[String],
    clobber: bool,
) -> Result<(), AppError> {
    if files.is_empty() {
        return Err(AppError::Usage(
            "no files given; usage: ifg release upload <tag> <files…>".into(),
        ));
    }
    let mut uploads = prepare_uploads(files).await?;
    let releases = ctx.client.releases(&repo.owner, &repo.name);
    let release = releases
        .find_by_tag(tag)
        .await?
        .ok_or_else(|| not_found(tag))?;
    let assets = releases.assets(release.id).await?;
    let mut skipped = std::collections::HashSet::new();
    for item in &mut uploads {
        let mut entries = assets.iter().filter(|a| a.filename == item.name);
        let existing = entries.next();
        if entries.next().is_some() {
            return Err(AppError::Other(format!(
                "ambiguous asset {:?}; use release view and delete-asset --asset-id to resolve duplicates",
                item.name
            )));
        }
        if let Some(asset) = existing {
            if asset.release_id != release.id || asset.id <= 0 {
                return Err(AppError::Other(
                    "asset does not belong to the selected release".into(),
                ));
            }
            if !clobber {
                // Even older servers accept duplicate POSTs. Never send a
                // second one when the manifest already contains this name.
                use sha2::{Digest, Sha256};
                use tokio::io::AsyncReadExt;
                let mut hasher = Sha256::new();
                let mut buffer = vec![0; 65536];
                loop {
                    let n = item
                        .file
                        .read(&mut buffer)
                        .await
                        .map_err(|e| read_error(item.name, &e))?;
                    if n == 0 {
                        break;
                    }
                    hasher.update(&buffer[..n]);
                }
                let sha = format!("{:x}", hasher.finalize());
                if !asset
                    .sha256
                    .as_deref()
                    .is_some_and(|d| d.eq_ignore_ascii_case(&sha))
                {
                    return Err(AppError::Other(format!(
                        "asset {:?} already exists with different or unknown content; pass --clobber to replace",
                        item.name
                    )));
                }
                let remote = releases.verify_remote_raw(asset.id).await?;
                if remote["content_sha256"] != sha
                    || remote["filename"] != item.name
                    || remote["id"] != asset.id
                    || remote["release_id"] != release.id
                    || remote["content_size"] != asset.size
                {
                    return Err(AppError::Other(format!(
                        "cannot confirm existing asset {:?} on this server; no duplicate uploaded",
                        item.name
                    )));
                }
                skipped.insert(item.name);
            }
        }
        if clobber {
            item.expected = Some(existing.map_or(0, |a| a.id));
        }
    }
    uploads.retain(|item| {
        if skipped.contains(item.name) {
            output::line!("Unchanged {} (verified)", item.name);
            false
        } else {
            true
        }
    });
    send_uploads(&releases, release.id, uploads, true).await?;
    Ok(())
}

async fn send_uploads(
    releases: &ifg_client::Releases<'_>,
    id: i64,
    uploads: Vec<Upload<'_>>,
    progress: bool,
) -> Result<Vec<Value>, AppError> {
    let mut results = Vec::with_capacity(uploads.len());
    let mut completed = Vec::new();
    let mut iter = uploads.into_iter();
    while let Some(item) = iter.next() {
        let content_type = guess_content_type(item.path);
        let value = match releases
            .store_open_file_raw(id, item.path, &content_type, item.file, item.expected)
            .await
        {
            Ok(value) => value,
            Err(error) => {
                let pending = iter.map(|u| u.name).collect::<Vec<_>>();
                eprintln!(
                    "Release {id}: completed {completed:?}; failed or unconfirmed {:?}; not attempted {pending:?}. Check release view before retrying unfinished files.",
                    item.name
                );
                if item.expected.is_some() {
                    eprintln!("--clobber requires server-side atomic replacement. No delete or POST fallback was attempted.");
                }
                return Err(error.into());
            }
        };
        if progress {
            let asset: ifg_client::Asset = serde_json::from_value(value.clone())
                .map_err(|e| AppError::Other(format!("could not decode uploaded asset: {e}")))?;
            output::line!(
                "Uploaded {} ({} bytes, {})",
                output::sanitize(&asset.filename),
                asset.size,
                content_type
            );
        }
        completed.push(item.name);
        results.push(value);
    }
    Ok(results)
}

async fn open_attachment(path: &Path) -> Result<tokio::fs::File, AppError> {
    if !path.is_file() {
        return Err(AppError::Usage(format!("{} is not a file", path.display())));
    }
    tokio::fs::File::open(path)
        .await
        .map_err(|error| read_error(&path.display().to_string(), &error))
}

/// The local name for a server-supplied asset filename. The server stores
/// filenames verbatim, so a name like `../../.zshrc` or `/etc/x` must never
/// reach the filesystem as a path: only a plain file name in the current
/// directory is accepted.
pub(super) fn local_filename(server_name: &str) -> Result<String, AppError> {
    let reject = || {
        AppError::Other(format!(
            "refusing to download asset with unsafe filename {server_name:?}"
        ))
    };
    if server_name.is_empty()
        || server_name.contains(['/', '\\', '\0'])
        || server_name.chars().any(char::is_control)
        || server_name
            .chars()
            .any(|ch| matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
        || server_name.ends_with('.')
        || server_name.ends_with(' ')
    {
        return Err(reject());
    }
    let upper = server_name.to_ascii_uppercase();
    let stem = upper.split('.').next().unwrap_or("");
    let reserved = matches!(stem, "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit()
            && stem.as_bytes()[3] != b'0');
    if reserved {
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

pub(super) fn not_found(tag: &str) -> AppError {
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
pub(super) fn glob_match(pattern: &str, text: &str) -> bool {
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
    target: Option<&str>,
    title: Option<String>,
    notes: Option<String>,
    notes_file: Option<String>,
    draft: Option<bool>,
    prerelease: Option<bool>,
    latest: Option<bool>,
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
    if title.is_none()
        && body.is_none()
        && draft.is_none()
        && prerelease.is_none()
        && latest.is_none()
        && target.is_none()
    {
        return Err(AppError::Usage(
            "nothing to edit: pass --title, -n/--notes-file, --draft, --prerelease, --latest or --target"
                .into(),
        ));
    }
    if target.is_some() {
        super::release_refs::require_support(ctx, repo, "--target").await?;
    }
    let releases = ctx.client.releases(&repo.owner, &repo.name);
    let release = releases
        .get_by_tag(tag)
        .await?
        .ok_or_else(|| not_found(tag))?;
    if latest.is_some() {
        require_latest(ctx, repo).await?;
    }
    let options = ifg_client::UpdateReleaseOptions {
        title,
        body,
        is_draft: draft,
        is_prerelease: prerelease,
        is_latest: latest,
    };
    if cli.structured() || latest.is_some() || target.is_some() {
        let value = match target {
            Some(target) => {
                super::release_refs::edit_target(&releases, &release, target, &options).await?
            }
            None => releases.update_raw(release.id, &options).await?,
        };
        check_latest_response(&value, latest)?;
        if !cli.structured() {
            let updated: ifg_client::Release = serde_json::from_value(value)
                .map_err(|e| AppError::Other(format!("invalid updated release: {e}")))?;
            output::line!("Updated release {} ({}).", updated.tag_name, updated.title);
            return Ok(());
        }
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

// Legacy servers silently ignore is_latest and can still create the release
// or apply other edits. Check support before either write.
async fn require_latest(ctx: &super::CommandContext, repo: &RepoContext) -> Result<(), AppError> {
    let response = ctx.client.repos().get_raw(&repo.owner, &repo.name).await?;
    if response["supports_release_latest"] != true {
        return Err(AppError::Other(
            "server does not advertise explicit latest support. Upgrade IronForge before using --latest".into()
        ));
    }
    Ok(())
}

fn check_latest_response(value: &Value, requested: Option<bool>) -> Result<(), AppError> {
    let Some(wanted) = requested else {
        return Ok(());
    };
    let actual = value
        .get("is_latest")
        .and_then(Value::as_bool)
        .ok_or_else(|| {
            AppError::Other("server did not confirm explicit latest (missing is_latest)".into())
        })?;
    if actual != wanted {
        return Err(AppError::Other(format!(
            "server did not apply explicit latest={wanted} (response is_latest={actual}); upgrade IronForge"
        )));
    }
    Ok(())
}

/// `release delete <tag>`.
async fn delete(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    tag: &str,
    yes: bool,
    cleanup_tag: bool,
) -> Result<(), AppError> {
    if cleanup_tag {
        super::release_refs::require_support(ctx, repo, "--cleanup-tag").await?;
    }
    let releases = ctx.client.releases(&repo.owner, &repo.name);
    let release = releases
        .get_by_tag(tag)
        .await?
        .ok_or_else(|| not_found(tag))?;
    if cleanup_tag {
        return super::release_refs::cleanup(cli, repo, &releases, &release, yes).await;
    }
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
    if cli.structured() {
        super::release_refs::print_result(
            cli,
            &json!({
                "release_deleted": true, "release_id": release.id, "tag_name": release.tag_name,
                "tag_status": "retained",
            }),
        );
    } else {
        output::line!("Deleted release {}.", release.tag_name);
    }
    Ok(())
}

/// `release delete-asset <tag> <filename>`.
async fn delete_asset(
    ctx: &super::CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    tag: &str,
    filename: Option<&str>,
    asset_id: Option<i64>,
    yes: bool,
) -> Result<(), AppError> {
    let filename = filename.unwrap_or_default();
    if asset_id.is_none() && filename.trim().is_empty() {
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
        .filter(|asset| {
            asset.release_id == release.id
                && asset_id.map_or_else(|| asset.filename == filename, |id| asset.id == id)
        })
        .collect();
    let asset = match matching.as_slice() {
        [] => {
            return Err(AppError::NotFound(format!(
                "asset '{}' not found in release '{}' in {repo}",
                asset_id.map_or_else(|| filename.to_owned(), |id| id.to_string()),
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
    if cli.structured() {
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
            "CON",
            "con.txt",
            "AUX.log",
            "NUL",
            "COM1",
            "com9.tar.gz",
            "LPT1",
            "trailing.",
            "trailing ",
            "bad:name",
            "bad*name",
        ] {
            assert!(local_filename(name).is_err(), "{name:?} must be rejected");
        }
        assert_eq!(local_filename("console.txt").unwrap(), "console.txt");
        assert_eq!(local_filename("COM10").unwrap(), "COM10");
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
