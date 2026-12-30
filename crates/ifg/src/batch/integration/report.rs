use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{json, Value};

use crate::batch::changes::{collect, diff_paths, git, git_path, revision};
use crate::batch::compact::{self, project};
use crate::batch::paging;
use crate::batch::run_record::{hash, RunRecord};
use crate::batch::scope::{self, IntegrationScope, RepositoryScope, Role};
use crate::batch::{Repo, Snapshot};
use crate::error::AppError;

use super::baseline::{self, Baseline};
use super::candidate::{self, Candidate};
use super::remote::{CiState, Observed, PullObservation, PullState};
use super::{delivery_ready, Scope, State};

#[derive(Clone, Copy, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Verdict {
    Ready,
    Blocked,
    Stale,
    Unknown,
}

#[derive(Serialize)]
struct Stage<'a> {
    id: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    repo: Option<&'a str>,
    verdict: Verdict,
    required: bool,
    source: &'static str,
    reasons: Vec<String>,
    action: &'static str,
    details: Value,
}

impl<'a> Stage<'a> {
    fn new(
        id: &'static str,
        repo: Option<&'a str>,
        verdict: Verdict,
        reason: &str,
        action: &'static str,
    ) -> Self {
        Self {
            id,
            repo,
            verdict,
            required: true,
            source: "local",
            reasons: vec![reason.into()],
            action,
            details: Value::Null,
        }
    }

    fn details(mut self, details: Value) -> Self {
        self.details = details;
        self
    }

    fn source(mut self, source: &'static str) -> Self {
        self.source = source;
        self
    }

    fn optional(mut self) -> Self {
        self.required = false;
        self
    }
}

#[derive(Serialize)]
pub(super) struct Report<'a> {
    schema: &'static str,
    batch_id: &'a str,
    revision: u64,
    manifest_digest: String,
    scope: &'static str,
    integration_scope: &'a IntegrationScope,
    observed_at: &'a str,
    offline: bool,
    online_sources: Vec<&'static str>,
    writes_performed: bool,
    first_incomplete: Option<usize>,
    stages: Vec<Stage<'a>>,
    can_continue: Vec<Value>,
    runs: Vec<Value>,
}

impl<'a> Report<'a> {
    pub(super) fn make(
        scope: &'a Scope,
        state: &'a State,
        deliveries: &Value,
        observations: &'a BTreeMap<String, Observed<PullObservation>>,
        time: &'a str,
        online: (bool, bool),
        changed: bool,
    ) -> Self {
        let runs = state.runs(&scope.dir);
        let mut repositories = Vec::new();
        let mut stages = Vec::new();
        if scope.integration.resolved() {
            repositories.extend(scope.repos().map(|repo| {
                View::new(
                    scope,
                    state,
                    observations,
                    repo,
                    &scope.integration.repositories[&repo.id],
                )
            }));
            repositories.sort_by_key(|view| view.plan.role != Role::Server);
        } else {
            stages.push(
                Stage::new(
                    "integration_scope",
                    None,
                    Verdict::Blocked,
                    "INTEGRATION_SCOPE_UNRESOLVED",
                    scope::CONFIRM,
                )
                .source("manifest")
                .details(json!(&scope.integration)),
            );
        }
        stages.push(delivery(deliveries, &repositories));

        let mut can_continue = Vec::new();
        let cross_repo = scope.integration.kind == "server_then_client";
        for view in &repositories {
            let server = view.plan.role == Role::Server;
            let docs = !server && !cross_repo && view.docs_only();
            stages.push(view.candidate_stage(scope));
            if let Some(contract) = view
                .plan
                .contract
                .as_ref()
                .filter(|contract| contract.requires_baseline_evidence())
            {
                let server_view = repositories
                    .iter()
                    .find(|entry| entry.repo.id == contract.server)
                    .expect("validated contract server");
                let latest = state.baselines.iter().rev().find(|entry| {
                    entry.client_repo == view.repo.id && entry.server_repo == contract.server
                });
                let baseline = view.baseline(server_view, latest);
                let ready = latest.filter(|_| baseline.verdict == Verdict::Ready);
                let missing_proof = ready
                    .is_none()
                    .then(|| json!({"baseline_reasons": baseline.reasons}));
                if contract.baseline {
                    stages.push(baseline);
                }
                if contract.combined_e2e {
                    let mut e2e = view.validation(
                        "client_e2e",
                        &runs,
                        ready,
                        false,
                        "record authenticated image proof and run the controlled E2E",
                    );
                    if let Some(details) = missing_proof {
                        e2e.details = details;
                    }
                    stages.push(e2e);
                    if ready.is_none() {
                        can_continue.push(json!({"repo": view.repo.id, "action": "run independent client documentation, help and targeted checks"}));
                    }
                }
            }
            stages.push(view.validation(
                if server {
                    "server_full"
                } else if docs {
                    "client_docs"
                } else {
                    "client_full"
                },
                &runs,
                None,
                docs,
                if docs {
                    "record a controlled documentation run"
                } else {
                    "record a controlled full run for this candidate"
                },
            ));
            stages.extend(view.pull_stages());
        }
        for view in &repositories {
            stages.push(view.synchronize());
            stages.push(view.smoke(&runs, state));
            stages.push(
                Stage::new(
                    "resources",
                    Some(&view.repo.id),
                    Verdict::Unknown,
                    "RESOURCE_REVIEW_OPTIONAL",
                    "review the post-sync resource inventory",
                )
                .optional()
                .source("local"),
            );
        }
        // Independent candidates and gate results stay visible even if an
        // earlier repository is waiting for its authorization or evidence.
        for stage in stages.iter().filter(|stage| {
            stage.verdict == Verdict::Unknown
                && matches!(
                    stage.id,
                    "candidate" | "server_full" | "client_docs" | "client_full"
                )
        }) {
            can_continue.push(json!({"repo": stage.repo, "action": stage.action}));
        }
        let first_incomplete = stages
            .iter()
            .position(|stage| stage.required && stage.verdict != Verdict::Ready);
        let online_sources: Vec<_> = [(online.0, "github"), (online.1, "ironforge")]
            .into_iter()
            .filter_map(|(enabled, source)| enabled.then_some(source))
            .collect();
        Self {
            schema: "ifg.collab.integration/1", batch_id: &scope.batch.batch_id, revision: scope.batch.revision,
            manifest_digest: format!("sha256:{}", scope.digest),
            scope: scope.integration.kind, integration_scope: &scope.integration,
            observed_at: time, offline: online_sources.is_empty(), online_sources, writes_performed: changed,
            first_incomplete, stages, can_continue,
            runs: runs.iter().map(|run| match run {
                Ok(run) => json!({"run_id":run.run_id,"repo":run.repo,"candidate_oid":run.candidate_oid,"tree_oid":run.tree_oid,
                    "kind":run.kind,"selection":run.selection,"source":run.source,"outcome":run.outcome,"observed_at":run.observed_at}),
                Err(id) => json!({"run_id":id,"outcome":"unavailable","reason":"RUN_RECORD_MISSING_OR_INVALID"}),
            }).collect(),
        }
    }

    pub(super) fn ready(&self) -> bool {
        self.first_incomplete.is_none()
    }

    pub(super) fn snapshot(
        &self,
        observed: &Snapshot,
        deliveries: &Value,
    ) -> super::snapshot::Document {
        super::snapshot::Document::collect(
            observed,
            deliveries,
            &self.manifest_digest,
            self.online_sources.contains(&"ironforge"),
            self.stages.iter().map(stage_compact),
        )
    }

    pub(super) fn compact(
        &self,
        snapshot: &Snapshot,
        deliveries: &Value,
        resources: Value,
        cursor: Option<&str>,
        prior: Option<&super::snapshot::Document>,
    ) -> Result<Value, AppError> {
        let first = self.first_incomplete.map(|index| {
            project(
                &stage_compact(&self.stages[index]),
                &["id", "repo", "verdict", "source", "reasons", "action"],
            )
        });
        let verdict = first
            .as_ref()
            .map_or(json!("ready"), |stage| stage["verdict"].clone());
        let candidate = self
            .stages
            .iter()
            .filter(|stage| stage.id == "candidate" && stage.details["oid"].is_string())
            .min_by_key(|stage| first.as_ref().and_then(|row| row["repo"].as_str()) != stage.repo)
            .map(|stage| project(&stage.details, &["repo", "oid", "target_oid", "tree_oid"]));
        let required = self.stages.iter().filter(|stage| stage.required).count();
        let ready = self
            .stages
            .iter()
            .filter(|stage| stage.required && stage.verdict == Verdict::Ready)
            .count();
        let mut header = json!({
            "schema":"ifg.collab.compact/1", "command":"integration",
            "batch_id":self.batch_id,"revision":self.revision,"manifest_digest":self.manifest_digest,
            "scope":self.scope,"scope_source":self.integration_scope.source,
            "source":if self.offline {"offline"} else {"configured_sources"},
            "online_sources":self.online_sources, "observed_at":self.observed_at,
            "verdict":verdict, "complete":self.ready(),
            "first_incomplete":first, "candidate":candidate,
            "counts":{"required":required, "ready":ready, "pending":required-ready,
                "optional":self.stages.len()-required, "can_continue":self.can_continue.len()},
            "delivery_counts":deliveries["counts"],
            "batch_counts":compact::batch_counts(&snapshot.batch, true),
            "expand":["collab batch integration --batch BATCH", "collab resume --batch BATCH --compact",
                "collab batch runs --batch BATCH show RUN_ID", "collab batch resources --batch BATCH"],
        });
        let mut rows = self.stages.iter().map(stage_compact).collect::<Vec<_>>();
        // Keep the formally earliest incomplete stage on the first page,
        // including when there are many independently observed repositories.
        if let Some(index) = self.first_incomplete {
            let first = rows.remove(index);
            rows.insert(0, first);
        }
        for action in &self.can_continue {
            let mut entry = action.clone();
            entry["kind"] = json!("can_continue");
            rows.push(entry);
        }
        if resources.to_string().len() <= 1200 {
            header["resources"] = resources;
        } else if let Some(by_repo) = resources.as_object() {
            header["resource_repositories"] = json!(by_repo.len());
            rows.extend(
                by_repo
                    .iter()
                    .map(|(repo, value)| json!({"kind":"resources","repo":repo,"resources":value})),
            );
        }
        rows.extend(compact::deliveries(snapshot, deliveries, false));
        if let Some(prior) = prior {
            super::snapshot::append(
                &mut header,
                &mut rows,
                prior,
                &self.snapshot(snapshot, deliveries),
                None,
                None,
            )?;
        }
        paging::page(header, "entries", rows, cursor)
    }

    pub(super) fn write(&self, summary: bool) -> Result<(), AppError> {
        let mut out = io::stdout().lock();
        let io_error = |_| AppError::Io("could not write integration report".into());
        if summary {
            writeln!(out, "{} r{} integration", self.batch_id, self.revision).map_err(io_error)?;
            for line in scope::summary(&json!(self.integration_scope)) {
                writeln!(out, "{line}").map_err(io_error)?;
            }
            if let Some(index) = self.first_incomplete {
                let stage = &self.stages[index];
                writeln!(
                    out,
                    "First incomplete: {} {} ({})",
                    stage.repo.unwrap_or("batch"),
                    stage.id,
                    stage.reasons.join(", ")
                )
                .map_err(io_error)?;
                writeln!(out, "Next: {}", stage.action).map_err(io_error)?;
            } else {
                writeln!(out, "All required stages confirmed").map_err(io_error)?;
            }
            for action in &self.can_continue {
                writeln!(
                    out,
                    "Can continue: {} {}",
                    action["repo"].as_str().unwrap_or("batch"),
                    action["action"].as_str().unwrap_or("")
                )
                .map_err(io_error)?;
            }
            for stage in &self.stages {
                let label = match stage.verdict {
                    Verdict::Ready => "ready",
                    Verdict::Blocked => "blocked",
                    Verdict::Stale => "stale",
                    Verdict::Unknown => "unknown",
                };
                writeln!(
                    out,
                    "  {} {} {} · {} · {}",
                    stage.repo.unwrap_or("batch"),
                    stage.id,
                    label,
                    stage.source,
                    stage.reasons.join(", ")
                )
                .map_err(io_error)?;
            }
        } else {
            let mut json = serde_json::to_value(self)
                .map_err(|_| AppError::Io("could not encode integration report".into()))?;
            json["verdict"] = if self.ready() {
                "ready".into()
            } else {
                json["stages"][self.first_incomplete.unwrap_or_default()]["verdict"].clone()
            };
            json["first_incomplete"] = self
                .first_incomplete
                .map_or(Value::Null, |index| json["stages"][index].clone());
            serde_json::to_writer(&mut out, &json)
                .map_err(|_| AppError::Io("could not encode integration report".into()))?;
            writeln!(out).map_err(io_error)?;
        }
        out.flush().map_err(io_error)
    }
}

fn stage_compact(stage: &Stage<'_>) -> Value {
    let details = &stage.details;
    let reference = match stage.id {
        "candidate" => project(details, &["oid", "target_oid", "tree_oid"]),
        "pull_request" => {
            let mut result = project(details, &["number"]);
            let observation = project(
                &details["observation"],
                &[
                    "source",
                    "head_oid",
                    "target_oid",
                    "merge_oid",
                    "state",
                    "ci",
                ],
            );
            if observation
                .as_object()
                .is_some_and(|fields| !fields.is_empty())
            {
                result["observation"] = observation;
                // Live observation timestamps are generated for every invocation.
                if stage.source == "historical" {
                    result["observation"]["observed_at"] =
                        details["observation"]["observed_at"].clone();
                }
            }
            result
        }
        "baseline" => project(
            details,
            &[
                "server_repo",
                "server_commit",
                "client_candidate",
                "image_id",
                "build_commit",
                "build_dirty",
                "snapshot_sha256",
                "authenticated_openapi_sha256",
            ],
        ),
        _ => project(
            details,
            &[
                "run_id",
                "merge_oid",
                "target_oid",
                "local_oid",
                "baseline_reasons",
            ],
        ),
    };
    let mut row = json!({
        "kind":"stage","id":stage.id,"repo":stage.repo,"verdict":stage.verdict,
        "required":stage.required,"source":stage.source,"reasons":stage.reasons,"action":stage.action,
    });
    if reference
        .as_object()
        .is_some_and(|fields| !fields.is_empty())
    {
        row["evidence_refs"] = reference;
    }
    let prerequisite = match stage.reasons.first().map(String::as_str) {
        Some("LIVE_MERGE_PROOF_REQUIRED") => Some("merge"),
        Some("PR_MERGE_NOT_PROVEN" | "CI_LIVE_RESULT_UNAVAILABLE") => Some("pull_request"),
        Some("E2E_BASELINE_UNAVAILABLE") => Some("baseline"),
        Some("CANDIDATE_NOT_RECORDED") if stage.id != "candidate" => Some("candidate"),
        _ => None,
    };
    if let Some(prerequisite) = prerequisite {
        row["blocked_by_stage"] = json!(prerequisite);
    }
    row
}

fn delivery<'a>(report: &Value, repositories: &[View<'a>]) -> Stage<'a> {
    let current = report["verdict"] == "ready" && report["complete"] == true;
    let historically_confirmed = !repositories.is_empty()
        && repositories.iter().all(|view| {
            delivery_ready(report, &view.repo.id)
                || (view
                    .candidate
                    .is_some_and(|candidate| candidate.delivery_ready)
                    && view.merged().is_ok()
                    && historical_delivery_applicable(report, &view.repo.id))
        });
    let (verdict, reason) = if current || historically_confirmed {
        (
            Verdict::Ready,
            if current {
                "DELIVERIES_VERIFIED"
            } else {
                "VERIFIED_DELIVERIES_INCLUDED_IN_MERGE"
            },
        )
    } else {
        let verdict = match report["verdict"].as_str() {
            Some("blocked") => Verdict::Blocked,
            Some("stale") => Verdict::Stale,
            _ => Verdict::Unknown,
        };
        (verdict, "DELIVERY_VERIFY_INCOMPLETE")
    };
    Stage::new("delivery", None, verdict, reason, "verify selected deliveries and their prerequisites")
        .source("p0_verify")
        .details(json!({
            "counts":report["counts"],"reasons":report["reasons"],
            "items":report["items"].as_array().into_iter().flatten().map(|item| json!({
                "id":item["id"],"verdict":item["verdict"],"reasons":item["reasons"],"required":item["required"]
            })).collect::<Vec<_>>()
        }))
}

fn historical_delivery_applicable(report: &Value, repo: &str) -> bool {
    // A merged PR can prove delivery when topic refs were removed. Current
    // review or policy failures still apply, including revoked evidence.
    report["items"].as_array().is_some_and(|items| {
        items
            .iter()
            .filter(|item| item["repo"] == repo && item["required"] == true)
            .all(|item| {
                item["candidate_oid"].is_string()
                    && item["reasons"].as_array().is_some_and(|reasons| {
                        reasons.iter().all(|reason| {
                            matches!(
                                reason["code"].as_str(),
                                Some(
                                    "REMOTE_MISSING"
                                        | "REMOTE_MISSING_AT_TARGET"
                                        | "REMOTE_UNAVAILABLE"
                                        | "WORKTREE_UNAVAILABLE"
                                        | "LOCAL_CANDIDATE_UNAVAILABLE"
                                )
                            )
                        })
                    })
            })
    })
}

struct View<'a> {
    repo: &'a Repo,
    plan: &'a RepositoryScope,
    root: Observed<PathBuf>,
    candidate: Option<&'a Candidate>,
    pr: Option<&'a super::remote::PullBinding>,
    live: Option<&'a Observed<PullObservation>>,
}

impl<'a> View<'a> {
    fn new(
        scope: &Scope,
        state: &'a State,
        observations: &'a BTreeMap<String, Observed<PullObservation>>,
        repo: &'a Repo,
        plan: &'a RepositoryScope,
    ) -> Self {
        Self {
            repo,
            plan,
            root: candidate::root(repo, &scope.local),
            candidate: state.candidate(&repo.id),
            pr: state.pull(&repo.id),
            live: observations.get(&repo.id),
        }
    }

    fn stage(
        &self,
        id: &'static str,
        verdict: Verdict,
        reason: &str,
        action: &'static str,
    ) -> Stage<'a> {
        Stage::new(id, Some(&self.repo.id), verdict, reason, action)
    }

    fn candidate_stage(&self, scope: &Scope) -> Stage<'a> {
        let stage = |verdict, reason| {
            self.stage(
                "candidate",
                verdict,
                reason,
                "compose and record the real candidate against the current target",
            )
        };
        let Some(record) = self.candidate else {
            return stage(Verdict::Unknown, "CANDIDATE_NOT_RECORDED");
        };
        let details = json!(record);
        if !scope.candidate_matches(record) {
            return stage(Verdict::Stale, "CANDIDATE_INTEGRATION_SCOPE_CHANGED").details(details);
        }
        let Ok(root) = &self.root else {
            return stage(Verdict::Unknown, root_reason(&self.root)).details(details);
        };
        if candidate::tree(root, &record.oid).as_deref() != Some(&record.tree_oid) {
            return stage(Verdict::Unknown, "CANDIDATE_OBJECT_OR_TREE_UNAVAILABLE")
                .details(details);
        }
        match candidate::inputs(scope, self.repo) {
            Ok(inputs) if inputs == record.inputs => {}
            Ok(_) => return stage(Verdict::Stale, "CANDIDATE_INPUTS_CHANGED").details(details),
            Err(_) => {
                return stage(Verdict::Unknown, "CANDIDATE_INPUTS_UNAVAILABLE").details(details)
            }
        }
        if self.merged().is_err() {
            let observed = match candidate::observed_repo(&scope.batch, &scope.local, self.repo) {
                Ok(value) => value,
                Err(reason) => return stage(Verdict::Unknown, reason).details(details),
            };
            let historical_merge = self
                .pr
                .and_then(|pr| pr.observation.as_ref())
                .is_some_and(|obs| confirmed_merge(root, record, obs).is_ok());
            let live_target = self
                .live
                .and_then(|obs| obs.as_ref().ok())
                .map(|obs| obs.target_oid.as_str());
            let target = live_target.or(observed.target.as_deref());
            match target {
                None => return stage(Verdict::Unknown, "TARGET_UNAVAILABLE").details(details),
                Some(target) if target != record.target_oid && !historical_merge => {
                    let mut changed =
                        stage(Verdict::Stale, "CANDIDATE_TARGET_CHANGED").details(details);
                    changed.action = "check whether the current target contains the candidate before recomposing against it";
                    return changed;
                }
                _ => {}
            }
            if !historical_merge
                && !candidate::observed_input_heads(
                    &scope.batch,
                    self.repo,
                    &observed,
                    &record.inputs,
                )
            {
                return stage(Verdict::Stale, "DELIVERY_HEAD_CHANGED").details(details);
            }
        }
        stage(Verdict::Ready, "CANDIDATE_COMPOSITION_VERIFIED").details(details)
    }

    fn docs_only(&self) -> bool {
        let Some(candidate) = self.candidate else {
            return false;
        };
        let Ok(root) = &self.root else { return false };
        diff_paths(root, &candidate.target_oid, &candidate.oid)
            .is_ok_and(|paths| !paths.is_empty() && paths.iter().all(|path| path.ends_with(".md")))
    }

    fn current_observation(&self) -> Option<&'a PullObservation> {
        self.live.and_then(|observed| observed.as_ref().ok())
    }

    fn merged(&self) -> Observed<&'a str> {
        let root = self.root.as_ref().map_err(|reason| *reason)?;
        let candidate = self.candidate.ok_or("CANDIDATE_NOT_RECORDED")?;
        let observation = self
            .current_observation()
            .ok_or("LIVE_PR_OBSERVATION_REQUIRED")?;
        confirmed_merge(root, candidate, observation)
    }

    fn pull_stages(&self) -> [Stage<'a>; 3] {
        let pr_stage =
            |verdict, reason, action| self.stage("pull_request", verdict, reason, action);
        let ci_stage = |verdict, reason| {
            self.stage(
                "ci",
                verdict,
                reason,
                "check required CI for this exact PR head",
            )
        };
        let merge_stage = |verdict, reason, action| self.stage("merge", verdict, reason, action);
        let verify = "look up the existing PR and target before deciding whether a merge is needed";
        let Some(pr) = self.pr else {
            return [
                pr_stage(
                    Verdict::Unknown,
                    "PR_NOT_BOUND",
                    "look up an existing PR and verify its head and target before binding",
                ),
                ci_stage(Verdict::Unknown, "CI_NOT_QUERIED").optional(),
                merge_stage(Verdict::Unknown, "PR_MERGE_NOT_PROVEN", verify),
            ];
        };
        let historical = pr.observation.as_ref();
        let Some(obs) = self.current_observation() else {
            let reason = self
                .live
                .and_then(|current| current.as_ref().err().copied())
                .unwrap_or(if historical.is_some() {
                    "HISTORICAL_OBSERVATION_ONLY"
                } else {
                    "PR_SOURCE_NOT_QUERIED"
                });
            return [
                pr_stage(Verdict::Unknown, reason, "refresh the bound PR and target from its configured remote")
                    .source(match (self.live, historical) {
                        (Some(Err(_)), _) => "remote_unavailable",
                        (None, Some(_)) => "historical",
                        _ => "manual_binding",
                    })
                    .details(json!({"number":pr.number,"observation":historical.filter(|_| self.live.is_none())})),
                if pr.require_ci {
                    ci_stage(Verdict::Unknown, "CI_LIVE_RESULT_UNAVAILABLE")
                } else {
                    ci_stage(Verdict::Unknown, "CI_NOT_QUERIED").optional()
                },
                merge_stage(Verdict::Unknown, "PR_MERGE_NOT_PROVEN",
                    "refresh the bound PR and target from its configured remote"),
            ];
        };
        let (pr_status, pr_reason, pr_action) = if obs.head_oid != pr.candidate {
            (Verdict::Stale, "PR_HEAD_CHANGED", "compare the bound PR head and target with the recorded candidate and recheck its evidence")
        } else {
            match obs.state {
                PullState::Closed => (
                    Verdict::Blocked,
                    "PR_CLOSED_UNMERGED",
                    "inspect the closed bound PR and its current target",
                ),
                PullState::Draft => (
                    Verdict::Blocked,
                    "PR_DRAFT",
                    "inspect the draft bound PR and its readiness",
                ),
                _ => (
                    Verdict::Ready,
                    "PR_HEAD_AND_TARGET_VERIFIED",
                    "inspect the bound PR and its exact head and target",
                ),
            }
        };
        let source = obs.source.name();
        let ci = if pr.require_ci {
            match (pr_status, obs.ci) {
                (Verdict::Stale, _) => ci_stage(Verdict::Stale, "CI_HEAD_CHANGED"),
                (_, CiState::Passed) => ci_stage(Verdict::Ready, "CI_PASSED"),
                (_, CiState::Failed) => ci_stage(Verdict::Blocked, "CI_FAILED"),
                (_, CiState::Pending) => ci_stage(Verdict::Blocked, "CI_PENDING"),
                _ => ci_stage(Verdict::Unknown, "CI_RESULT_UNAVAILABLE"),
            }
        } else {
            ci_stage(Verdict::Unknown, "CI_NOT_QUERIED").optional()
        };
        let merge = match self.merged() {
            Ok(oid) => merge_stage(Verdict::Ready, "PR_MERGE_CONTAINED_IN_TARGET", "compare the local target and exact merged commit")
                .details(json!({"merge_oid":oid,"target_oid":obs.target_oid,
                    "same_tree": self.root.as_ref().ok().and_then(|root| candidate::tree(root, oid))
                        .zip(self.candidate.map(|candidate| candidate.tree_oid.as_str())).is_some_and(|(tree, expected)| tree == expected)})),
            Err("PR_HEAD_CHANGED") => merge_stage(Verdict::Stale, "PR_HEAD_CHANGED", pr_action),
            Err("PR_OPEN") if pr_status == Verdict::Ready =>
                merge_stage(Verdict::Blocked, "PR_OPEN", "confirm preceding gates and let the coordinator decide whether to merge"),
            Err("PR_CLOSED_UNMERGED" | "PR_DRAFT") =>
                merge_stage(Verdict::Unknown, pr_reason, pr_action),
            Err(reason) if obs.state == PullState::Merged =>
                merge_stage(Verdict::Unknown, reason,
                    "verify that the live target contains the recorded merge and that the merge includes the exact candidate"),
            Err(reason) => merge_stage(Verdict::Unknown, reason, verify),
        };
        [
            pr_stage(pr_status, pr_reason, pr_action)
                .source(source)
                .details(json!({"number":pr.number,"observation":obs})),
            ci.source(source),
            merge.source(source),
        ]
    }

    fn baseline(&self, server: &View<'_>, baseline: Option<&Baseline>) -> Stage<'a> {
        let stage = |verdict, reason| {
            self.stage(
                "baseline",
                verdict,
                reason,
                "refresh the image and authenticated OpenAPI for the proven server merge",
            )
        };
        let Some(baseline) = baseline else {
            return stage(Verdict::Unknown, "BASELINE_NOT_RECORDED");
        };
        let value = json!(baseline);
        let Some(client) = self.candidate else {
            return stage(Verdict::Unknown, "CLIENT_CANDIDATE_NOT_RECORDED").details(value);
        };
        if client.oid != baseline.client_candidate {
            return stage(Verdict::Stale, "BASELINE_CLIENT_CANDIDATE_CHANGED").details(value);
        }
        let latest_merge = match server.merged() {
            Ok(merge) => merge,
            Err(reason) => {
                return stage(Verdict::Unknown, reason)
                    .source("historical")
                    .details(value)
            }
        };
        if latest_merge != baseline.server_commit {
            return stage(Verdict::Stale, "IMAGE_MERGE_CHANGED").details(value);
        }
        if !baseline.reasons.is_empty() {
            let mut stage = stage(Verdict::Stale, "BASELINE_MISMATCH")
                .source("recorded_authenticated_baseline")
                .details(value);
            stage.reasons.clone_from(&baseline.reasons);
            return stage;
        }
        if !self
            .root
            .as_ref()
            .is_ok_and(|root| baseline::files_match(root, client, baseline))
        {
            return stage(Verdict::Unknown, "BASELINE_CANDIDATE_FILES_UNAVAILABLE").details(value);
        }
        stage(Verdict::Ready, "BASELINE_MATCHES_MERGE_AND_CANDIDATE")
            .source("recorded_authenticated_baseline")
            .details(value)
    }

    fn validation(
        &self,
        id: &'static str,
        runs: &[Result<RunRecord, &str>],
        baseline: Option<&Baseline>,
        docs: bool,
        action: &'static str,
    ) -> Stage<'a> {
        let stage = |verdict, reason| self.stage(id, verdict, reason, action).source("b4");
        let Some(candidate) = self.candidate else {
            return stage(Verdict::Unknown, "CANDIDATE_NOT_RECORDED");
        };
        if id == "client_e2e"
            && baseline
                .and_then(|entry| entry.e2e_selection.as_ref())
                .is_none()
        {
            return stage(Verdict::Unknown, "E2E_BASELINE_UNAVAILABLE");
        }
        let profile = self.plan.validation_profile.selection();
        let matches = |run: &RunRecord| {
            if let Some(baseline) = baseline {
                run.kind == "e2e"
                    && baseline.e2e_selection.as_deref() == Some(run.selection.as_str())
            } else {
                (run.kind == "full" || (docs && run.kind == "docs")) && run.selection == profile
            }
        };
        let applicable = runs
            .iter()
            .filter_map(|result| result.as_ref().ok())
            .filter(|run| run.repo == self.repo.id && run.source == "controlled" && matches(run))
            .collect::<Vec<_>>();
        let Some(run) = latest(applicable.iter().copied().filter(|run| {
            run.candidate_oid == candidate.oid && run.tree_oid == candidate.tree_oid
        })) else {
            return if applicable.is_empty() {
                stage(Verdict::Unknown, "NO_MATCHING_CONTROLLED_RUN")
            } else {
                stage(Verdict::Stale, "RUN_CANDIDATE_OR_TREE_CHANGED")
            };
        };
        let data = json!({"run_id":run.run_id,"selection":run.selection,"kind":run.kind,
            "observed_at":run.observed_at,"steps":run.steps,"build":run.build});
        if runs.iter().any(Result::is_err) {
            return stage(Verdict::Unknown, "RUN_RECORD_MISSING_OR_INVALID").details(data);
        }
        if run.outcome != "passed" {
            return stage(
                if run.outcome == "failed" {
                    Verdict::Blocked
                } else {
                    Verdict::Unknown
                },
                "RUN_DID_NOT_PROVE_SUCCESS",
            )
            .details(data);
        }
        if !self.root.as_ref().is_ok_and(|root| matches_lock(root, run)) {
            return stage(Verdict::Unknown, "RUN_LOCKFILE_IDENTITY_UNCONFIRMED").details(data);
        }
        if let Some(baseline) = baseline {
            if !run.build.as_ref().is_some_and(|build| {
                build.image_id.as_deref() == Some(&baseline.image_id)
                    && build.server_commit.as_deref() == Some(&baseline.server_commit)
                    && build.server_dirty == Some(false)
                    && build.binary_source.as_deref() == Some("candidate_build")
            }) {
                return stage(Verdict::Stale, "E2E_BUILD_OR_IMAGE_CHANGED").details(data);
            }
        }
        stage(Verdict::Ready, "CONTROLLED_RUN_VERIFIED").details(data)
    }

    fn synchronize(&self) -> Stage<'a> {
        let stage = |verdict, reason| {
            self.stage(
                "sync",
                verdict,
                reason,
                match reason {
                    "LIVE_MERGE_PROOF_REQUIRED" | "LIVE_TARGET_REQUIRED" => {
                        "verify the bound PR merge and current target before inspecting local synchronization"
                    }
                    "LOCAL_TARGET_BEHIND" => {
                        "check that the local target is clean and can fast-forward to the verified remote target"
                    }
                    "LOCAL_TARGET_AHEAD" | "LOCAL_TARGET_DIVERGED" => {
                        "inspect local and verified remote target ancestry"
                    }
                    _ => "inspect the local target checkout and its changes",
                },
            )
        };
        if self.merged().is_err() {
            return stage(Verdict::Unknown, "LIVE_MERGE_PROOF_REQUIRED");
        }
        let Ok(root) = &self.root else {
            return stage(Verdict::Unknown, root_reason(&self.root));
        };
        let Some(observed) = self.current_observation() else {
            return stage(Verdict::Unknown, "LIVE_TARGET_REQUIRED");
        };
        let target = &observed.target_oid;
        let local = revision(root, &self.repo.target_ref);
        let local_value = local.as_deref();
        let current_checkout = checkout(root, &self.repo.target_ref).and_then(|checkout| {
            let changes = collect(&checkout, "HEAD").ok()?;
            (changes.complete && Some(changes.head.as_str()) == local_value).then_some(changes)
        });
        let (verdict, reason) = match local.as_deref() {
            None => (Verdict::Unknown, "LOCAL_TARGET_UNAVAILABLE"),
            Some(local) if local == target => {
                if current_checkout.is_some() {
                    (Verdict::Ready, "LOCAL_TARGET_SYNCHRONIZED")
                } else {
                    (Verdict::Unknown, "LOCAL_TARGET_WORKTREE_UNAVAILABLE")
                }
            }
            Some(local) => match (
                candidate::ancestor(root, local, target),
                candidate::ancestor(root, target, local),
            ) {
                (Some(true), _) => (Verdict::Stale, "LOCAL_TARGET_BEHIND"),
                (_, Some(true)) => (Verdict::Stale, "LOCAL_TARGET_AHEAD"),
                (Some(false), Some(false)) => (Verdict::Stale, "LOCAL_TARGET_DIVERGED"),
                _ => (Verdict::Unknown, "TARGET_ANCESTRY_UNAVAILABLE"),
            },
        };
        let details = json!({"target_ref":self.repo.target_ref,"target_oid":target,"local_oid":local,
            "worktree_paths":current_checkout.as_ref().map(|changes| &changes.paths)});
        if current_checkout
            .as_ref()
            .is_some_and(|changes| changes.dirty)
        {
            let mut blocked =
                stage(Verdict::Blocked, "LOCAL_TARGET_WORKTREE_DIRTY").details(details);
            if verdict != Verdict::Ready {
                blocked.reasons.push(reason.into());
            }
            blocked
        } else {
            stage(verdict, reason).details(details)
        }
    }

    fn smoke(&self, runs: &[Result<RunRecord, &str>], state: &State) -> Stage<'a> {
        let stage = |verdict, reason| {
            self.stage(
                "smoke",
                verdict,
                reason,
                "after synchronizing, record a controlled smoke run for the current target",
            )
        };
        if self.merged().is_err() {
            return stage(Verdict::Unknown, "LIVE_MERGE_PROOF_REQUIRED");
        }
        let Some(observed) = self.current_observation() else {
            return stage(Verdict::Unknown, "LIVE_TARGET_REQUIRED");
        };
        let Ok(root) = &self.root else {
            return stage(Verdict::Unknown, root_reason(&self.root));
        };
        let benchmark = latest(
            runs.iter()
                .filter_map(|result| result.as_ref().ok())
                .filter(|run| {
                    run.repo == self.repo.id
                        && run.candidate_oid == observed.target_oid
                        && run.source == "controlled"
                        && state
                            .runs
                            .iter()
                            .any(|reference| reference.id == run.run_id && reference.post_sync)
                        && match run.kind.as_str() {
                            "cargo" | "nextest" => true,
                            "full" => run.selection == self.plan.validation_profile.selection(),
                            "docs" => {
                                self.docs_only()
                                    && run.selection == self.plan.validation_profile.selection()
                            }
                            _ => false,
                        }
                        && candidate::tree(root, &run.candidate_oid).as_deref()
                            == Some(&run.tree_oid)
                        && matches_lock(root, run)
                }),
        );
        match benchmark {
            Some(run) if run.outcome == "passed" && !runs.iter().any(Result::is_err) => {
                stage(Verdict::Ready, "CURRENT_TARGET_RUN_VERIFIED")
                    .details(json!({"run_id":run.run_id,"target_oid":observed.target_oid}))
            }
            _ => stage(Verdict::Unknown, "CURRENT_TARGET_SMOKE_UNPROVEN")
                .details(json!({"target_oid":observed.target_oid})),
        }
    }
}

fn matches_lock(root: &Path, run: &RunRecord) -> bool {
    run.kind == "docs"
        || run
            .inputs
            .as_ref()
            .and_then(|inputs| inputs.lock_sha256.as_ref())
            .is_some_and(|expected| {
                candidate::blob(root, &run.candidate_oid, "Cargo.lock")
                    .is_ok_and(|lock| hash(&lock) == *expected)
            })
}

fn latest<'a>(runs: impl Iterator<Item = &'a RunRecord>) -> Option<&'a RunRecord> {
    runs.max_by_key(|run| crate::time::parse_rfc3339(&run.observed_at))
}

fn checkout(root: &Path, target_ref: &str) -> Option<PathBuf> {
    let result = git(root, &["worktree", "list", "--porcelain", "-z"])
        .ok()?
        .success()
        .ok()?;
    let common = git_path(root, "--git-common-dir").ok()?;
    for record in result
        .stdout
        .split(|byte| *byte == 0)
        .collect::<Vec<_>>()
        .split(|part| part.is_empty())
    {
        let Some(path) = record
            .first()
            .and_then(|part| part.strip_prefix(b"worktree "))
        else {
            continue;
        };
        if record
            .iter()
            .any(|part| part.strip_prefix(b"branch ") == Some(target_ref.as_bytes()))
        {
            let path = PathBuf::from(std::str::from_utf8(path).ok()?);
            let valid = git_path(&path, "--git-common-dir").ok()? == common
                && git(&path, &["symbolic-ref", "--quiet", "HEAD"])
                    .ok()?
                    .text()
                    .ok()?
                    .as_str()
                    == target_ref;
            return valid.then_some(path);
        }
    }
    None
}

pub(super) fn synced_target(root: &Path, repo: &Repo, target: &str) -> bool {
    revision(root, &repo.target_ref).as_deref() == Some(target)
        && checkout(root, &repo.target_ref).is_some_and(|path| {
            collect(&path, "HEAD")
                .is_ok_and(|changes| changes.complete && !changes.dirty && changes.head == target)
        })
}

fn root_reason(root: &Observed<PathBuf>) -> &'static str {
    root.as_ref().err().copied().unwrap_or("REPO_UNAVAILABLE")
}

pub(super) fn confirmed_merge<'a>(
    root: &Path,
    candidate: &Candidate,
    observed: &'a PullObservation,
) -> Observed<&'a str> {
    if observed.head_oid != candidate.oid {
        return Err("PR_HEAD_CHANGED");
    }
    if observed.state != PullState::Merged {
        return Err(match observed.state {
            PullState::Open => "PR_OPEN",
            PullState::Draft => "PR_DRAFT",
            _ => "PR_CLOSED_UNMERGED",
        });
    }
    let oid = observed
        .merge_oid
        .as_deref()
        .ok_or("PR_MERGE_OID_UNAVAILABLE")?;
    match candidate::ancestor(root, oid, &observed.target_oid) {
        Some(true) => {}
        Some(false) => return Err("PR_MERGE_NOT_CONTAINED_IN_TARGET"),
        None => return Err("MERGE_TARGET_ANCESTRY_UNAVAILABLE"),
    }
    if candidate::ancestor(root, &candidate.target_oid, oid) != Some(true) {
        return Err("MERGE_BASE_NOT_PROVEN");
    }
    if candidate::ancestor(root, &candidate.oid, oid) != Some(true)
        && candidate::tree(root, oid).as_deref() != Some(&candidate.tree_oid)
    {
        return Err("MERGE_CANDIDATE_EQUIVALENCE_UNPROVEN");
    }
    Ok(oid)
}

/// Expose the existing offline candidate and validation judgments without an
/// integration write path or large embedded run transcripts.
pub(super) fn audit_stages(
    scope: &Scope,
    state: &State,
    selected_repos: &std::collections::BTreeSet<&str>,
    runs: &[Result<RunRecord, &str>],
) -> Vec<Value> {
    let observations = BTreeMap::new();
    let views = scope
        .repos()
        .filter_map(|repo| {
            scope.integration.repositories.get(&repo.id).map(|plan| {
                (
                    repo.id.as_str(),
                    View::new(scope, state, &observations, repo, plan),
                )
            })
        })
        .collect::<BTreeMap<_, _>>();
    let mut rows = Vec::new();
    for (id, view) in &views {
        if !selected_repos.contains(id) || view.candidate.is_none() {
            continue;
        }
        let record = view.candidate.expect("recorded candidate");
        let candidate = if record.repo == view.repo.id
            && crate::batch::observe::records::full_oid(&record.target_oid)
        {
            view.candidate_stage(scope)
        } else {
            view.stage(
                "candidate",
                Verdict::Unknown,
                "CANDIDATE_RECORD_INVALID",
                "",
            )
        };
        let docs = view.plan.role != Role::Server
            && scope.integration.kind != "server_then_client"
            && view.docs_only();
        let gate = if view.plan.role == Role::Server {
            "server_full"
        } else if docs {
            "client_docs"
        } else {
            "client_full"
        };
        let validation = view.validation(gate, runs, None, docs, "");
        let [pull, ci, _] = view.pull_stages();
        let candidate_oid =
            crate::batch::observe::records::full_oid(&record.oid).then_some(&record.oid);
        let mut stages = vec![candidate, validation, pull.optional(), ci];
        if let Some(contract) = view
            .plan
            .contract
            .as_ref()
            .filter(|entry| entry.requires_baseline_evidence())
        {
            if let Some(server) = views.get(contract.server.as_str()) {
                let latest =
                    state.baselines.iter().rev().find(|entry| {
                        entry.client_repo == *id && entry.server_repo == contract.server
                    });
                let baseline = view.baseline(server, latest);
                if contract.combined_e2e {
                    let ready = latest.filter(|_| baseline.verdict == Verdict::Ready);
                    stages.push(view.validation("client_e2e", runs, ready, false, ""));
                }
                if contract.baseline {
                    stages.push(baseline);
                }
            }
        }
        rows.extend(stages.into_iter().map(|stage| {
            let details = &stage.details;
            let history = view.pr.and_then(|binding| binding.observation.as_ref());
            let historical = (stage.id == "pull_request").then_some(history).flatten().map(|obs| {
                let full = crate::batch::observe::records::full_oid;
                json!({
                    "source":obs.source.name(), "state":obs.state, "ci":obs.ci,
                    "head_oid":full(&obs.head_oid).then_some(&obs.head_oid),
                    "target_oid":full(&obs.target_oid).then_some(&obs.target_oid),
                    "merge_oid":obs.merge_oid.as_deref().filter(|oid| full(oid)),
                    "observed_at":crate::time::parse_rfc3339(&obs.observed_at).map(|_| &obs.observed_at),
                })
            });
            json!({
                "kind":"integration", "repo":stage.repo, "stage":stage.id,
                "verdict":stage.verdict, "required":stage.required, "source":stage.source,
                "candidate_oid":candidate_oid, "reason":stage.reasons.first(),
                "run_id":details["run_id"],
                "tree_oid":details["tree_oid"].as_str().filter(|oid| crate::batch::observe::records::full_oid(oid)),
                "target_oid":details["target_oid"].as_str().filter(|oid| crate::batch::observe::records::full_oid(oid)),
                "pr_number":details["number"], "historical":historical,
            })
        }));
    }
    rows
}
