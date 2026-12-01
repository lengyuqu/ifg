//! Repository webhook settings.

use ifg_client::{Client, Method};
use serde_json::{json, Map, Value};

use crate::cli::{Cli, WebhookCommand, WebhookOptions};
use crate::context::resolve_repo;
use crate::error::AppError;
use crate::output;

use super::{bootstrap, confirm, read_input, show};

pub async fn run(command: &WebhookCommand, cli: &Cli) -> Result<(), AppError> {
    let ctx = bootstrap(cli)?;
    let repo = resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    let path = format!(
        "repos/{}/{}/hooks",
        ifg_client::path_segment(&repo.owner),
        ifg_client::path_segment(&repo.name)
    );
    let client = &ctx.client;
    match command {
        WebhookCommand::List => {
            let mut hooks: Vec<Value> = client.send(Method::GET, &path, None).await?;
            for hook in &mut hooks {
                redact_secret(hook);
            }
            if cli.json || cli.template.is_some() {
                show(cli, &Value::Array(hooks));
            } else if hooks.is_empty() {
                output::line!("No webhooks in {repo}.");
            } else {
                let rows = hooks.iter().map(fields).collect::<Vec<_>>();
                output::print_table(&["ID", "URL", "EVENTS", "ACTIVE"], &rows);
            }
        }
        WebhookCommand::View { id } => {
            let mut hook: Value = client
                .send(Method::GET, &format!("{path}/{id}"), None)
                .await?;
            redact_secret(&mut hook);
            if cli.json || cli.template.is_some() {
                show(cli, &hook);
            } else {
                output::print_table(&["ID", "URL", "EVENTS", "ACTIVE"], &[fields(&hook)]);
            }
        }
        WebhookCommand::Create { options } => {
            if options.url.is_none() || options.events.is_empty() {
                return Err(AppError::Usage(
                    "webhook create requires --url and at least one --event".into(),
                ));
            }
            write(client, cli, Method::POST, &path, options, "Created").await?;
        }
        WebhookCommand::Edit { id, options } => {
            write(
                client,
                cli,
                Method::PATCH,
                &format!("{path}/{id}"),
                options,
                "Updated",
            )
            .await?;
        }
        WebhookCommand::Delete { id, yes } => {
            if !*yes && !confirm(&format!("Delete webhook {id} from {repo}?"))? {
                eprintln!("Aborted.");
                return Ok(());
            }
            client
                .raw(Method::DELETE, &format!("{path}/{id}"), None)
                .await?;
            show_result(cli, "Deleted", &json!({"id": id, "deleted": true}));
        }
    }
    Ok(())
}

async fn write(
    client: &Client,
    cli: &Cli,
    method: Method,
    path: &str,
    options: &WebhookOptions,
    verb: &str,
) -> Result<(), AppError> {
    let body = request_body(options)?;
    let bytes = client.raw(method, path, Some(&body)).await?;
    // A server may echo the signing secret on create and edit. In particular,
    // a malformed response must never be copied into a JSON decode error.
    let mut value: Value = serde_json::from_slice(&bytes)
        .map_err(|_| AppError::Other("server returned an invalid webhook response".into()))?;
    redact_secret(&mut value);
    show_result(cli, verb, &value);
    Ok(())
}

fn request_body(options: &WebhookOptions) -> Result<Value, AppError> {
    let mut body = Map::new();
    if let Some(url) = &options.url {
        body.insert("url".into(), json!(url));
    }
    if !options.events.is_empty() {
        body.insert("events".into(), json!(options.events));
    }
    if let Some(content_type) = &options.content_type {
        body.insert("content_type".into(), json!(content_type));
    }
    if options.enable || options.disable {
        body.insert("active".into(), json!(options.enable));
    }
    if let Some(file) = &options.secret_file {
        let text = read_input(file, "webhook secret")?;
        let secret = text.trim_end_matches(['\r', '\n']);
        if secret.is_empty() {
            return Err(AppError::Usage("webhook secret is empty".into()));
        }
        body.insert("secret".into(), json!(secret));
    }
    if body.is_empty() {
        return Err(AppError::Usage(
            "provide at least one webhook setting to change".into(),
        ));
    }
    Ok(Value::Object(body))
}

fn redact_secret(value: &mut Value) {
    if let Some(object) = value.as_object_mut() {
        object.remove("secret");
    }
}

fn fields(value: &Value) -> Vec<String> {
    vec![
        value["id"].to_string(),
        value["url"].as_str().unwrap_or("").into(),
        value["events"].as_str().unwrap_or("").into(),
        value["active"].to_string(),
    ]
}

fn show_result(cli: &Cli, verb: &str, value: &Value) {
    if cli.json || cli.template.is_some() {
        show(cli, value);
    } else {
        output::line!("{verb} webhook {}.", value["id"]);
    }
}
