use std::fs::File;
use std::io::{self, IsTerminal, Read};

use ifg_client::sanitize;
use serde_json::{json, Map, Value};

use crate::cli::{Cli, IssueArtifactCommand, IssueArtifactInput};
use crate::cmd::{confirm, CommandContext};
use crate::context::RepoContext;
use crate::error::AppError;
use crate::output;

mod download;

const MAX_TITLE_BYTES: usize = 256;
const MAX_BODY_BYTES: usize = 32 * 1024;
const MAX_URL_BYTES: usize = 2048;

enum Content {
    Document(String),
    Link(String),
}

pub(super) async fn run(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    command: &IssueArtifactCommand,
) -> Result<(), AppError> {
    let artifacts = |number| ctx.client.issue_artifacts(&repo.owner, &repo.name, number);

    match command {
        IssueArtifactCommand::Create {
            number,
            title,
            input,
            format,
        } => {
            let mut body = Map::new();
            body.insert("title".into(), json!(validate_title(title)?));
            let content = read_content(input)?
                .ok_or_else(|| AppError::Usage("provide --body, --body-file or --url".into()))?;
            let kind = match &content {
                Content::Link(_) => "link",
                Content::Document(_) => format.as_deref().unwrap_or("text"),
            };
            body.insert("kind".into(), json!(kind));
            add_content(&mut body, content);
            require_support(ctx, repo, false).await?;
            let result = artifacts(*number).create(&Value::Object(body)).await?;
            print_result(cli, &result, "Created");
        }
        IssueArtifactCommand::List {
            number,
            limit,
            kind,
            deleted,
        } => {
            require_support(ctx, repo, kind.is_some() || *deleted).await?;
            let mut pages = artifacts(*number).list_filtered(kind.as_deref(), *deleted);
            if let Some(limit) = limit {
                pages = pages.limit(*limit);
            }
            let rows = pages.collect().await?;
            if cli.structured() {
                print_rows(cli, rows);
            } else if rows.is_empty() {
                if *deleted {
                    output::line!("No deleted artifacts on {repo}#{number}.");
                } else {
                    output::line!("No artifacts on {repo}#{number}.");
                }
            } else {
                let rows = rows
                    .iter()
                    .map(|item| {
                        vec![
                            item["id"].to_string(),
                            item["version"].to_string(),
                            safe_text(item, "kind"),
                            safe_text(item, "title"),
                        ]
                    })
                    .collect::<Vec<_>>();
                output::print_table(&["ID", "VERSION", "TYPE", "TITLE"], &rows);
            }
        }
        IssueArtifactCommand::Download { number, options } => {
            download::validate(cli, options)?;
            require_support(ctx, repo, false).await?;
            download::run(cli, &artifacts(*number), options).await?;
        }
        IssueArtifactCommand::History {
            number,
            artifact_id,
            limit,
        } => {
            require_support(ctx, repo, true).await?;
            let mut pages = artifacts(*number).history(*artifact_id);
            if let Some(limit) = limit {
                pages = pages.limit(*limit);
            }
            let rows = pages.collect().await?;
            if cli.structured() {
                print_rows(cli, rows);
            } else {
                let rows = rows
                    .iter()
                    .map(|item| {
                        vec![
                            item["version"].to_string(),
                            safe_text(item, "operation"),
                            safe_text(item, "title"),
                            safe_text(item, "updated_at"),
                            item["updated_by"]
                                .as_i64()
                                .map(|id| id.to_string())
                                .unwrap_or_default(),
                            item["restored_from_version"]
                                .as_i64()
                                .map(|version| version.to_string())
                                .unwrap_or_default(),
                        ]
                    })
                    .collect::<Vec<_>>();
                output::print_table(
                    &[
                        "VERSION",
                        "OPERATION",
                        "TITLE",
                        "UPDATED AT",
                        "ACTOR ID",
                        "FROM",
                    ],
                    &rows,
                );
            }
        }
        IssueArtifactCommand::View {
            number,
            artifact_id,
            version,
        } => {
            require_support(ctx, repo, false).await?;
            let result = artifacts(*number).get(*artifact_id, *version).await?;
            if cli.structured() {
                super::print_value(cli, &result);
            } else {
                output::line!(
                    "{} ({} #{}, version {})",
                    safe_text(&result, "title"),
                    safe_text(&result, "kind"),
                    result["id"],
                    result["version"],
                );
                let field = if result["kind"] == "link" {
                    "url"
                } else {
                    "body"
                };
                output::line!("\n{}", safe_text(&result, field));
            }
        }
        IssueArtifactCommand::Edit {
            number,
            artifact_id,
            expected_version,
            title,
            input,
            restore_version,
            yes,
        } => {
            if let Some(source) = restore_version {
                if *source >= *expected_version {
                    return Err(AppError::Usage(
                        "--restore-version must be earlier than --expected-version".into(),
                    ));
                }
                if !*yes
                    && !confirm(&format!(
                        "Restore version {source} of artifact #{artifact_id} on {repo}#{number}?"
                    ))?
                {
                    return Ok(());
                }
                require_support(ctx, repo, true).await?;
                let result = artifacts(*number)
                    .restore_version(*artifact_id, *expected_version, *source)
                    .await?;
                check_revision(
                    &result,
                    *artifact_id,
                    *expected_version,
                    "restore_version",
                    Some(*source),
                )?;
                print_result(cli, &result, "Restored historical version of");
                return Ok(());
            }
            let mut body = Map::new();
            if let Some(title) = title {
                body.insert("title".into(), json!(validate_title(title)?));
            }
            if let Some(content) = read_content(input)? {
                add_content(&mut body, content);
            }
            if body.is_empty() {
                return Err(AppError::Usage(
                    "provide a new --title, --body, --body-file, --url or --restore-version".into(),
                ));
            }
            body.insert("expected_version".into(), json!(expected_version));
            require_support(ctx, repo, false).await?;
            let result = artifacts(*number)
                .edit(*artifact_id, &Value::Object(body))
                .await?;
            print_result(cli, &result, "Updated");
        }
        action @ (IssueArtifactCommand::Delete {
            number,
            artifact_id,
            expected_version,
            yes,
        }
        | IssueArtifactCommand::Restore {
            number,
            artifact_id,
            expected_version,
            yes,
        }) => {
            let delete = matches!(action, IssueArtifactCommand::Delete { .. });
            let verb = if delete { "Delete" } else { "Restore" };
            if !*yes
                && !confirm(&format!(
                    "{verb} artifact #{artifact_id} on {repo}#{number}?"
                ))?
            {
                return Ok(());
            }
            require_support(ctx, repo, true).await?;
            let result = if delete {
                artifacts(*number)
                    .delete(*artifact_id, *expected_version)
                    .await?
            } else {
                artifacts(*number)
                    .restore(*artifact_id, *expected_version)
                    .await?
            };
            let (operation, label) = if delete {
                ("delete", "Deleted")
            } else {
                ("restore", "Restored")
            };
            check_revision(&result, *artifact_id, *expected_version, operation, None)?;
            print_result(cli, &result, label);
        }
    }
    Ok(())
}

async fn require_support(
    ctx: &CommandContext,
    repo: &RepoContext,
    lifecycle: bool,
) -> Result<(), AppError> {
    let capabilities = ctx.client.repos().get_raw(&repo.owner, &repo.name).await?;
    if capabilities["supports_issue_artifacts"] != true {
        return Err(AppError::Other(
            "server does not advertise issue artifacts. Upgrade IronForge to use issue artifact commands".into(),
        ));
    }
    if lifecycle && capabilities["supports_issue_artifact_lifecycle"] != true {
        return Err(AppError::Other(
            "server does not advertise issue artifact lifecycle support. Upgrade IronForge to use this operation".into(),
        ));
    }
    Ok(())
}

fn check_revision(
    result: &Value,
    id: i64,
    expected_version: i64,
    operation: &str,
    source: Option<i64>,
) -> Result<(), AppError> {
    let next = expected_version
        .checked_add(1)
        .ok_or_else(|| AppError::Other("artifact version limit reached".into()))?;
    if result["id"] != id
        || result["version"] != next
        || result["operation"] != operation
        || result["deleted"] != (operation == "delete")
        || result["restored_from_version"].as_i64() != source
    {
        return Err(AppError::Other(
            "server did not confirm the requested artifact revision".into(),
        ));
    }
    Ok(())
}

fn print_rows(cli: &Cli, rows: Vec<Value>) {
    match &cli.template {
        Some(template) => output::print_template(&rows, template),
        None => output::print_json(&Value::Array(rows)),
    }
}

fn print_result(cli: &Cli, result: &Value, action: &str) {
    if cli.structured() {
        super::print_value(cli, result);
    } else {
        output::line!(
            "{action} artifact #{} (version {}).",
            result["id"],
            result["version"],
        );
    }
}

fn safe_text(row: &Value, field: &str) -> String {
    sanitize(row[field].as_str().unwrap_or_default())
}

fn add_content(request: &mut Map<String, Value>, content: Content) {
    let (field, value) = match content {
        Content::Document(body) => ("body", body),
        Content::Link(url) => ("url", url),
    };
    request.insert(field.into(), json!(value));
}

fn validate_title(title: &str) -> Result<&str, AppError> {
    let title = title.trim_matches(' ');
    if title.is_empty() || title.len() > MAX_TITLE_BYTES || !safe_inline(title) {
        return Err(AppError::Usage(format!(
            "artifact title must be 1–{MAX_TITLE_BYTES} UTF-8 bytes without control characters"
        )));
    }
    Ok(title)
}

fn safe_inline(value: &str) -> bool {
    !value.chars().any(char::is_control) && sanitize(value) == value
}

fn valid_url(url: &str) -> bool {
    let authority = url
        .split_once("://")
        .and_then(|(_, rest)| rest.split(['/', '?', '#']).next());
    url.len() <= MAX_URL_BYTES
        && safe_inline(url)
        && authority.is_some_and(|authority| !authority.is_empty() && !authority.contains('@'))
        && !url.chars().any(|ch| ch.is_whitespace() || ch == '\\')
        && url::Url::parse(url).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
        })
}

fn read_content(input: &IssueArtifactInput) -> Result<Option<Content>, AppError> {
    if let Some(url) = &input.url {
        if !valid_url(url) {
            return Err(AppError::Usage(format!(
                "artifact URL must be an absolute HTTP(S) URL up to {MAX_URL_BYTES} UTF-8 bytes without credentials or whitespace"
            )));
        }
        return Ok(Some(Content::Link(url.clone())));
    }

    let body = match (&input.body, &input.body_file) {
        (Some(body), None) => body.clone(),
        (None, Some(file)) if file == "-" => {
            if io::stdin().is_terminal() {
                return Err(AppError::Usage(
                    "--body-file - requires piped or redirected input".into(),
                ));
            }
            read_document(io::stdin().lock())?
        }
        (None, Some(file)) => read_document(
            File::open(file)
                .map_err(|error| AppError::Usage(format!("cannot open artifact file: {error}")))?,
        )?,
        (None, None) => return Ok(None),
        _ => return Err(AppError::Usage("provide exactly one document input".into())),
    };
    let length = body.len();
    let body = body.replace("\r\n", "\n");
    if length > MAX_BODY_BYTES || body.trim().is_empty() || sanitize(&body) != body {
        return Err(AppError::Usage(format!(
            "artifact document must contain text up to {MAX_BODY_BYTES} UTF-8 bytes without control characters other than newline and tab"
        )));
    }
    Ok(Some(Content::Document(body)))
}

fn read_document(reader: impl Read) -> Result<String, AppError> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_BODY_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| AppError::Usage(format!("cannot read artifact document: {error}")))?;
    if bytes.len() > MAX_BODY_BYTES {
        return Err(AppError::Usage(format!(
            "artifact document exceeds {MAX_BODY_BYTES} UTF-8 bytes"
        )));
    }
    String::from_utf8(bytes)
        .map_err(|_| AppError::Usage("artifact document must be valid UTF-8".into()))
}
