//! Git-only preflight. Reports are local observations of pinned inputs.

pub(super) mod inputs;
pub(super) mod merge;

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::error::{AppError, EXIT_GENERAL};

use super::changes::{collect, diff_paths, revision, Changes};
use super::observe::records::{self, Directory, Local};
use super::{Item, Repo};
use inputs::{active, Delivery, ObservedRepo, Order, OrderEntry};
use merge::{Isolated, Merge, Status};

pub(crate) fn run(
    batch: &Path,
    order: Option<&Path>,
    strict: bool,
    summary: bool,
) -> Result<(), AppError> {
    let directory = Directory::open(batch).map_err(|error| error.input("batch directory"))?;
    let (manifest, bytes) = directory
        .read(&["batch.json"])
        .map_err(|error| error.input("batch.json"))?;
    let batch = records::parse_manifest(manifest)?;
    let (_, publication_issues) = super::dispatch::publication_issues(&directory, &batch, &bytes);
    let local = Local::load(&directory, &batch)?;
    let deliveries = inputs::deliveries(&directory, &batch)?;
    let order = Order::load(&directory, &batch, order)?;
    let repositories = batch
        .repos
        .iter()
        .filter_map(|repo| {
            let items = batch
                .items
                .iter()
                .filter(|item| active(item) && item.repo == repo.id)
                .collect::<Vec<_>>();
            (!items.is_empty()).then(|| {
                let entries = order.repos.get(&repo.id).map_or(&[][..], Vec::as_slice);
                let mut report =
                    inspect(repo, &items, &local, &deliveries, entries, &order, strict);
                if strict {
                    for item in &items {
                        if let Some(code) = publication_issues.get(item.id.as_str()) {
                            report.issue(Verdict::Unknown, code, vec![item.id.as_str()]);
                        }
                    }
                }
                report
            })
        })
        .collect::<Vec<_>>();
    let verdict = repositories
        .iter()
        .map(|repo| repo.verdict)
        .max()
        .unwrap_or_default();
    let dependencies = batch
        .items
        .iter()
        .filter(|item| active(item))
        .flat_map(|item| {
            item.dependencies.iter().filter_map(|dependency| {
                let prerequisite = batch
                    .items
                    .iter()
                    .find(|other| other.id == dependency.item)?;
                (item.repo != prerequisite.repo).then_some(CrossRepositoryDependency {
                    item: &item.id,
                    repo: &item.repo,
                    prerequisite: &prerequisite.id,
                    prerequisite_repo: &prerequisite.repo,
                    at: &dependency.at,
                    requires: &dependency.requires,
                })
            })
        })
        .collect();
    let report = Report {
        schema: "ifg.collab.preflight/1",
        batch_id: &batch.batch_id,
        revision: batch.revision,
        manifest_digest: format!("sha256:{:x}", Sha256::digest(bytes)),
        mode: if strict { "strict" } else { "early" },
        verdict: verdict.name(strict),
        offline: true,
        order_source: order.source,
        repositories,
        dependencies,
    };
    report.write(summary)?;
    if strict && verdict != Verdict::Clean {
        return Err(AppError::Exit(EXIT_GENERAL));
    }
    Ok(())
}

#[derive(Serialize)]
struct Report<'a> {
    schema: &'static str,
    batch_id: &'a str,
    revision: u64,
    manifest_digest: String,
    mode: &'static str,
    verdict: &'static str,
    offline: bool,
    order_source: &'static str,
    repositories: Vec<RepositoryReport<'a>>,
    dependencies: Vec<CrossRepositoryDependency<'a>>,
}

#[derive(Serialize)]
struct CrossRepositoryDependency<'a> {
    item: &'a str,
    repo: &'a str,
    prerequisite: &'a str,
    prerequisite_repo: &'a str,
    at: &'a str,
    requires: &'a str,
}

impl Report<'_> {
    fn write(&self, summary: bool) -> Result<(), AppError> {
        let mut output = io::stdout().lock();
        let io_error = |_| AppError::Io("could not write preflight output".into());
        if summary {
            self.write_summary(&mut output).map_err(io_error)?;
        } else {
            serde_json::to_writer(&mut output, self)
                .map_err(|_| AppError::Io("could not write preflight output".into()))?;
            writeln!(output).map_err(io_error)?;
        }
        output.flush().map_err(io_error)
    }

    fn write_summary(&self, output: &mut impl Write) -> io::Result<()> {
        writeln!(
            output,
            "{} r{} preflight {}",
            self.batch_id, self.revision, self.verdict
        )?;
        for dependency in &self.dependencies {
            writeln!(
                output,
                "  {} / {} needs {} / {} at {}",
                dependency.repo,
                dependency.item,
                dependency.prerequisite_repo,
                dependency.prerequisite,
                dependency.at,
            )?;
        }
        for repo in &self.repositories {
            writeln!(
                output,
                "{} {} · {} heads, {} independent pairs, {} ordered steps",
                repo.repo,
                repo.verdict.name(true),
                repo.heads.len(),
                repo.pairs.len(),
                repo.ordered_steps.len()
            )?;
            for (id, item) in &repo.items {
                if item.worktree_dirty {
                    let paths = item.worktree_paths.as_deref().unwrap_or_default();
                    writeln!(output, "  {id} uncommitted paths {paths:?}")?;
                }
            }
            for issue in &repo.issues {
                writeln!(output, "  {} {}", issue.code, issue.items.join(", "))?;
            }
            for pair in &repo.pairs {
                writeln!(
                    output,
                    "  {} / {} {} · {} actual overlapping files",
                    pair.left_items.join(", "),
                    pair.right_items.join(", "),
                    pair.merge.reason,
                    pair.actual_overlap.len()
                )?;
                for path in &pair.merge.conflict_paths {
                    writeln!(output, "    {path:?}")?;
                }
            }
            for step in &repo.ordered_steps {
                writeln!(
                    output,
                    "  step {} {} {}",
                    step.step,
                    step.items.join(", "),
                    step.reason
                )?;
                if let Some(merge) = &step.merge {
                    for path in &merge.conflict_paths {
                        writeln!(output, "    {path:?}")?;
                    }
                }
            }
            for check in &repo.follow_up_checks {
                writeln!(
                    output,
                    "  review {} {}",
                    check.check,
                    check.items.join(", ")
                )?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
enum Verdict {
    #[default]
    Clean,
    Unknown,
    Blocked,
}

impl Verdict {
    fn name(self, strict: bool) -> &'static str {
        match self {
            Self::Clean if strict => "clean",
            Self::Clean => "preview",
            Self::Unknown => "unknown",
            Self::Blocked => "blocked",
        }
    }
}

#[derive(Serialize)]
struct Issue<'a> {
    code: &'static str,
    items: Vec<&'a str>,
}

#[derive(Serialize)]
struct RepositoryReport<'a> {
    repo: &'a str,
    verdict: Verdict,
    dispatch_base_oid: &'a str,
    target_ref: Option<String>,
    target_oid: Option<String>,
    target_source: Option<&'static str>,
    target_change: &'static str,
    target_changed_paths: Option<BTreeSet<String>>,
    items: BTreeMap<&'a str, ItemReport<'a>>,
    heads: Vec<Head<'a>>,
    containments: Vec<Containment<'a>>,
    pairs: Vec<Pair<'a>>,
    ordered_steps: Vec<Step<'a>>,
    follow_up_checks: Vec<FollowUp<'a>>,
    issues: Vec<Issue<'a>>,
}

impl<'a> RepositoryReport<'a> {
    fn new(repo: &'a Repo) -> Self {
        Self {
            repo: &repo.id,
            verdict: Verdict::Clean,
            dispatch_base_oid: &repo.base_oid,
            target_ref: None,
            target_oid: None,
            target_source: None,
            target_change: "unknown",
            target_changed_paths: None,
            items: BTreeMap::new(),
            heads: Vec::new(),
            containments: Vec::new(),
            pairs: Vec::new(),
            ordered_steps: Vec::new(),
            follow_up_checks: Vec::new(),
            issues: Vec::new(),
        }
    }

    fn issue(&mut self, state: Verdict, code: &'static str, items: Vec<&'a str>) {
        self.verdict = self.verdict.max(state);
        self.issues.push(Issue { code, items });
    }
}

#[derive(Serialize)]
struct ItemReport<'a> {
    branch: &'a str,
    required: bool,
    candidate_oid: Option<String>,
    candidate_source: Option<&'static str>,
    current_local_oid: Option<String>,
    cached_remote_oid: Option<String>,
    declared_paths: &'a [String],
    worktree_paths: Option<Vec<String>>,
    worktree_dirty: bool,
    undeclared_paths: Option<BTreeSet<String>>,
}

#[derive(Serialize)]
struct Head<'a> {
    oid: String,
    branches: BTreeSet<&'a str>,
    items: Vec<&'a str>,
    dispatch_paths: Option<BTreeSet<String>>,
    target_merge_bases: Vec<String>,
    target_relation: &'static str,
    actual_paths: Option<BTreeSet<String>>,
}

#[derive(Serialize)]
struct Containment<'a> {
    ancestor_oid: String,
    descendant_oid: String,
    ancestor_items: Vec<&'a str>,
    descendant_items: Vec<&'a str>,
}

#[derive(Serialize)]
struct Pair<'a> {
    left_items: Vec<&'a str>,
    right_items: Vec<&'a str>,
    actual_overlap: BTreeSet<String>,
    actual_paths_complete: bool,
    declared_overlap: BTreeSet<&'a str>,
    merge: Merge,
}

#[derive(Serialize)]
struct Step<'a> {
    step: usize,
    items: Vec<&'a str>,
    previous_items: Vec<&'a str>,
    input_oid: String,
    status: Status,
    reason: &'static str,
    merge: Option<Merge>,
}

#[derive(Serialize)]
struct FollowUp<'a> {
    check: &'a str,
    items: Vec<&'a str>,
    paths: BTreeSet<String>,
}

fn inspect<'a>(
    repo: &'a Repo,
    items: &[&'a Item],
    local: &Local,
    deliveries: &BTreeMap<String, Delivery>,
    entries: &[OrderEntry],
    order: &Order,
    strict: bool,
) -> RepositoryReport<'a> {
    let mut before = ObservedRepo::read(repo, items, local);
    for _ in 0..2 {
        let mut report = RepositoryReport::new(repo);
        match &before {
            Ok(observed) => {
                observe_items(&mut report, repo, items, observed, deliveries, strict);
                observe_merges(&mut report, observed, entries, order.source == "explicit");
            }
            Err(reason) => {
                report.issue(Verdict::Unknown, reason, ids(items));
            }
        }
        let after = ObservedRepo::read(repo, items, local);
        if before == after {
            return report;
        }
        before = after;
    }
    let mut report = RepositoryReport::new(repo);
    report.issue(Verdict::Unknown, "OBSERVATION_CHANGED", ids(items));
    report
}

fn ids<'a>(items: &[&'a Item]) -> Vec<&'a str> {
    items.iter().map(|item| item.id.as_str()).collect()
}

fn observe_items<'a>(
    report: &mut RepositoryReport<'a>,
    repo: &Repo,
    items: &[&'a Item],
    observed: &ObservedRepo,
    deliveries: &BTreeMap<String, Delivery>,
    strict: bool,
) {
    let mut worktrees = BTreeMap::<&PathBuf, Result<Changes, AppError>>::new();
    for item in items {
        let local = &observed.items[&item.id];
        let id = item.id.as_str();
        let selected = deliveries.get(id);
        let reviewed = selected.and_then(|delivery| delivery.candidate.as_deref());
        let current = local.current(item);
        let candidate = reviewed.or(current);
        if let Some(reason) = selected.and_then(|delivery| delivery.problem) {
            report.issue(Verdict::Unknown, reason, vec![id]);
        }
        if candidate.is_none() && item.required {
            report.issue(Verdict::Unknown, "CANDIDATE_UNAVAILABLE", vec![id]);
        }
        if strict && reviewed.is_none() && (item.required || candidate.is_some()) {
            report.issue(Verdict::Unknown, "DELIVERY_NOT_SELECTED", vec![id]);
        }
        if let Some(reviewed) = reviewed {
            if current.is_some_and(|head| head != reviewed) {
                report.issue(Verdict::Unknown, "CANDIDATE_MOVED", vec![id]);
            }
            if current.is_none() && strict {
                report.issue(Verdict::Unknown, "CURRENT_BRANCH_UNAVAILABLE", vec![id]);
            }
        }
        if strict
            && (item.required || candidate.is_some())
            && (item.delivery == "remote" || item.require_remote_for_combine)
        {
            if local.cached_remote.as_deref() != candidate || local.cached_remote.is_none() {
                report.issue(
                    Verdict::Unknown,
                    "CACHED_REMOTE_CANDIDATE_UNCONFIRMED",
                    vec![id],
                );
            }
            if !observed.target_is_cached {
                report.issue(
                    Verdict::Unknown,
                    "CACHED_REMOTE_TARGET_UNAVAILABLE",
                    vec![id],
                );
            }
        }

        let mut worktree_paths = None;
        let mut worktree_dirty = false;
        match &local.checkout {
            Ok(Some(checkout)) => {
                let status = worktrees
                    .entry(&checkout.root)
                    .or_insert_with(|| collect(&checkout.root, &checkout.head));
                if let Ok(changes) = status {
                    if changes.complete && changes.head == checkout.head {
                        worktree_paths = Some(changes.paths.clone());
                        worktree_dirty = changes.dirty;
                    }
                }
                if worktree_paths.is_none() {
                    report.issue(Verdict::Unknown, "WORKTREE_CHANGES_INCOMPLETE", vec![id]);
                } else if strict && worktree_dirty {
                    report.issue(Verdict::Blocked, "UNDELIVERED_CHANGES", vec![id]);
                }
                if strict && candidate.is_some_and(|oid| oid != checkout.head) {
                    report.issue(Verdict::Unknown, "WORKTREE_HEAD_DIFFERS", vec![id]);
                }
            }
            Ok(None)
                if strict
                    && (item.required || candidate.is_some())
                    && (item.delivery == "local" || repo.require_local_clean) =>
            {
                report.issue(Verdict::Unknown, "WORKTREE_UNBOUND", vec![id]);
            }
            Ok(None) => {}
            Err(reason) => report.issue(Verdict::Unknown, reason, vec![id]),
        }
        report.items.insert(
            id,
            ItemReport {
                branch: &item.branch,
                required: item.required,
                candidate_oid: candidate.map(str::to_owned),
                candidate_source: candidate.map(|_| {
                    if reviewed.is_some() {
                        "selected_delivery"
                    } else if item.delivery == "remote" && local.cached_remote.is_some() {
                        "cached_remote"
                    } else {
                        "local_branch"
                    }
                }),
                current_local_oid: local.local.clone(),
                cached_remote_oid: local.cached_remote.clone(),
                declared_paths: &item.paths,
                worktree_paths,
                worktree_dirty,
                undeclared_paths: None,
            },
        );
    }
}

fn observe_merges<'a>(
    report: &mut RepositoryReport<'a>,
    observed: &ObservedRepo,
    entries: &[OrderEntry],
    explicit: bool,
) {
    report.target_ref = Some(observed.target_ref.clone());
    report.target_oid.clone_from(&observed.target);
    report.target_source = Some(if observed.target_is_cached {
        "cached_remote"
    } else {
        "local_ref"
    });

    let mut heads = BTreeMap::<String, Head<'a>>::new();
    let mut branches = BTreeMap::<&str, BTreeMap<String, Vec<&str>>>::new();
    for (&id, item) in &report.items {
        if let Some(oid) = &item.candidate_oid {
            let head = heads.entry(oid.to_owned()).or_insert_with(|| Head {
                oid: oid.to_owned(),
                branches: BTreeSet::new(),
                items: Vec::new(),
                dispatch_paths: None,
                target_merge_bases: Vec::new(),
                target_relation: "unknown",
                actual_paths: None,
            });
            head.branches.insert(item.branch);
            head.items.push(id);
            branches
                .entry(item.branch)
                .or_default()
                .entry(oid.clone())
                .or_default()
                .push(id);
        }
    }
    for candidates in branches.values().filter(|candidates| candidates.len() > 1) {
        report.issue(
            Verdict::Blocked,
            "SAME_BRANCH_MULTIPLE_CANDIDATES",
            candidates.values().flatten().copied().collect(),
        );
    }

    let Some(target) = observed.target.as_deref() else {
        report.issue(Verdict::Unknown, "TARGET_UNAVAILABLE", Vec::new());
        report.heads = heads.into_values().collect();
        return;
    };
    let git = match Isolated::open(&observed.root, target) {
        Ok(git) => git,
        Err(reason) => {
            report.issue(Verdict::Unknown, reason, Vec::new());
            report.heads = heads.into_values().collect();
            return;
        }
    };

    let base = revision(git.path(), report.dispatch_base_oid);
    if let Some(base) = &base {
        report.target_change = match git.bases(base, target).as_deref() {
            Ok([_]) if base == target => "unchanged",
            Ok([ancestor]) if ancestor == base => "advanced",
            Ok([ancestor]) if ancestor == target => "rewound",
            Ok([_]) => "diverged",
            _ => "unknown",
        };
        if report.target_change == "unknown" {
            report.issue(
                Verdict::Unknown,
                "DISPATCH_TARGET_HISTORY_UNAVAILABLE",
                Vec::new(),
            );
        }
        match diff_paths(git.path(), base, target) {
            Ok(paths) => report.target_changed_paths = Some(paths),
            Err(error) => report.issue(Verdict::Unknown, merge::failure(error), Vec::new()),
        }
    } else {
        report.issue(Verdict::Unknown, "DISPATCH_BASE_UNAVAILABLE", Vec::new());
    }

    for head in heads.values_mut() {
        if let Err(reason) = observe_head(head, &git, base.as_deref(), target) {
            report.issue(Verdict::Unknown, reason, head.items.clone());
        }
        if let Some(paths) = &head.actual_paths {
            for id in &head.items {
                let item = report
                    .items
                    .get_mut(id)
                    .expect("head references an observed item");
                let mut actual = paths.clone();
                actual.extend(item.worktree_paths.iter().flatten().cloned());
                item.undeclared_paths = Some(
                    actual
                        .into_iter()
                        .filter(|path| {
                            !item
                                .declared_paths
                                .iter()
                                .any(|scope| in_scope(path, scope))
                        })
                        .collect(),
                );
            }
        }
    }
    report.heads = heads.into_values().collect();
    let (pairs, containments) = compare_heads(&report.heads, &report.items, &git);
    if pairs
        .iter()
        .any(|pair| pair.merge.status == Status::Unknown)
    {
        report.verdict = report.verdict.max(Verdict::Unknown);
    }
    report.pairs = pairs;
    report.containments = containments;

    ordered(report, &git, target, &branches, entries, explicit);
    follow_up(report);
}

fn observe_head(
    head: &mut Head<'_>,
    git: &Isolated,
    base: Option<&str>,
    target: &str,
) -> Result<(), &'static str> {
    if let Some(base) = base {
        head.dispatch_paths =
            Some(diff_paths(git.path(), base, &head.oid).map_err(merge::failure)?);
    }
    head.target_merge_bases = git.bases(target, &head.oid)?;
    let ancestor = match head.target_merge_bases.as_slice() {
        [] => return Err("NO_COMMON_ANCESTOR"),
        [base] => base,
        _ => return Err("MULTIPLE_MERGE_BASES"),
    };
    head.target_relation = if head.oid == target {
        "same"
    } else if *ancestor == head.oid {
        "target_contains_head"
    } else if ancestor == target {
        "head_contains_target"
    } else {
        "diverged"
    };
    head.actual_paths = Some(diff_paths(git.path(), ancestor, &head.oid).map_err(merge::failure)?);
    Ok(())
}

fn compare_heads<'a>(
    heads: &[Head<'a>],
    items: &BTreeMap<&'a str, ItemReport<'a>>,
    git: &Isolated,
) -> (Vec<Pair<'a>>, Vec<Containment<'a>>) {
    let mut pairs = Vec::new();
    let mut containments = Vec::new();
    for (index, left) in heads.iter().enumerate() {
        for right in heads.iter().skip(index + 1) {
            let simulation = git.simulate(&left.oid, &right.oid, false);
            let (ancestor, descendant) = match simulation.reason {
                "ALREADY_CONTAINED" => (right, left),
                "FAST_FORWARD" => (left, right),
                _ => {
                    pairs.push(compare_pair(left, right, items, git, simulation));
                    continue;
                }
            };
            containments.push(Containment {
                ancestor_oid: ancestor.oid.clone(),
                descendant_oid: descendant.oid.clone(),
                ancestor_items: ancestor.items.clone(),
                descendant_items: descendant.items.clone(),
            });
        }
    }
    (pairs, containments)
}

fn compare_pair<'a>(
    left: &Head<'a>,
    right: &Head<'a>,
    items: &BTreeMap<&'a str, ItemReport<'a>>,
    git: &Isolated,
    mut simulation: Merge,
) -> Pair<'a> {
    let actual_overlap = match simulation.merge_bases.as_slice() {
        [base] => {
            let overlap = diff_paths(git.path(), base, &left.oid).and_then(|left_paths| {
                diff_paths(git.path(), base, &right.oid)
                    .map(|right_paths| left_paths.intersection(&right_paths).cloned().collect())
            });
            match overlap {
                Ok(paths) => Some(paths),
                Err(error) => {
                    if simulation.status == Status::Clean {
                        simulation.status = Status::Unknown;
                        simulation.reason = merge::failure(error);
                    }
                    None
                }
            }
        }
        _ => None,
    };
    let mut declared_overlap = BTreeSet::new();
    for left_id in &left.items {
        for right_id in &right.items {
            for a in items[left_id].declared_paths {
                for b in items[right_id].declared_paths {
                    if in_scope(a, b) {
                        declared_overlap.insert(a.as_str());
                    } else if in_scope(b, a) {
                        declared_overlap.insert(b.as_str());
                    }
                }
            }
        }
    }
    Pair {
        left_items: left.items.clone(),
        right_items: right.items.clone(),
        actual_paths_complete: actual_overlap.is_some(),
        actual_overlap: actual_overlap.unwrap_or_default(),
        declared_overlap,
        merge: simulation,
    }
}

fn in_scope(path: &str, scope: &str) -> bool {
    let scope = scope.trim_end_matches('/');
    path == scope
        || path
            .strip_prefix(scope)
            .is_some_and(|part| part.starts_with('/'))
}

fn ordered<'a>(
    report: &mut RepositoryReport<'a>,
    git: &Isolated,
    target: &str,
    branches: &BTreeMap<&'a str, BTreeMap<String, Vec<&'a str>>>,
    entries: &[OrderEntry],
    explicit: bool,
) {
    let mut order = Vec::new();
    let mut seen = BTreeSet::new();
    let mut order_valid = true;
    for entry in entries {
        let (&id, item) = report
            .items
            .get_key_value(entry.item())
            .expect("validated order entry");
        let oid = match branches.get(item.branch) {
            Some(candidates) if candidates.len() == 1 => {
                candidates.keys().next().expect("one candidate")
            }
            Some(_) => {
                order_valid = false;
                continue;
            }
            None if !item.required && entry.oid().is_none() => continue,
            None => {
                report.issue(Verdict::Unknown, "ORDER_CANDIDATE_UNAVAILABLE", vec![id]);
                order_valid = false;
                continue;
            }
        };
        if entry
            .oid()
            .is_some_and(|expected| !expected.eq_ignore_ascii_case(oid))
        {
            report.issue(Verdict::Blocked, "ORDER_HEAD_CHANGED", vec![id]);
            order_valid = false;
        }
        if seen.insert(oid.clone()) {
            order.push(oid.clone());
        } else if explicit {
            report.issue(Verdict::Blocked, "ORDER_REPEATED_HEAD", vec![id]);
            order_valid = false;
        }
    }
    for head in &report.heads {
        if !seen.contains(&head.oid) {
            report.verdict = Verdict::Blocked;
            report.issues.push(Issue {
                code: "ORDER_MISSING_HEAD",
                items: head.items.clone(),
            });
            order_valid = false;
        }
    }

    let mut current = order_valid.then(|| target.to_owned());
    let mut previous_items = Vec::new();
    for (index, oid) in order.into_iter().enumerate() {
        let head = report
            .heads
            .iter()
            .find(|head| head.oid == oid)
            .expect("order references observed heads");
        let simulation = current
            .as_deref()
            .map(|left| git.simulate(left, &oid, true));
        let (status, reason) = simulation.as_ref().map_or(
            (Status::NotRun, "PRIOR_STEP_OR_ORDER_UNAVAILABLE"),
            |result| (result.status, result.reason),
        );
        current = simulation
            .as_ref()
            .and_then(|result| result.result_oid.clone());
        match status {
            Status::Conflict => report.verdict = Verdict::Blocked,
            Status::Unknown => report.verdict = report.verdict.max(Verdict::Unknown),
            Status::Clean | Status::NotRun => {}
        }
        report.ordered_steps.push(Step {
            step: index + 1,
            items: head.items.clone(),
            previous_items: previous_items.clone(),
            input_oid: oid,
            status,
            reason,
            merge: simulation,
        });
        previous_items.extend(head.items.iter().copied());
    }
}

fn follow_up<'a>(report: &mut RepositoryReport<'a>) {
    let mut checks = BTreeMap::<&str, (BTreeSet<&str>, BTreeSet<String>)>::new();
    for head in &report.heads {
        for path in head.actual_paths.iter().flatten() {
            let path_lower = path.to_ascii_lowercase();
            let check = if path_lower.contains("schema")
                || path_lower.contains("openapi")
                || path_lower.contains("/api/")
                || path_lower.contains("contract")
            {
                "api_contract"
            } else if path_lower.contains("migration") {
                "migration_registration"
            } else if path_lower.ends_with("/mod.rs")
                || path_lower.ends_with("/lib.rs")
                || path_lower.ends_with("cargo.toml")
                || path_lower.ends_with("/main.rs")
            {
                "shared_entry_point"
            } else {
                continue;
            };
            let (items, paths) = checks.entry(check).or_default();
            items.extend(head.items.iter().copied());
            paths.insert(path.clone());
        }
    }
    for pair in &report.pairs {
        if !pair.actual_overlap.is_empty() {
            let (items, paths) = checks.entry("shared_file_behavior").or_default();
            items.extend(pair.left_items.iter().chain(&pair.right_items).copied());
            paths.extend(pair.actual_overlap.iter().cloned());
        }
    }
    report.follow_up_checks = checks
        .into_iter()
        .map(|(check, (items, paths))| FollowUp {
            check,
            items: items.into_iter().collect(),
            paths,
        })
        .collect();
}
