//! Local collaboration batches. Reading a manifest or a review never executes actions.
pub(crate) mod audit;
pub mod changes;
pub(crate) mod compact;
pub mod dispatch;
pub(crate) mod handoff;
pub mod observe;
/// Explicit local preparation, kept separate from read-only observation.
pub mod prepare;
pub(crate) mod snapshot;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) mod run_record;
pub(crate) mod targets;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Batch {
    pub schema: String,
    pub batch_id: String,
    pub revision: u64,
    pub title: String,
    pub repos: Vec<Repo>,
    pub checks: Vec<Check>,
    pub items: Vec<Item>,
    #[serde(default)]
    pub anchor: Option<String>,
    #[serde(default)]
    pub group_id: Option<String>,
    #[serde(default)]
    pub platform_binding: Option<PlatformBinding>,
    #[serde(default)]
    pub previous_revision: Option<u64>,
    #[serde(default)]
    pub change_note: Option<String>,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlatformBinding {
    Optional,
    Required,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Repo {
    pub id: String,
    pub kind: String,
    pub identity: String,
    #[serde(default)]
    pub repo_id: Option<i64>,
    pub target_ref: String,
    pub base_oid: String,
    #[serde(default)]
    pub require_local_clean: bool,
    #[serde(default)]
    pub(crate) role: Option<scope::Role>,
    #[serde(default)]
    pub(crate) validation_profile: Option<scope::Profile>,
    #[serde(default)]
    pub(crate) contract: Option<scope::Contract>,
}
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub id: String,
    pub kind: String,
    pub accepts: Vec<String>,
    pub expected: BTreeMap<String, Value>,
}
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub id: String,
    pub group: String,
    pub repo: String,
    pub title: String,
    pub branch: String,
    pub required: bool,
    pub delivery: String,
    pub required_checks: Vec<String>,
    #[serde(default)]
    pub task_id: Option<String>,
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub dependencies: Vec<Dependency>,
    #[serde(default)]
    pub disposition: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub replaced_by: Option<String>,
    #[serde(default)]
    pub require_remote_for_combine: bool,
}
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dependency {
    pub item: String,
    pub at: String,
    pub requires: String,
}
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub batch: Batch,
    /// Parsed review.json or null. Evidence evaluation checks the content digest.
    pub review: Value,
    /// Observations keyed by stable item ID, never by branch alone.
    pub facts: BTreeMap<String, Facts>,
}
#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub local_oid: Option<String>,
    pub remote_oid: Option<String>,
    pub target_oid: Option<String>,
    /// Git relationship between candidate and remote (or unknown).
    pub relation: Relation,
    /// This item's actual local checkout, when bound.
    pub worktree: Worktree,
    /// Selected delivery record and digest of its exact bytes.
    pub delivery: Value,
    pub digest: Option<String>,
    pub(in crate::batch) audit_runs: checks::review::AuditRuns,
    pub(in crate::batch) run_evidence: BTreeMap<String, checks::review::RunEvidence>,
    /// Stable diagnostic codes only. Keep details out of machine output.
    pub issues: Vec<String>,
    /// A local publication prerequisite for combining this item.
    pub publication_issue: Option<&'static str>,
    /// Server responses obtained directly for a bound IronForge task.
    pub task: Value,
    pub completion: Value,
    pub dependencies: Value,
    /// Metadata obtained from the optional, explicitly requested handoff read.
    pub(crate) handoff: Value,
    pub(crate) handoff_context: Value,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Relation {
    Equal,
    CandidateAhead,
    RemoteAhead,
    Diverged,
    Missing,
    Incomplete,
    Offline,
    #[default]
    Unavailable,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Worktree {
    Clean,
    Dirty,
    Unrelated,
    WrongBranch,
    Unavailable,
    #[default]
    Unbound,
}

pub mod checks;
pub mod evaluate;
pub mod integration;
pub(crate) mod paging;
pub mod platform;
pub mod preflight;
pub mod resources;
pub mod runs;
pub(crate) mod scope;
