//! A portable local observation. It is never used as approval or live evidence.
mod diff;

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{cli::Cli, error::AppError, time::parse_rfc3339};

use super::compact::{entries, write};
use super::observe::records::{full_oid, Directory};
use super::run_record::hash;
use super::scope::IntegrationScope;
use super::{integration, Snapshot};

pub(super) use diff::append;

const SCHEMA: &str = "ifg.collab.snapshot/1";
const LIMIT: usize = 4 * 1024 * 1024;

type Fields = BTreeMap<String, Atom>;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(untagged)]
enum Atom {
    Text(String),
    Bool(bool),
    Number(u64),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Document {
    schema: String,
    batch_id: String,
    revision: u64,
    previous_revision: Option<u64>,
    manifest_digest: String,
    observed_at: String,
    stage: String,
    source: String,
    scope: String,
    manifest_complete: bool,
    remote_capability: String,
    platform_capability: String,
    repositories: BTreeMap<String, Repository>,
    deliveries: BTreeMap<String, Delivery>,
    integration: BTreeMap<String, BTreeMap<String, Fields>>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Repository {
    identity_digest: String,
    fields: Fields,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Delivery {
    repo: String,
    group: String,
    fields: Fields,
    checks: BTreeMap<String, Fields>,
    platform: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    observation: Document,
    record_digest: String,
}

const REPO_FIELDS: &[&str] = &[
    "role",
    "validation_profile",
    "basis",
    "problem",
    "base_oid",
    "target_ref_digest",
    "server",
    "baseline",
    "combined_e2e",
];

const DELIVERY_FIELDS: &[&str] = &[
    "owner_label",
    "disposition",
    "replaced_by",
    "required",
    "delivery",
    "branch_digest",
    "policy_digest",
    "candidate_oid",
    "local_oid",
    "remote_oid",
    "target_oid",
    "verdict",
    "evaluated_stage",
    "delivery_digest",
    "delivery_source",
];

const CHECK_FIELDS: &[&str] = &["verdict", "source", "evidence_id"];

const STAGE_FIELDS: &[&str] = &[
    "verdict",
    "source",
    "required",
    "reason",
    "action",
    "oid",
    "target_oid",
    "tree_oid",
    "number",
    "head_oid",
    "merge_oid",
    "state",
    "ci",
    "pull_source",
    "pull_observed_at",
    "server_repo",
    "server_commit",
    "client_candidate",
    "image_id",
    "build_commit",
    "build_dirty",
    "snapshot_sha256",
    "authenticated_openapi_sha256",
    "run_id",
    "local_oid",
];

pub(super) fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

fn token(value: &str) -> bool {
    value.len() <= 128
        && !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-:".contains(&byte))
        && !value.starts_with("ifp_")
}

fn sha256(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|digest| {
        digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

fn digest(bytes: &[u8]) -> String {
    format!("sha256:{}", hash(bytes))
}

fn atom(value: &Value) -> Option<Atom> {
    match value {
        Value::String(text) if token(text) => Some(Atom::Text(text.clone())),
        Value::Bool(value) => Some(Atom::Bool(*value)),
        Value::Number(value) => value.as_u64().map(Atom::Number),
        _ => None,
    }
}

fn project(fields: &mut Fields, value: &Value, keys: &[&str]) {
    fields.extend(
        keys.iter()
            .filter_map(|&key| Some((key.into(), atom(&value[key])?))),
    );
}

impl Document {
    /// For narrow views, report rows are scoped but the entire validated
    /// manifest is still available to distinguish omission from removal.
    pub(super) fn collect(
        snapshot: &Snapshot,
        report: &Value,
        manifest_digest: &str,
        platform_requested: bool,
        stages: impl IntoIterator<Item = Value>,
    ) -> Self {
        let batch = &snapshot.batch;
        let scope = IntegrationScope::resolve(batch);
        let roles = json!(scope.repositories);
        let repositories = batch
            .repos
            .iter()
            .map(|repo| {
                let mut fields = Fields::new();
                project(&mut fields, &roles[&repo.id], REPO_FIELDS);
                project(&mut fields, &roles[&repo.id]["contract"], REPO_FIELDS);
                if let Some(problem) = scope.problems.get(&repo.id) {
                    fields.insert("problem".into(), Atom::Text((*problem).into()));
                }
                fields.insert("base_oid".into(), Atom::Text(repo.base_oid.clone()));
                fields.insert(
                    "target_ref_digest".into(),
                    Atom::Text(digest(repo.target_ref.as_bytes())),
                );
                (
                    repo.id.clone(),
                    Repository {
                        identity_digest: digest(
                            json!([repo.kind, repo.identity, repo.repo_id])
                                .to_string()
                                .as_bytes(),
                        ),
                        fields,
                    },
                )
            })
            .collect();
        let reports: BTreeMap<_, _> = entries(&report["items"])
            .filter_map(|item| Some((item["id"].as_str()?, item)))
            .collect();
        let deliveries = batch.items.iter().map(|item| {
            let mut fields = Fields::new();
            let policy_digest = digest(json!([
                item.paths,
                item.required_checks.iter().map(|id| {
                    batch.checks.iter().find(|check| &check.id == id).map(|check|
                        json!([id, check.kind, check.accepts, check.expected]))
                }).collect::<Vec<_>>(),
                item.dependencies.iter().map(|dep| json!([dep.item, dep.at, dep.requires])).collect::<Vec<_>>(),
                item.require_remote_for_combine,
            ]).to_string().as_bytes());
            project(&mut fields, &json!({
                "owner_label":item.owner,"disposition":item.disposition.as_deref().unwrap_or("active"),
                "replaced_by":item.replaced_by,"required":item.required,"delivery":item.delivery,
                "branch_digest":digest(item.branch.as_bytes()),"policy_digest":policy_digest,
            }), DELIVERY_FIELDS);
            let row = reports.get(item.id.as_str()).copied().unwrap_or(&Value::Null);
            project(&mut fields, row, DELIVERY_FIELDS);
            let checks = entries(&row["checks"]).filter_map(|check| {
                let mut fields = Fields::new();
                project(&mut fields, check, CHECK_FIELDS);
                Some((check["id"].as_str()?.to_owned(), fields))
            }).collect();
            let facts = snapshot.facts.get(&item.id);
            let delivery_source = match facts {
                Some(facts) if facts.digest.is_some() => {
                    project(&mut fields, &json!({"delivery_digest":facts.digest}), DELIVERY_FIELDS);
                    "observed"
                }
                Some(facts) if facts.issues.iter().any(|issue| issue == "DELIVERY_MISSING") =>
                    "source_missing",
                Some(facts) if facts.issues.iter().any(|issue| matches!(issue.as_str(),
                    "DELIVERY_INVALID" | "DELIVERY_UNAVAILABLE")) => "unreadable",
                Some(_) => "no_selection",
                None => "not_queried",
            };
            fields.insert("delivery_source".into(), Atom::Text(delivery_source.into()));
            let platform = if item.task_id.is_none() {
                "unbound"
            } else if facts.is_some_and(|facts| !facts.task.is_null()) {
                "observed"
            } else if platform_requested && facts.is_some() {
                "unavailable"
            } else {
                "not_queried"
            };
            (item.id.clone(), Delivery {
                repo: item.repo.clone(), group: item.group.clone(), fields, checks, platform: platform.into(),
            })
        }).collect();
        let mut integration = BTreeMap::<String, BTreeMap<String, Fields>>::new();
        for row in stages {
            let Some(id) = row["id"].as_str() else {
                continue;
            };
            let repo = row["repo"].as_str().unwrap_or_default().to_owned();
            let mut fields = Fields::new();
            project(&mut fields, &row, STAGE_FIELDS);
            project(&mut fields, &row["evidence_refs"], STAGE_FIELDS);
            project(
                &mut fields,
                &row["evidence_refs"]["observation"],
                &["head_oid", "target_oid", "merge_oid", "state", "ci"],
            );
            project(
                &mut fields,
                &json!({
                        "reason": row["reasons"][0],
                        "pull_source": row["evidence_refs"]["observation"]["source"],
                "pull_observed_at": row["evidence_refs"]["observation"]["observed_at"],
                    }),
                STAGE_FIELDS,
            );
            integration
                .entry(repo)
                .or_default()
                .insert(id.into(), fields);
        }
        Self {
            schema: SCHEMA.into(),
            batch_id: batch.batch_id.clone(),
            revision: batch.revision,
            previous_revision: batch.previous_revision,
            manifest_digest: manifest_digest.into(),
            observed_at: report["observed_at"].as_str().unwrap_or_default().into(),
            stage: report["stage"].as_str().unwrap_or_default().into(),
            source: "offline".into(),
            scope: "batch".into(),
            manifest_complete: true,
            remote_capability: "not_queried".into(),
            platform_capability: if platform_requested {
                "requested"
            } else {
                "not_queried"
            }
            .into(),
            repositories,
            deliveries,
            integration,
        }
    }

    pub(crate) fn contains_group(&self, group: &str) -> bool {
        self.deliveries
            .values()
            .any(|delivery| delivery.group == group)
    }

    pub(crate) fn read(path: &Path) -> Result<Self, AppError> {
        let (parent, name) = location(path)?;
        let directory =
            Directory::open(parent).map_err(|error| error.input("snapshot directory"))?;
        let (value, _) = directory
            .read(&[name])
            .map_err(|error| error.input("snapshot"))?;
        let saved: Saved = serde_json::from_value(value).map_err(|_| invalid())?;
        if !saved.observation.valid() || saved.record_digest != seal(&saved.observation)? {
            return Err(invalid());
        }
        Ok(saved.observation)
    }

    fn valid(&self) -> bool {
        self.schema == SCHEMA
            && identifier(&self.batch_id)
            && self.revision > 0
            && match self.previous_revision {
                Some(previous) => previous > 0 && previous < self.revision,
                None => self.revision == 1,
            }
            && sha256(&self.manifest_digest)
            && parse_rfc3339(&self.observed_at).is_some()
            && self.stage == "combine"
            && self.source == "offline"
            && self.scope == "batch"
            && self.manifest_complete
            && self.remote_capability == "not_queried"
            && self.platform_capability == "not_queried"
            && (1..=32).contains(&self.repositories.len())
            && (1..=256).contains(&self.deliveries.len())
            && self.repositories.iter().all(|(id, repo)| {
                identifier(id)
                    && sha256(&repo.identity_digest)
                    && valid_fields(&repo.fields, REPO_FIELDS)
            })
            && self.deliveries.iter().all(|(id, delivery)| {
                identifier(id)
                    && identifier(&delivery.group)
                    && self.repositories.contains_key(&delivery.repo)
                    && matches!(delivery.platform.as_str(), "unbound" | "not_queried")
                    && valid_fields(&delivery.fields, DELIVERY_FIELDS)
                    && delivery
                        .checks
                        .iter()
                        .all(|(id, fields)| identifier(id) && valid_fields(fields, CHECK_FIELDS))
            })
            && self.integration.iter().all(|(repo, stages)| {
                (repo.is_empty() || self.repositories.contains_key(repo))
                    && stages
                        .iter()
                        .all(|(id, fields)| identifier(id) && valid_fields(fields, STAGE_FIELDS))
            })
    }
}

fn valid_fields(fields: &Fields, keys: &[&str]) -> bool {
    fields.iter().all(|(name, value)| {
        keys.contains(&name.as_str())
            && match value {
                Atom::Text(value)
                    if name.ends_with("_oid")
                        || matches!(
                            name.as_str(),
                            "oid" | "server_commit" | "client_candidate" | "build_commit"
                        ) =>
                {
                    full_oid(value)
                }
                Atom::Text(value) if name.ends_with("_digest") => sha256(value),
                Atom::Text(value) => token(value),
                Atom::Bool(_) => matches!(
                    name.as_str(),
                    "required" | "baseline" | "combined_e2e" | "build_dirty"
                ),
                Atom::Number(_) => name == "number",
            }
    })
}

fn invalid() -> AppError {
    AppError::Usage(
        "SNAPSHOT_INVALID: expected a valid offline batch snapshot and matching record digest"
            .into(),
    )
}

fn seal(observation: &Document) -> Result<String, AppError> {
    serde_json::to_vec(observation)
        .map(|bytes| digest(&bytes))
        .map_err(|_| invalid())
}

fn location(path: &Path) -> Result<(&Path, &OsStr), AppError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .ok_or_else(|| AppError::Usage("expected a snapshot file path".into()))?;
    Ok((parent, name))
}

pub(crate) async fn save(cli: &Cli, batch: &Path, out: &Path) -> Result<(), AppError> {
    let (parent, name) = location(out)?;
    let parent = parent
        .canonicalize()
        .map_err(|_| AppError::Io("snapshot output directory is unavailable".into()))?;
    let root = batch
        .canonicalize()
        .map_err(|_| AppError::Io("batch directory is unavailable".into()))?;
    let target = parent.join(name);
    if target
        .strip_prefix(&root)
        .ok()
        .and_then(|path| path.components().next())
        .is_some_and(|part| {
            [
                "batch.json",
                "local.json",
                "review.json",
                "p1",
                "deliveries",
                ".ifg-p1.lock",
            ]
            .iter()
            .any(|reserved| part.as_os_str().eq_ignore_ascii_case(reserved))
        })
    {
        return Err(AppError::Usage(
            "choose a snapshot path outside the batch record locations".into(),
        ));
    }
    if std::fs::symlink_metadata(&target).is_ok() {
        return Err(exists());
    }
    let observation = integration::capture_snapshot(cli, batch).await?;
    if !observation.valid() {
        return Err(invalid());
    }
    let record_digest = seal(&observation)?;
    let metadata = json!({
        "schema":SCHEMA, "batch_id":observation.batch_id, "revision":observation.revision,
        "manifest_digest":observation.manifest_digest, "observed_at":observation.observed_at,
        "record_digest":record_digest,
    });
    let saved = Saved {
        observation,
        record_digest,
    };
    let mut bytes = serde_json::to_vec(&saved).map_err(|_| invalid())?;
    bytes.push(b'\n');
    if bytes.len() > LIMIT {
        return Err(AppError::Usage(
            "SNAPSHOT_TOO_LARGE: local observation exceeds the file limit".into(),
        ));
    }
    let io = || AppError::Io("could not publish batch snapshot".into());
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(|_| io())?;
    temporary.write_all(&bytes).map_err(|_| io())?;
    temporary.as_file().sync_all().map_err(|_| io())?;
    temporary.persist_noclobber(target).map_err(|error| {
        if error.error.kind() == std::io::ErrorKind::AlreadyExists {
            exists()
        } else {
            io()
        }
    })?;
    write(&metadata)
}

fn exists() -> AppError {
    AppError::Usage("SNAPSHOT_EXISTS: choose a new --out file".into())
}
