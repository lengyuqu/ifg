use std::fs::File;
use std::io::{self, IsTerminal, Read};

use ifg_client::sanitize;
use serde_json::{json, Map, Value};

use crate::cli::{Cli, IssueArtifactCommand, IssueArtifactInput};
use crate::cmd::CommandContext;
use crate::context::RepoContext;
use crate::error::AppError;
use crate::output;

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
    let metadata = ctx.client.repos();
    let require_support = || async {
        if metadata.get_raw(&repo.owner, &repo.name).await?["supports_issue_artifacts"] == true {
            return Ok(());
        }
        Err(AppError::Other(
            "server does not advertise issue artifacts. Upgrade IronForge to use issue artifact commands".into(),
        ))
    };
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
            require_support().await?;
            let result = artifacts(*number).create(&Value::Object(body)).await?;
            print_result(cli, &result, "Created");
        }
        IssueArtifactCommand::List { number, limit } => {
            require_support().await?;
            let mut pages = artifacts(*number).list();
            if let Some(limit) = limit {
                pages = pages.limit(*limit);
            }
            let rows = pages.collect().await?;
            if cli.structured() {
                match &cli.template {
                    Some(template) => output::print_template(&rows, template),
                    None => output::print_json(&Value::Array(rows)),
                }
            } else if rows.is_empty() {
                output::line!("No artifacts on {repo}#{number}.");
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
        IssueArtifactCommand::View {
            number,
            artifact_id,
            version,
        } => {
            require_support().await?;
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
        } => {
            let mut body = Map::new();
            if let Some(title) = title {
                body.insert("title".into(), json!(validate_title(title)?));
            }
            if let Some(content) = read_content(input)? {
                add_content(&mut body, content);
            }
            if body.is_empty() {
                return Err(AppError::Usage(
                    "provide a new --title, --body, --body-file or --url".into(),
                ));
            }
            body.insert("expected_version".into(), json!(expected_version));
            require_support().await?;
            let result = artifacts(*number)
                .edit(*artifact_id, &Value::Object(body))
                .await?;
            print_result(cli, &result, "Updated");
        }
    }
    Ok(())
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

fn read_content(input: &IssueArtifactInput) -> Result<Option<Content>, AppError> {
    if let Some(url) = &input.url {
        if url.len() > MAX_URL_BYTES
            || !safe_inline(url)
            || url.chars().any(|ch| ch.is_whitespace() || ch == '\\')
            || !url::Url::parse(url).is_ok_and(|url| {
                matches!(url.scheme(), "http" | "https")
                    && url.has_host()
                    && url.username().is_empty()
                    && url.password().is_none()
            })
            || !url
                .split_once("://")
                .is_some_and(|(_, rest)| !rest.is_empty() && !rest.starts_with('/'))
        {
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
