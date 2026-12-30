//! Candidate-bound integration validation from fixed commands and typed transcripts.
mod e2e;
mod process;
mod transcript;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use serde_json::{json, Value};

use crate::batch::checks::{
    execute::{cargo_command, fingerprint, markdown},
    impact::Selection,
};
use crate::batch::integration::audit::observation_time;
use crate::batch::observe::records::full_oid;
use crate::batch::resources::{git_text, usage, value, Context};
use crate::batch::run_record::{self, required_steps, RunInputs, RunRecord, Step};
use crate::batch::{changes, targets::TESTS, Repo};
use crate::cli::resources_args::{RunAction, RunKind, RunSpec, RunsArgs};
use crate::error::AppError;

use self::process::{hash_file, observe, read_transcript};

const TIMEOUT: Duration = Duration::from_secs(60 * 60);
const FACT_TIMEOUT: Duration = Duration::from_secs(30);
const LOCK: &str = ".ifg-p1.lock";

impl RunKind {
    fn name(self) -> &'static str {
        match self {
            Self::Cargo => "cargo",
            Self::Nextest => "nextest",
            Self::Docs => "docs",
            Self::Full => "full",
            Self::E2e => "e2e",
        }
    }
}

pub(super) fn run(args: &RunsArgs) -> Result<(), AppError> {
    let ctx = Context::open(&args.batch)?;
    match &args.action {
        Some(RunAction::Show { run_id }) => {
            show(&run_record::load(&ctx.dir, run_id)?, args.summary)?
        }
        Some(RunAction::Collect(spec)) => {
            let run = record(&ctx, spec, None)?;
            show(&run, args.summary)?;
            if run.outcome != "passed" {
                return Err(AppError::Exit(crate::error::EXIT_GENERAL));
            }
        }
        Some(RunAction::Import {
            spec,
            transcript,
            exit_code,
        }) => {
            let bytes = read_transcript(transcript)
                .ok_or_else(|| usage("transcript is unavailable or exceeds 32 MiB"))?;
            show(
                &record(&ctx, spec, Some((*exit_code, &bytes)))?,
                args.summary,
            )?;
        }
        None => {
            let run_ids = run_ids(&ctx)?;
            let records = run_ids
                .iter()
                .filter(|id| run_record::valid_id(id))
                .map(|id| match run_record::load(&ctx.dir, id) {
                    Ok(record) => {
                        json!({"run_id":id,"kind":record.kind,"selection":record.selection,
                        "repo":record.repo,"candidate_oid":record.candidate_oid,
                        "source":record.source,"outcome":record.outcome})
                    }
                    Err(_) => json!({"run_id":id,"outcome":"unavailable"}),
                })
                .collect::<Vec<_>>();
            if args.summary {
                for row in &records {
                    println!(
                        "{} · {} · {} · {}",
                        row["run_id"], row["kind"], row["selection"], row["outcome"]
                    );
                }
                if records.is_empty() {
                    println!("No integration runs.");
                }
            } else {
                crate::output::print_json(&json!({"schema":"ifg.collab.integration-runs/1",
                    "batch_id":ctx.batch.batch_id,"revision":ctx.batch.revision,"runs":records}));
            }
        }
    }
    Ok(())
}

fn run_ids(ctx: &Context) -> Result<Vec<String>, AppError> {
    let path = ctx.dir.join("p1/integration-runs");
    match path.canonicalize() {
        Ok(actual) if actual == path => {}
        Ok(_) => return Err(usage("unsafe integration run directory")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err(usage("integration run directory unavailable")),
    }
    let directory = crate::batch::observe::records::Directory::open(&path)
        .map_err(|err| err.input("integration run directory"))?;
    let entries = directory
        .children()
        .map_err(|err| err.input("integration run directory"))?;
    let mut ids = entries
        .take(257)
        .map(|entry| {
            entry
                .map_err(|err| err.input("integration run directory"))?
                .into_string()
                .map_err(|_| usage("invalid run directory name"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if ids.len() > 256 {
        return Err(usage("too many runs to list; use runs show RUN_ID"));
    }
    ids.sort();
    Ok(ids)
}

fn show(record: &RunRecord, summary: bool) -> Result<(), AppError> {
    if summary {
        println!(
            "{} · {} · {} · {} ({})",
            record.run_id, record.repo, record.kind, record.outcome, record.source
        );
        for step in &record.steps {
            if let Some(counts) = &step.counts {
                println!(
                    "  {} · {} passed · {} failed · {} skipped ({} isolated E2E) · {} filtered",
                    step.id,
                    counts.passed,
                    counts.failed,
                    counts.skipped,
                    counts.ignored_e2e,
                    counts.filtered
                );
                for name in &counts.failed_cases {
                    println!("    failed · {name}");
                }
            } else {
                println!(
                    "  {} · {}",
                    step.id,
                    if step.complete {
                        "completed"
                    } else {
                        "incomplete"
                    }
                );
            }
        }
        for reason in &record.reasons {
            println!("  {reason}");
        }
    } else {
        crate::output::print_json(&value(record)?);
    }
    Ok(())
}

fn record(
    ctx: &Context,
    spec: &RunSpec,
    import: Option<(i32, &[u8])>,
) -> Result<RunRecord, AppError> {
    let repo = ctx.repo(&spec.repo_id)?;
    let checkout = ctx.checkout(repo, &spec.checkout)?;
    let selection = select(spec)?;
    if !full_oid(&spec.candidate)
        || changes::revision(&checkout, &spec.candidate).as_deref() != Some(&spec.candidate)
    {
        return Err(usage(
            "candidate requires an existing canonical full commit OID",
        ));
    }
    if !changes::git(
        &checkout,
        &[
            "merge-base",
            "--is-ancestor",
            &repo.base_oid,
            &spec.candidate,
        ],
    )
    .is_ok_and(|output| output.status.success())
    {
        return Err(usage("candidate is outside the batch base history"));
    }
    let tree_oid = git_text(
        &checkout,
        &[
            "rev-parse",
            "--verify",
            &format!("{}^{{tree}}", spec.candidate),
        ],
    )?;
    let run_id = random_id("run")?;
    let mut record = RunRecord {
        schema: String::new(),
        batch_id: ctx.batch.batch_id.clone(),
        revision: ctx.batch.revision,
        manifest_digest: ctx.manifest_digest.clone(),
        repo: repo.id.clone(),
        candidate_oid: spec.candidate.clone(),
        tree_oid,
        run_id,
        kind: spec.kind.name().into(),
        selection: spec.selection.clone(),
        source: if import.is_some() {
            "manual"
        } else {
            "controlled"
        }
        .into(),
        outcome: String::new(),
        observed_at: observation_time()?,
        steps: Vec::new(),
        build: None,
        inputs: None,
        allowed_skips: approvals(&spec.allowed_skips)?,
        reasons: Vec::new(),
        record_digest: String::new(),
    };
    if let Some((code, bytes)) = import {
        import_run(&mut record, spec.kind, code, bytes);
    } else {
        let fresh = candidate_clean(&checkout, repo, &record);
        if !fresh {
            record
                .reasons
                .push("CANDIDATE_NOT_CLEAN_OR_CHECKOUT_HEAD_DIFFERS".into());
        } else {
            collect(ctx, repo, &checkout, spec.kind, selection, &mut record)?;
        }
    }
    if record.steps.iter().any(|step| !step.complete) {
        record
            .reasons
            .push("REQUIRED_STEP_MISSING_OR_TRANSCRIPT_INCOMPLETE".into());
    }
    if record
        .steps
        .iter()
        .filter_map(|step| step.counts.as_ref())
        .any(|counts| {
            counts.skipped > counts.ignored_e2e
                && counts.skipped_cases.iter().any(|case| {
                    !counts.ignored_e2e_cases.contains(case)
                        && !record.allowed_skips.contains_key(case)
                })
        })
    {
        record.reasons.push("UNAPPROVED_SKIPPED_TESTS".into());
    }
    record.observed_at = observation_time()?;
    record.schema = run_record::SCHEMA.into();
    record.outcome = record.measured_outcome().into();
    record.record_digest = record.digest()?;
    record.validate(&record.run_id)?;
    let writer = ctx.writer()?;
    let _lock = crate::batch::checks::storage::lock_to_seal(&writer, LOCK)?;
    ctx.current()?;
    writer
        .child("p1")?
        .child("integration-runs")?
        .child(&record.run_id)?
        .save("result.json", &value(&record)?, false)?;
    Ok(record)
}

fn random_id(prefix: &str) -> Result<String, AppError> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| usage("could not allocate a local run identity"))?;
    let id = u128::from_le_bytes(bytes);
    Ok(format!("{prefix}-{id:032x}"))
}

fn select(spec: &RunSpec) -> Result<Selection, AppError> {
    match (spec.kind, spec.selection.as_str()) {
        (RunKind::Cargo | RunKind::Nextest, selector) => TESTS
            .iter()
            .find(|(package, target)| selector.split_once(':') == Some((*package, *target)))
            .map(|(package, target)| Selection::Cargo(package, target)),
        (RunKind::Docs, "ifg" | "ironforge") => Some(Selection::Docs),
        (RunKind::Full, "ifg" | "ironforge")
        | (RunKind::E2e, "collab-context" | "collab-registry") => {
            Some(Selection::Cargo("ifg", "collab_checks"))
        }
        _ => None,
    }
    .ok_or_else(|| usage("unsupported validation kind and selection"))
}

fn approvals(options: &[String]) -> Result<BTreeMap<String, String>, AppError> {
    let mut approvals = BTreeMap::new();
    for option in options {
        let (case, reason) = option
            .split_once('=')
            .ok_or_else(|| usage("use --allow-skip CASE=REASON"))?;
        if case.trim().is_empty()
            || reason.trim().is_empty()
            || option.len() > 768
            || option.chars().any(char::is_control)
            || approvals.insert(case.into(), reason.into()).is_some()
        {
            return Err(usage(
                "skip approvals require a unique exact test name and a reason",
            ));
        }
    }
    Ok(approvals)
}

fn import_run(record: &mut RunRecord, kind: RunKind, exit_code: i32, bytes: &[u8]) {
    record
        .reasons
        .push("EXTERNAL_TRANSCRIPT_MANUAL_SOURCE".into());
    let mut delivered = bytes.to_vec();
    if let Ok(json) = serde_json::from_slice::<Value>(bytes) {
        if json["schema"] == "cargoy.check/1" {
            record
                .reasons
                .push("CARGOY_COMPACT_OUTPUT_HAS_LIMITED_COVERAGE".into());
            let text = json["test_output"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n");
            delivered = text.into_bytes();
            if json["cargo_rc"].as_i64() != Some(i64::from(exit_code))
                || json["ok"].as_bool() != Some(exit_code == 0)
                || json["timed_out"] == true
                || json["interrupted"] == true
            {
                record
                    .reasons
                    .push("CARGOY_STATUS_DISAGREES_OR_INTERRUPTED".into());
            }
        }
    }
    if matches!(kind, RunKind::Full) {
        record.steps = transcript::full(&record.selection, Some(exit_code), Some(&delivered), &[]);
    } else {
        let ids = required_steps(&record.kind, &record.selection, false).unwrap_or_default();
        let id = match kind {
            RunKind::E2e => "e2e",
            RunKind::Docs if ids.len() > 1 => "docs",
            _ => ids.first().copied().unwrap_or("unavailable"),
        };
        record
            .steps
            .push(transcript::step(id, Some(exit_code), Some(&delivered), &[]));
        if matches!(kind, RunKind::Docs) {
            record.steps[0].complete = false;
        }
    }
}

fn collect(
    ctx: &Context,
    repo: &Repo,
    checkout: &Path,
    kind: RunKind,
    selection: Selection,
    record: &mut RunRecord,
) -> Result<(), AppError> {
    let temp = tempfile::Builder::new()
        .prefix("ifg-run-")
        .tempdir()
        .map_err(|_| usage("could not allocate an isolated work directory"))?;
    let home = temp
        .path()
        .canonicalize()
        .map_err(|_| usage("isolated directory unavailable"))?;
    if home.starts_with(&ctx.dir) || home.starts_with(checkout) {
        return Err(usage(
            "isolated run directory must be outside the batch and checkout",
        ));
    }
    let root = home.join("checkout");
    if !isolate(checkout, &root, &record.candidate_oid) || !candidate_clean(&root, repo, record) {
        record.reasons.push("ISOLATED_CANDIDATE_UNAVAILABLE".into());
        return Ok(());
    }
    let inputs = inputs(&root, selection);
    if let Some(inputs) = inputs {
        record.inputs = Some(inputs);
    } else {
        record.reasons.push("BUILD_INPUTS_UNAVAILABLE".into());
        return Ok(());
    }
    let target = home.join("target");
    let targets = e2e_targets(&root);
    match kind {
        RunKind::Cargo | RunKind::Nextest => {
            let Selection::Cargo(package, name) = selection else {
                unreachable!("fixed test selector")
            };
            let nextest = matches!(kind, RunKind::Nextest);
            if !crate::batch::checks::execute::standard_harness(
                &root,
                &format!("crates/{package}/Cargo.toml"),
                name,
            ) {
                record.reasons.push("TEST_HARNESS_UNVERIFIED".into());
                return Ok(());
            }
            let mut command = build_command(&root, &target, "cargo");
            let id = if nextest {
                command.args([
                    "nextest",
                    "run",
                    "--status-level",
                    "all",
                    "--final-status-level",
                    "skip",
                    "--no-fail-fast",
                ]);
                "nextest"
            } else {
                command.arg("test");
                "cargo_test"
            };
            command.args(["--locked", "--offline", "-p", package, "--test", name]);
            if !nextest {
                command.args(["--", "--format", "pretty", "--color", "never"]);
            }
            let output = observe(command, TIMEOUT);
            record
                .steps
                .push(transcript::step(id, output.code, output.bytes(), &[]));
        }
        RunKind::Full => {
            let mut command = build_command(&root, &target, "bash");
            command.args(["scripts/check.sh", "--full"]);
            // The full workspace gate may have an explicit concurrency budget.
            if let Ok(threads) = std::env::var("RUST_TEST_THREADS") {
                if threads.parse::<usize>().is_ok_and(|n| n > 0) {
                    command.env("RUST_TEST_THREADS", threads);
                }
            }
            let output = observe(command, TIMEOUT);
            record.steps =
                transcript::full(&record.selection, output.code, output.bytes(), &targets);
        }
        RunKind::Docs if record.selection == "ironforge" => {
            let mut command = build_command(&root, &target, "python3");
            command.arg("scripts/check-docs.py");
            let output = observe(command, TIMEOUT);
            record
                .steps
                .push(transcript::step("docs", output.code, output.bytes(), &[]));
        }
        RunKind::Docs => {
            record.steps = docs(&root, &repo.base_oid, &record.candidate_oid);
        }
        RunKind::E2e => e2e::run(&root, &home, &target, record),
    }
    if !candidate_clean(&root, repo, record) || !candidate_clean(checkout, repo, record) {
        record.reasons.push("CANDIDATE_CHANGED_DURING_RUN".into());
    }
    if inputs_changed(&root, selection, record) {
        record
            .reasons
            .push("BUILD_INPUTS_CHANGED_DURING_RUN".into());
    }
    Ok(())
}

fn inputs(root: &Path, selection: Selection) -> Option<RunInputs> {
    let environment_sha256 = fingerprint(root, selection)
        .ok()?
        .strip_prefix("sha256:")?
        .to_owned();
    Some(RunInputs {
        environment_sha256,
        lock_sha256: hash_file(&root.join("Cargo.lock")),
        platform: format!("{}/{}", std::env::consts::OS, std::env::consts::ARCH),
    })
}

fn inputs_changed(root: &Path, selection: Selection, record: &RunRecord) -> bool {
    match (inputs(root, selection), record.inputs.as_ref()) {
        (Some(actual), Some(expected)) => {
            actual.environment_sha256 != expected.environment_sha256
                || actual.lock_sha256 != expected.lock_sha256
                || actual.platform != expected.platform
        }
        _ => true,
    }
}

fn candidate_clean(root: &Path, repo: &Repo, record: &RunRecord) -> bool {
    changes::collect(root, &repo.base_oid).is_ok_and(|changes| {
        changes.complete && !changes.dirty && changes.head == record.candidate_oid
    }) && git_text(root, &["rev-parse", "--verify", "HEAD^{tree}"])
        .as_ref()
        .ok()
        == Some(&record.tree_oid)
}

fn isolate(checkout: &Path, root: &Path, oid: &str) -> bool {
    let mut command = clean_git(checkout);
    command
        .env("GIT_ALLOW_PROTOCOL", "file")
        .args([
            "clone",
            "--quiet",
            "--no-checkout",
            "--shared",
            "--local",
            "--",
        ])
        .arg(checkout)
        .arg(root);
    if !observe(command, FACT_TIMEOUT).passed() {
        return false;
    }
    let mut command = clean_git(root);
    command.args(["checkout", "--quiet", "--detach", oid]);
    observe(command, FACT_TIMEOUT).passed()
}

fn clean_git(root: &Path) -> Command {
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let mut command = cargo_command(root, "git");
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", null)
        .env("GIT_CONFIG_SYSTEM", null)
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "-c",
            "core.hooksPath=",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "maintenance.auto=false",
        ]);
    command
}

fn build_command(root: &Path, target: &Path, tool: &str) -> Command {
    let mut command = cargo_command(root, tool);
    command
        .env("CARGO_TARGET_DIR", target)
        .env("CARGO_BUILD_BUILD_DIR", target)
        // The workspace tests clone and push disposable local fixtures.
        // Retain the network transport restriction for Git.
        .env("GIT_ALLOW_PROTOCOL", "file")
        .env("CARGOY_DISABLE", "1")
        .env("CARGO_TERM_COLOR", "never")
        .env("NEXTEST_STATUS_LEVEL", "all")
        .env("NEXTEST_FINAL_STATUS_LEVEL", "skip")
        .env("RUST_BACKTRACE", "0")
        .env("RUST_TEST_THREADS", "1");
    command
}

fn e2e_targets(root: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(root.join("tests/e2e/tests")) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            (path.extension()?.to_str()? == "rs")
                .then(|| path.file_stem()?.to_str().map(str::to_owned))
                .flatten()
        })
        .collect()
}

fn docs(root: &Path, base: &str, oid: &str) -> Vec<Step> {
    let diff = changes::git(
        root,
        &[
            "diff",
            "--check",
            "--no-ext-diff",
            "--no-textconv",
            base,
            oid,
            "--",
        ],
    );
    let check = changes::collect(root, base)
        .ok()
        .filter(|facts| facts.complete)
        .map(|facts| {
            let paths = facts
                .paths
                .iter()
                .filter(|path| {
                    Path::new(path)
                        .extension()
                        .is_some_and(|ext| ext == "md" || ext == "markdown")
                })
                .collect::<Vec<_>>();
            (
                !paths.is_empty(),
                paths.iter().all(|path| markdown(root, Path::new(path))),
            )
        });
    vec![
        transcript::step(
            "git_diff_check",
            diff.as_ref().ok().and_then(|output| output.status.code()),
            diff.as_ref().ok().map(|output| output.stdout.as_slice()),
            &[],
        ),
        transcript::step(
            "markdown",
            check.and_then(|(present, valid)| present.then_some(i32::from(!valid))),
            check.map(|_| &b"markdown content and local links"[..]),
            &[],
        ),
    ]
}
