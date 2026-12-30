use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::batch::Repo;
use crate::error::AppError;

use super::{inventory, Context};

#[derive(Deserialize, Serialize)]
struct Worktree {
    items: Vec<String>,
    path: Option<PathBuf>,
    target: Option<Location>,
    build_dir: Option<Location>,
    #[serde(default)]
    issues: Vec<String>,
    dirty: Option<bool>,
    merged: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    layout_digest: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Location {
    configured: PathBuf,
    resolved: PathBuf,
    identity: Option<(u64, u64)>,
    filesystem: Option<u64>,
    allocated_bytes: Option<u64>,
    exists: bool,
    active: Option<bool>,
    source: String,
}

#[derive(Deserialize, Serialize)]
struct Capacity {
    total_bytes: u64,
    available_bytes: u64,
}

#[derive(Deserialize)]
struct Snapshot {
    schema: String,
    repository: String,
    batch_id: String,
    revision: u64,
    phase: String,
    observed_at: String,
    source: String,
    worktrees: Vec<Worktree>,
    extra: Vec<Option<Location>>,
    filesystems: BTreeMap<u64, Capacity>,
    reserve_bytes: u64,
    estimate_bytes: Option<u64>,
    #[serde(default)]
    cargo_directory_overrides: BTreeMap<String, PathBuf>,
    shared_sccache: Value,
}

#[derive(Clone, Serialize)]
pub(super) struct Build<'a> {
    pub repo: &'a str,
    pub items: Vec<&'a str>,
    pub groups: Vec<&'a str>,
    repository_phase: &'a str,
    pub kind: &'static str,
    pub paths: Vec<PathObservation>,
    pub unknown: bool,
    binding_changed: bool,
    #[serde(skip)]
    pub estimate_bytes: Option<u64>,
    #[serde(skip)]
    pub reserve_bytes: u64,
    #[serde(skip)]
    pub observed_at: Option<String>,
    #[serde(skip)]
    pub checkout: Option<PathBuf>,
    #[serde(skip)]
    pub layout_digest: Option<String>,
}

#[derive(Clone, Serialize)]
pub(super) struct PathObservation {
    saved: PathBuf,
    pub current: Option<PathBuf>,
    #[serde(skip)]
    pub filesystem: Option<u64>,
    #[serde(skip)]
    pub existing: Option<PathBuf>,
    #[serde(skip)]
    saved_identity: Option<(u64, u64)>,
    #[serde(skip)]
    pub current_identity: Option<(u64, u64)>,
    pub changed: bool,
}

struct Resolved {
    path: PathBuf,
    existing: PathBuf,
    identity: Option<(u64, u64)>,
    filesystem: Option<u64>,
}

impl PathObservation {
    fn current(ctx: &Context, path: &Path) -> Option<Resolved> {
        if !path.is_absolute() {
            return None;
        }
        let (resolved, existing) = inventory::resolve(path)?;
        let metadata = fs::metadata(&existing).ok()?;
        if !metadata.is_dir() || !inventory::valid_build_root(ctx, &resolved) {
            return None;
        }
        let identity = inventory::file_identity(&metadata);
        Some(Resolved {
            identity: if resolved == existing { identity } else { None },
            filesystem: identity.map(|(device, _)| device),
            path: resolved,
            existing,
        })
    }

    fn inspect(ctx: &Context, entry: &Location) -> Self {
        let current = Self::current(ctx, &entry.configured);
        let changed = current.as_ref().is_some_and(|path| {
            path.path != entry.resolved
                || path.identity != entry.identity
                || path.filesystem != entry.filesystem
        });
        Self {
            saved: entry.resolved.clone(),
            saved_identity: entry.identity,
            current_identity: current.as_ref().and_then(|path| path.identity),
            filesystem: current.as_ref().and_then(|path| path.filesystem),
            existing: current.as_ref().map(|path| path.existing.clone()),
            current: current.map(|path| path.path),
            changed,
        }
    }

    fn registration(ctx: &Context, entry: &Path) -> Self {
        let current = Self::current(ctx, entry);
        Self {
            saved: entry.to_owned(),
            saved_identity: None,
            current_identity: current.as_ref().and_then(|path| path.identity),
            filesystem: current.as_ref().and_then(|path| path.filesystem),
            existing: current.as_ref().map(|path| path.existing.clone()),
            current: current.map(|path| path.path),
            changed: true,
        }
    }
}

fn configured_overrides(snapshot: &Snapshot) -> bool {
    [
        "CARGO_TARGET_DIR",
        "CARGO_BUILD_TARGET_DIR",
        "CARGO_BUILD_BUILD_DIR",
    ]
    .into_iter()
    .any(|key| {
        std::env::var_os(key).map(PathBuf::from)
            != snapshot.cargo_directory_overrides.get(key).cloned()
    })
}

impl Snapshot {
    fn check(
        ctx: &Context,
        repo: &Repo,
        revision: Option<u64>,
        phase: &str,
        data: Value,
    ) -> Option<Self> {
        let snapshot: Self = serde_json::from_value(data).ok()?;
        (snapshot.schema == inventory::SCHEMA
            && snapshot.repository == repo.id
            && snapshot.batch_id == ctx.batch.batch_id
            && Some(snapshot.revision) == revision
            && snapshot.phase == phase
            && snapshot.source == "local_cargo_metadata_and_filesystem"
            && crate::time::parse_rfc3339(&snapshot.observed_at).is_some()
            && snapshot.estimate_bytes != Some(0)
            && snapshot
                .filesystems
                .values()
                .all(|capacity| capacity.available_bytes <= capacity.total_bytes))
        .then_some(snapshot)
    }

    fn builds<'a>(&self, ctx: &'a Context, repo: &'a Repo, phase: &'a str) -> Vec<Build<'a>> {
        let mut builds = Vec::new();
        for row in &self.worktrees {
            // Multiple delivery items on the same repository and branch share one build.
            let mut branches = BTreeMap::<_, Vec<_>>::new();
            for item in ctx.batch.items.iter().filter(|item| {
                item.repo == repo.id
                    && item.disposition.as_deref().unwrap_or("active") == "active"
                    && row.items.contains(&item.id)
            }) {
                branches.entry(item.branch.as_str()).or_default().push(item);
            }
            let paths = [&row.target, &row.build_dir]
                .into_iter()
                .flatten()
                .map(|entry| PathObservation::inspect(ctx, entry))
                .collect::<Vec<_>>();
            for items in branches.values() {
                let binding_matches = |item: &&crate::batch::Item| {
                    ctx.local
                        .worktrees
                        .get(&item.id)
                        .and_then(|path| path.canonicalize().ok())
                        .zip(row.path.as_ref())
                        .map(|(current, old)| &current == old)
                };
                let binding_changed = items
                    .iter()
                    .any(|item| binding_matches(item) == Some(false));
                let unknown = paths.len() != 2
                    || paths.iter().any(|path| path.current.is_none())
                    || configured_overrides(self)
                    || !items.iter().all(|item| binding_matches(item) == Some(true));
                builds.push(Build {
                    repo: &repo.id,
                    items: items.iter().map(|item| item.id.as_str()).collect(),
                    groups: distinct(items.iter().map(|item| item.group.as_str())),
                    repository_phase: phase,
                    kind: "worktree",
                    paths: paths.clone(),
                    unknown,
                    binding_changed,
                    estimate_bytes: self.estimate_bytes,
                    reserve_bytes: self.reserve_bytes,
                    observed_at: Some(self.observed_at.clone()),
                    checkout: row.path.clone(),
                    layout_digest: row.layout_digest.clone(),
                });
            }
        }
        for item in ctx.batch.items.iter().filter(|item| {
            item.repo == repo.id
                && item.disposition.as_deref().unwrap_or("active") == "active"
                && !self
                    .worktrees
                    .iter()
                    .any(|row| row.items.contains(&item.id))
        }) {
            builds.push(Build {
                repo: &repo.id,
                items: vec![&item.id],
                groups: vec![&item.group],
                repository_phase: phase,
                kind: "worktree",
                paths: vec![],
                unknown: true,
                binding_changed: false,
                estimate_bytes: None,
                reserve_bytes: 0,
                observed_at: None,
                checkout: None,
                layout_digest: None,
            });
        }
        for location in self.extra.iter().flatten() {
            let path = PathObservation::inspect(ctx, location);
            builds.push(Build {
                repo: &repo.id,
                items: vec![],
                groups: vec![],
                repository_phase: phase,
                kind: "registered_directory",
                unknown: path.current.is_none(),
                binding_changed: false,
                estimate_bytes: None,
                reserve_bytes: self.reserve_bytes,
                observed_at: None,
                checkout: None,
                layout_digest: None,
                paths: vec![path],
            });
        }
        builds
    }

    fn report(&self, status: &str, reasons: &[&str]) -> Value {
        json!({
            "status":status, "reasons":reasons, "source":"historical", "observed_at":self.observed_at,
            "collector":self.source, "worktrees":self.worktrees, "extra":self.extra,
            "filesystems":self.filesystems, "reserve_bytes":self.reserve_bytes,
            "estimate_bytes":self.estimate_bytes,
            "estimate_source":self.estimate_bytes.map(|_| "explicit_collection_input"),
            "shared_sccache":self.shared_sccache,
        })
    }

    fn budget(&self, builds: &[Build<'_>], conflicted: &BTreeSet<usize>) -> Value {
        let mut unknown = false;
        let mut ready = 0;
        let mut known = 0;
        let mut budget = self
            .filesystems
            .iter()
            .map(|(id, capacity)| {
                (
                    *id,
                    capacity.available_bytes.saturating_sub(self.reserve_bytes),
                )
            })
            .collect::<BTreeMap<_, _>>();
        let mut seen = BTreeSet::new();
        for (index, build) in builds.iter().enumerate() {
            if build.kind != "worktree" || conflicted.contains(&index) {
                continue;
            }
            let Some(estimate) = self.estimate_bytes else {
                unknown = true;
                continue;
            };
            let devices = self
                .worktrees
                .iter()
                .find(|row| {
                    build
                        .items
                        .iter()
                        .all(|item| row.items.iter().any(|id| id == item))
                })
                .and_then(|row| {
                    [&row.target, &row.build_dir]
                        .into_iter()
                        .map(|entry| entry.as_ref()?.filesystem)
                        .collect::<Option<BTreeSet<_>>>()
                });
            let Some(devices) = devices else {
                unknown = true;
                continue;
            };
            if build.unknown
                || build.paths.iter().any(|path| path.changed)
                || devices.iter().any(|device| !budget.contains_key(device))
                || !seen.insert(build.items.clone())
            {
                unknown = true;
                continue;
            }
            known += 1;
            if devices.iter().all(|device| budget[device] >= estimate) {
                for device in devices {
                    *budget.get_mut(&device).expect("known filesystem") -= estimate;
                }
                ready += 1;
            }
        }
        let recommendation = if unknown {
            "measure_current_capacity_and_paths"
        } else if known == 0 {
            "no_isolated_build_proven"
        } else if ready == 0 {
            "recorded_space_insufficient"
        } else if known > ready {
            "recorded_space_fits_subset"
        } else {
            "recorded_space_fits_isolated_builds"
        };
        json!({
            "source":"historical", "recommendation":recommendation, "available_now":null,
            "known_isolated_builds":known,
            "fitting_isolated_builds":(!unknown && known > 0).then_some(ready),
            "remaining_sample_budget_bytes":budget,
        })
    }
}

fn distinct<'a>(values: impl IntoIterator<Item = &'a str>) -> Vec<&'a str> {
    values
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// A path conflict can be observed even when other inputs are unknown.
fn conflicts(builds: &[Build<'_>]) -> (Vec<Value>, BTreeSet<usize>) {
    let mut rows = Vec::new();
    let mut affected = BTreeSet::new();
    for (index, left) in builds.iter().enumerate() {
        for (other, right) in builds.iter().enumerate().skip(index + 1) {
            let mut matches = BTreeSet::new();
            for a in &left.paths {
                for b in &right.paths {
                    if same_or_nested(&a.saved, a.saved_identity, &b.saved, b.saved_identity) {
                        matches.insert(("historical", &a.saved, &b.saved));
                    }
                    if let Some((one, two)) = a.current.as_ref().zip(b.current.as_ref()) {
                        if same_or_nested(one, a.current_identity, two, b.current_identity) {
                            matches.insert(("local_path_resolution", one, two));
                        }
                    }
                }
            }
            if !matches.is_empty() {
                affected.extend([index, other]);
                rows.push(json!({
                    "left": {"repo":left.repo, "items":left.items, "groups":left.groups, "kind":left.kind},
                    "right":{"repo":right.repo, "items":right.items, "groups":right.groups, "kind":right.kind},
                    "paths":matches,
                }));
            }
        }
    }
    (rows, affected)
}

pub(super) fn same_or_nested(
    a: &Path,
    a_identity: Option<(u64, u64)>,
    b: &Path,
    b_identity: Option<(u64, u64)>,
) -> bool {
    inventory::overlaps(a, b) || a_identity.is_some() && a_identity == b_identity
}

fn unavailable(status: &str, reason: &str) -> Value {
    json!({"status":status,"source":null,"observed_at":null,"reasons":[reason]})
}

fn repository<'a>(ctx: &'a Context, repo: &'a Repo) -> (Value, Vec<Build<'a>>) {
    let phase = match inventory::read(ctx, repo) {
        Ok(Some(record)) => {
            let digest = record.file_digest.clone();
            let report = saved(ctx, repo, record);
            if inventory::read(ctx, repo)
                .ok()
                .flatten()
                .is_some_and(|record| record.file_digest == digest)
            {
                return report;
            }
            unavailable("unavailable", "RESOURCE_RECORD_CHANGED_DURING_READ")
        }
        Ok(None) => unavailable("unobserved", "RESOURCE_NOT_COLLECTED"),
        Err(error) => {
            let code = error.reason();
            unavailable(
                if code == "RESOURCE_RECORD_UNAVAILABLE" {
                    "unavailable"
                } else {
                    "invalid"
                },
                code,
            )
        }
    };
    (
        json!({"repository":repo.id,"before":phase,"after":phase}),
        vec![],
    )
}

fn saved<'a>(
    ctx: &'a Context,
    repo: &'a Repo,
    record: inventory::SavedInventory,
) -> (Value, Vec<Build<'a>>) {
    let revision = record.revision.as_u64();
    let scope = match revision {
        Some(revision) if revision > 0 && revision < ctx.batch.revision => {
            Some(("previous_revision", "RESOURCE_PREVIOUS_REVISION"))
        }
        Some(revision)
            if revision == ctx.batch.revision && record.manifest != ctx.manifest_digest =>
        {
            Some(("manifest_mismatch", "RESOURCE_MANIFEST_MISMATCH"))
        }
        Some(revision) if revision == ctx.batch.revision => None,
        _ => Some(("invalid", "RESOURCE_REVISION_INVALID")),
    };
    let mut selected = vec![];
    let mut selected_time = None;
    let mut outputs = BTreeMap::new();
    let registrations = record.inventory.extra;
    for (phase, data) in [
        ("before", record.inventory.before),
        ("after", record.inventory.after),
    ] {
        let value = match data {
            Some(data) => match Snapshot::check(ctx, repo, revision, phase, data) {
                Some(snapshot) => {
                    if let Some((status, reason)) = scope {
                        snapshot.report(status, &[reason])
                    } else {
                        let mut builds = snapshot.builds(ctx, repo, phase);
                        let registered: BTreeSet<_> = registrations.iter().collect();
                        let collected: BTreeSet<_> = snapshot
                            .extra
                            .iter()
                            .flatten()
                            .map(|location| &location.configured)
                            .collect();
                        let mut reasons = Vec::new();
                        if registered != collected {
                            reasons.push("RESOURCE_REGISTRATIONS_CHANGED");
                            for path in registered.difference(&collected) {
                                builds.push(Build {
                                    repo: &repo.id,
                                    items: vec![],
                                    groups: vec![],
                                    repository_phase: phase,
                                    kind: "registered_after_collection",
                                    paths: vec![PathObservation::registration(ctx, path)],
                                    unknown: true,
                                    binding_changed: false,
                                    estimate_bytes: None,
                                    reserve_bytes: 0,
                                    observed_at: None,
                                    checkout: None,
                                    layout_digest: None,
                                });
                            }
                        }
                        if builds.iter().any(|build| build.binding_changed) {
                            reasons.push("RESOURCE_WORKTREE_BINDING_CHANGED");
                        }
                        if configured_overrides(&snapshot) {
                            reasons.push("RESOURCE_DIRECTORY_OVERRIDES_CHANGED");
                        }
                        if builds
                            .iter()
                            .flat_map(|build| &build.paths)
                            .any(|path| path.changed)
                        {
                            reasons.push("RESOURCE_PATHS_CHANGED");
                        }
                        let (conflicts, affected) = conflicts(&builds);
                        let mut report = snapshot.report(
                            if reasons.is_empty() {
                                "observed"
                            } else {
                                "observed_with_changes"
                            },
                            &reasons,
                        );
                        report["conflicts"] = json!(conflicts);
                        report["budget"] = snapshot.budget(&builds, &affected);
                        report["directory_coverage"] = json!(if builds.is_empty()
                            || builds.iter().any(|build| build.unknown)
                        {
                            "incomplete"
                        } else {
                            "observed"
                        });
                        let observed = crate::time::parse_rfc3339(&snapshot.observed_at);
                        if observed >= selected_time {
                            selected = builds;
                            selected_time = observed;
                        }
                        report
                    }
                }
                None => unavailable("invalid", "RESOURCE_SNAPSHOT_INVALID"),
            },
            None => unavailable("unobserved", "RESOURCE_NOT_COLLECTED"),
        };
        outputs.insert(phase, value);
    }
    (
        json!({
            "repository":repo.id, "inventory_revision":record.revision,
            "inventory_manifest_digest":record.manifest, "record_digest":record.seal,
            "registered_directories":registrations, "before":outputs["before"], "after":outputs["after"],
        }),
        selected,
    )
}

/// The integration view uses the same validated observations as resource
/// advice, but never exposes local paths, configured overrides or cache data.
pub(crate) fn snapshot_summary(dir: &Path, manifest_digest: &str) -> Value {
    let Ok(ctx) = Context::open(dir) else {
        return json!({"status":"unavailable"});
    };
    if ctx.manifest_digest != manifest_digest {
        return json!({"status":"changed"});
    }
    let mut result = BTreeMap::new();
    for repo in &ctx.batch.repos {
        let (view, _) = repository(&ctx, repo);
        let before = &view["before"];
        let after = &view["after"];
        let status = if before["status"] == after["status"] {
            match before["status"].as_str() {
                Some("unobserved") if view.get("record_digest").is_none() => "missing",
                Some("observed" | "observed_with_changes") => "saved",
                Some(status) => status,
                None => "unavailable",
            }
        } else {
            "partial"
        };
        result.insert(
            &repo.id,
            json!({
                "status": status,
                "before": compact_phase(before),
                "after": compact_phase(after),
            }),
        );
    }
    if ctx.current().is_err() {
        return json!({"status":"changed"});
    }
    json!(result)
}

fn compact_phase(phase: &Value) -> Value {
    let minimum = phase["filesystems"].as_object().and_then(|map| {
        map.values()
            .filter_map(|row| row["available_bytes"].as_u64())
            .min()
    });
    json!({
        "status":phase["status"], "source":phase["source"],
        "observed_at":phase["observed_at"], "reasons":phase["reasons"],
        "conflicts":phase["conflicts"].as_array().map(Vec::len),
        "min_available_bytes":minimum, "estimate_bytes":phase["estimate_bytes"],
    })
}

pub(super) fn report(
    ctx: &Context,
    budget: Option<&super::budget::Input>,
) -> Result<Value, AppError> {
    let (repositories, builds): (Vec<_>, Vec<_>) = ctx
        .batch
        .repos
        .iter()
        .map(|repo| repository(ctx, repo))
        .unzip();
    let builds: Vec<_> = builds.into_iter().flatten().collect();
    let (conflicts, affected) = conflicts(&builds);
    let budget = budget
        .map(|input| super::budget::plan(ctx, input, &builds))
        .transpose()?;
    let coverage = if builds
        .iter()
        .any(|build| build.unknown || build.paths.iter().any(|path| path.changed))
        || ctx.batch.items.iter().any(|item| {
            item.disposition.as_deref().unwrap_or("active") == "active"
                && !builds
                    .iter()
                    .any(|build| build.items.contains(&item.id.as_str()))
        }) {
        "incomplete"
    } else {
        "observed"
    };
    let builds: Vec<_> = builds
        .iter()
        .enumerate()
        .map(|(index, build)| {
            json!({
                "build":build, "directory_advice":if affected.contains(&index) {
                    "isolate_writable_directories"
                } else if build.unknown || build.paths.iter().any(|path| path.changed) {
                    "confirm_effective_directories"
                } else if coverage == "incomplete" {
                    "no_known_conflict_confirm_other_paths"
                } else {
                    "no_overlap_observed"
                },
            })
        })
        .collect();
    ctx.current()?;
    let mut report = json!({
        "repositories":repositories, "directory_coverage":coverage,
        "conflicts":conflicts, "builds":builds, "capacity_now":null,
    });
    if let Some(budget) = budget {
        report["build_budget"] = budget;
    }
    Ok(report)
}

pub(super) fn summary(report: &Value) {
    for repo in report["repositories"].as_array().into_iter().flatten() {
        let mut phases = Vec::new();
        for phase in ["before", "after"] {
            let row = &repo[phase];
            let status = row["status"].as_str().unwrap_or("unknown");
            let seen = row["observed_at"].as_str().unwrap_or("unrecorded");
            let recommendation = row["budget"]["recommendation"]
                .as_str()
                .unwrap_or("capacity_unknown");
            let reasons = row["reasons"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            phases.push(format!(
                "{phase} {status} · {seen} · {recommendation} {reasons}"
            ));
        }
        println!(
            "{} · {} · {} · {} extra directories",
            repo["repository"].as_str().unwrap_or_default(),
            phases[0],
            phases[1],
            repo["registered_directories"]
                .as_array()
                .map_or(0, Vec::len)
        );
    }
    for conflict in report["conflicts"].as_array().into_iter().flatten() {
        println!(
            "  {} {} and {} {} have overlapping writable paths",
            conflict["left"]["repo"],
            conflict["left"]["groups"],
            conflict["right"]["repo"],
            conflict["right"]["groups"]
        );
    }
    if let Some(status) = report["build_budget"]["status"].as_str() {
        let budget = &report["build_budget"];
        let selected = budget["selected_groups"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        println!("Build budget {status} · selected [{}]", selected);
        for (device, fs) in budget["filesystems"].as_object().into_iter().flatten() {
            println!(
                "  filesystem {device} · available {} · remaining {} bytes · {}",
                fs["available_bytes"], fs["remaining_bytes"], fs["source"]
            );
        }
        for (group, row) in budget["groups"].as_object().into_iter().flatten() {
            println!("  group {group} · {} · {}", row["status"], row["reasons"]);
        }
    } else {
        println!(
            "Directory coverage {} · capacity now unknown · --advice for details",
            report["directory_coverage"].as_str().unwrap_or("unknown")
        );
    }
}

#[cfg(test)]
mod summary_tests {
    use super::*;

    #[test]
    fn saved_inventory_projects_only_historical_values() {
        let sample = json!({"status":"observed","source":"historical",
            "observed_at":"2026-12-30T00:00:00Z",
            "filesystems":{"1":{"available_bytes":11},"2":{"available_bytes":7}},
            "conflicts":[{"path":"/private/path"}],"extra":["/private/path"]});
        let projected = compact_phase(&sample);
        assert_eq!(projected["min_available_bytes"], 7);
        assert_eq!(projected["conflicts"], 1);
        assert!(projected["estimate_bytes"].is_null());
        assert!(!projected.to_string().contains("/private"));
        let absent = compact_phase(&unavailable("unavailable", "RESOURCE_RECORD_UNAVAILABLE"));
        assert!(absent["min_available_bytes"].is_null());
        assert!(absent["conflicts"].is_null());
    }
}
