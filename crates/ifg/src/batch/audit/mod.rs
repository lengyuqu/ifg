//! Trace local records through the existing delivery evaluator and integration gates.

mod bundle;
mod export;
mod recap;
mod report;

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::path::Path;

use serde_json::{json, Value};

use crate::cli::audit_args::AuditArgs;
use crate::error::{AppError, EXIT_GENERAL};

use super::{evaluate, integration, observe, paging, run_record, Snapshot};

pub(crate) fn run(args: &AuditArgs, explicit_json: bool) -> Result<(), AppError> {
    if args.compact && explicit_json {
        return Err(AppError::Usage(
            "--compact and --json are mutually exclusive".into(),
        ));
    }
    let (output, strict_gap) = if let Some(path) = args.from.as_deref() {
        bundle::verify(path, args.batch.as_deref(), &args.rerun)?
    } else {
        let path = args.batch.as_deref().expect("required by clap");
        let time = integration::audit::observation_time()?;
        let observed = stable(path, &args.item, &time)?;
        let (mut header, rows) = report::project(&observed);
        let strict_gap = header["required_gaps"].as_u64().unwrap_or_default() != 0;
        let output = if let Some(destination) = args.export.as_deref() {
            export::write(destination, &observed, &header, rows)?
        } else if args.compact {
            paging::page(header, "entries", rows, args.cursor.as_deref())?
        } else {
            if args.recap {
                header["recap"] = recap::recap(&rows, path, &observed);
            }
            header["entries"] = json!(rows);
            header
        };
        (output, strict_gap)
    };
    let mut out = io::stdout().lock();
    let error = || AppError::Io("could not write audit report".into());
    serde_json::to_writer(&mut out, &output).map_err(|_| error())?;
    writeln!(out).map_err(|_| error())?;
    out.flush().map_err(|_| error())?;
    if args.strict && strict_gap {
        return Err(AppError::Exit(EXIT_GENERAL));
    }
    Ok(())
}

struct Observation {
    snapshot: Snapshot,
    manifest_digest: String,
    evaluated: Value,
    integration: Vec<Value>,
}

impl Observation {
    fn read(path: &Path, selected: &[String], time: &str) -> Result<Self, AppError> {
        let (snapshot, manifest_digest) =
            observe::collect_for_audit(path, selected).map_err(|error| match error {
                AppError::NotFound(message) if message == "item is absent from batch.json" => {
                    AppError::Usage(message)
                }
                other => other,
            })?;
        let evaluated = evaluate::evaluate(&snapshot, "audit", "combine", selected, time)?;
        let integration = integration::audit::collect(path, &manifest_digest, &evaluated)?;
        Ok(Self {
            snapshot,
            manifest_digest,
            evaluated,
            integration,
        })
    }

    fn item_tokens(&self) -> BTreeMap<&str, String> {
        let mut review: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
        for row in values(&self.snapshot.review["selections"])
            .chain(values(&self.snapshot.review["acknowledgements"]))
        {
            if let Some(id) = row["item_id"].as_str() {
                review.entry(id).or_default().push(row);
            }
        }
        values(&self.evaluated["items"])
            .filter_map(|item| {
                let id = item["id"].as_str()?;
                let facts = self.snapshot.facts.get(id)?;
                // Only compare direct evidence and observations here. The
                // evaluator propagates a changed prerequisite in its graph.
                let data = json!([
                    review.get(id),
                    facts.digest,
                    facts.audit_runs.records,
                    facts.audit_runs.issue,
                    facts.issues,
                    facts.publication_issue,
                    format!("{:?}", facts.worktree),
                    item["own_verdict"],
                    item["local_oid"],
                    item["remote_oid"],
                    item["target_oid"],
                    item["checks"],
                ]);
                Some((id, run_record::hash(data.to_string().as_bytes())))
            })
            .collect()
    }
}

fn stable(path: &Path, selected: &[String], time: &str) -> Result<Observation, AppError> {
    let mut before = Observation::read(path, selected, time)?;
    let mut after = match Observation::read(path, selected, time) {
        Ok(observed) => observed,
        Err(AppError::Usage(_) | AppError::NotFound(_) | AppError::Io(_)) => {
            let items = before
                .item_tokens()
                .into_keys()
                .map(str::to_owned)
                .collect();
            invalidate(&mut before, &items, selected, time)?;
            before.integration = vec![changed_integration(&Value::Null)];
            return Ok(before);
        }
        Err(error) => return Err(error),
    };
    let changed_manifest = before.manifest_digest != after.manifest_digest;
    let changed = changed_items(&before, &after, changed_manifest);
    invalidate(&mut after, &changed, selected, time)?;
    if changed_manifest {
        after.integration = vec![changed_integration(&Value::Null)];
    } else if before.integration != after.integration || !changed.is_empty() {
        let changed_repos: BTreeSet<_> = after
            .snapshot
            .batch
            .items
            .iter()
            .filter(|item| changed.contains(&item.id))
            .map(|item| item.repo.as_str())
            .collect();
        let mut rows = after
            .integration
            .iter()
            .filter(|row| {
                before.integration.contains(row)
                    && !row["repo"]
                        .as_str()
                        .is_some_and(|repo| changed_repos.contains(repo))
            })
            .cloned()
            .collect::<Vec<_>>();
        let unstable = before
            .integration
            .iter()
            .chain(&after.integration)
            .filter(|row| !rows.contains(row))
            .map(|row| row["repo"].as_str())
            .collect::<BTreeSet<_>>();
        for repo in unstable {
            rows.push(changed_integration(&json!(repo)));
        }
        after.integration = rows;
    }
    Ok(after)
}

fn invalidate(
    after: &mut Observation,
    changed: &BTreeSet<String>,
    selected: &[String],
    time: &str,
) -> Result<(), AppError> {
    for id in changed {
        let facts = after.snapshot.facts.get_mut(id).expect("observed item");
        // Clear evidence that was read from different states before asking
        // the authoritative evaluator for the affected dependency verdicts.
        facts.delivery = Value::Null;
        facts.digest = None;
        facts.run_evidence.clear();
        facts.audit_runs = Default::default();
        facts.local_oid = None;
        facts.remote_oid = None;
        facts.target_oid = None;
        facts.relation = super::Relation::Unavailable;
        facts.issues.retain(|issue| !issue.starts_with("DELIVERY_"));
        facts.issues.push("OBSERVATION_CHANGED".into());
    }
    if !changed.is_empty() {
        after.evaluated = evaluate::evaluate(&after.snapshot, "audit", "combine", selected, time)?;
    }
    Ok(())
}

fn changed_items(
    before: &Observation,
    after: &Observation,
    manifest_changed: bool,
) -> BTreeSet<String> {
    let before = before.item_tokens();
    after
        .item_tokens()
        .into_iter()
        .filter(|(id, token)| manifest_changed || before.get(id) != Some(token))
        .map(|(id, _)| id.to_owned())
        .collect()
}

fn changed_integration(repo: &Value) -> Value {
    json!({
        "kind":"integration", "repo":repo, "stage":"integration", "reason":"OBSERVATION_CHANGED",
        "required":true, "verdict":"unknown",
    })
}

fn values(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}
