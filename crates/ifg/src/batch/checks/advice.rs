use std::path::Path;

use serde_json::{json, Value};

use super::{changes, impact, policy, Context, Sealed, Selection};

/// Compare current inputs against an original using the check executor's own
/// checkout identity, path inventory, definition and environment fingerprint.
pub(in crate::batch) fn inputs(
    path: &Path,
    item: &str,
    check: &str,
    run_id: Option<&str>,
    run_digest: Option<&str>,
    recorded_candidate: Option<&str>,
) -> Value {
    let (mut changed, mut unknown) = (Vec::new(), Vec::new());
    let mut selection_label = None;
    let mut impact_report = Value::Null;
    let mut observed_at = None;
    let mut current_inputs = Value::Null;
    let mut candidate_paths = Vec::new();
    let mut original_inputs = Value::Null;
    let mut compare = || -> Result<(), &'static str> {
        let ctx = Context::load(path, item).map_err(|_| "CHECK_CONTEXT_UNAVAILABLE")?;
        let check = policy(&ctx.batch, check).ok_or("CHECK_POLICY_UNAVAILABLE")?;
        let selection = Selection::for_check(check).map_err(|_| "CHECK_SELECTION_UNSUPPORTED")?;
        selection_label = Some(selection.label());
        let checkout = ctx.binding().map_err(|_| "WORKTREE_UNAVAILABLE")?;
        let repo = ctx.repo();
        let facts = checkout
            .facts(repo)
            .map_err(|_| "CHANGE_FACTS_UNAVAILABLE")?;
        if !facts.complete {
            return Err("CHANGE_FACTS_UNAVAILABLE");
        }
        let mut paths = facts.paths.clone();
        candidate_paths = facts.paths.clone();
        let current = checkout.snapshot(repo, &facts, selection);
        if let Ok(snapshot) = &current {
            current_inputs = json!({
                "candidate_oid":snapshot.head,"tree_oid":snapshot.tree_oid,"base_oid":snapshot.base_oid,
                "target_oid":snapshot.target_oid,"dirty":snapshot.dirty,"checkout_digest":snapshot.checkout_digest,
                "environment_digest":snapshot.environment_digest,"paths_digest":snapshot.changes_digest,
                "definition_digest":selection.definition(),
                "platform":format!("{}/{}", std::env::consts::OS, std::env::consts::ARCH),
            });
        }
        let comparison = run_id
            .zip(run_digest)
            .map(|(id, expected)| original(&ctx, id, expected))
            .transpose();
        // A selected delivery can still identify the candidate when the original
        // result cannot be loaded. Its OID is only used to compute the path delta.
        let candidate = match &comparison {
            Ok(Some(original)) => Some(original.result.snapshot.head.as_str()),
            _ => recorded_candidate.filter(|oid| crate::batch::observe::records::full_oid(oid)),
        };
        if let Some(candidate) = candidate {
            if facts.head != candidate || facts.dirty {
                match changes::collect(&checkout.path, candidate) {
                    Ok(delta) if delta.complete && delta.head == facts.head => paths = delta.paths,
                    _ => unknown.push("CHANGED_PATHS_UNAVAILABLE"),
                }
            } else {
                paths.clear();
            }
        }
        impact_report = impact::report(&ctx.batch, ctx.item(), &paths);
        let Some(original) = comparison? else {
            return Err("CONTROLLED_CHECK_ORIGINAL_UNAVAILABLE");
        };
        let run = original.result;
        observed_at = Some(run.observed_at.clone());
        original_inputs = json!({
            "candidate_oid":run.snapshot.head,"tree_oid":run.snapshot.tree_oid,"base_oid":run.snapshot.base_oid,
            "target_oid":run.snapshot.target_oid,"definition_digest":run.definition_digest,
            "environment_digest":run.snapshot.environment_digest,"paths_digest":run.snapshot.changes_digest,
            "complete_suite":run.eligible && run.case.is_none() && !run.snapshot.dirty,
        });
        if run.definition_digest != selection.definition() || run.selection != selection.label() {
            changed.push("check_definition");
        }
        if !run.eligible || run.case.is_some() || run.snapshot.dirty {
            return Err("ORIGINAL_COVERAGE_UNCONFIRMED");
        }
        if checkout.identity != run.snapshot.checkout_digest {
            changed.push("worktree_binding");
        }
        if facts.head != run.snapshot.head {
            changed.push("candidate");
        }
        if facts.dirty {
            changed.push("worktree");
        }
        let compare_lock = selection != Selection::Docs;
        let lock_path = String::from("Cargo.lock");
        let mut lock_differs = compare_lock && paths.contains(&lock_path);
        if compare_lock && !lock_differs && facts.head != run.snapshot.head {
            let lock = |oid: &str| {
                changes::git(&checkout.path, &["show", &format!("{oid}:Cargo.lock")])
                    .ok()
                    .and_then(|output| output.success().ok())
                    .map(|output| super::digest(&output.stdout))
            };
            match lock(&run.snapshot.head).zip(lock(&facts.head)) {
                Some((old, new)) => lock_differs = old != new,
                None => unknown.push("LOCKFILE_IDENTITY_UNAVAILABLE"),
            }
        }
        if lock_differs {
            changed.push("cargo_lock");
        }
        match current {
            Ok(current) => {
                let old = run.snapshot;
                if current.tree_oid != old.tree_oid {
                    changed.push("tree");
                }
                if current.base_oid != old.base_oid {
                    changed.push("manifest_base");
                }
                match current.target_oid.zip(old.target_oid) {
                    Some((current, old)) if current != old => changed.push("target"),
                    Some(_) => {}
                    None => unknown.push("TARGET_IDENTITY_UNAVAILABLE"),
                }
                if current.environment_digest != old.environment_digest {
                    changed.push("execution_environment");
                }
                if current.changes_digest != old.changes_digest {
                    changed.push("changed_paths");
                }
            }
            Err(_) => return Err("CURRENT_CHECK_INPUTS_UNAVAILABLE"),
        }
        ctx.current().map_err(|_| "BATCH_CHANGED")?;
        Ok(())
    };
    if let Err(reason) = compare() {
        unknown.push(reason);
    }
    json!({
        "execution_policy":"batch_check", "selection":selection_label,
        "changed_inputs":changed, "unknown_conditions":unknown,
        "path_impact":impact_report, "run_observed_at":observed_at,
        "current_inputs":current_inputs,"original_inputs":original_inputs,"candidate_paths":candidate_paths,
    })
}

fn original(ctx: &Context, id: &str, digest: &str) -> Result<Sealed, &'static str> {
    use crate::batch::observe::records::RecordError;

    if !super::record_id(id) {
        return Err("CHECK_ORIGINAL_INVALID");
    }
    let (record, _) = ctx
        .directory
        .read(&["p1", "runs", id, "result.json"])
        .map_err(|error| match error {
            RecordError::Missing => "CHECK_ORIGINAL_MISSING",
            RecordError::Invalid => "CHECK_ORIGINAL_INVALID",
            RecordError::Unavailable => "CHECK_ORIGINAL_UNAVAILABLE",
        })?;
    if record["result"]["batch_id"] == ctx.batch.batch_id
        && record["result"]["repo"] == ctx.item().repo
        && record["result"]["branch"] == ctx.item().branch
        && record["record_digest"] == digest
    {
        let old_manifest = record["result"]["manifest_digest"].as_str();
        let old_revision = record["result"]["revision"].as_u64();
        if old_manifest != Some(&ctx.manifest_digest) || old_revision != Some(ctx.batch.revision) {
            // Verify the original seal against its declared revision so corrupt or
            // substituted inputs do not masquerade as revision drift.
            let mut old = ctx.batch.clone();
            let (Some(manifest), Some(revision)) = (old_manifest, old_revision) else {
                return Err("CHECK_ORIGINAL_INVALID");
            };
            old.revision = revision;
            let _ = Sealed::validate(record.clone(), id, &old, manifest)
                .map_err(|_| "CHECK_ORIGINAL_INVALID")?;
            return Err("CHECK_POLICY_OR_MANIFEST_CHANGED");
        }
    }
    let original = Sealed::validate(record, id, &ctx.batch, &ctx.manifest_digest)
        .map_err(|_| "CHECK_ORIGINAL_INVALID")?;
    if original.record_digest != digest
        || original.result.repo != ctx.item().repo
        || original.result.branch != ctx.item().branch
    {
        return Err("CHECK_ORIGINAL_SCOPE_MISMATCH");
    }
    Ok(original)
}
