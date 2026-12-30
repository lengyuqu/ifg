use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::batch::observe::records::Directory;
use crate::error::AppError;

use super::{inventory, peaks, snapshot, usage, Context};

const MAX_PARALLEL_GROUPS: usize = 3;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Input {
    schema: String,
    #[serde(default)]
    required_first: Vec<String>,
    #[serde(default)]
    order: Vec<String>,
    #[serde(default)]
    filesystems: BTreeMap<u64, FilesystemInput>,
    #[serde(default)]
    estimates: BTreeMap<String, u64>,
    #[serde(default)]
    sample_classes: BTreeMap<String, peaks::Class>,
    #[serde(default)]
    directory_owners: BTreeMap<PathBuf, String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FilesystemInput {
    reserve_bytes: Option<u64>,
    #[serde(default)]
    unspent_commitment_bytes: u64,
    available_bytes: Option<u64>,
    observed_at: Option<String>,
}

impl Input {
    pub fn load(ctx: &Context, path: &Path) -> Result<Self, AppError> {
        let input: Self = read_input(path, "build budget input")?;
        let groups = active_groups(ctx);
        let valid_groups = |values: &[String]| {
            values.iter().all(|group| groups.contains(group.as_str()))
                && values.iter().collect::<BTreeSet<_>>().len() == values.len()
        };
        if input.schema != "ifg.collab.resource-budget-input/1"
            || !valid_groups(&input.order)
            || !valid_groups(&input.required_first)
            || input
                .estimates
                .iter()
                .any(|(group, amount)| !groups.contains(group.as_str()) || *amount == 0)
            || input
                .sample_classes
                .iter()
                .any(|(group, class)| !groups.contains(group.as_str()) || !class.valid())
            || input
                .directory_owners
                .iter()
                .any(|(path, group)| !path.is_absolute() || !groups.contains(group.as_str()))
            || input.filesystems.values().any(|filesystem| {
                match (
                    filesystem.available_bytes,
                    filesystem.observed_at.as_deref(),
                ) {
                    (Some(_), Some(observed_at)) => {
                        instant(observed_at).is_none_or(|time| time > SystemTime::now())
                    }
                    (None, None) => false,
                    _ => true,
                }
            })
        {
            return Err(usage("invalid build budget schema, group priority, estimate, ownership, or capacity observation"));
        }
        Ok(input)
    }
}

pub(super) fn read_input<T: DeserializeOwned>(path: &Path, label: &str) -> Result<T, AppError> {
    let name = path
        .file_name()
        .ok_or_else(|| usage("use a regular JSON input file"))?;
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let directory = parent
        .canonicalize()
        .map_err(|_| usage("JSON input directory is unavailable"))?;
    let directory = Directory::open(&directory).map_err(|error| error.input(label))?;
    let (value, _) = directory
        .read(&[name])
        .map_err(|error| error.input(label))?;
    serde_json::from_value(value).map_err(|_| usage(&format!("invalid {label}")))
}

pub(super) fn instant(value: &str) -> Option<SystemTime> {
    let suffix = value.get(19..)?;
    if !(suffix.ends_with('Z') || suffix.contains(['+', '-'])) {
        return None;
    }
    crate::time::parse_rfc3339(value)
}

#[derive(Default)]
struct Group<'a> {
    items: Vec<&'a str>,
    reasons: BTreeSet<&'static str>,
    builds: Vec<&'a snapshot::Build<'a>>,
    demand: BTreeMap<u64, u64>,
    estimates: Vec<Value>,
    shortfall: BTreeMap<u64, u64>,
    status: &'static str,
}

#[derive(Default)]
struct Filesystem<'a> {
    existing: BTreeSet<&'a Path>,
    snapshot_reserve: u64,
    reserve: u64,
    committed: u64,
    available: Option<u64>,
    available_after_commitments: Option<u64>,
    remaining: Option<u64>,
    source: Option<&'static str>,
    observed_at: Option<String>,
    requested: Option<u64>,
}

fn active_groups(ctx: &Context) -> BTreeSet<&str> {
    ctx.batch
        .items
        .iter()
        .filter(|item| item.disposition.as_deref().unwrap_or("active") == "active")
        .map(|item| item.group.as_str())
        .collect()
}

fn in_priority<'a>(ctx: &'a Context, input: &Input) -> Vec<&'a str> {
    let mut groups = active_groups(ctx);
    let active: BTreeMap<_, _> = ctx
        .batch
        .items
        .iter()
        .filter(|item| item.disposition.as_deref().unwrap_or("active") == "active")
        .map(|item| (item.id.as_str(), item.group.as_str()))
        .collect();
    let mut prerequisites = BTreeMap::<&str, BTreeSet<&str>>::new();
    for item in ctx
        .batch
        .items
        .iter()
        .filter(|item| item.required && active.contains_key(item.id.as_str()))
    {
        for parent in item
            .dependencies
            .iter()
            .filter_map(|dependency| active.get(dependency.item.as_str()))
        {
            if *parent != item.group {
                prerequisites.entry(&item.group).or_default().insert(parent);
            }
        }
    }
    let order = |group: &str| {
        input
            .order
            .iter()
            .position(|entry| entry == group)
            .unwrap_or(usize::MAX)
    };
    let rank = |group: &str| {
        if input.required_first.iter().any(|entry| entry == group) {
            0
        } else if prerequisites
            .values()
            .any(|parents| parents.contains(group))
        {
            1
        } else {
            2
        }
    };
    let mut result = Vec::with_capacity(groups.len());
    while !groups.is_empty() {
        let available = |group: &&str| {
            prerequisites
                .get(group)
                .is_none_or(|parents| parents.is_disjoint(&groups))
        };
        let key = |group: &&'a str| (rank(group), order(group), *group);
        let next = groups
            .iter()
            .copied()
            .filter(available)
            .min_by_key(key)
            .or_else(|| groups.iter().copied().min_by_key(key))
            .expect("groups remain");
        groups.remove(next);
        result.push(next);
    }
    result
}

fn overlapping<'a>(
    input: &Input,
    builds: &[snapshot::Build<'a>],
    groups: &mut BTreeMap<&'a str, Group<'a>>,
) {
    for (index, left) in builds.iter().enumerate() {
        for right in &builds[index + 1..] {
            if left.groups.is_empty() && right.groups.is_empty() {
                continue;
            }
            for (a, b) in left
                .paths
                .iter()
                .flat_map(|a| right.paths.iter().map(move |b| (a, b)))
            {
                let Some((a_path, b_path)) = a.current.as_deref().zip(b.current.as_deref()) else {
                    continue;
                };
                if !snapshot::same_or_nested(a_path, a.current_identity, b_path, b.current_identity)
                {
                    continue;
                }
                let left_owner = input.directory_owners.get(a_path);
                let right_owner = input.directory_owners.get(b_path);
                let owner = match (left_owner, right_owner) {
                    (Some(a), Some(b)) if a != b => None,
                    (Some(owner), _) | (_, Some(owner)) => Some(owner.as_str()),
                    _ => None,
                };
                let allowed = |side: &snapshot::Build<'_>, other: &snapshot::Build<'_>| {
                    side.groups.len() == 1
                        && Some(side.groups[0]) == owner
                        && !other.groups.contains(&side.groups[0])
                };
                for (side, other) in [(left, right), (right, left)] {
                    if !allowed(side, other) {
                        for id in &side.groups {
                            groups
                                .get_mut(id)
                                .expect("active group")
                                .reasons
                                .insert("OVERLAPPING_WRITABLE_DIRECTORIES");
                        }
                    }
                }
            }
        }
    }
}

fn probe(
    ctx: &Context,
    input: &Input,
    fs: &mut BTreeMap<u64, Filesystem<'_>>,
) -> Result<(), AppError> {
    for (device, entry) in fs {
        let explicit = input.filesystems.get(device);
        entry.reserve = explicit
            .and_then(|entry| entry.reserve_bytes)
            .unwrap_or(entry.snapshot_reserve);
        entry.committed = explicit.map_or(0, |entry| entry.unspent_commitment_bytes);
        if let Some(explicit) = explicit.filter(|entry| entry.available_bytes.is_some()) {
            entry.available = explicit.available_bytes;
            entry.observed_at = explicit.observed_at.clone();
            entry.source = Some("explicit_filesystem_observation");
        } else {
            entry.available = entry
                .existing
                .iter()
                .filter_map(|path| {
                    let metadata = std::fs::metadata(path).ok()?;
                    let (current, _) = inventory::file_identity(&metadata)?;
                    if current != *device {
                        return None;
                    }
                    inventory::capacity(path).map(|value| value.available_bytes)
                })
                .min();
            if entry.available.is_some() {
                entry.source = Some("local_statvfs");
                entry.observed_at = Some(crate::batch::integration::timestamp()?);
            }
        }
        let remaining = entry.available.map(|capacity| {
            capacity
                .saturating_sub(entry.reserve)
                .saturating_sub(entry.committed)
        });
        entry.available_after_commitments = remaining;
        entry.remaining = remaining;
    }
    ctx.current()
}

fn add_amount(demand: &mut BTreeMap<u64, u64>, device: u64, add: u64) -> bool {
    let current = demand.entry(device).or_default();
    let Some(total) = current.checked_add(add) else {
        return false;
    };
    *current = total;
    true
}

fn estimate(
    ctx: &Context,
    input: &Input,
    id: &str,
    group: &mut Group<'_>,
    history: &mut BTreeMap<String, Result<peaks::History, &'static str>>,
) {
    let explicit = input.estimates.get(id).copied();
    let mut seen_devices = BTreeSet::new();
    for build in &group.builds {
        let devices: BTreeSet<_> = build
            .paths
            .iter()
            .filter_map(|path| path.filesystem)
            .collect();
        for device in devices {
            let (bytes, source, count, latest_sample_at) = if let Some(bytes) = explicit {
                if !seen_devices.insert(device) {
                    continue;
                }
                (Some(bytes), "explicit_group_estimate", None, None)
            } else if let Some(class) = input.sample_classes.get(id) {
                let history = history.entry(build.repo.to_owned()).or_insert_with(|| {
                    ctx.repo(build.repo)
                        .map_err(|_| "PEAK_HISTORY_REPOSITORY_UNKNOWN")
                        .and_then(|repo| peaks::History::load(ctx, repo))
                });
                let (bytes, count, latest) = match history {
                    Ok(history) => history.estimate(device, class),
                    Err(reason) => {
                        group.reasons.insert(reason);
                        (None, 0, None)
                    }
                };
                (
                    bytes,
                    "historical_maximum_peak_increment",
                    Some(count),
                    latest,
                )
            } else {
                (
                    build.estimate_bytes,
                    "explicit_snapshot_estimate",
                    None,
                    None,
                )
            };
            if let Some(bytes) = bytes {
                if !add_amount(&mut group.demand, device, bytes) {
                    group.reasons.insert("ESTIMATED_BYTES_OVERFLOW");
                }
            } else {
                group.reasons.insert(if count.is_some() {
                    "FIRST_MEASURE_ONE_BUILD"
                } else {
                    "BUILD_ESTIMATE_UNAVAILABLE"
                });
            }
            group.estimates.push(json!({
                "filesystem":device,"repository":if explicit.is_some() { None } else { Some(build.repo) },
                "items":if explicit.is_some() { vec![] } else { build.items.clone() },
                "source":source,"sample_count":count,"latest_sample_at":latest_sample_at,
                "sample_class":count.and_then(|_| input.sample_classes.get(id)),
                "incremental_bytes":bytes,
                "layout_observed_at":build.observed_at,
            }));
        }
    }
}

pub(super) fn plan(
    ctx: &Context,
    input: &Input,
    builds: &[snapshot::Build<'_>],
) -> Result<Value, AppError> {
    let mut groups: BTreeMap<_, _> = active_groups(ctx)
        .into_iter()
        .map(|id| (id, Group::default()))
        .collect();
    for item in &ctx.batch.items {
        if item.disposition.as_deref().unwrap_or("active") == "active" {
            groups
                .get_mut(item.group.as_str())
                .expect("active group")
                .items
                .push(&item.id);
        }
    }
    let mut filesystems = BTreeMap::<u64, Filesystem<'_>>::new();
    for build in builds {
        for path in &build.paths {
            if let Some((device, existing)) = path.filesystem.zip(path.existing.as_deref()) {
                let fs = filesystems.entry(device).or_default();
                fs.existing.insert(existing);
                fs.snapshot_reserve = fs.snapshot_reserve.max(build.reserve_bytes);
            }
        }
        let layout_verified = if let Some((checkout, digest)) = build
            .checkout
            .as_deref()
            .zip(build.layout_digest.as_deref())
        {
            let representative = build
                .items
                .first()
                .and_then(|id| ctx.batch.items.iter().find(|item| item.id == *id));
            representative.is_some_and(|item| {
                ctx.repo(build.repo)
                    .ok()
                    .and_then(|repo| ctx.checkout(repo, checkout).ok())
                    .is_some()
                    && super::git_text(checkout, &["symbolic-ref", "--quiet", "HEAD"])
                        .ok()
                        .as_deref()
                        == Some(format!("refs/heads/{}", item.branch).as_str())
                    && inventory::layout_digest(checkout).as_deref() == Some(digest)
            })
        } else {
            false
        };
        for id in &build.groups {
            let group = groups.get_mut(id).expect("active group");
            if !layout_verified {
                group.reasons.insert("COLLECT_EFFECTIVE_BUILD_LAYOUT");
            }
            group.builds.push(build);
            if build.unknown
                || build.paths.len() != 2
                || build.paths.iter().any(|path| path.changed)
            {
                group.reasons.insert("BUILD_PATHS_INCOMPLETE_OR_CHANGED");
            }
            if build.paths.iter().any(|path| path.filesystem.is_none()) {
                group.reasons.insert("FILESYSTEM_IDENTITY_UNAVAILABLE");
            }
            if build.groups.len() > 1 {
                group.reasons.insert("WORKTREE_GROUP_ASSIGNMENT_AMBIGUOUS");
            }
        }
    }
    overlapping(input, builds, &mut groups);
    probe(ctx, input, &mut filesystems)?;

    let mut history = BTreeMap::new();
    for (id, group) in &mut groups {
        if group
            .items
            .iter()
            .any(|item| !group.builds.iter().any(|build| build.items.contains(item)))
        {
            group.reasons.insert("BUILD_PATHS_NOT_COLLECTED");
        }
        estimate(ctx, input, id, group, &mut history);
        if group
            .builds
            .iter()
            .flat_map(|build| &build.paths)
            .filter_map(|path| path.filesystem)
            .any(|device| filesystems[&device].remaining.is_none())
        {
            group.reasons.insert("CURRENT_CAPACITY_UNAVAILABLE");
        }
    }
    // The aggregate assumes every independently eligible group runs at once.
    for (device, filesystem) in &mut filesystems {
        filesystem.requested = groups
            .values()
            .filter(|group| group.reasons.is_empty())
            .filter_map(|group| group.demand.get(device))
            .try_fold(0u64, |sum, bytes| sum.checked_add(*bytes));
    }
    let priority = in_priority(ctx, input);
    let selected = select_groups(&priority, &mut groups, &mut filesystems);
    let counts = (selected.len(), groups.len());
    let status = match counts {
        (_, 0) => "no_active_groups",
        (0, _) => "no_build_proven",
        (selected, total) if selected == total => "all_groups_fit",
        _ => "subset_fits",
    };
    let filesystems = filesystems.iter().map(|(device, fs)| {
        let shortfall = fs.requested.zip(fs.available_after_commitments).map(|(fill, free)| fill.saturating_sub(free));
        (*device, json!({
            "available_bytes":fs.available,"source":fs.source,"observed_at":fs.observed_at,
            "reserve_bytes":fs.reserve,"unspent_commitment_bytes":fs.committed,
            "budget_bytes":fs.available_after_commitments,"remaining_bytes":fs.remaining,
            "eligible_groups_demand_bytes":fs.requested,"eligible_groups_shortfall_bytes":shortfall,
        }))
    }).collect::<BTreeMap<_, _>>();
    let group_report = groups.into_iter().map(|(id, group)| (id, json!({
        "items":group.items,"status":group.status,"reasons":group.reasons,
        "demand_bytes":group.demand,"estimates":group.estimates,"shortfall_bytes":group.shortfall,
    }))).collect::<BTreeMap<_, _>>();
    let unbound_filesystems: Vec<_> = input
        .filesystems
        .keys()
        .filter(|device| !filesystems.contains_key(device))
        .collect();
    Ok(json!({
        "status":status,"limits":"disk_only","editable_groups":priority,"priority_order":priority,
        "selected_groups":selected,"groups":group_report,"filesystems":filesystems,
        "unbound_explicit_filesystems":unbound_filesystems,
        "directory_owners":input.directory_owners,
        "unknown_groups_must_confirm_layout_before_building":true,
    }))
}

fn select_groups<'a>(
    priority: &[&'a str],
    groups: &mut BTreeMap<&str, Group<'_>>,
    filesystems: &mut BTreeMap<u64, Filesystem<'_>>,
) -> Vec<&'a str> {
    let mut selected = Vec::new();
    for id in priority {
        let group = groups.get_mut(*id).expect("active group");
        group.status = if group.reasons.contains("OVERLAPPING_WRITABLE_DIRECTORIES") {
            "isolate_writable_directories"
        } else if !group.reasons.is_empty() || group.demand.is_empty() {
            "measure_or_confirm_inputs"
        } else {
            group.shortfall = group
                .demand
                .iter()
                .filter_map(|(device, bytes)| {
                    let lack = bytes
                        .saturating_sub(filesystems[device].remaining.expect("known capacity"));
                    (lack > 0).then_some((*device, lack))
                })
                .collect();
            if !group.shortfall.is_empty() {
                group.reasons.insert("INSUFFICIENT_REMAINING_BYTES");
                "wait_for_space"
            } else if selected.len() == MAX_PARALLEL_GROUPS {
                group.reasons.insert("THREE_GROUP_LIMIT_REACHED");
                "wait_for_next_wave"
            } else {
                selected.push(*id);
                for (device, bytes) in &group.demand {
                    *filesystems
                        .get_mut(device)
                        .and_then(|fs| fs.remaining.as_mut())
                        .expect("known capacity") -= bytes;
                }
                "selected"
            }
        };
    }
    selected
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_use_separate_filesystem_budgets_and_unknown_capacity_never_fits() {
        let mut groups = BTreeMap::from([
            (
                "A",
                Group {
                    demand: BTreeMap::from([(1, 10)]),
                    ..Group::default()
                },
            ),
            (
                "B",
                Group {
                    demand: BTreeMap::from([(1, 8)]),
                    ..Group::default()
                },
            ),
            (
                "C",
                Group {
                    demand: BTreeMap::from([(2, 7)]),
                    ..Group::default()
                },
            ),
            (
                "D",
                Group {
                    demand: BTreeMap::from([(2, 1)]),
                    ..Group::default()
                },
            ),
            (
                "E",
                Group {
                    demand: BTreeMap::from([(1, 1), (3, 1)]),
                    reasons: BTreeSet::from(["CURRENT_CAPACITY_UNAVAILABLE"]),
                    ..Group::default()
                },
            ),
        ]);
        let mut filesystems = BTreeMap::from([
            (
                1,
                Filesystem {
                    remaining: Some(18),
                    ..Filesystem::default()
                },
            ),
            (
                2,
                Filesystem {
                    remaining: Some(9),
                    ..Filesystem::default()
                },
            ),
            (3, Filesystem::default()),
        ]);
        assert_eq!(
            select_groups(&["A", "B", "C", "D", "E"], &mut groups, &mut filesystems),
            ["A", "B", "C"]
        );
        assert_eq!(filesystems[&1].remaining, Some(0));
        assert_eq!(filesystems[&2].remaining, Some(2));
        assert_eq!(filesystems[&3].remaining, None);
        assert_eq!(groups["D"].status, "wait_for_next_wave");
        assert_eq!(groups["E"].status, "measure_or_confirm_inputs");
    }
}
