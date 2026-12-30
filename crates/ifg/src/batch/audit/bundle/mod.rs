//! Independent verification of the redacted audit bundle format.
mod files;
mod projection;
mod site;

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::batch::run_record;
use crate::error::AppError;

pub(super) use files::publish;
pub(super) use projection::{opaque, row};

const SCHEMA: &str = "ifg.collab.audit-bundle/1";
const MAX_FILES: usize = 512;
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 16 * 1024 * 1024;
const MAX_ROWS: usize = 16384;
const MAX_DEPTH: usize = 12;
const INDEX: &str = "manifest.json";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ScopeItem {
    pub repo: String,
    pub selected: bool,
    pub required: bool,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Deliveries,
    Findings,
    Run,
    IntegrationRun,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FileEntry {
    path: String,
    kind: Kind,
    record_id: Option<String>,
    items: BTreeSet<String>,
    bytes: u64,
    digest: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Manifest {
    schema: String,
    batch_id: String,
    revision: u64,
    manifest_digest: String,
    observed_at: String,
    originals: String,
    platform: String,
    scope: BTreeMap<String, ScopeItem>,
    files: Vec<FileEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    index_digest: Option<String>,
}

impl Manifest {
    pub(super) fn new(header: &Value, scope: BTreeMap<String, ScopeItem>) -> Self {
        let field = |key: &str| header[key].as_str().unwrap_or_default().to_owned();
        Self {
            schema: SCHEMA.into(),
            batch_id: field("batch_id"),
            revision: header["revision"].as_u64().unwrap_or_default(),
            manifest_digest: field("manifest_digest"),
            observed_at: field("observed_at"),
            originals: "omitted".into(),
            platform: "not_queried".into(),
            scope,
            files: Vec::new(),
            index_digest: None,
        }
    }

    pub(super) fn encode(
        mut self,
        artifacts: Vec<Artifact>,
    ) -> Result<Vec<(String, Vec<u8>)>, AppError> {
        if artifacts.len() >= MAX_FILES {
            return Err(limit());
        }
        let mut projections = Vec::new();
        let mut files = Vec::new();
        for artifact in artifacts {
            if projections.len() + artifact.rows.len() > MAX_ROWS {
                return Err(limit());
            }
            let bytes = encode(&artifact.rows)?;
            let path = filename(self.files.len());
            let entry = FileEntry {
                path: path.clone(),
                kind: artifact.kind,
                record_id: artifact.record_id,
                items: artifact.items,
                digest: digest(&bytes),
                bytes: bytes.len() as u64,
            };
            if !validate_artifact(&self, &entry, &artifact.rows) {
                return Err(AppError::Usage(
                    "could not project audit evidence in the bundle format".into(),
                ));
            }
            projections.extend(artifact.rows);
            self.files.push(entry);
            files.push((path, bytes));
        }
        self.index_digest = Some(digest(&encode(&self)?));
        self.validate()?;
        if !valid_relationships(&self, &projections) {
            return Err(AppError::Usage(
                "audit projection contains inconsistent references".into(),
            ));
        }
        let index = encode(&self)?;
        if files
            .iter()
            .map(|(_, bytes)| bytes.len() as u64)
            .sum::<u64>()
            + index.len() as u64
            > MAX_TOTAL_BYTES
        {
            return Err(limit());
        }
        files.push((INDEX.into(), index));
        Ok(files)
    }

    fn validate(&self) -> Result<(), AppError> {
        if self.schema != SCHEMA
            || self.originals != "omitted"
            || self.platform != "not_queried"
            || self.revision == 0
            || !projection::id(&self.batch_id)
            || !projection::prefixed_digest(&self.manifest_digest)
            || !projection::timestamp(&self.observed_at)
            || self.files.len() >= MAX_FILES
            || self.scope.is_empty()
            || self.scope.len() > 256
            || self
                .scope
                .iter()
                .any(|(id, item)| !projection::id(id) || !projection::id(&item.repo))
            || !self.scope.values().any(|item| item.selected)
            || !self.valid_files()
        {
            return Err(invalid_index());
        }
        Ok(())
    }

    fn valid_files(&self) -> bool {
        if !matches!(self.files.as_slice(), [deliveries, findings, ..]
            if deliveries.kind == Kind::Deliveries && findings.kind == Kind::Findings)
        {
            return false;
        }
        let mut ids = BTreeSet::new();
        self.files.iter().enumerate().all(|(index, entry)| {
            let id = entry.record_id.as_deref();
            entry.path == filename(index)
                && entry.bytes <= MAX_FILE_BYTES
                && entry.bytes > 0
                && projection::prefixed_digest(&entry.digest)
                && entry.items.iter().all(|item| self.scope.contains_key(item))
                && if index < 2 {
                    id.is_none()
                } else {
                    matches!(entry.kind, Kind::Run | Kind::IntegrationRun)
                        && id.is_some_and(projection::id)
                        && ids.insert((entry.kind, id))
                }
        })
    }
}

pub(super) struct Artifact {
    pub kind: Kind,
    pub record_id: Option<String>,
    pub items: BTreeSet<String>,
    pub rows: Vec<Value>,
}

pub(super) fn verify(
    directory: &Path,
    local: Option<&Path>,
    rerun: &[String],
) -> Result<(Value, bool), AppError> {
    if rerun.iter().any(|id| !run_record::valid_id(id))
        || rerun.iter().collect::<BTreeSet<_>>().len() != rerun.len()
    {
        return Err(AppError::Usage(
            "provide distinct controlled --rerun IDs".into(),
        ));
    }
    let reader = files::Reader::open(directory)
        .map_err(|_| AppError::Usage("bundle directory is missing, unreadable or unsafe".into()))?;
    let index = reader.read(INDEX).map_err(|_| invalid_index())?;
    let index_value = decode(&index).ok_or_else(invalid_index)?;
    let manifest: Manifest =
        serde_json::from_value(index_value.clone()).map_err(|_| invalid_index())?;
    manifest.validate()?;
    let mut serialized = serde_json::to_value(&manifest).map_err(|_| invalid_index())?;
    if serialized != index_value {
        return Err(invalid_index());
    }
    serialized
        .as_object_mut()
        .expect("manifest object")
        .remove("index_digest");
    if manifest.index_digest.as_deref() != Some(&digest(&encode(&serialized)?)) {
        return Err(invalid_index());
    }
    if manifest.files.iter().map(|entry| entry.bytes).sum::<u64>() + index.len() as u64
        > MAX_TOTAL_BYTES
    {
        return Err(limit());
    }
    let names = reader.names().map_err(|_| limit())?;
    let expected = file_names(&manifest);
    if !names.is_subset(&expected) {
        return Err(AppError::Usage(
            "bundle contains unindexed files or directories".into(),
        ));
    }
    let mut projections = Vec::new();
    let mut issues = Vec::new();
    let mut total_rows = 0;
    let mut total_bytes = index.len() as u64;
    for entry in &manifest.files {
        let report = read_artifact(&reader, entry, &mut total_bytes).and_then(|rows| {
            total_rows += rows.len();
            (total_rows <= MAX_ROWS && validate_artifact(&manifest, entry, &rows))
                .then_some(rows)
                .ok_or("PROJECTION_INVALID")
        });
        match report {
            Ok(rows) => projections.extend(rows),
            Err(reason) => issues.push(json!({
                "reason":reason, "path":entry.path, "kind":entry.kind,
                "record_id":entry.record_id, "affected_items":entry.items,
            })),
        }
    }
    if reader.names().ok().as_ref() != Some(&names)
        || reader.read(INDEX).ok().as_ref() != Some(&index)
    {
        issues.push(json!({"reason":"BUNDLE_CHANGED", "path":INDEX}));
    }
    if issues.is_empty() && !valid_relationships(&manifest, &projections) {
        issues.push(json!({"reason":"BUNDLE_REFERENCES_INVALID", "path":INDEX}));
    }
    let consistent = issues.is_empty();
    let (local_site, independent_rerun) =
        site::verify(&manifest, &projections, local, rerun, consistent);
    let source_required_gaps = projections.iter().filter(|row| required_gap(row)).count();
    let strict_gap = !consistent
        || source_required_gaps != 0
        || (local.is_some() && local_site["status"] != "consistent")
        || (!rerun.is_empty() && independent_rerun["status"] != "passed_for_selection");
    Ok((
        json!({
            "schema":"ifg.collab.audit-bundle-report/1", "batch_id":manifest.batch_id,
            "revision":manifest.revision, "manifest_digest":manifest.manifest_digest,
            "observed_at":manifest.observed_at, "scope":manifest.scope,
            "internal_consistency":{"status":if consistent { "consistent" } else { "inconsistent" }, "issues":issues},
            "local_site":local_site, "independent_rerun":independent_rerun,
            "source_originals":"not_included", "source_originals_verified":false,
            "platform":{"status":"not_queried", "reason":"OFFLINE"},
            "source_required_gaps":source_required_gaps, "writes_performed":false,
            "entries":projections,
        }),
        strict_gap,
    ))
}

fn required_gap(row: &Value) -> bool {
    matches!(
        row["kind"].as_str(),
        Some("gap" | "integration" | "integration_run")
    ) && row["required"] == true
        && row["verdict"] != "ready"
}

fn read_artifact(
    reader: &files::Reader,
    entry: &FileEntry,
    total: &mut u64,
) -> Result<Vec<Value>, &'static str> {
    if *total > MAX_TOTAL_BYTES {
        return Err("BUNDLE_SIZE_LIMIT_EXCEEDED");
    }
    let bytes = reader
        .read(&entry.path)
        .map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => "PROJECTION_MISSING",
            io::ErrorKind::InvalidData
            | io::ErrorKind::InvalidInput
            | io::ErrorKind::NotADirectory => "PROJECTION_INVALID",
            _ => "PROJECTION_UNREADABLE",
        })?;
    *total += bytes.len() as u64;
    if *total > MAX_TOTAL_BYTES {
        return Err("BUNDLE_SIZE_LIMIT_EXCEEDED");
    }
    if bytes.len() as u64 != entry.bytes || digest(&bytes) != entry.digest {
        return Err("PROJECTION_DIGEST_MISMATCH");
    }
    let value = decode(&bytes).ok_or("PROJECTION_INVALID")?;
    match value {
        Value::Array(rows) => Ok(rows),
        _ => Err("PROJECTION_INVALID"),
    }
}

fn validate_artifact(manifest: &Manifest, entry: &FileEntry, rows: &[Value]) -> bool {
    let id_matches = |row: &Value, key: &str| row[key].as_str() == entry.record_id.as_deref();
    if !rows
        .iter()
        .all(|value| projection::row(value).as_ref() == Some(value))
    {
        return false;
    }
    match entry.kind {
        Kind::Deliveries => {
            let mut seen = BTreeSet::new();
            rows.len() == manifest.scope.len()
                && entry.items.len() == manifest.scope.len()
                && rows.iter().all(|row| {
                    let Some(id) = row["id"].as_str().filter(|id| seen.insert(*id)) else {
                        return false;
                    };
                    let Some(scope) = manifest.scope.get(id) else {
                        return false;
                    };
                    row["kind"] == "item"
                        && row["repo"] == scope.repo
                        && row["selected"] == scope.selected
                        && row["required"] == scope.required
                        && row["stage"].is_string()
                        && row["disposition"].is_string()
                })
        }
        Kind::Findings => rows.iter().all(|row| {
            !matches!(
                row["kind"].as_str(),
                Some("item" | "run" | "integration_run")
            )
        }),
        Kind::Run => matches!(rows, [row] if row["kind"] == "run" && id_matches(row, "id")),
        Kind::IntegrationRun => {
            matches!(rows, [row] if row["kind"] == "integration_run" && id_matches(row, "run_id"))
        }
    }
}

fn valid_relationships(manifest: &Manifest, rows: &[Value]) -> bool {
    let find_item = |id: &Value| {
        id.as_str()
            .is_some_and(|id| manifest.scope.contains_key(id))
    };
    let refs: BTreeSet<_> = rows
        .iter()
        .filter_map(|row| {
            matches!(
                row["kind"].as_str(),
                Some("gap" | "integration" | "integration_run")
            )
            .then(|| row["ref"].as_str())
            .flatten()
        })
        .collect();
    let known_runs: BTreeSet<_> = manifest
        .files
        .iter()
        .filter_map(|entry| entry.record_id.as_deref().map(|id| (entry.kind, id)))
        .collect();
    let run_exists = |run: &Value, kind| {
        run.as_str()
            .is_some_and(|id| known_runs.contains(&(kind, id)))
    };
    let checks: BTreeSet<_> = rows
        .iter()
        .filter(|row| row["kind"] == "check")
        .map(|row| (row["item"].as_str(), row["check_id"].as_str()))
        .collect();
    rows.iter().all(|row| {
        let kind = row["kind"].as_str().unwrap_or_default();
        let optional_item = |key: &str| row[key].is_null() || find_item(&row[key]);
        let optional_run = |kind| row["run_id"].is_null() || run_exists(&row["run_id"], kind);
        optional_item("item")
            && match kind {
                "item" => optional_item("replaced_by"),
                "impact" => {
                    find_item(&row["item"]) && row["ref"].as_str().is_some_and(|r| refs.contains(r))
                }
                "dependency" => {
                    find_item(&row["item"])
                        && optional_item("prerequisite")
                        && optional_item("resolved_item")
                }
                "check" => find_item(&row["item"]) && row["check_id"].is_string(),
                "evidence" => {
                    checks.contains(&(row["item"].as_str(), row["check_id"].as_str()))
                        && optional_run(Kind::Run)
                }
                "run_reference" => find_item(&row["item"]) && run_exists(&row["run_id"], Kind::Run),
                "run_replacement" => {
                    row["run_id"] != row["supersedes"]
                        && run_exists(&row["run_id"], Kind::Run)
                        && run_exists(&row["supersedes"], Kind::Run)
                }
                "integration" => optional_run(Kind::IntegrationRun),
                _ => true,
            }
    }) && manifest.files.iter().all(|entry| {
        entry.items == footprint(manifest, entry.kind, entry.record_id.as_deref(), rows)
    })
}

pub(super) fn footprint(
    manifest: &Manifest,
    kind: Kind,
    id: Option<&str>,
    rows: &[Value],
) -> BTreeSet<String> {
    let row_items = |id| {
        rows.iter()
            .filter(move |row| {
                row["run_id"].as_str() == id
                    && matches!(row["kind"].as_str(), Some("run_reference" | "evidence"))
            })
            .filter_map(|row| row["item"].as_str())
    };
    match kind {
        Kind::Deliveries | Kind::Findings => manifest.scope.keys().cloned().collect(),
        Kind::Run => {
            let mut affected: BTreeSet<_> = row_items(id).collect();
            for edge in rows
                .iter()
                .filter(|row| row["kind"] == "run_replacement" && row["supersedes"].as_str() == id)
            {
                affected.extend(row_items(edge["run_id"].as_str()));
            }
            affected.into_iter().map(str::to_owned).collect()
        }
        Kind::IntegrationRun => {
            let repo = rows
                .iter()
                .find(|row| row["kind"] == "integration_run" && row["run_id"].as_str() == id)
                .and_then(|row| row["repo"].as_str());
            manifest
                .scope
                .iter()
                .filter(|(_, item)| repo.is_none_or(|repo| repo == item.repo))
                .map(|(id, _)| id.clone())
                .collect()
        }
    }
}

fn file_names(manifest: &Manifest) -> BTreeSet<String> {
    manifest
        .files
        .iter()
        .map(|entry| entry.path.clone())
        .chain([INDEX.into()])
        .collect()
}

fn filename(position: usize) -> String {
    match position {
        0 => "deliveries.json".into(),
        1 => "findings.json".into(),
        _ => format!("record-{position:04}.json"),
    }
}

fn encode(value: &impl Serialize) -> Result<Vec<u8>, AppError> {
    let value = serde_json::to_value(value).map_err(|_| invalid_index())?;
    let bytes = serde_json::to_vec(&value).map_err(|_| invalid_index())?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(limit());
    }
    Ok(bytes)
}

fn decode(bytes: &[u8]) -> Option<Value> {
    let value = serde_json::from_slice(bytes).ok()?;
    // All v1 files use canonical JSON. This also rejects repeated map keys.
    (bounded_depth(&value, 0) && serde_json::to_vec(&value).ok()?.as_slice() == bytes)
        .then_some(value)
}

fn bounded_depth(value: &Value, depth: usize) -> bool {
    depth <= MAX_DEPTH
        && match value {
            Value::Object(map) => map.values().all(|value| bounded_depth(value, depth + 1)),
            Value::Array(array) => array.iter().all(|value| bounded_depth(value, depth + 1)),
            _ => true,
        }
}

pub(super) fn digest(bytes: &[u8]) -> String {
    format!("sha256:{}", run_record::hash(bytes))
}

fn invalid_index() -> AppError {
    AppError::Usage("bundle manifest has an invalid schema, checksum or file index".into())
}

fn limit() -> AppError {
    AppError::Usage("bundle exceeds its file, path, row or size limits".into())
}
