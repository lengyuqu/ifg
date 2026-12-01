//! SSH public keys on the authenticated account.

use ifg_client::Method;
use serde_json::{json, Value};

use crate::cli::{Cli, SshKeyCommand};
use crate::error::AppError;
use crate::output;

use super::{bootstrap, confirm, read_input, show};

pub async fn run(command: &SshKeyCommand, cli: &Cli) -> Result<(), AppError> {
    let ctx = bootstrap(cli)?;
    match command {
        SshKeyCommand::List => {
            let keys: Vec<Value> = ctx.client.send(Method::GET, "users/ssh-keys", None).await?;
            if cli.json || cli.template.is_some() {
                show(cli, &Value::Array(keys));
            } else if keys.is_empty() {
                output::line!("No SSH public keys.");
            } else {
                let rows = keys
                    .iter()
                    .map(|key| {
                        vec![
                            key["id"].to_string(),
                            key["title"].as_str().unwrap_or("").into(),
                            key["fingerprint"].as_str().unwrap_or("").into(),
                        ]
                    })
                    .collect::<Vec<_>>();
                output::print_table(&["ID", "TITLE", "FINGERPRINT"], &rows);
            }
        }
        SshKeyCommand::Add { file, title } => {
            let input = read_input(file, "SSH public key")?;
            let key = input.trim();
            let mut fields = key.split_ascii_whitespace();
            let kind = fields.next().unwrap_or_default();
            if key.lines().count() != 1
                || !(kind.starts_with("ssh-")
                    || kind.starts_with("ecdsa-")
                    || kind.starts_with("sk-"))
                || fields.next().is_none()
            {
                return Err(AppError::Usage("provide one OpenSSH public key".into()));
            }
            let body = json!({"title": title, "public_key": key});
            let created: Value = ctx
                .client
                .send(Method::POST, "users/ssh-keys", Some(&body))
                .await?;
            if cli.json || cli.template.is_some() {
                show(cli, &created);
            } else {
                output::line!("Added SSH public key {}.", created["id"]);
            }
        }
        SshKeyCommand::Delete { id, yes } => {
            if !*yes && !confirm(&format!("Delete SSH public key {id}?"))? {
                eprintln!("Aborted.");
                return Ok(());
            }
            ctx.client
                .raw(Method::DELETE, &format!("users/ssh-keys/{id}"), None)
                .await?;
            if cli.json || cli.template.is_some() {
                show(cli, &json!({"id": id, "deleted": true}));
            } else {
                output::line!("Deleted SSH public key {id}.");
            }
        }
    }
    Ok(())
}
