//! Command entry points and presentation for read-only collaboration handoffs.
use std::path::Path;
use std::time::SystemTime;

use serde_json::{json, Value};

use crate::batch::observe::records::{self, Directory};
use crate::batch::scope::{self, IntegrationScope};
use crate::batch::{compact, evaluate, handoff, observe, platform, snapshot};
use crate::cli::{Cli, CollabBatchOutput, CollabBatchStage, CollabResumeArgs, CollabVerifyArgs};
use crate::error::{AppError, EXIT_GENERAL};
use crate::output;

mod discovery;

pub(super) use discovery::valid_id;

pub(super) async fn resume(
    args: &CollabResumeArgs,
    session_file: Option<&Path>,
    cli: &Cli,
) -> Result<(), AppError> {
    validate_session_flag(session_file)?;
    if let Some(dir) = &args.batch {
        if args
            .for_group
            .as_deref()
            .is_some_and(|id| !discovery::valid_id(id))
        {
            return Err(AppError::Usage(
                "--for-group needs a nonempty batch group ID".into(),
            ));
        }
        return run_batch(
            "resume",
            dir,
            args.stage,
            &args.selected_items,
            &args.options,
            args.compact.then_some(compact::ResumeOptions {
                group: args.for_group.as_deref(),
                cursor: args.cursor.as_deref(),
                ironforge: args.ironforge,
                since: args.since.as_deref(),
            }),
            cli,
        )
        .await;
    }
    if args.stage.is_some() || !args.selected_items.is_empty() {
        return Err(AppError::Usage("--stage and --item require --batch".into()));
    }
    let source = match (&args.group, &args.task) {
        (Some(group), None) => discovery::Source::Group(group),
        (None, Some(task)) => discovery::Source::Task(task),
        _ => return Err(AppError::Usage("choose --batch, --group or --task".into())),
    };
    let report = discovery::read(source, cli, args.options.offline, &timestamp()?).await?;
    show(report, args.options.summary);
    Ok(())
}

pub(super) async fn verify(
    args: &CollabVerifyArgs,
    session_file: Option<&Path>,
    cli: &Cli,
) -> Result<(), AppError> {
    validate_session_flag(session_file)?;
    run_batch(
        "verify",
        &args.batch,
        args.stage,
        &args.selected_items,
        &args.options,
        None,
        cli,
    )
    .await
}

fn validate_session_flag(session_file: Option<&Path>) -> Result<(), AppError> {
    if session_file.is_some() {
        return Err(AppError::Usage(
            "--session-file is unavailable for collab resume and verify".into(),
        ));
    }
    Ok(())
}

async fn run_batch(
    command: &str,
    dir: &Path,
    stage: Option<CollabBatchStage>,
    items: &[String],
    options: &CollabBatchOutput,
    compact_options: Option<compact::ResumeOptions<'_>>,
    cli: &Cli,
) -> Result<(), AppError> {
    if cli.repo.is_some() {
        return Err(AppError::Usage(
            "--repo/-R is available for --group and --task discovery only".into(),
        ));
    }
    if items.iter().any(|item| !discovery::valid_id(item)) {
        return Err(AppError::Usage(
            "--item needs a nonempty batch item ID".into(),
        ));
    }
    let prior = compact_options
        .as_ref()
        .and_then(|args| args.since)
        .map(snapshot::Document::read)
        .transpose()?;
    let observed_at = timestamp()?;
    let stage = stage.unwrap_or_default().name();
    let group = compact_options.as_ref().and_then(|args| args.group);
    // A group handoff or saved comparison uses local Git. Its platform
    // source has separate bindings and must be requested explicitly.
    let snapshot_view = group.is_some() || prior.is_some();
    let offline = options.offline
        || snapshot_view && compact_options.as_ref().is_some_and(|args| !args.ironforge);
    let collect = || {
        let result =
            observe::collect_with_scope(dir, offline || snapshot_view, stage, items, group);
        match result {
            Err(AppError::NotFound(_))
                if group
                    .zip(prior.as_ref())
                    .is_some_and(|(group, prior)| prior.contains_group(group)) =>
            {
                let directory =
                    Directory::open(dir).map_err(|error| error.input("batch directory"))?;
                let (batch, bytes) = records::manifest(&directory)?;
                if batch
                    .items
                    .iter()
                    .any(|item| Some(item.group.as_str()) == group)
                {
                    // The group reappeared during observation. Resolve it against the new manifest.
                    return observe::collect_with_scope(dir, true, stage, items, group)
                        .map(|result| (result, false));
                }
                Ok((
                    observe::SelectedSnapshot {
                        manifest_digest: format!(
                            "sha256:{}",
                            crate::batch::run_record::hash(&bytes)
                        ),
                        selected_items: Vec::new(),
                        snapshot: crate::batch::Snapshot {
                            batch,
                            ..Default::default()
                        },
                    },
                    true,
                ))
            }
            result => result.map(|value| (value, false)),
        }
    };
    let (mut observed, mut removed_group) = collect()?;
    for attempt in 0..2 {
        if compact_options.as_ref().is_some_and(|args| args.ironforge) {
            platform::enrich_handoffs(cli, &mut observed.snapshot, group.is_some()).await?;
        } else {
            platform::enrich(cli, &mut observed.snapshot, offline).await?;
        }
        if compact_options.is_none() || compact::current_manifest(dir, &observed.manifest_digest)? {
            break;
        }
        if attempt == 1 {
            return Err(AppError::Usage(
                "COMPACT_OBSERVATION_CHANGED: restart at the first page".into(),
            ));
        }
        (observed, removed_group) = collect()?;
    }
    let manifest_digest = observed.manifest_digest;
    let items = &observed.selected_items;
    let snapshot = observed.snapshot;
    let mut report = if removed_group {
        let mut empty = crate::batch::Snapshot::default();
        empty.batch.batch_id.clone_from(&snapshot.batch.batch_id);
        empty.batch.revision = snapshot.batch.revision;
        let mut report = evaluate::evaluate(&empty, command, stage, &[], &observed_at)?;
        report["scope"]["kind"] = json!("subset");
        report["scope"]["known"] = json!(true);
        report["reasons"] = json!([{"code":"GROUP_ABSENT_FROM_CURRENT_MANIFEST"}]);
        report
    } else {
        evaluate::evaluate(&snapshot, command, stage, items, &observed_at)?
    };
    let integration_scope = IntegrationScope::resolve(&snapshot.batch);
    if !removed_group && stage == "combine" && !integration_scope.resolved() {
        let across_repositories = {
            let mut repositories = list(&report["items"])
                .filter(|item| item["required"] == true)
                .filter_map(|item| item["repo"].as_str());
            let first = repositories.next();
            repositories.any(|repo| Some(repo) != first)
        };
        if items.is_empty() || across_repositories {
            report["verdict"] = json!("blocked");
            report["complete"] = json!(false);
            if let Some(reasons) = report["reasons"].as_array_mut() {
                reasons.push(json!({"code": "INTEGRATION_SCOPE_UNRESOLVED"}));
            }
        }
    }
    report["integration_scope"] = json!(integration_scope);
    let ready = report["verdict"] == "ready" && report["complete"] == true;
    if let Some(args) = compact_options {
        clean_report(&mut report, crate::context::env_pat().as_deref());
        let details = if args.group.is_some() && !removed_group {
            handoff::local_rows(dir, &snapshot, &report)?
        } else {
            Vec::new()
        };
        if !compact::current_manifest(dir, &manifest_digest)? {
            return Err(AppError::Usage(
                "COMPACT_OBSERVATION_CHANGED: restart at the first page".into(),
            ));
        }
        compact::write(&compact::resume(
            &snapshot,
            &report,
            &manifest_digest,
            offline,
            args,
            prior.as_ref(),
            details,
        )?)?;
    } else {
        show(report, options.summary);
    }
    if command == "verify" && !ready {
        return Err(AppError::Exit(EXIT_GENERAL));
    }
    Ok(())
}

fn timestamp() -> Result<String, AppError> {
    observation_time(SystemTime::now())
        .ok_or_else(|| AppError::Other("could not determine the observation time".into()))
}

// A review recorded earlier in this second may itself have subsecond precision.
// Dropping our fractional part would make that acknowledgement look future-dated.
fn observation_time(instant: SystemTime) -> Option<String> {
    let utc = crate::time::format_rfc3339(instant)?;
    let nanos = instant
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()?
        .subsec_nanos();
    Some(format!("{}.{nanos:09}Z", utc.strip_suffix('Z')?))
}

fn show(mut report: Value, text: bool) {
    clean_report(&mut report, crate::context::env_pat().as_deref());
    if text {
        summary(&report);
    } else {
        output::print_json(&report);
    }
}

fn clean_report(value: &mut Value, token: Option<&str>) {
    match value {
        Value::String(text) => {
            *text = ifg_client::sanitize(text);
            text.retain(|ch| !matches!(ch, '\n' | '\t' | '\u{2028}' | '\u{2029}'));
            let path_or_url = text.contains("://")
                || text.starts_with(['/', '\\'])
                || text
                    .as_bytes()
                    .get(1..3)
                    .is_some_and(|suffix| suffix[0] == b':' && matches!(suffix[1], b'/' | b'\\'));
            let pat = text.match_indices("ifp_").any(|(index, _)| {
                text[index + 4..]
                    .bytes()
                    .take_while(u8::is_ascii_hexdigit)
                    .count()
                    >= 64
            });
            if path_or_url || pat || token.is_some_and(|token| text.contains(token)) {
                *value = Value::Null;
            }
        }
        Value::Array(values) => values
            .iter_mut()
            .for_each(|value| clean_report(value, token)),
        // Field names are defined by the report producers.
        Value::Object(fields) => fields
            .values_mut()
            .for_each(|value| clean_report(value, token)),
        _ => {}
    }
}

fn label(value: &Value) -> &str {
    value.as_str().unwrap_or("unknown")
}

fn list(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn reason_labels(value: &Value) -> String {
    let mut seen = std::collections::BTreeSet::new();
    list(value)
        .map(|reason| reason["code"].as_str().unwrap_or("UNKNOWN"))
        .filter(|code| seen.insert(*code))
        .collect::<Vec<_>>()
        .join(", ")
}

fn summary(report: &Value) {
    let scope = &report["scope"];
    let counts = &report["counts"];
    let discovery = scope["kind"] == "discovery";
    let group = report["discovery"]["kind"] == "group";
    if discovery {
        let source = &report["discovery"];
        if group && source["anchor_repo"].is_string() {
            output::line!(
                "Anchor {} · coordination group {} · {}",
                label(&source["anchor_repo"]),
                label(&source["id"]),
                if source["links_complete"] == true {
                    "visible links read"
                } else {
                    "visible link read incomplete"
                }
            );
            let count = |key: &str| {
                source[key]
                    .as_u64()
                    .map_or("unknown".into(), |n| n.to_string())
            };
            output::line!(
                "Visible links {} · unique tasks {} · commit-only links {} · expected total unknown",
                count("visible_link_count"),
                count("unique_task_count"),
                count("commit_only_link_count")
            );
            output::line!("Delivery verdict unknown · local batch unbound");
        } else {
            output::line!(
                "Visible {} {} · scope unknown · {} located",
                label(&source["kind"]),
                label(&source["id"]),
                counts["located"],
            );
        }
    } else {
        output::line!(
            "Batch {} · revision {} · {} · {} scope · {}",
            label(&report["batch_id"]),
            report["revision"],
            label(&report["stage"]),
            label(&scope["kind"]),
            label(&report["verdict"]),
        );
        output::line!(
            "Required {} · located {} · complete {} · ready {} · blocked {} · stale {} · unknown {} · optional {}",
            counts["required"],
            counts["located"],
            counts["complete"],
            counts["ready"],
            counts["blocked"],
            counts["stale"],
            counts["unknown"],
            counts["optional"],
        );
        for line in scope::summary(&report["integration_scope"]) {
            output::line!("{line}");
        }
        let dependencies = list(&scope["added_dependencies"])
            .filter_map(Value::as_str)
            .collect::<Vec<_>>();
        if !dependencies.is_empty() {
            output::line!("Added prerequisites: {}", dependencies.join(", "));
        }
    }
    for key in ["reasons", "warnings"] {
        let labels = reason_labels(&report[key]);
        if !labels.is_empty() {
            output::line!("{key}: {labels}");
        }
    }
    let items = &report["items"];
    if discovery {
        for item in list(items) {
            if item["next_action"] == "inspect_linked_commit" {
                output::line!(
                    "  {} · commit {} · {}",
                    label(&item["repo"]),
                    label(&item["linked_oid"]),
                    label(&item["linked_commit_state"])
                );
                continue;
            }
            let state = item["declared_status"].as_str().unwrap_or("unknown");
            let id = item["task_id"]
                .as_str()
                .unwrap_or_else(|| label(&item["id"]));
            output::line!("  {id} · {} · declared {state}", label(&item["repo"]));
            if item["next_action"] == "read_task_context"
                && item["repo"].is_string()
                && item["task_id"].is_string()
            {
                output::line!(
                    "    Read task details with ifg -R {} collab task view {id}",
                    label(&item["repo"])
                );
            }
            if let Some(owner) = item["owner"].as_str() {
                output::line!("    Owner session: {owner}");
            }
            if let Some(packages) = item["work_packages"].as_array() {
                output::line!("    Visible work packages: {}", packages.len());
            }
            let blocked_by = list(&item["dependencies"]["blocked_by"])
                .filter_map(Value::as_str)
                .collect::<Vec<_>>();
            if !blocked_by.is_empty() {
                output::line!("    Declared blockers: {}", blocked_by.join(", "));
            }
            if let Some(overall) = item["completion"]["default"]["overall"].as_str() {
                output::line!("    Default completion conditions: {overall}");
            }
            if let Some(overall) = item["completion"]["defined"]["overall"].as_str() {
                output::line!("    Custom completion conditions: {overall}");
            }
        }
        if group {
            output::line!("To check the batch, provide the confirmed local directory to ifg collab resume --batch DIR.");
        }
        return;
    }

    for item in list(items).filter(|item| item["verdict"] != "ready") {
        let owner = item["owner"]
            .as_str()
            .or_else(|| item["group"].as_str())
            .unwrap_or("unassigned");
        output::line!(
            "  {} · {} · {} · {}",
            label(&item["id"]),
            label(&item["repo"]),
            label(&item["verdict"]),
            owner,
        );
        let reasons = reason_labels(&item["reasons"]);
        if !reasons.is_empty() {
            output::line!("    {reasons}");
        }
        let prerequisites = list(&item["reasons"])
            .filter_map(|reason| reason["item"].as_str())
            .collect::<Vec<_>>();
        if !prerequisites.is_empty() {
            output::line!("    Waiting on: {}", prerequisites.join(", "));
        }
        if let Some(action) = item["next_action"].as_str() {
            let instruction = match action {
                "review_push" => "Confirm the selected candidate and remote before delivering it",
                "select_candidate" => "Record or confirm the selected delivery in review.json",
                "await_dependency" => "Review the prerequisite items",
                "recheck_scope" => {
                    "Check evidence against the current candidate and required inputs"
                }
                "review_worktree" => "Check the bound worktree and its outstanding changes",
                "locate_result" => "Find the missing fact or terminal result",
                _ => action,
            };
            output::line!("    Next: {instruction}");
        }
    }
    let ready = list(items)
        .filter(|item| item["verdict"] == "ready")
        .filter_map(|item| item["id"].as_str())
        .collect::<Vec<_>>();
    if !ready.is_empty() {
        output::line!("Ready: {}", ready.join(", "));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_observation_preserves_same_second_review_ordering() {
        let review = crate::time::parse_rfc3339("2026-12-28T18:09:57.460231Z").unwrap();
        let now = review + std::time::Duration::from_nanos(1);
        let actual = crate::time::parse_rfc3339(&observation_time(now).unwrap()).unwrap();
        assert_eq!(actual, now);
        assert!(actual > review);
    }

    #[test]
    fn batch_summary_lists_a_shared_warning_once() {
        let warnings = serde_json::json!([{"code":"CI_NOT_QUERIED","item":"A1"},
                              {"code":"OFFLINE"},{"code":"CI_NOT_QUERIED","item":"A2"}]);
        assert_eq!(reason_labels(&warnings), "CI_NOT_QUERIED, OFFLINE");
        assert_eq!(warnings.as_array().unwrap().len(), 3);
    }
}
