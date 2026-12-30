//! Read-only collaboration integration views with explicit local fact recording.

pub(super) mod advice;
mod baseline;
mod candidate;
mod remote;
mod report;

pub(super) mod audit;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::batch::observe::records::{self, Directory, Local, RecordError};
use crate::batch::prepare::files;
use crate::batch::run_record::{self, hash, RunRecord};
use crate::batch::scope::{self, IntegrationScope};
use crate::batch::{compact, evaluate, observe, snapshot, Batch, Relation, Repo, Snapshot};
use crate::cli::integration_args::{Commands, IntegrationArgs};
use crate::cli::Cli;
use crate::error::{AppError, EXIT_GENERAL};

use baseline::Baseline;
use candidate::Candidate;
use remote::{PullBinding, PullObservation, Remote};

const STATE_SCHEMA: &str = "ifg.collab.integration-record/1";

impl Commands {
    pub async fn run(&self, cli: &Cli) -> Result<(), AppError> {
        match self {
            Self::Integration(args) => run(cli, args).await,
        }
    }
}

struct Scope {
    directory: Directory,
    dir: PathBuf,
    batch: Batch,
    local: Local,
    digest: String,
    integration: IntegrationScope,
    integration_digest: String,
    plan_inputs: [Option<String>; 3],
}

impl Scope {
    fn open(path: &Path) -> Result<Self, AppError> {
        let dir = std::fs::canonicalize(path)
            .map_err(|error| RecordError::from(error).input("batch directory"))?;
        let directory = Directory::open(path).map_err(|error| error.input("batch directory"))?;
        let (batch, bytes) = directory
            .read(&["batch.json"])
            .map_err(|error| error.input("batch.json"))?;
        let batch = records::parse_manifest(batch)?;
        let integration = IntegrationScope::resolve(&batch);
        let integration_digest = digest(
            &serde_json::to_value(&integration)
                .map_err(|_| reject("INTEGRATION_SCOPE_ENCODING"))?,
        )?;
        let local = Local::load(&directory, &batch)?;
        let plan_inputs = Self::fingerprints(&directory)?;
        Ok(Self {
            directory,
            dir,
            batch,
            local,
            digest: hash(&bytes),
            integration,
            integration_digest,
            plan_inputs,
        })
    }

    fn fingerprints(directory: &Directory) -> Result<[Option<String>; 3], AppError> {
        fn optional(directory: &Directory, path: &[&str]) -> Result<Option<String>, AppError> {
            match directory.read(path) {
                Ok((_, bytes)) => Ok(Some(hash(&bytes))),
                Err(RecordError::Missing) => Ok(None),
                Err(error) => Err(error.input("integration input")),
            }
        }
        Ok([
            optional(directory, &["local.json"])?,
            optional(directory, &["review.json"])?,
            optional(directory, &["p1", "order.json"])?,
        ])
    }

    fn repo(&self, id: &str) -> Result<&Repo, AppError> {
        self.batch
            .repos
            .iter()
            .find(|repo| repo.id == id && self.active(repo))
            .ok_or_else(|| AppError::NotFound("active repository is absent from the batch".into()))
    }

    fn active(&self, repo: &Repo) -> bool {
        self.batch.items.iter().any(|item| {
            item.disposition.as_deref().unwrap_or("active") == "active" && item.repo == repo.id
        })
    }

    fn repos(&self) -> impl Iterator<Item = &Repo> {
        self.batch.repos.iter().filter(|repo| self.active(repo))
    }

    fn candidate_matches(&self, candidate: &Candidate) -> bool {
        match candidate.integration_scope_digest.as_deref() {
            Some(seal) => seal == self.integration_digest,
            // Older candidates are already bound to the exact legacy manifest.
            None => self.integration.source == "legacy_inferred",
        }
    }

    fn state_path(&self) -> PathBuf {
        self.dir
            .join("p1")
            .join("integration")
            .join(&self.digest)
            .join("state.json")
    }

    fn load(&self) -> Result<(State, Option<Vec<u8>>), AppError> {
        match self
            .directory
            .read(&["p1", "integration", &self.digest, "state.json"])
        {
            Ok((mut json, bytes)) => {
                let seal = json
                    .as_object_mut()
                    .and_then(|object| object.remove("record_digest"));
                if seal
                    .and_then(|seal| seal.as_str().map(str::to_owned))
                    .as_deref()
                    != Some(&digest(&json)?)
                {
                    return Err(reject("INTEGRATION_RECORD_DIGEST_MISMATCH"));
                }
                let state: State = serde_json::from_value(json)
                    .map_err(|_| reject("INTEGRATION_RECORD_INVALID"))?;
                if state.schema != STATE_SCHEMA
                    || state.batch_id != self.batch.batch_id
                    || state.revision != self.batch.revision
                    || state.manifest_digest != self.digest
                {
                    return Err(reject("INTEGRATION_RECORD_SCOPE_MISMATCH"));
                }
                Ok((state, Some(bytes)))
            }
            Err(RecordError::Missing) => Ok((
                State {
                    schema: STATE_SCHEMA.into(),
                    batch_id: self.batch.batch_id.clone(),
                    revision: self.batch.revision,
                    manifest_digest: self.digest.clone(),
                    repositories: BTreeMap::new(),
                    baselines: Vec::new(),
                    runs: Vec::new(),
                },
                None,
            )),
            Err(error) => Err(error.input("integration record")),
        }
    }

    fn save(&self, state: &State, previous: Option<&[u8]>) -> Result<(), AppError> {
        let _lock = files::lock(&self.dir.join(".ifg-p1.lock"))?;
        // Open the current path again so a moved batch directory cannot
        // cause observations from the old directory to be published here.
        let directory =
            Directory::open(&self.dir).map_err(|error| error.input("batch directory"))?;
        let (_, bytes) = directory
            .read(&["batch.json"])
            .map_err(|error| error.input("batch.json"))?;
        if hash(&bytes) != self.digest || Self::fingerprints(&directory)? != self.plan_inputs {
            return Err(reject("PLAN_CHANGED"));
        }
        let path = self.state_path();
        let parent = path
            .parent()
            .ok_or_else(|| reject("INTEGRATION_RECORD_DIRECTORY_INVALID"))?;
        files::dir(parent, true)?;
        if files::bytes(&path)?.as_deref() != previous {
            return Err(reject("PLAN_CHANGED"));
        }
        let mut value =
            serde_json::to_value(state).map_err(|_| reject("INTEGRATION_RECORD_ENCODING"))?;
        value["record_digest"] = Value::String(digest(&value)?);
        let mut data =
            serde_json::to_vec_pretty(&value).map_err(|_| reject("INTEGRATION_RECORD_ENCODING"))?;
        data.push(b'\n');
        files::publish(&path, &data, previous)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct State {
    schema: String,
    batch_id: String,
    revision: u64,
    manifest_digest: String,
    repositories: BTreeMap<String, Repository>,
    baselines: Vec<Baseline>,
    runs: Vec<RunRef>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Repository {
    candidates: Vec<Candidate>,
    pulls: Vec<PullBinding>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RunRef {
    id: String,
    digest: String,
    post_sync: bool,
}

impl State {
    fn candidate(&self, repo: &str) -> Option<&Candidate> {
        self.repositories.get(repo)?.candidates.last()
    }

    fn scoped_candidate<'a>(&'a self, scope: &Scope, repo: &str) -> Option<&'a Candidate> {
        self.candidate(repo)
            .filter(|candidate| scope.candidate_matches(candidate))
    }

    fn pull(&self, repo: &str) -> Option<&PullBinding> {
        let candidate = self.candidate(repo)?;
        self.repositories
            .get(repo)?
            .pulls
            .iter()
            .rev()
            .find(|pr| pr.candidate == candidate.oid)
    }

    fn runs(&self, batch: &Path) -> Vec<Result<RunRecord, &str>> {
        self.runs
            .iter()
            .map(|reference| {
                run_record::load(batch, &reference.id)
                    .ok()
                    .filter(|record| record.record_digest == reference.digest)
                    .ok_or(reference.id.as_str())
            })
            .collect()
    }
}

pub(super) async fn capture_snapshot(
    cli: &Cli,
    batch: &Path,
) -> Result<snapshot::Document, AppError> {
    let args = IntegrationArgs {
        batch: batch.to_owned(),
        offline: true,
        ..Default::default()
    };
    for _ in 0..2 {
        let scope = Scope::open(batch)?;
        let (state, bytes) = scope.load()?;
        let time = timestamp()?;
        let remote = Remote::new(cli, &args);
        let Some((observed, deliveries)) = delivery_report(&scope, &remote, &time, true).await?
        else {
            continue;
        };
        let observations = BTreeMap::new();
        let report = report::Report::make(
            &scope,
            &state,
            &deliveries,
            &observations,
            &time,
            (false, false),
            false,
        );
        if scope_still_current(&scope, bytes.as_deref())? {
            return Ok(report.snapshot(&observed, &deliveries));
        }
    }
    Err(AppError::Usage(
        "SNAPSHOT_OBSERVATION_CHANGED: retry the snapshot".into(),
    ))
}

fn scope_still_current(scope: &Scope, state: Option<&[u8]>) -> Result<bool, AppError> {
    let latest = Scope::open(&scope.dir)?;
    Ok(latest.digest == scope.digest
        && latest.plan_inputs == scope.plan_inputs
        && latest.load()?.1.as_deref() == state)
}

async fn run(cli: &Cli, args: &IntegrationArgs) -> Result<(), AppError> {
    let prior = args
        .since
        .as_deref()
        .map(snapshot::Document::read)
        .transpose()?;
    let attempts = if args.compact { 2 } else { 1 };
    for _ in 0..attempts {
        if run_once(cli, args, prior.as_ref()).await? {
            return Ok(());
        }
    }
    Err(if args.compact {
        AppError::Usage("COMPACT_OBSERVATION_CHANGED: restart at the first page".into())
    } else {
        reject("PLAN_CHANGED")
    })
}

async fn run_once(
    cli: &Cli,
    args: &IntegrationArgs,
    prior: Option<&snapshot::Document>,
) -> Result<bool, AppError> {
    let scope = Scope::open(&args.batch)?;
    let records = args.record_candidate.is_some()
        || args.record_pr.is_some()
        || args.record_run.is_some()
        || args.record_baseline.is_some()
        || args.record_observation.is_some();
    if !scope.integration.resolved() && records {
        return Err(AppError::Usage(format!(
            "INTEGRATION_SCOPE_UNRESOLVED: {}",
            scope::CONFIRM
        )));
    }
    let (mut state, bytes) = scope.load()?;
    let time = timestamp()?;
    let remote = Remote::new(cli, args);
    let Some((snapshot, deliveries)) =
        delivery_report(&scope, &remote, &time, args.compact).await?
    else {
        return Ok(false);
    };
    let mut observations = BTreeMap::new();
    for repo in scope.repos().filter(|repo| remote.enabled(repo)) {
        if let Some((candidate, pull)) = state
            .scoped_candidate(&scope, &repo.id)
            .zip(state.pull(&repo.id))
        {
            observations.insert(
                repo.id.clone(),
                remote.pull(repo, candidate, pull, &time).await,
            );
        }
    }
    let update = UpdateContext {
        scope: &scope,
        remote: &remote,
        deliveries: &deliveries,
        time: &time,
    };
    let (changed, operation_failed) = update.apply(args, &mut state, &mut observations).await?;
    if changed {
        scope.save(&state, bytes.as_deref())?;
    }
    let report = report::Report::make(
        &scope,
        &state,
        &deliveries,
        &observations,
        &time,
        (args.github, args.ironforge),
        changed,
    );
    if args.compact {
        let resources = super::resources::snapshot_summary(&scope.dir, &scope.digest);
        if !scope_still_current(&scope, bytes.as_deref())? {
            return Ok(false);
        }
        compact::write(&report.compact(
            &snapshot,
            &deliveries,
            resources,
            args.cursor.as_deref(),
            prior,
        )?)?;
    } else {
        report.write(args.summary)?;
    }
    if operation_failed || (args.strict && !report.ready()) {
        return Err(AppError::Exit(EXIT_GENERAL));
    }
    Ok(true)
}

struct UpdateContext<'a> {
    scope: &'a Scope,
    remote: &'a Remote<'a>,
    deliveries: &'a Value,
    time: &'a str,
}

impl UpdateContext<'_> {
    async fn apply(
        &self,
        args: &IntegrationArgs,
        state: &mut State,
        live: &mut BTreeMap<String, remote::Observed<PullObservation>>,
    ) -> Result<(bool, bool), AppError> {
        let scope = self.scope;
        if let Some(value) = &args.record_candidate {
            let (id, oid) = assignment(value)?;
            let repo = scope.repo(id)?;
            let target = if self.remote.enabled(repo) {
                Some(self.remote.target(repo).await.map_err(reject)?)
            } else {
                None
            };
            let candidate = candidate::record(
                scope,
                repo,
                oid,
                args,
                target.as_deref(),
                delivery_ready(self.deliveries, id),
            )?;
            if self.remote.enabled(repo)
                && self.remote.target(repo).await.map_err(reject)? != candidate.target_oid
            {
                return Err(reject("OBSERVATION_CHANGED"));
            }
            if state.candidate(id) == Some(&candidate) {
                return Ok((false, false));
            }
            let previous_oid = state.candidate(id).map(|old| old.oid.clone());
            state
                .repositories
                .entry(id.into())
                .or_default()
                .candidates
                .push(candidate);
            if previous_oid.as_deref() != state.candidate(id).map(|new| new.oid.as_str()) {
                live.remove(id);
            }
        } else if let Some(value) = &args.record_pr {
            let (id, number) = assignment(value)?;
            let repo = scope.repo(id)?;
            let number = number
                .parse::<i64>()
                .ok()
                .filter(|number| *number > 0)
                .ok_or_else(|| AppError::Usage("PR number must be a positive integer".into()))?;
            let candidate = state
                .scoped_candidate(scope, id)
                .ok_or_else(|| reject("SCOPE_MATCHING_CANDIDATE_NOT_RECORDED"))?;
            let mut binding = PullBinding {
                candidate: candidate.oid.clone(),
                number,
                require_ci: args.require_ci,
                observation: state
                    .pull(id)
                    .filter(|old| old.number == number)
                    .and_then(|old| old.observation.clone()),
            };
            if self.remote.enabled(repo) {
                let result = self.remote.pull(repo, candidate, &binding, self.time).await;
                if let Ok(observation) = &result {
                    binding.observation = Some(observation.clone());
                }
                live.insert(id.to_owned(), result);
            }
            let failed = self.remote.enabled(repo)
                && live
                    .get(id)
                    .and_then(|result| result.as_ref().ok())
                    .is_none_or(|obs| obs.head_oid != candidate.oid);
            if state.pull(id) == Some(&binding) {
                return Ok((false, failed));
            }
            state
                .repositories
                .entry(id.into())
                .or_default()
                .pulls
                .push(binding);
            return Ok((true, failed));
        } else if let Some(id) = &args.record_observation {
            scope.repo(id)?;
            let mut binding = state
                .pull(id)
                .cloned()
                .ok_or_else(|| reject("PR_NOT_BOUND"))?;
            let observation = live
                .get(id)
                .ok_or_else(|| reject("REMOTE_SOURCE_NOT_AUTHORIZED"))?
                .as_ref()
                .map_err(|reason| reject(reason))?;
            let failed = observation.head_oid != binding.candidate;
            binding.observation = Some(observation.clone());
            state
                .repositories
                .entry(id.into())
                .or_default()
                .pulls
                .push(binding);
            return Ok((true, failed));
        } else if let Some(id) = &args.record_run {
            if !run_id(id) {
                return Err(AppError::Usage("invalid run ID".into()));
            }
            let run = run_record::load(&scope.dir, id)?;
            let repo = scope.repo(&run.repo)?;
            let candidate = state
                .scoped_candidate(scope, &repo.id)
                .ok_or_else(|| reject("SCOPE_MATCHING_CANDIDATE_NOT_RECORDED"))?;
            let root = candidate::root(repo, &scope.local).map_err(reject)?;
            let sync_target = live
                .get(&repo.id)
                .and_then(|result| result.as_ref().ok())
                .filter(|obs| report::confirmed_merge(&root, candidate, obs).is_ok())
                .map(|obs| obs.target_oid.as_str());
            if args.post_sync
                && (sync_target != Some(&run.candidate_oid)
                    || !report::synced_target(&root, repo, &run.candidate_oid))
            {
                return Err(reject("SMOKE_REQUIRES_SYNCHRONIZED_TARGET"));
            }
            if (run.candidate_oid != candidate.oid && sync_target != Some(&run.candidate_oid))
                || candidate::tree(&root, &run.candidate_oid).as_deref() != Some(&run.tree_oid)
            {
                return Err(reject("RUN_CANDIDATE_OR_TREE_MISMATCH"));
            }
            if let Some(existing) = state.runs.iter_mut().find(|reference| reference.id == *id) {
                if existing.digest != run.record_digest {
                    return Err(reject("RUN_RECORD_DIGEST_MISMATCH"));
                }
                let changed = args.post_sync && !existing.post_sync;
                existing.post_sync |= args.post_sync;
                return Ok((changed, false));
            }
            state.runs.push(RunRef {
                id: id.clone(),
                digest: run.record_digest,
                post_sync: args.post_sync,
            });
        } else if let Some(id) = &args.record_baseline {
            let repo = scope.repo(id)?;
            let client_repo = baseline_client(scope, id, args.baseline_client.as_deref())?;
            let contract = &scope.integration.repositories[&client_repo.id].contract;
            if contract.as_ref().is_some_and(|entry| entry.combined_e2e)
                && args.e2e_selection.is_none()
            {
                return Err(AppError::Usage(
                    "--e2e-selection is required by the selected contract".into(),
                ));
            }
            let server = state
                .scoped_candidate(scope, id)
                .ok_or_else(|| reject("SERVER_CANDIDATE_NOT_RECORDED"))?;
            let server_root = candidate::root(repo, &scope.local).map_err(reject)?;
            let observed = live
                .get(id)
                .ok_or_else(|| reject("SERVER_MERGE_REQUIRES_LIVE_READ"))?
                .as_ref()
                .map_err(|reason| reject(reason))?;
            let commit = report::confirmed_merge(&server_root, server, observed).map_err(reject)?;
            let client = state
                .scoped_candidate(scope, &client_repo.id)
                .ok_or_else(|| reject("CLIENT_CANDIDATE_NOT_RECORDED"))?;
            let root = candidate::root(client_repo, &scope.local).map_err(reject)?;
            let baseline = baseline::collect(
                self.remote,
                baseline::Inputs {
                    server_repo: id,
                    server_commit: commit,
                    client_root: &root,
                    client,
                    container_id: args
                        .baseline_container
                        .as_deref()
                        .expect("clap requires container"),
                    snapshot_path: args
                        .baseline_snapshot
                        .as_deref()
                        .expect("clap requires snapshot"),
                    batch_exemptions: args
                        .batch_exemptions
                        .as_ref()
                        .expect("clap requires exemption file"),
                    e2e_selection: args.e2e_selection.as_deref(),
                    time: self.time,
                },
            )
            .await?;
            let failed = !baseline.reasons.is_empty();
            state.baselines.push(baseline);
            return Ok((true, failed));
        } else {
            return Ok((false, false));
        }
        Ok((true, false))
    }
}

fn baseline_client<'a>(
    scope: &'a Scope,
    server: &str,
    selected_client: Option<&str>,
) -> Result<&'a Repo, AppError> {
    let mut matches = scope.repos().filter(|repo| {
        selected_client.is_none_or(|id| repo.id == id)
            && scope.integration.repositories[&repo.id]
                .contract
                .as_ref()
                .is_some_and(|contract| {
                    contract.server == server && contract.requires_baseline_evidence()
                })
    });
    let client = matches
        .next()
        .ok_or_else(|| reject("BASELINE_CONTRACT_NOT_REQUIRED_OR_UNMAPPED"))?;
    if matches.next().is_some() {
        return Err(AppError::Usage(
            "select the mapped client repository with --baseline-client".into(),
        ));
    }
    Ok(client)
}

async fn delivery_report(
    scope: &Scope,
    remote: &Remote<'_>,
    time: &str,
    compact: bool,
) -> Result<Option<(Snapshot, Value)>, AppError> {
    let mut snapshot = if compact {
        let selected = observe::collect_with_scope(&scope.dir, true, "combine", &[], None)?;
        if selected.manifest_digest.strip_prefix("sha256:") != Some(scope.digest.as_str()) {
            return Ok(None);
        }
        selected.snapshot
    } else {
        let snapshot = observe::collect(&scope.dir, true)?;
        if snapshot.batch.batch_id != scope.batch.batch_id
            || snapshot.batch.revision != scope.batch.revision
        {
            return Ok(None);
        }
        snapshot
    };
    for repo in snapshot
        .batch
        .repos
        .iter()
        .filter(|repo| remote.enabled(repo))
    {
        let requiring_remote = snapshot
            .batch
            .items
            .iter()
            .filter(|item| {
                item.repo == repo.id
                    && (item.delivery == "remote" || item.require_remote_for_combine)
            })
            .collect::<Vec<_>>();
        if requiring_remote.is_empty() {
            continue;
        }
        let target = remote.target(repo).await.ok();
        for item in requiring_remote {
            let Some(facts) = snapshot.facts.get_mut(&item.id) else {
                continue;
            };
            let actual = remote.branch_head(repo, &item.branch).await.ok();
            let candidate = facts.delivery["candidate_oid"].as_str();
            let relation = match (candidate, actual.as_deref()) {
                (Some(expected), Some(actual)) if expected.eq_ignore_ascii_case(actual) => {
                    Relation::Equal
                }
                (Some(expected), Some(actual)) => {
                    match candidate::root(repo, &scope.local).ok().map(|root| {
                        (
                            candidate::ancestor(&root, expected, actual),
                            candidate::ancestor(&root, actual, expected),
                        )
                    }) {
                        Some((Some(true), _)) => Relation::RemoteAhead,
                        Some((_, Some(true))) => Relation::CandidateAhead,
                        Some((Some(false), Some(false))) => Relation::Diverged,
                        _ => Relation::Incomplete,
                    }
                }
                _ => Relation::Unavailable,
            };
            facts.target_oid.clone_from(&target);
            facts.remote_oid = actual;
            facts.relation = relation;
            if target.is_some() {
                facts.issues.retain(|reason| reason != "TARGET_UNAVAILABLE");
            }
        }
    }
    remote.platform(&mut snapshot).await?;
    let report = evaluate::evaluate(&snapshot, "verify", "combine", &[], time)?;
    Ok(Some((snapshot, report)))
}

fn delivery_ready(report: &Value, repo: &str) -> bool {
    let Some(items) = report["items"].as_array() else {
        return false;
    };
    let relevant = items
        .iter()
        .filter(|item| item["repo"] == repo && item["required"] == true)
        .collect::<Vec<_>>();
    !relevant.is_empty()
        && relevant
            .iter()
            .all(|item| item["verdict"] == "ready" && item["complete"] == true)
}

fn assignment(value: &str) -> Result<(&str, &str), AppError> {
    value
        .split_once('=')
        .filter(|(left, right)| !left.is_empty() && !right.is_empty())
        .ok_or_else(|| AppError::Usage("expected REPO=VALUE".into()))
}

fn run_id(value: &str) -> bool {
    (1..=96).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(super) fn timestamp() -> Result<String, AppError> {
    let now = SystemTime::now();
    let utc =
        crate::time::format_rfc3339(now).ok_or_else(|| reject("OBSERVATION_TIME_UNAVAILABLE"))?;
    let nanos = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|_| reject("OBSERVATION_TIME_UNAVAILABLE"))?
        .subsec_nanos();
    Ok(format!(
        "{}.{nanos:09}Z",
        utc.strip_suffix('Z')
            .ok_or_else(|| reject("OBSERVATION_TIME_UNAVAILABLE"))?
    ))
}

fn digest(value: &Value) -> Result<String, AppError> {
    serde_json::to_vec(value)
        .map(|data| hash(&data))
        .map_err(|_| reject("INTEGRATION_RECORD_ENCODING"))
}

fn reject(reason: &str) -> AppError {
    AppError::Other(reason.into())
}
