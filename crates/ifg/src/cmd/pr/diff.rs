use glob::{MatchOptions, Pattern};
use serde_json::{json, Value};
use std::io::Write;
use std::process::Stdio;

use crate::cmd::CommandContext;
use crate::context::RepoContext;
use crate::error::AppError;
use crate::output;

pub(super) async fn run(
    ctx: &CommandContext,
    repo: &RepoContext,
    number: i64,
    name_only: bool,
    patch_only: bool,
    exclude: &[String],
) -> Result<(), AppError> {
    let patterns = patterns(exclude)?;
    let raw = ctx
        .client
        .pulls(&repo.owner, &repo.name)
        .diff(number)
        .await?;
    let mut structured = serde_json::from_str::<Value>(&raw)
        .ok()
        .filter(|value| value.get("files_changed").is_some());
    let mut raw = raw;
    if !patterns.is_empty() {
        if let Some(value) = &mut structured {
            filter_structured(value, &patterns)?;
        } else {
            raw = raw_sections(&raw)?
                .into_iter()
                .filter(|(_, paths)| !excluded(&patterns, paths.iter().map(String::as_str)))
                .map(|(section, _)| section)
                .collect();
        }
    }
    if name_only {
        for path in changed_paths(structured.as_ref(), &raw)? {
            output::line!("{}", output::sanitize(&path));
        }
        return Ok(());
    }
    if patch_only {
        let patch = apply_usable_patch(structured.as_ref(), &raw)?;
        if !patterns.is_empty() && !patch.is_empty() {
            validate_patch(&patch)?;
        }
        output::print_bytes(patch.as_bytes());
        return Ok(());
    }
    // The server returns a structured JSON diff; render the patches. Older or
    // proxied deployments may answer with a plain text patch — print those
    // verbatim.
    match structured {
        Some(value) => {
            let stats = &value["stats"];
            output::line!(
                "{} file(s) changed, {} insertion(s), {} deletion(s)",
                stats["files_changed"].as_i64().unwrap_or(0),
                stats["total_additions"].as_i64().unwrap_or(0),
                stats["total_deletions"].as_i64().unwrap_or(0),
            );
            for file in value["files_changed"].as_array().unwrap_or(&Vec::new()) {
                output::line!(
                    "\n{} ({})",
                    file["path"].as_str().unwrap_or("?"),
                    file["status"].as_str().unwrap_or("?")
                );
                if let Some(patch) = file["patch"].as_str() {
                    output::print_diff(patch);
                }
            }
            Ok(())
        }
        None => {
            output::print_diff(&raw);
            Ok(())
        }
    }
}

fn is_binary_patch(patch: &str) -> bool {
    patch
        .lines()
        .any(|line| line == "GIT binary patch" || line.starts_with("Binary files "))
}

/// Build one patch suitable for `git apply`. Anything the server could not
/// give us completely (binary files, omitted/truncated patches) is an error
/// instead of a partial patch that would silently apply only half a change.
fn apply_usable_patch(structured: Option<&Value>, raw: &str) -> Result<String, AppError> {
    let Some(value) = structured else {
        let binary: Vec<String> = raw
            .lines()
            .filter(|line| line.starts_with("Binary files "))
            .map(|line| line.to_string())
            .collect();
        if !binary.is_empty() {
            return Err(AppError::Other(format!(
                "the server returned a plain-text diff containing binary file(s) ({}) that \
                 `git apply` cannot apply; use --name-only or the web view",
                binary.join("; ")
            )));
        }
        return Ok(raw.to_string());
    };
    for flag in ["files_truncated", "truncated", "patch_truncated"] {
        if value[flag].as_bool() == Some(true) {
            return Err(AppError::Other(format!(
                "the server truncated the diff ({flag}); refusing to print a partial patch for git apply"
            )));
        }
    }
    let files = value["files_changed"]
        .as_array()
        .ok_or_else(|| AppError::Other("diff response lacks files_changed".into()))?;
    let mut binary = Vec::new();
    let mut incomplete = Vec::new();
    let mut out = String::new();
    for file in files {
        let path = file["path"].as_str().unwrap_or("?").to_string();
        if file["binary"].as_bool() == Some(true) {
            binary.push(path);
            continue;
        }
        if file["patch_omitted"].as_bool() == Some(true) {
            incomplete.push(path);
            continue;
        }
        match file["patch"].as_str() {
            Some(patch) if is_binary_patch(patch) => binary.push(path),
            Some(patch) if !patch.is_empty() => {
                out.push_str(patch);
                if !patch.ends_with('\n') {
                    out.push('\n');
                }
            }
            _ => incomplete.push(path),
        }
    }
    if !binary.is_empty() {
        return Err(AppError::Other(format!(
            "the diff contains binary file(s) that a text patch cannot apply: {}; \
             use --name-only or check them out with `ifg pr checkout`",
            binary.join(", ")
        )));
    }
    if !incomplete.is_empty() {
        return Err(AppError::Other(format!(
            "the diff has no complete patch for: {}; refusing to print a patch that `git apply` \
             would only partially apply",
            incomplete.join(", ")
        )));
    }
    Ok(out)
}

fn patterns(input: &[String]) -> Result<Vec<Pattern>, AppError> {
    input
        .iter()
        .map(|raw| {
            if raw.is_empty() {
                return Err(AppError::Usage("--exclude requires a nonempty glob".into()));
            }
            Pattern::new(raw)
                .map_err(|err| AppError::Usage(format!("invalid --exclude glob {raw:?}: {err}")))
        })
        .collect()
}

fn excluded<'a>(patterns: &[Pattern], paths: impl IntoIterator<Item = &'a str>) -> bool {
    paths.into_iter().any(|path| {
        patterns.iter().any(|pattern| {
            pattern.matches_with(
                path,
                MatchOptions {
                    require_literal_separator: true,
                    ..MatchOptions::new()
                },
            )
        })
    })
}

fn filter_structured(value: &mut Value, patterns: &[Pattern]) -> Result<(), AppError> {
    if ["files_truncated", "patch_truncated", "truncated"]
        .iter()
        .any(|flag| value[*flag].as_bool() == Some(true))
    {
        return Err(AppError::Other(
            "server truncated the diff; cannot apply --exclude reliably".into(),
        ));
    }
    let files = value["files_changed"]
        .as_array_mut()
        .ok_or_else(bad_paths)?;
    let mut retained = Vec::with_capacity(files.len());
    for file in std::mem::take(files) {
        let path = file["path"].as_str().ok_or_else(bad_paths)?;
        if excluded(patterns, [path]) {
            continue;
        }
        if matches!(file["status"].as_str(), Some("renamed" | "copied"))
            || file["old_path"].is_string()
            || file["previous_filename"].is_string()
        {
            let old = file["old_path"]
                .as_str()
                .or_else(|| file["previous_filename"].as_str())
                .map(str::to_string)
                .or_else(|| {
                    let patch = file["patch"].as_str()?;
                    metadata_path(patch, &["rename from ", "copy from "])
                        .ok()
                        .flatten()
                })
                .ok_or_else(bad_paths)?;
            if excluded(patterns, [old.as_str()]) {
                continue;
            }
        }
        retained.push(file);
    }
    *files = retained;
    value["stats"] = json!({
        "files_changed": files.len(),
        "total_additions": files.iter().map(|file| file["additions"].as_i64().unwrap_or_default()).sum::<i64>(),
        "total_deletions": files.iter().map(|file| file["deletions"].as_i64().unwrap_or_default()).sum::<i64>(),
    });
    Ok(())
}

fn changed_paths(structured: Option<&Value>, raw: &str) -> Result<Vec<String>, AppError> {
    match structured {
        Some(value) => value["files_changed"]
            .as_array()
            .ok_or_else(bad_paths)?
            .iter()
            .map(|file| {
                file["path"]
                    .as_str()
                    .map(str::to_string)
                    .ok_or_else(bad_paths)
            })
            .collect(),
        None => Ok(raw_sections(raw)?
            .into_iter()
            .map(|(_, [_, new])| new)
            .collect()),
    }
}

fn bad_paths() -> AppError {
    AppError::Other("could not identify all paths in the server diff; use the web view".into())
}

fn raw_sections(raw: &str) -> Result<Vec<(&str, [String; 2])>, AppError> {
    let starts = raw
        .match_indices("diff --git ")
        .filter_map(|(pos, _)| (pos == 0 || raw.as_bytes()[pos - 1] == b'\n').then_some(pos))
        .collect::<Vec<_>>();
    if !raw.is_empty() && starts.first() != Some(&0) {
        return Err(bad_paths());
    }
    starts
        .iter()
        .enumerate()
        .map(|(index, start)| {
            let section = &raw[*start..starts.get(index + 1).copied().unwrap_or(raw.len())];
            Ok((section, section_paths(section)?))
        })
        .collect()
}

fn section_paths(section: &str) -> Result<[String; 2], AppError> {
    let old = metadata_path(section, &["rename from ", "copy from "])?;
    let new = metadata_path(section, &["rename to ", "copy to "])?;
    match (old, new) {
        (Some(old), Some(new)) => return Ok([old, new]),
        (None, None) => {}
        _ => return Err(bad_paths()),
    }
    let head = section
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("diff --git "))
        .ok_or_else(bad_paths)?;
    // Git leaves spaces unquoted in many headers. Without rename metadata both
    // sides must name the same path, even for additions and deletions.
    for (split, _) in head.match_indices(' ') {
        let Some(old) = decode_path(&head[..split])
            .ok()
            .and_then(|value| value.strip_prefix("a/").map(str::to_string))
        else {
            continue;
        };
        let Some(new) = decode_path(&head[split + 1..])
            .ok()
            .and_then(|value| value.strip_prefix("b/").map(str::to_string))
        else {
            continue;
        };
        if old == new {
            return Ok([old, new]);
        }
    }
    Err(bad_paths())
}

fn metadata_path(section: &str, prefixes: &[&str]) -> Result<Option<String>, AppError> {
    section
        .lines()
        .take_while(|line| !line.starts_with("@@") && *line != "GIT binary patch")
        .find_map(|line| prefixes.iter().find_map(|prefix| line.strip_prefix(prefix)))
        .map(decode_path)
        .transpose()
}

fn decode_path(value: &str) -> Result<String, AppError> {
    let Some(quoted) = value.strip_prefix('"') else {
        return Ok(value.to_string());
    };
    let bytes = quoted.strip_suffix('"').ok_or_else(bad_paths)?.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut bytes = bytes.iter().copied();
    while let Some(byte) = bytes.next() {
        match byte {
            b'"' => return Err(bad_paths()),
            b'\\' => decoded.push(match bytes.next().ok_or_else(bad_paths)? {
                b'\\' => b'\\',
                b'"' => b'"',
                b'a' => 7,
                b'b' => 8,
                b't' => b'\t',
                b'n' => b'\n',
                b'v' => 11,
                b'f' => 12,
                b'r' => b'\r',
                first @ b'0'..=b'3' => {
                    let digit = |digit| match digit {
                        Some(byte @ b'0'..=b'7') => Ok(byte - b'0'),
                        _ => Err(bad_paths()),
                    };
                    (first - b'0') * 64 + digit(bytes.next())? * 8 + digit(bytes.next())?
                }
                _ => return Err(bad_paths()),
            }),
            _ => decoded.push(byte),
        }
    }
    String::from_utf8(decoded).map_err(|_| bad_paths())
}

fn validate_patch(patch: &str) -> Result<(), AppError> {
    // The parser only computes stats. It never checks out or applies changes.
    let mut git = crate::git::command()
        .args(["apply", "--numstat"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| AppError::Io(format!("could not validate Git patch: {e}")))?;
    let written = git
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(patch.as_bytes());
    let status = git.wait().map_err(|e| AppError::Io(e.to_string()))?;
    if written.is_err() || !status.success() {
        return Err(AppError::Other(
            "server returned an incomplete or invalid patch; refusing to print it for git apply"
                .into(),
        ));
    }
    Ok(())
}
