//! Focused local checks and P0-compatible handoff records.

mod advice;
pub(super) use advice::inputs as advice_inputs;
pub(super) mod execute;
pub(super) mod impact;
pub(super) mod review;
pub(super) mod storage;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::cli::checks_args::{CheckArgs, Commands, SubmitArgs};
use crate::error::AppError;

use super::changes::{self, Changes};
use super::observe::git::authorized_transport;
use super::observe::records::{self, Directory, Local, RecordError};
use super::{Batch, Check, Item, Repo};
use execute::ResultFacts;
use impact::Selection;
use storage::Writer;

const LOCK: &str = ".ifg-p1.lock";
const RUN_SCHEMA: &str = "ifg.collab.run/1";
const MAX_RUNS: usize = 256;

impl Commands {
    pub fn run(&self, _no_input: bool) -> Result<(), AppError> {
        match self {
            Self::Check(args) => check(args),
            Self::Submit(args) => submit(args),
            Self::Review(args) => review::review(args),
        }
    }
}

fn usage(reason: &str) -> AppError {
    AppError::Usage(reason.into())
}

fn changed() -> AppError {
    AppError::Other("PLAN_CHANGED: batch, checkout, or record inputs changed; preview again".into())
}

fn digest(bytes: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(bytes))
}

fn json_digest(data: &Value) -> String {
    digest(&serde_json::to_vec(data).expect("serializable JSON"))
}

fn new_id(prefix: &str) -> Result<String, AppError> {
    let mut random = [0u8; 16];
    getrandom::fill(&mut random)
        .map_err(|_| AppError::Other("could not generate a collaboration record ID".into()))?;
    let hex: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!("{prefix}-{hex}"))
}

fn record_id(value: &str) -> bool {
    let stem = value
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    value.len() <= 128
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && !value.ends_with('.')
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        && !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        && !(stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit())
}

fn names(value: Option<&Value>) -> Result<BTreeSet<&str>, AppError> {
    let Some(value) = value else {
        return Ok(BTreeSet::new());
    };
    let Some(list) = value.as_array() else {
        return Err(usage("CHECK_POLICY_INVALID: expected a list of names"));
    };
    let result: Option<BTreeSet<_>> = list.iter().map(Value::as_str).collect();
    result
        .filter(|names| names.len() == list.len() && names.iter().all(|name| valid_text(name)))
        .ok_or_else(|| usage("CHECK_POLICY_INVALID: expected distinct non-empty test names"))
}

fn valid_text(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= 4096 && !text.chars().any(char::is_control)
}

fn now() -> Result<String, AppError> {
    let instant = SystemTime::now();
    let utc = crate::time::format_rfc3339(instant)
        .ok_or_else(|| AppError::Other("could not determine the observation time".into()))?;
    let nanos = instant
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|_| AppError::Other("could not determine the observation time".into()))?
        .subsec_nanos();
    Ok(format!("{}.{nanos:09}Z", utc.trim_end_matches('Z')))
}

fn policy<'a>(batch: &'a Batch, id: &str) -> Option<&'a Check> {
    batch.checks.iter().find(|check| check.id == id)
}

struct Context {
    path: PathBuf,
    directory: Directory,
    batch: Batch,
    manifest_digest: String,
    local: Local,
    local_digest: Option<String>,
    item_id: String,
}

impl Context {
    fn load(path: &Path, item: &str) -> Result<Self, AppError> {
        let path = storage::directory(path)?;
        let directory = Directory::open(&path).map_err(|err| err.input("batch directory"))?;
        let (batch, bytes) = records::manifest(&directory)?;
        if batch.items.iter().any(|item| {
            batch
                .items
                .iter()
                .any(|other| item.id != other.id && item.id.eq_ignore_ascii_case(&other.id))
        }) {
            return Err(usage(
                "item IDs must not collide when filenames are case-insensitive",
            ));
        }
        let local_digest =
            optional_record(&directory, &["local.json"])?.map(|(_, bytes)| digest(&bytes));
        let local = Local::load(&directory, &batch)?;
        if optional_record(&directory, &["local.json"])?.map(|(_, bytes)| digest(&bytes))
            != local_digest
        {
            return Err(changed());
        }
        let context = Self {
            path,
            directory,
            batch,
            manifest_digest: digest(&bytes),
            local,
            local_digest,
            item_id: item.into(),
        };
        if !context.batch.items.iter().any(|entry| entry.id == item) {
            return Err(AppError::NotFound("item is absent from batch.json".into()));
        }
        if context.item().disposition.as_deref().unwrap_or("active") != "active" {
            return Err(usage("the delivery item is inactive"));
        }
        Ok(context)
    }

    fn item(&self) -> &Item {
        self.batch
            .items
            .iter()
            .find(|item| item.id == self.item_id)
            .expect("known item")
    }

    fn repo(&self) -> &Repo {
        self.batch
            .repos
            .iter()
            .find(|repo| repo.id == self.item().repo)
            .expect("known repository")
    }

    fn binding(&self) -> Result<Checkout, AppError> {
        let item = self.item();
        let checkout = self.local.worktrees.get(&item.id).ok_or_else(|| {
            AppError::NotFound("WORKTREE_UNBOUND: bind this item in local.json".into())
        })?;
        let binding = self.local.repos.get(&item.repo).ok_or_else(|| {
            AppError::NotFound("REPO_UNBOUND: bind this repository in local.json".into())
        })?;
        let path = storage::directory(checkout)?;
        let root = storage::directory(&binding.root)?;
        if self.path.starts_with(&path) || path.starts_with(&self.path) {
            return Err(usage(
                "batch evidence and worktree must use separate directory trees",
            ));
        }
        let remote = format!("remote.{}.url", binding.remote);
        let configured = git_text(&root, &["config", "--local", "--get-all", &remote])?;
        let actual = git_text(&root, &["remote", "get-url", "--", &binding.remote])?;
        authorized_transport(self.repo(), &actual, true).map_err(usage)?;
        let common =
            changes::git_path(&root, "--git-common-dir").map_err(|_| usage("REPO_UNAVAILABLE"))?;
        if changes::git_path(&root, "--show-toplevel").ok().as_ref() != Some(&root)
            && (root != common
                || git_text(&root, &["rev-parse", "--is-bare-repository"])? != "true")
        {
            return Err(usage(
                "REPO_IDENTITY_MISMATCH: repository binding must be its exact root",
            ));
        }
        if changes::git_path(&path, "--git-common-dir").ok().as_ref() != Some(&common)
            || changes::git_path(&path, "--show-toplevel").ok().as_ref() != Some(&path)
            || git_text(&path, &["symbolic-ref", "--quiet", "HEAD"])?
                != format!("refs/heads/{}", item.branch)
        {
            return Err(usage(
                "WORKTREE_BINDING_MISMATCH: repository or branch differs",
            ));
        }
        let git_dir =
            changes::git_path(&path, "--git-dir").map_err(|_| usage("REPO_UNAVAILABLE"))?;
        let identity = json_digest(&json!([
            path,
            common,
            git_dir,
            item.repo,
            item.branch,
            configured,
            actual
        ]));
        Ok(Checkout { path, identity })
    }

    fn current(&self) -> Result<(), AppError> {
        let current = Self::load(&self.path, &self.item_id)?;
        if current.manifest_digest != self.manifest_digest
            || current.local_digest != self.local_digest
        {
            return Err(changed());
        }
        Ok(())
    }

    fn run_epoch(&self) -> Result<Option<String>, AppError> {
        Ok(
            optional_record(&self.directory, &["p1", "runs", "epoch.json"])?
                .map(|(_, bytes)| digest(&bytes)),
        )
    }

    fn run_record(&self, id: &str) -> Result<Sealed, AppError> {
        if !record_id(id) {
            return Err(usage("invalid run ID"));
        }
        let (record, _) = self
            .directory
            .read(&["p1", "runs", id, "result.json"])
            .map_err(|err| err.input("run result"))?;
        let sealed = Sealed::validate(record, id, &self.batch, &self.manifest_digest)?;
        Ok(sealed)
    }
}

fn optional_record(
    directory: &Directory,
    path: &[&str],
) -> Result<Option<(Value, Vec<u8>)>, AppError> {
    match directory.read(path) {
        Ok(record) => Ok(Some(record)),
        Err(RecordError::Missing) => Ok(None),
        Err(err) => Err(err.input("collaboration record")),
    }
}

fn git_text(path: &Path, args: &[&str]) -> Result<String, AppError> {
    changes::git(path, args)
        .and_then(|output| output.text())
        .ok()
        .filter(|output| valid_text(output))
        .ok_or_else(|| usage("GIT_FACT_UNAVAILABLE: cannot verify the bound checkout"))
}

#[derive(PartialEq, Eq)]
struct Checkout {
    path: PathBuf,
    identity: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    head: String,
    tree_oid: String,
    dirty: bool,
    changes_digest: String,
    base_oid: String,
    target_oid: Option<String>,
    checkout_digest: String,
    environment_digest: String,
}

impl Checkout {
    fn facts(&self, repo: &Repo) -> Result<Changes, AppError> {
        changes::collect(&self.path, &repo.base_oid)
    }

    fn snapshot(
        &self,
        repo: &Repo,
        facts: &Changes,
        selection: Selection,
    ) -> Result<Snapshot, AppError> {
        if !facts.complete || !records::full_oid(&facts.head) {
            return Err(usage(
                "CHANGE_FACTS_INCOMPLETE: cannot verify the selection",
            ));
        }
        let base_is_ancestor = changes::git(
            &self.path,
            &["merge-base", "--is-ancestor", &repo.base_oid, &facts.head],
        )
        .is_ok_and(|result| result.status.success());
        if !base_is_ancestor {
            return Err(usage(
                "CHANGE_BASE_UNRELATED: the candidate must descend from the batch base",
            ));
        }
        let tree = git_text(&self.path, &["rev-parse", "--verify", "HEAD^{tree}"])?;
        if !records::full_oid(&tree)
            || changes::revision(&self.path, "HEAD").as_ref() != Some(&facts.head)
        {
            return Err(changed());
        }
        Ok(Snapshot {
            head: facts.head.clone(),
            tree_oid: tree,
            dirty: facts.dirty,
            changes_digest: json_digest(&json!(facts.paths)),
            base_oid: repo.base_oid.to_ascii_lowercase(),
            target_oid: changes::revision(&self.path, &repo.target_ref),
            checkout_digest: self.identity.clone(),
            environment_digest: execute::fingerprint(&self.path, selection)?,
        })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Run {
    schema: String,
    run_id: String,
    batch_id: String,
    revision: u64,
    manifest_digest: String,
    origin_item: String,
    repo: String,
    branch: String,
    selection: String,
    definition_digest: String,
    observed_at: String,
    snapshot: Snapshot,
    result: ResultFacts,
    document_paths: Vec<String>,
    case: Option<String>,
    supersedes: Vec<String>,
    eligible: bool,
}

impl Run {
    fn digest(&self) -> String {
        json_digest(&json!(self))
    }

    fn belongs(&self, ctx: &Context, snapshot: &Snapshot, selection: Selection) -> bool {
        self.repo == ctx.item().repo
            && self.branch == ctx.item().branch
            && self.snapshot == *snapshot
            && self.selection == selection.label()
            && self.definition_digest == selection.definition()
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Sealed {
    record_digest: String,
    result: Run,
}

impl Sealed {
    fn validate(value: Value, id: &str, batch: &Batch, manifest: &str) -> Result<Self, AppError> {
        let sealed = Self::verify(value, id)?;
        if !sealed.in_scope(batch, manifest) {
            return Err(usage(
                "RUN_RECORD_INVALID: digest or batch identity does not match",
            ));
        }
        Ok(sealed)
    }

    fn verify(value: Value, id: &str) -> Result<Self, AppError> {
        let sealed: Self =
            serde_json::from_value(value).map_err(|_| usage("RUN_RECORD_INVALID"))?;
        if sealed.result.schema != RUN_SCHEMA
            || sealed.result.run_id != id
            || sealed.record_digest != sealed.result.digest()
        {
            return Err(usage(
                "RUN_RECORD_INVALID: digest or batch identity does not match",
            ));
        }
        Ok(sealed)
    }

    fn in_scope(&self, batch: &Batch, manifest: &str) -> bool {
        self.result.batch_id == batch.batch_id
            && self.result.revision == batch.revision
            && self.result.manifest_digest == manifest
    }
}

fn check(args: &CheckArgs) -> Result<(), AppError> {
    let ctx = Context::load(&args.batch, &args.item)?;
    let checkout = match ctx.binding() {
        Ok(checkout) => checkout,
        Err(error) if args.run.is_none() => {
            let mut report = report(&ctx, "check")?;
            report["verdict"] = json!("unknown");
            report["reasons"] = json!([error.to_string()]);
            return show(&report, args.summary);
        }
        Err(error) => return Err(error),
    };
    let facts = checkout.facts(ctx.repo())?;
    let Some(check_id) = args.run.as_deref() else {
        let mut report = report(&ctx, "check")?;
        report["verdict"] = json!(if facts.complete { "ready" } else { "unknown" });
        report["head"] = json!(facts.head);
        report["dirty"] = json!(facts.dirty);
        report["complete"] = json!(facts.complete);
        report["impact"] = impact::report(&ctx.batch, ctx.item(), &facts.paths);
        if !facts.complete {
            report["reasons"] = json!(["CHANGE_FACTS_INCOMPLETE"]);
        }
        return show(&report, args.summary);
    };

    if !facts.complete {
        return Err(usage(
            "CHANGE_FACTS_INCOMPLETE: cannot verify the selection",
        ));
    }
    let trusted = args
        .trust_worktree
        .as_deref()
        .ok_or_else(|| usage("explicit worktree authorization is required"))?;
    if !trusted.is_absolute() || storage::directory(trusted)? != checkout.path {
        return Err(usage(
            "WORKTREE_NOT_TRUSTED: specify the exact bound worktree",
        ));
    }
    let check = policy(&ctx.batch, check_id)
        .filter(|check| ctx.item().required_checks.contains(&check.id))
        .ok_or_else(|| usage("check is not declared for this item"))?;
    let selection = Selection::for_check(check)?;
    let required = names(check.expected.get("required_cases"))?;
    let optional = names(check.expected.get("optional_cases"))?;
    if !required.is_disjoint(&optional) {
        return Err(usage(
            "CHECK_POLICY_INVALID: required and optional cases overlap",
        ));
    }
    if !impact::applies(selection, &ctx.batch, ctx.item(), &facts.paths) {
        return Err(usage(
            "CHECK_NOT_APPLICABLE: documentation check requires a Markdown-only item scope",
        ));
    }
    if args.case.as_deref().is_some_and(|case| {
        selection == Selection::Docs || !valid_text(case) || case.starts_with('-')
    }) {
        return Err(usage(
            "an exact case requires a test selection and a valid test name",
        ));
    }

    let writer = Writer::open(&ctx.path)?;
    let run_id = new_id("run")?;
    let worktree_key = json_digest(&json!(&checkout.path));
    let checkout_lock;
    {
        let _lock = storage::lock_to_seal(&writer, LOCK)?;
        ctx.current()?;
        let p1 = writer.child("p1")?;
        checkout_lock = p1
            .child("worktree-locks")?
            .lock(worktree_key.strip_prefix("sha256:").expect("known digest"))?;
    }
    let facts = checkout.facts(ctx.repo())?;
    if !impact::applies(selection, &ctx.batch, ctx.item(), &facts.paths) {
        return Err(changed());
    }
    let snapshot = checkout.snapshot(ctx.repo(), &facts, selection)?;
    let paths = if selection == Selection::Docs {
        // One Markdown run can cover several explicitly scoped items.
        facts
            .paths
            .iter()
            .filter(|path| impact::is_docs(path))
            .map(String::as_str)
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let mut replaced = Vec::new();
    for id in args.supersedes.iter().collect::<BTreeSet<_>>() {
        let old = ctx.run_record(id)?;
        if !old.result.belongs(&ctx, &snapshot, selection)
            || !old.result.eligible
            || old.result.case.is_some()
            || policy_outcome(check, &old.result.result)? != "failed"
            || old.result.document_paths != paths
        {
            return Err(usage(
                "RETRY_SCOPE_MISMATCH: redo the original selection on the same candidate",
            ));
        }
        replaced.push(old.result);
    }
    {
        let _lock = storage::lock_to_seal(&writer, LOCK)?;
        ctx.current()?;
        writer.child("p1")?.child("runs")?.child(&run_id)?.save(
            "intent.json",
            &json!({
                "schema": "ifg.collab.run-intent/1", "run_id": run_id,
                "batch_id": ctx.batch.batch_id, "revision": ctx.batch.revision,
                "manifest_digest": ctx.manifest_digest, "item_id": ctx.item_id,
                "selection": selection.label(), "candidate_oid": snapshot.head,
                "snapshot": snapshot, "case": args.case,
                "observed_at": now()?,
            }),
            false,
        )?;
    }
    let mut result = execute::run(
        &checkout.path,
        &snapshot.base_oid,
        &snapshot.head,
        &paths,
        selection,
        args.case.as_deref(),
    );
    let mut eligible = args.case.is_none() && !snapshot.dirty;
    if snapshot.dirty {
        result.reasons.push("EVIDENCE_WORKTREE_DIRTY".into());
    }
    if args.case.is_some() {
        result.reasons.push("NARROW_DEVELOPMENT_RUN".into());
    }
    let after_snapshot = after_run(&ctx, &checkout, selection);
    let inputs_stable = after_snapshot.as_ref() == Some(&snapshot);
    match after_snapshot {
        Some(_) if inputs_stable => {}
        Some(after_snapshot) => {
            eligible = false;
            if snapshot.head != after_snapshot.head || snapshot.tree_oid != after_snapshot.tree_oid
            {
                result.reasons.push("CHECK_HEAD_CHANGED".into());
            }
            if snapshot.dirty != after_snapshot.dirty
                || snapshot.changes_digest != after_snapshot.changes_digest
            {
                result.reasons.push("CHECK_WORKTREE_CHANGED".into());
            }
            if snapshot.environment_digest != after_snapshot.environment_digest {
                result.reasons.push("CHECK_ENVIRONMENT_CHANGED".into());
            }
            if snapshot.target_oid != after_snapshot.target_oid {
                result.reasons.push("CHECK_TARGET_CHANGED".into());
            }
        }
        None => {
            eligible = false;
            result.reasons.push("CHECK_INPUTS_UNVERIFIED".into());
        }
    }
    if result.outcome == "passed" && args.case.is_none() && !result_policy(check, &result)? {
        result.outcome = "failed".into();
        result.reasons.push("CHECK_COVERAGE_INCOMPLETE".into());
    }
    let supersedes: Vec<_> = replaced
        .iter()
        .filter(|old| result.outcome == "passed" && covers(&result, &old.result))
        .map(|old| old.run_id.clone())
        .collect();
    if supersedes.len() != replaced.len() {
        result.reasons.push("RETRY_SCOPE_INCOMPLETE".into());
    }
    let run = Run {
        schema: RUN_SCHEMA.into(),
        run_id: run_id.clone(),
        batch_id: ctx.batch.batch_id.clone(),
        revision: ctx.batch.revision,
        manifest_digest: ctx.manifest_digest.clone(),
        origin_item: ctx.item_id.clone(),
        repo: ctx.item().repo.clone(),
        branch: ctx.item().branch.clone(),
        selection: selection.label(),
        definition_digest: selection.definition(),
        observed_at: now()?,
        snapshot,
        result,
        document_paths: paths.iter().map(|path| (*path).to_owned()).collect(),
        case: args.case.clone(),
        supersedes,
        eligible,
    };
    let sealed = Sealed {
        record_digest: run.digest(),
        result: run,
    };
    {
        let _lock = storage::lock_to_seal(&writer, LOCK)?;
        let runs = writer.child("p1")?.child("runs")?;
        runs.save("epoch.json", &json!({"sealed_run": run_id}), true)?;
        runs.child(&run_id)?
            .save("result.json", &json!(sealed), false)?;
    }
    drop(checkout_lock);
    let mut report = report(&ctx, "check")?;
    report["verdict"] = json!(if !sealed.result.eligible {
        "stale"
    } else {
        match sealed.result.result.outcome.as_str() {
            "passed" => "ready",
            "failed" => "blocked",
            _ => "unknown",
        }
    });
    report["run_id"] = json!(run_id);
    report["run"] = json!(sealed);
    report["writes_performed"] = json!(true);
    show(&report, args.summary)?;
    if sealed.result.result.outcome != "passed" || !inputs_stable {
        return Err(AppError::Exit(1));
    }
    Ok(())
}

fn after_run(ctx: &Context, checkout: &Checkout, selection: Selection) -> Option<Snapshot> {
    if ctx.current().is_err() || ctx.binding().ok().as_ref() != Some(checkout) {
        return None;
    }
    checkout
        .facts(ctx.repo())
        .ok()
        .and_then(|facts| checkout.snapshot(ctx.repo(), &facts, selection).ok())
}

fn result_policy(check: &Check, result: &ResultFacts) -> Result<bool, AppError> {
    let required = names(check.expected.get("required_cases"))?;
    let optional = names(check.expected.get("optional_cases"))?;
    Ok(match result.counts.as_ref() {
        Some(counts) => {
            required.is_disjoint(&optional)
                && counts.passed > 0
                && counts.failed == 0
                && counts.filtered == 0
                && required
                    .iter()
                    .all(|name| counts.covered_cases.contains(*name))
                && counts
                    .skipped_cases
                    .iter()
                    .all(|name| optional.contains(name.as_str()))
        }
        None => {
            check.kind == "docs"
                && required.is_empty()
                && optional.is_empty()
                && result.steps.len() == 2
                && result.steps.values().all(|step| *step)
        }
    } && result.exit_code == Some(0))
}

fn policy_outcome<'a>(check: &Check, result: &'a ResultFacts) -> Result<&'a str, AppError> {
    if result.execution_outcome == "passed" && !result_policy(check, result)? {
        return Ok("failed");
    }
    Ok(&result.execution_outcome)
}

fn covers(new: &ResultFacts, old: &ResultFacts) -> bool {
    match &old.counts {
        Some(previous) => new.counts.as_ref().is_some_and(|current| {
            current.passed >= previous.passed.saturating_add(previous.failed)
                && previous
                    .ran()
                    .iter()
                    .all(|name| current.covered_cases.contains(*name))
        }),
        None => {
            old.steps.contains_key("git_diff_check")
                || old.steps.get("no_test_transcript") == Some(&true)
        }
    }
}

fn report(ctx: &Context, command: &str) -> Result<Value, AppError> {
    Ok(json!({
        "schema": format!("ifg.collab.{command}/1"), "command": command,
        "batch_id": ctx.batch.batch_id, "revision": ctx.batch.revision,
        "manifest_digest": ctx.manifest_digest, "item_id": ctx.item_id,
        "source": "local", "observed_at": now()?, "writes_performed": false,
    }))
}

// JSON strings keep newlines and terminal controls out of the human report.
fn print_paths(label: &str, paths: &Value) {
    if let Some(paths) = paths.as_array() {
        for path in paths.iter().take(3) {
            println!("    {label} · {path}");
        }
        if paths.len() > 3 {
            println!("    {} more paths in JSON", paths.len() - 3);
        }
    }
}

fn show(report: &Value, summary: bool) -> Result<(), AppError> {
    if summary {
        println!(
            "Batch {} / item {} · {} · {}",
            report["batch_id"].as_str().unwrap_or_default(),
            report["item_id"].as_str().unwrap_or_default(),
            report["command"].as_str().unwrap_or_default(),
            report["verdict"].as_str().unwrap_or("unknown"),
        );
        if let Some(suggestions) = report["impact"]["suggestions"].as_array() {
            for row in suggestions {
                println!("  {}", row["selection"].as_str().unwrap_or_default());
                if let Some(rules) = row["rules"].as_object() {
                    for (rule, paths) in rules {
                        print_paths(rule, paths);
                    }
                }
            }
            print_paths(
                "Review unmapped changes",
                &report["impact"]["uncovered_paths"],
            );
        }
        if let Some(counts) = report["run"]["result"]["result"]["counts"].as_object() {
            println!(
                "  Passed {} · failed {} · skipped {} · filtered {}",
                counts["passed"], counts["failed"], counts["skipped"], counts["filtered"],
            );
        }
        for field in ["evidence", "eligible_evidence"] {
            for row in report[field].as_array().into_iter().flatten() {
                println!(
                    "  {} · {} · {}",
                    row["check_id"].as_str().unwrap_or_default(),
                    row["outcome"].as_str().unwrap_or_default(),
                    row["id"].as_str().unwrap_or_default(),
                );
            }
        }
        for (label, value) in [
            ("Run", &report["run"]["result"]["run_id"]),
            ("Attempt", &report["attempt_id"]),
            ("Delivery digest", &report["delivery_digest"]),
            ("Review digest", &report["review_digest"]),
        ] {
            if let Some(value) = value.as_str() {
                println!("{label} {value}");
            }
        }
        for reasons in [
            &report["reasons"],
            &report["impact"]["reasons"],
            &report["run"]["result"]["result"]["reasons"],
        ] {
            for reason in reasons
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                println!("  {reason}");
            }
        }
    } else {
        crate::output::print_json(report);
    }
    Ok(())
}

fn submit(args: &SubmitArgs) -> Result<(), AppError> {
    review::submit(args)
}

/// The recap reads results outside the currently selected attempt too.
/// Reuse the check seal and identity checks without opening a checkout.
pub(super) fn verify_record(value: &Value, id: &str) -> bool {
    record_id(id) && Sealed::verify(value.clone(), id).is_ok()
}
