//! Local specifications, read-only previews, and acknowledged Git worktrees.

mod actions;
pub(super) mod files;
mod git;
mod init;
mod plan;
pub(super) mod publication;

use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::batch::scope::{self, IntegrationScope};
use crate::batch::Batch;
use crate::cli::prepare_args::{Commands, PrepareArgs};
use crate::error::AppError;

use plan::Plan;

impl Commands {
    pub fn run(&self, no_input: bool) -> Result<(), AppError> {
        match self {
            Self::Init(args) => {
                let value = init::run(args, no_input)?;
                if args.summary {
                    println!(
                        "Wrote {} for {} items in {} worktrees.",
                        value["spec"].as_str().unwrap_or_default(),
                        value["items"],
                        value["worktrees"],
                    );
                    for line in scope::summary(&value["integration_scope"]) {
                        println!("{line}");
                    }
                } else {
                    crate::output::print_json(&value);
                }
                Ok(())
            }
            Self::Prepare(args) => prepare(args),
        }
    }
}

fn invalid(message: impl Into<String>) -> AppError {
    AppError::Usage(message.into())
}

fn changed(message: impl std::fmt::Display) -> AppError {
    AppError::Other(format!("PLAN_CHANGED: {message}"))
}

fn json_bytes<T: Serialize>(value: &T) -> Result<Vec<u8>, AppError> {
    serde_json::to_vec_pretty(value).map_err(|_| invalid("could not serialize preparation data"))
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn observed_at() -> String {
    crate::time::format_rfc3339(SystemTime::now()).unwrap_or_default()
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    schema: String,
    batch_id: String,
    revision: u64,
    manifest_digest: String,
    plan_digest: String,
    plan: Value,
    outputs: BTreeMap<PathBuf, String>,
    previous_outputs: BTreeMap<PathBuf, String>,
    previous_plan: Option<String>,
    observed_at: String,
}

struct Prepared {
    plan: Plan,
    value: Value,
    digest: String,
    batch: Batch,
    files: BTreeMap<PathBuf, Vec<u8>>,
}

impl Saved {
    fn read(path: &Path, batch_id: &str) -> Result<Option<Self>, AppError> {
        let Some(value) = files::json_file(path)? else {
            return Ok(None);
        };
        Self::parse(value, batch_id).map(Some)
    }

    fn parse(value: Value, batch_id: &str) -> Result<Self, AppError> {
        let saved: Self =
            serde_json::from_value(value).map_err(|_| invalid("invalid p1/plan.json"))?;
        if saved.schema != "ifg.collab.prepare-plan/1"
            || saved.plan_digest != format!("sha256:{}", digest(&json_bytes(&saved.plan)?))
            || saved.manifest_digest != digest(&json_bytes(&saved.plan["manifest"])?)
            || saved.batch_id != batch_id
            || saved.plan["manifest"]["batch_id"] != batch_id
            || saved.plan["manifest"]["revision"] != saved.revision
        {
            return Err(changed(
                "the persisted plan does not match its batch or digest",
            ));
        }
        Ok(saved)
    }
}

const BRIEF_TOOLS: &str = "\nBefore starting, verify the coordinator-selected ifg executable in this terminal.\nRun `ifg --version`, `ifg collab batch check --help` and `ifg collab resume --help`.\nIf a command is missing, use the coordinator's verified binary path. A version string alone does not establish support.\n";

impl Prepared {
    fn read(spec: &Path, batch: &Path) -> Result<Self, AppError> {
        let value = files::require_json(spec)?;
        let spec =
            serde_json::from_value(value).map_err(|_| invalid("invalid prepare specification"))?;
        let (plan, batch) = Plan::build(spec, batch)?;
        Self::from_plan(plan, batch)
    }

    fn from_plan(plan: Plan, batch: Batch) -> Result<Self, AppError> {
        let value = serde_json::to_value(&plan).map_err(|_| invalid("invalid plan"))?;
        let plan_digest = format!("sha256:{}", digest(&json_bytes(&value)?));
        let mut files = outputs(&plan, &batch)?;
        let saved = Saved::read(&plan.batch.join("p1/plan.json"), &batch.batch_id)?;
        for (name, contents) in &mut files {
            if name.starts_with("p1/briefs")
                && !saved.as_ref().is_some_and(|prior| {
                    prior.plan_digest == plan_digest
                        && prior.outputs.get(name) == Some(&digest(contents))
                })
            {
                contents.extend_from_slice(BRIEF_TOOLS.as_bytes());
            }
        }
        Ok(Self {
            plan,
            value,
            digest: plan_digest,
            batch,
            files,
        })
    }

    fn saved(&self) -> Result<Option<Saved>, AppError> {
        Saved::read(&self.plan.batch.join("p1/plan.json"), &self.batch.batch_id)
    }

    fn validate_files(&self, saved: Option<&Saved>) -> Result<(), AppError> {
        let manifest = digest(&json_bytes(&self.plan.manifest)?);
        if let Some(saved) = saved {
            if saved.revision == self.batch.revision && saved.manifest_digest != manifest {
                return Err(changed("manifest content changed without a new revision"));
            }
            if saved.revision != self.batch.revision
                && self.batch.previous_revision != Some(saved.revision)
            {
                return Err(changed(
                    "manifest must directly follow the prepared revision",
                ));
            }
            if saved.plan_digest != self.digest {
                for (name, hash) in &saved.outputs {
                    let bytes = files::bytes(&self.plan.batch.join(name))?;
                    if !bytes.as_ref().is_some_and(|bytes| digest(bytes) == *hash) {
                        return Err(changed(format!(
                            "finish the previous plan or restore {}",
                            name.display()
                        )));
                    }
                }
            }
        }
        for (name, expected) in &self.files {
            let path = self.plan.batch.join(name);
            files::check_spelling(&path)?;
            if let Some(contents) = files::bytes(&path)? {
                let managed = saved.is_some_and(|saved| {
                    let hash = digest(&contents);
                    saved.outputs.get(name) == Some(&hash)
                        || saved.previous_outputs.get(name) == Some(&hash)
                });
                if contents != *expected && !managed {
                    return Err(invalid(format!(
                        "OUTPUT_ALREADY_EXISTS: {}",
                        path.display()
                    )));
                }
            }
        }
        Ok(())
    }

    fn save(&self, previous: Option<&Saved>, writes: &mut bool) -> Result<(), AppError> {
        if previous.is_some_and(|saved| saved.plan_digest == self.digest) {
            return Ok(());
        }
        let plan = Saved {
            schema: "ifg.collab.prepare-plan/1".into(),
            batch_id: self.batch.batch_id.clone(),
            revision: self.batch.revision,
            manifest_digest: digest(&json_bytes(&self.plan.manifest)?),
            plan_digest: self.digest.clone(),
            plan: self.value.clone(),
            outputs: self
                .files
                .iter()
                .map(|(name, content)| (name.clone(), digest(content)))
                .collect(),
            previous_outputs: previous
                .map(|saved| saved.outputs.clone())
                .unwrap_or_default(),
            previous_plan: previous.map(|saved| saved.plan_digest.clone()),
            observed_at: observed_at(),
        };
        let archive = self.plan.batch.join("p1/plans").join(format!(
            "{}.json",
            self.digest.trim_start_matches("sha256:")
        ));
        let contents = json_bytes(&plan)?;
        *writes = true;
        files::dir(archive.parent().expect("archive parent"), true)?;
        match files::json_file(&archive)? {
            None => files::publish(&archive, &contents, None)?,
            Some(prior) => {
                if prior["plan_digest"] != plan.plan_digest || prior["plan"] != plan.plan {
                    return Err(changed("the archived plan differs from the applied plan"));
                }
            }
        }
        let path = self.plan.batch.join("p1/plan.json");
        let previous = files::bytes(&path)?;
        files::publish(&path, &contents, previous.as_deref())
    }

    fn publish_outputs(&self, writes: &mut bool) -> Result<(), AppError> {
        let saved = self
            .saved()?
            .ok_or_else(|| changed("missing applied plan"))?;
        self.validate_files(Some(&saved))?;
        if saved.plan_digest != self.digest {
            return Err(changed("the persisted plan has changed"));
        }
        let manifest = Path::new("batch.json");
        let records = self
            .files
            .iter()
            .filter(|(name, _)| name.as_path() != manifest)
            .chain(self.files.get_key_value(manifest));
        for (name, content) in records {
            let path = self.plan.batch.join(name);
            let previous = files::bytes(&path)?;
            if previous.as_ref() == Some(content) {
                continue;
            }
            *writes = true;
            files::dir(path.parent().expect("record parent"), true)?;
            files::publish(&path, content, previous.as_deref())?;
        }
        Ok(())
    }

    fn report(&self, apply: bool, writes: bool, failure: Option<&str>) -> Value {
        let worktrees = actions::observations(&self.plan);
        let integration_scope = IntegrationScope::resolve(&self.batch);
        let blocked = !integration_scope.resolved()
            || worktrees
                .iter()
                .any(|row| row["observation"]["state"] == "blocked");
        let verdict = if blocked || failure.is_some() {
            "blocked"
        } else if apply {
            "applied"
        } else {
            "ready"
        };
        let briefs: Vec<_> = self
            .files
            .keys()
            .filter(|name| name.starts_with("p1/briefs"))
            .collect();
        json!({
            "schema": "ifg.collab.batch-prepare/1", "observed_at": observed_at(),
            "batch_id": self.batch.batch_id, "revision": self.batch.revision,
            "platform_binding": self.batch.platform_binding,
            "cli_version": env!("CARGO_PKG_VERSION"),
            "cli_executable": std::env::current_exe().ok(),
            "batch": self.plan.batch, "plan_digest": self.digest,
            "manifest": "batch.json", "local": "local.json", "order": "p1/order.json",
            "items": self.batch.items.len(), "briefs": briefs, "worktrees": worktrees,
            "repositories": self.plan.repos, "integration_scope": integration_scope,
            "source": "local_git", "mode": if apply { "apply" } else { "preview" },
            "verdict": verdict, "writes_performed": writes, "error": failure,
        })
    }
}

fn prepare(args: &PrepareArgs) -> Result<(), AppError> {
    let spec = files::absolute(&args.spec)?;
    let prepared = Prepared::read(&spec, &args.batch)?;
    if let Some(transition) = publication::for_prepare(&prepared)? {
        return finish_publication(args, &spec, transition);
    }
    let saved = prepared.saved()?;
    if let Some(approved) = &args.apply {
        if *approved != prepared.digest {
            return Err(changed("the approved digest differs from the current plan"));
        }
    }
    prepared.validate_files(saved.as_ref())?;
    let preview = prepared.report(false, false, None);
    if args.apply.is_none() {
        print_report(&preview, args.summary);
        return Ok(());
    }
    if preview["verdict"] == "blocked" {
        print_report(&preview, args.summary);
        let problem = if preview["integration_scope"]["kind"] == "unresolved" {
            scope::CONFIRM
        } else {
            "resolve the reported resource conflicts"
        };
        return Err(AppError::Other(format!("PREPARE_BLOCKED: {problem}")));
    }

    let batch = &prepared.plan.batch;
    files::dir(batch, true)?;
    let lock_path = batch.join(".ifg-p1.lock");
    let _lock = files::lock(&lock_path)?;
    let current = Prepared::read(&spec, &args.batch)?;
    if current.digest != prepared.digest {
        return Err(changed(
            "input or target changed before taking the batch lock",
        ));
    }
    if publication::for_prepare(&current)?.is_some() {
        return Err(changed(
            "the publication changed during preparation; preview again",
        ));
    }
    let saved = current.saved()?;
    current.validate_files(saved.as_ref())?;
    let mut writes = false;
    let result = (|| {
        if current.report(false, false, None)["verdict"] == "blocked" {
            return Err(AppError::Other(
                "PREPARE_BLOCKED: resource changed before execution".into(),
            ));
        }
        current.save(saved.as_ref(), &mut writes)?;
        files::dir(&batch.join("p1/actions"), true)?;
        for action in &current.plan.worktrees {
            actions::apply(&current.plan, action, &mut writes)?;
        }
        let after = Prepared::read(&spec, &args.batch)?;
        if after.digest != current.digest {
            return Err(changed("input or target changed during preparation"));
        }
        current.publish_outputs(&mut writes)
    })();
    let error = result.as_ref().err().map(ToString::to_string);
    let report = current.report(true, writes, error.as_deref());
    print_report(&report, args.summary);
    if result.is_ok() && report["verdict"] == "blocked" {
        return Err(AppError::Other(
            "PREPARE_BLOCKED: could not confirm all resulting bindings".into(),
        ));
    }
    result
}

fn finish_publication(
    args: &PrepareArgs,
    spec: &Path,
    transition: publication::Transition,
) -> Result<(), AppError> {
    let Some(approval) = args.apply.as_deref() else {
        print_report(
            &transition.prepared.report(false, false, None),
            args.summary,
        );
        return Ok(());
    };
    if approval != transition.prepared.digest {
        return Err(changed(
            "the approved digest differs from the published plan",
        ));
    }
    let _lock = files::lock(&transition.prepared.plan.batch.join(".ifg-p1.lock"))?;
    let current = Prepared::read(spec, &args.batch)?;
    let transition = publication::for_prepare(&current)?
        .filter(|transition| transition.prepared.digest == approval)
        .ok_or_else(|| changed("the publication changed before taking the batch lock"))?;
    let mut writes = false;
    let result = transition.apply(&mut writes);
    let error = result.as_ref().err().map(ToString::to_string);
    print_report(
        &transition.prepared.report(true, writes, error.as_deref()),
        args.summary,
    );
    result
}

fn outputs(plan: &Plan, batch: &Batch) -> Result<BTreeMap<PathBuf, Vec<u8>>, AppError> {
    let mut files = BTreeMap::from([
        (PathBuf::from("batch.json"), json_bytes(&plan.manifest)?),
        (PathBuf::from("local.json"), json_bytes(&plan.local(batch))?),
        (PathBuf::from("p1/order.json"), json_bytes(&plan.order())?),
    ]);
    let mut briefs = BTreeMap::<&str, String>::new();
    for action in &plan.worktrees {
        let resource = &action.resource;
        let text = briefs.entry(&resource.group).or_insert_with(|| {
            let mut heading = format!(
                "# Group {}\n\nBatch `{}` · revision {}\n\n",
                resource.group, batch.batch_id, batch.revision
            );
            if let Some(group_id) = &batch.group_id {
                let _ = writeln!(heading, "IronForge group ID: `{group_id}`\n");
            }
            heading
        });
        let _ = writeln!(
            text,
            "    Repository: {}\n    Branch: refs/heads/{}\n    Starting commit: {}\n    Worktree: {}\n    Build directory: {}\n",
            resource.repo, resource.branch, resource.start, resource.path.display(),
            resource.path.join("target").display(),
        );
        for id in &action.items {
            let item = batch
                .items
                .iter()
                .find(|item| item.id == *id)
                .expect("plan item");
            let _ = writeln!(
                text,
                "    {} · {}\n    Owner: {}\n    Delivery: {}",
                item.id,
                item.title,
                item.owner.as_deref().unwrap_or("unassigned"),
                item.delivery
            );
            if let Some(task_id) = &item.task_id {
                let _ = writeln!(text, "    IronForge task ID: {task_id}");
            }
            for path in &item.paths {
                let _ = writeln!(text, "    Scope: {path}");
            }
            for id in &item.required_checks {
                let check = batch
                    .checks
                    .iter()
                    .find(|check| check.id == *id)
                    .expect("validated check");
                let _ = writeln!(
                    text,
                    "    Check: {id}, selection {}",
                    check.expected["selection"]
                );
            }
            for dependency in &item.dependencies {
                let _ = writeln!(
                    text,
                    "    At {}, requires {} {}",
                    dependency.at, dependency.item, dependency.requires
                );
            }
            text.push('\n');
        }
        for (path, owner) in &plan.shared_paths {
            if path
                .split_once(':')
                .is_some_and(|(repo, _)| repo == resource.repo)
            {
                let _ = writeln!(text, "    Shared: {path}, owner {owner}");
            }
        }
    }
    for (group, mut brief) in briefs {
        brief.push_str("\nKeep evidence in the batch directory. Coordinate changes to shared paths with their owner.\nThe coordinator authorizes remote pushes and merges separately.\n");
        files.insert(
            PathBuf::from(format!("p1/briefs/{group}.md")),
            brief.into_bytes(),
        );
    }
    Ok(files)
}

fn print_report(value: &Value, summary: bool) {
    if !summary {
        crate::output::print_json(value);
        return;
    }
    println!(
        "Batch {} · revision {} · {} · {}",
        value["batch_id"].as_str().unwrap_or_default(),
        value["revision"],
        value["verdict"].as_str().unwrap_or_default(),
        value["plan_digest"].as_str().unwrap_or_default(),
    );
    println!(
        "CLI ifg {} at {}",
        env!("CARGO_PKG_VERSION"),
        value["cli_executable"]
    );
    for line in scope::summary(&value["integration_scope"]) {
        println!("{line}");
    }
    for worktree in value["worktrees"].as_array().into_iter().flatten() {
        let resource = &worktree["resource"];
        let observation = &worktree["observation"];
        println!(
            "  {}/{} {} · {}",
            resource["repo"].as_str().unwrap_or_default(),
            resource["branch"].as_str().unwrap_or_default(),
            resource["path"].as_str().unwrap_or_default(),
            observation["state"].as_str().unwrap_or_default()
        );
        if let Some(reason) = observation["reason"].as_str() {
            println!("    {reason}");
        }
    }
}
