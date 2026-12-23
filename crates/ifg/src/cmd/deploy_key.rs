//! Repository deploy keys (`ifg repo deploy-key …`).
//!
//! Deploy keys are repository-scoped SSH public keys managed by repository
//! administrators. They are not account SSH keys (`ifg ssh-key`): the server
//! stores them separately and rejects a key that is already registered as
//! either. New keys default to read-only; `--allow-write` must be explicit.
//!
//! Key material is read from a file or stdin, validated locally, and never
//! echoed in an error message. Private keys, empty input, multiple keys and
//! mixed input are refused before any request is made.

use ifg_client::{path_segment, Method};
use serde_json::{json, Value};

use super::{confirm, read_input, show, CommandContext};
use crate::cli::{Cli, RepoDeployKeyCommand};
use crate::context::RepoContext;
use crate::error::AppError;
use crate::output;

/// Key types the server's OpenSSH fingerprint parser accepts.
const KEY_TYPES: &[&str] = &[
    "ssh-ed25519",
    "ssh-rsa",
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "sk-ssh-ed25519@openssh.com",
    "sk-ecdsa-sha2-nistp256@openssh.com",
];

pub async fn run(
    ctx: &CommandContext,
    cli: &Cli,
    repo: &RepoContext,
    command: &RepoDeployKeyCommand,
) -> Result<(), AppError> {
    let base = format!(
        "repos/{}/{}",
        path_segment(&repo.owner),
        path_segment(&repo.name)
    );
    match command {
        RepoDeployKeyCommand::List => {
            let keys: Vec<Value> = ctx
                .client
                .send(Method::GET, &format!("{base}/keys"), None)
                .await?;
            if cli.structured() {
                show(cli, &Value::Array(keys));
                return Ok(());
            }
            if keys.is_empty() {
                output::line!("No deploy keys in {repo}.");
                return Ok(());
            }
            let rows: Vec<Vec<String>> = keys
                .iter()
                .map(|key| {
                    vec![
                        key["id"].to_string(),
                        key["title"].as_str().unwrap_or("").to_string(),
                        key["fingerprint"].as_str().unwrap_or("").to_string(),
                        permission(key).to_string(),
                        last_used(key),
                    ]
                })
                .collect();
            output::print_table(
                &["ID", "TITLE", "FINGERPRINT", "PERMISSION", "LAST USED"],
                &rows,
            );
        }
        RepoDeployKeyCommand::View { id } => {
            let keys: Vec<Value> = ctx
                .client
                .send(Method::GET, &format!("{base}/keys"), None)
                .await?;
            let key = find_key(&keys, *id).ok_or_else(|| {
                AppError::NotFound(format!("deploy key {id} was not found in {repo}"))
            })?;
            if cli.structured() {
                show(cli, key);
                return Ok(());
            }
            let rows = [
                ("ID", key["id"].to_string()),
                ("Title", key["title"].as_str().unwrap_or("").to_string()),
                (
                    "Fingerprint",
                    key["fingerprint"].as_str().unwrap_or("").to_string(),
                ),
                ("Permission", permission(key).to_string()),
                ("Last used", last_used(key)),
                ("Created", output::human_time(key["created_at"].as_str())),
                ("Created by", key["created_by_id"].to_string()),
                (
                    "Public key",
                    key["public_key"].as_str().unwrap_or("").to_string(),
                ),
            ]
            .into_iter()
            .map(|(field, value)| vec![field.to_string(), value])
            .collect::<Vec<_>>();
            output::print_table(&["FIELD", "VALUE"], &rows);
        }
        RepoDeployKeyCommand::Add {
            file,
            title,
            allow_write,
        } => {
            let title = validate_title(title)?;
            let raw = read_input(file, "SSH public key")?;
            let public_key = parse_public_key(&raw)?;
            let body = json!({
                "title": title,
                "public_key": public_key,
                "read_only": !*allow_write,
            });
            let created: Value = ctx
                .client
                .send(Method::POST, &format!("{base}/keys"), Some(&body))
                .await?;
            if cli.structured() {
                show(cli, &created);
                return Ok(());
            }
            output::line!(
                "Added deploy key {} ({}; {}; {}).",
                created["id"],
                output::sanitize(&title),
                created["fingerprint"]
                    .as_str()
                    .unwrap_or("unknown fingerprint"),
                permission(&created)
            );
        }
        RepoDeployKeyCommand::Delete { id, yes } => {
            // Resolve the ID inside this repository before prompting or
            // deleting: an ID from another repository is reported as not found
            // here and never reaches the DELETE request.
            let keys: Vec<Value> = ctx
                .client
                .send(Method::GET, &format!("{base}/keys"), None)
                .await?;
            let key = find_key(&keys, *id).ok_or_else(|| {
                AppError::NotFound(format!("deploy key {id} was not found in {repo}"))
            })?;
            let title = key["title"].as_str().unwrap_or("");
            let fingerprint = key["fingerprint"].as_str().unwrap_or("");
            if !*yes
                && !confirm(&format!(
                    "Delete deploy key {id} ({}, {}) from {repo}?",
                    output::sanitize(title),
                    output::sanitize(fingerprint)
                ))?
            {
                output::line!("Aborted.");
                return Ok(());
            }
            ctx.client
                .raw(Method::DELETE, &format!("{base}/keys/{id}"), None)
                .await?;
            if cli.structured() {
                show(cli, &json!({"id": id, "deleted": true}));
            } else {
                output::line!("Deleted deploy key {id} ({}).", output::sanitize(title));
            }
        }
    }
    Ok(())
}

fn find_key(keys: &[Value], id: i64) -> Option<&Value> {
    keys.iter().find(|key| key["id"].as_i64() == Some(id))
}

fn permission(key: &Value) -> &'static str {
    if key["read_only"].as_bool().unwrap_or(true) {
        "read-only"
    } else {
        "read-write"
    }
}

fn last_used(key: &Value) -> String {
    match key["last_used_at"].as_str() {
        Some(value) => output::human_time(Some(value)),
        None => "never".to_string(),
    }
}

fn validate_title(title: &str) -> Result<String, AppError> {
    let trimmed = title.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 100 || trimmed.chars().any(char::is_control)
    {
        return Err(AppError::Usage(
            "deploy key title must contain 1-100 printable characters".into(),
        ));
    }
    Ok(trimmed.to_string())
}

fn is_supported_key_type(kind: &str) -> bool {
    KEY_TYPES.contains(&kind)
}

fn looks_like_blob(word: &str) -> bool {
    word.len() >= 16
        && word
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '/' | '=' | '-' | '_'))
}

/// Validate and normalize exactly one OpenSSH public key.
///
/// Error messages describe the class of problem and never include any part of
/// the input, so a mistakenly supplied private key or mixed file cannot leak
/// through the terminal, logs or `--json` error objects.
fn parse_public_key(input: &str) -> Result<String, AppError> {
    let text = super::strip_bom(input);
    // Check private key markers first: a private key block also has multiple
    // lines, and "private key material" is the more useful diagnosis for a
    // mixed file that contains both a public and a private key.
    let private_markers = [
        "PRIVATE KEY",
        "BEGIN OPENSSH",
        "BEGIN RSA",
        "BEGIN EC",
        "BEGIN DSA",
        "PuTTY-User-Key-File",
    ];
    if private_markers.iter().any(|marker| text.contains(marker)) {
        return Err(AppError::Usage(
            "private key material is not accepted; provide one OpenSSH public key".into(),
        ));
    }
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.is_empty() {
        return Err(AppError::Usage(
            "public key input is empty; provide one OpenSSH public key".into(),
        ));
    }
    if lines.len() != 1 {
        return Err(AppError::Usage(
            "provide exactly one OpenSSH public key; multiple lines or keys are not accepted"
                .into(),
        ));
    }
    let line = lines[0];
    if line.chars().any(char::is_control) {
        return Err(AppError::Usage(
            "provide one valid OpenSSH public key (control characters are not accepted)".into(),
        ));
    }
    let mut parts = line.split_whitespace();
    let kind = parts.next().unwrap_or_default();
    let blob = parts.next().unwrap_or_default();
    let rest: Vec<&str> = parts.collect();
    if !is_supported_key_type(kind) || !looks_like_blob(blob) {
        return Err(AppError::Usage(
            "provide one valid OpenSSH public key (type, base64 blob and optional comment)".into(),
        ));
    }
    // A comment is free text, but another key type followed by a base64-looking
    // blob on the same line means two keys were pasted together.
    if rest
        .windows(2)
        .any(|pair| is_supported_key_type(pair[0]) && looks_like_blob(pair[1]))
    {
        return Err(AppError::Usage(
            "provide exactly one OpenSSH public key; mixed or multiple keys are not accepted"
                .into(),
        ));
    }
    Ok(line.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAICAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA test@example";

    #[test]
    fn accepts_one_public_key_with_or_without_comment() {
        assert_eq!(parse_public_key(KEY).unwrap(), KEY);
        assert_eq!(parse_public_key(&format!("{KEY}\n")).unwrap(), KEY);
        assert_eq!(
            parse_public_key(
                "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAICAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
            )
            .unwrap(),
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAICAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
        );
    }

    #[test]
    fn rejects_private_empty_multiple_and_mixed_without_echoing() {
        let cases = [
            "",
            "   \n\n",
            "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA\n-----END OPENSSH PRIVATE KEY-----",
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAICAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA a\nssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQC7 b",
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAICAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQC7",
            "not-a-key AAAA",
        ];
        for input in cases {
            let error = parse_public_key(input).unwrap_err().to_string();
            assert!(!error.contains("AAAAC3NzaC1lZDI1NTE5"), "{error}");
            assert!(!error.contains("b3BlbnNzaC1rZXktdjEAAAAA"), "{error}");
            assert!(!error.contains("ssh-rsa"), "{error}");
        }
    }
}
