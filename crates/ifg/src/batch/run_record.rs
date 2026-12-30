//! Sealed evidence exchanged by the run collector and integration evaluator.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::batch::observe::records::{self, Directory};
use crate::batch::Batch;
use crate::error::AppError;

pub(super) const SCHEMA: &str = "ifg.collab.integration-run/1";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RunRecord {
    pub schema: String,
    pub batch_id: String,
    pub revision: u64,
    pub manifest_digest: String,
    pub repo: String,
    pub candidate_oid: String,
    pub tree_oid: String,
    pub run_id: String,
    pub kind: String,
    pub selection: String,
    pub source: String,
    pub outcome: String,
    pub observed_at: String,
    pub steps: Vec<Step>,
    pub build: Option<BuildIdentity>,
    pub inputs: Option<RunInputs>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub allowed_skips: BTreeMap<String, String>,
    pub reasons: Vec<String>,
    pub record_digest: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Step {
    pub id: String,
    pub exit_code: Option<i32>,
    pub complete: bool,
    pub counts: Option<Counts>,
    pub output_sha256: Option<String>,
    pub parser: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Counts {
    pub passed: u64,
    pub failed: u64,
    pub skipped: u64,
    pub filtered: u64,
    pub ignored_e2e: u64,
    pub cases: Vec<String>,
    // Preserve the digest of existing v1 records when names were not recorded.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_cases: Vec<String>,
    pub skipped_cases: Vec<String>,
    pub ignored_e2e_cases: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BuildIdentity {
    pub binary_sha256: Option<String>,
    pub binary_source: Option<String>,
    pub image_id: Option<String>,
    pub server_commit: Option<String>,
    pub server_dirty: Option<bool>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RunInputs {
    pub environment_sha256: String,
    pub lock_sha256: Option<String>,
    pub platform: String,
}

const IFG_FULL: &[&str] = &[
    "fmt",
    "clippy",
    "man",
    "release",
    "cargo_test",
    "audit",
    "dependency_boundary",
    "full_gate",
];
const IRONFORGE_FULL_CARGO: &[&str] = &["docs", "fmt", "clippy", "cargo_test", "full_gate"];
const IRONFORGE_FULL_NEXTEST: &[&str] =
    &["docs", "fmt", "clippy", "nextest", "doc_tests", "full_gate"];

pub(crate) fn required_steps(
    kind: &str,
    selection: &str,
    nextest: bool,
) -> Option<&'static [&'static str]> {
    match (kind, selection) {
        ("cargo", _) => Some(&["cargo_test"]),
        ("nextest", _) => Some(&["nextest"]),
        ("docs", "ifg") => Some(&["git_diff_check", "markdown"]),
        ("docs", "ironforge") => Some(&["docs"]),
        ("full", "ifg") => Some(IFG_FULL),
        ("full", "ironforge") if nextest => Some(IRONFORGE_FULL_NEXTEST),
        ("full", "ironforge") => Some(IRONFORGE_FULL_CARGO),
        ("e2e", _) => Some(&["build_binary", "image_identity", "server_identity", "e2e"]),
        _ => None,
    }
}

impl RunRecord {
    pub(super) fn digest(&self) -> Result<String, AppError> {
        let mut data = serde_json::to_value(self).map_err(|_| invalid())?;
        data.as_object_mut()
            .ok_or_else(invalid)?
            .remove("record_digest");
        Ok(hash(&serde_json::to_vec(&data).map_err(|_| invalid())?))
    }

    pub(super) fn measured_outcome(&self) -> &'static str {
        if self
            .steps
            .iter()
            .any(|step| step.exit_code.is_some_and(|code| code != 0))
        {
            return "failed";
        }
        let expected = required_steps(
            &self.kind,
            &self.selection,
            self.steps.iter().any(|step| step.id == "nextest"),
        );
        let exact_steps = expected.is_some_and(|required| {
            self.steps
                .iter()
                .map(|step| step.id.as_str())
                .eq(required.iter().copied())
        });
        let all_completed = self.steps.iter().all(|step| {
            step.complete
                && step.exit_code == Some(0)
                && match step.id.as_str() {
                    "cargo_test" | "nextest" | "doc_tests" | "e2e" => {
                        step.counts.as_ref().is_some_and(|counts| {
                            counts.passed > 0
                                && counts.failed == 0
                                && counts.skipped_cases.len() as u64 == counts.skipped
                                && counts.skipped_cases.iter().all(|name| {
                                    counts.ignored_e2e_cases.contains(name)
                                        || self.allowed_skips.contains_key(name)
                                })
                                && (step.id != "e2e" || counts.skipped == 0)
                        }) && step.parser.is_some()
                            && step.output_sha256.is_some()
                    }
                    _ => step.counts.is_none(),
                }
        });
        let candidate_inputs = self.inputs.as_ref().is_some_and(|inputs| {
            !inputs.platform.is_empty()
                && sha(&inputs.environment_sha256)
                && (self.kind == "docs" || inputs.lock_sha256.as_deref().is_some_and(sha))
        });
        let build_verified = self.kind != "e2e"
            || self.build.as_ref().is_some_and(|build| {
                build.binary_sha256.as_deref().is_some_and(sha)
                    && build.binary_source.as_deref() == Some("candidate_build")
                    && build
                        .image_id
                        .as_deref()
                        .and_then(|value| value.strip_prefix("sha256:"))
                        .is_some_and(sha)
                    && build
                        .server_commit
                        .as_deref()
                        .is_some_and(records::full_oid)
                    && build.server_dirty == Some(false)
            });
        if self.source == "controlled"
            && self.reasons.is_empty()
            && exact_steps
            && all_completed
            && candidate_inputs
            && build_verified
        {
            "passed"
        } else {
            "incomplete"
        }
    }

    pub(super) fn validate(&self, run_id: &str) -> Result<(), AppError> {
        let unique_steps = self
            .steps
            .iter()
            .map(|step| &step.id)
            .collect::<BTreeSet<_>>();
        if self.schema != SCHEMA
            || self.run_id != run_id
            || !valid_id(run_id)
            || !valid_selection(&self.kind, &self.selection)
            || !sha(&self.manifest_digest)
            || !records::full_oid(&self.candidate_oid)
            || !records::full_oid(&self.tree_oid)
            || !matches!(self.source.as_str(), "controlled" | "manual")
            || crate::time::parse_rfc3339(&self.observed_at).is_none()
            || required_steps(&self.kind, &self.selection, false).is_none()
            || unique_steps.len() != self.steps.len()
            || self.steps.iter().any(|step| {
                !valid_id(&step.id)
                    || step
                        .output_sha256
                        .as_deref()
                        .is_some_and(|value| !sha(value))
                    || step.counts.as_ref().is_some_and(|counts| {
                        counts.ignored_e2e > counts.skipped
                            || counts.ignored_e2e_cases.len() as u64 != counts.ignored_e2e
                            || counts
                                .ignored_e2e_cases
                                .iter()
                                .any(|case| !counts.skipped_cases.contains(case))
                            || counts.skipped_cases.iter().collect::<BTreeSet<_>>().len()
                                != counts.skipped_cases.len()
                            || counts.passed.checked_add(counts.failed).is_none()
                    })
            })
            || self.outcome != self.measured_outcome()
            || self.record_digest != self.digest()?
        {
            return Err(invalid());
        }
        Ok(())
    }
}

impl RunRecord {
    pub(super) fn matches_batch(&self, batch: &Batch, manifest_digest: &str) -> bool {
        self.batch_id == batch.batch_id
            && self.revision == batch.revision
            && self.manifest_digest == manifest_digest
            && batch.repos.iter().any(|repo| repo.id == self.repo)
    }
}

pub(super) fn read(directory: &Directory, run_id: &str) -> Result<RunRecord, AppError> {
    if !valid_id(run_id) {
        return Err(invalid());
    }
    let (value, _) = directory
        .read(&["p1", "integration-runs", run_id, "result.json"])
        .map_err(|err| err.input("integration run result"))?;
    let record: RunRecord = serde_json::from_value(value).map_err(|_| invalid())?;
    record.validate(run_id)?;
    Ok(record)
}

pub(crate) fn load(dir: &Path, run_id: &str) -> Result<RunRecord, AppError> {
    if !valid_id(run_id) {
        return Err(invalid());
    }
    let directory = Directory::open(dir).map_err(|err| err.input("batch directory"))?;
    let record = read(&directory, run_id)?;
    let (batch, bytes) = records::manifest(&directory)?;
    if !record.matches_batch(&batch, &hash(&bytes)) {
        return Err(invalid());
    }
    Ok(record)
}

fn valid_selection(kind: &str, value: &str) -> bool {
    if matches!(kind, "cargo" | "nextest") {
        return value
            .split_once(':')
            .is_some_and(|(package, target)| valid_id(package) && valid_id(target));
    }
    valid_id(value)
}

pub(crate) fn valid_id(value: &str) -> bool {
    (1..=96).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn sha(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(crate) fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn invalid() -> AppError {
    AppError::Usage(
        "RUN_RECORD_INVALID: check the schema, digest, batch or measured outcome".into(),
    )
}
