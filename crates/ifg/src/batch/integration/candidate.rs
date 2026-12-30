use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::batch::changes::{diff_paths, git, git_path, revision};
use crate::batch::observe::git::authorized_transport;
use crate::batch::observe::records::{full_oid, Local};
use crate::batch::preflight::inputs::{active, deliveries, ObservedRepo, Order};
use crate::batch::preflight::merge::{Isolated, Status};
use crate::batch::{Batch, Repo};
use crate::error::AppError;

use super::{reject, IntegrationArgs, Scope};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Candidate {
    pub repo: String,
    pub target_oid: String,
    pub oid: String,
    pub tree_oid: String,
    pub inputs: Vec<Input>,
    pub extra_paths: BTreeSet<String>,
    pub extra_reason: Option<String>,
    pub delivery_ready: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration_scope_digest: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Input {
    branch: String,
    oid: String,
}

pub(super) fn inputs(scope: &Scope, repo: &Repo) -> Result<Vec<Input>, AppError> {
    let batch = &scope.batch;
    let order = Order::load(&scope.directory, batch, None)?;
    let deliveries = deliveries(&scope.directory, batch)?;
    let items = batch
        .items
        .iter()
        .filter(|item| active(item) && item.repo == repo.id);
    let mut by_branch = BTreeMap::new();
    for item in items {
        let selected = deliveries.get(&item.id);
        if let Some(problem) = selected.and_then(|delivery| delivery.problem) {
            return Err(reject(problem));
        }
        let selected = selected.and_then(|delivery| delivery.candidate.as_deref());
        if selected.is_none() && item.required {
            return Err(reject("DELIVERY_NOT_SELECTED"));
        }
        if let Some(oid) = selected {
            if by_branch
                .insert(item.branch.as_str(), oid)
                .is_some_and(|old| old != oid)
            {
                return Err(reject("SAME_BRANCH_MULTIPLE_CANDIDATES"));
            }
        }
    }
    let mut chosen = Vec::new();
    for entry in order.repos.get(&repo.id).into_iter().flatten() {
        let item = batch
            .items
            .iter()
            .find(|item| item.id == entry.item())
            .expect("validated order");
        if let Some(oid) = by_branch.remove(item.branch.as_str()) {
            if entry
                .oid()
                .is_some_and(|pin| !pin.eq_ignore_ascii_case(oid))
            {
                return Err(reject("ORDER_PIN_CHANGED"));
            }
            chosen.push(Input {
                branch: item.branch.clone(),
                oid: oid.to_owned(),
            });
        }
    }
    if chosen.is_empty() || !by_branch.is_empty() {
        return Err(reject("CANDIDATE_ORDER_INCOMPLETE"));
    }
    Ok(chosen)
}

pub(super) fn observed_repo(
    batch: &Batch,
    local: &Local,
    repo: &Repo,
) -> Result<ObservedRepo, &'static str> {
    let items = batch
        .items
        .iter()
        .filter(|item| active(item) && item.repo == repo.id)
        .collect::<Vec<_>>();
    ObservedRepo::read(repo, &items, local)
}

pub(super) fn observed_input_heads(
    batch: &Batch,
    repo: &Repo,
    observed: &ObservedRepo,
    inputs: &[Input],
) -> bool {
    batch
        .items
        .iter()
        .filter(|item| active(item) && item.repo == repo.id)
        .all(|item| {
            inputs
                .iter()
                .find(|input| input.branch == item.branch)
                .is_none_or(|input| {
                    observed.items[&item.id].current(item) == Some(input.oid.as_str())
                })
        })
}

pub(super) fn record(
    scope: &Scope,
    repo: &Repo,
    oid: &str,
    args: &IntegrationArgs,
    live_target: Option<&str>,
    delivery_ready: bool,
) -> Result<Candidate, AppError> {
    let extra_paths = &args.extra_path;
    let extra_reason = args.extra_reason.as_deref();
    let observed = observed_repo(&scope.batch, &scope.local, repo).map_err(reject)?;
    let known_target = live_target
        .or(observed.target.as_deref())
        .ok_or_else(|| reject("TARGET_UNAVAILABLE"))?;
    let target = args.candidate_target.as_deref().unwrap_or(known_target);
    if !target.eq_ignore_ascii_case(known_target) {
        return Err(reject("CANDIDATE_TARGET_CHANGED"));
    }
    let oid = resolve(&observed.root, oid).ok_or_else(|| reject("CANDIDATE_OBJECT_UNAVAILABLE"))?;
    let target =
        resolve(&observed.root, target).ok_or_else(|| reject("TARGET_OBJECT_UNAVAILABLE"))?;
    let inputs = inputs(scope, repo)?;
    if !observed_input_heads(&scope.batch, repo, &observed, &inputs) {
        return Err(reject("DELIVERY_HEAD_CHANGED"));
    }
    let acknowledged = extra_paths.iter().cloned().collect::<BTreeSet<_>>();
    if acknowledged.len() != extra_paths.len()
        || acknowledged.iter().any(|path| !relative_path(path))
        || acknowledged.is_empty() != extra_reason.is_none()
        || extra_reason.is_some_and(|reason| {
            reason.trim().is_empty() || reason.len() > 512 || reason.chars().any(char::is_control)
        })
    {
        return Err(AppError::Usage(
            "extra paths must be unique relative paths with a reason".into(),
        ));
    }
    let tree_oid = composition(&observed.root, &target, &oid, &inputs, &acknowledged)?;
    let again = observed_repo(&scope.batch, &scope.local, repo).map_err(reject)?;
    if again != observed || self::inputs(scope, repo)? != inputs {
        return Err(reject("OBSERVATION_CHANGED"));
    }
    Ok(Candidate {
        repo: repo.id.clone(),
        target_oid: target,
        oid,
        tree_oid,
        inputs,
        extra_paths: acknowledged,
        extra_reason: extra_reason.map(str::to_owned),
        delivery_ready,
        integration_scope_digest: Some(scope.integration_digest.clone()),
    })
}

fn composition(
    root: &Path,
    target: &str,
    candidate: &str,
    inputs: &[Input],
    acknowledged: &BTreeSet<String>,
) -> Result<String, AppError> {
    let repository = Isolated::open(root, target).map_err(reject)?;
    let mut left = target.to_owned();
    let mut actual_extras = BTreeSet::new();
    let history = git(
        root,
        &[
            "rev-list",
            "--first-parent",
            "--parents",
            "--max-count=2049",
            candidate,
            &format!("^{target}"),
        ],
    )
    .and_then(|output| output.text())
    .map_err(|_| reject("CANDIDATE_HISTORY_UNAVAILABLE"))?;
    let history = history
        .lines()
        .map(|line| line.split_ascii_whitespace().collect::<Vec<_>>())
        .collect::<Vec<_>>();
    if history.len() > 2048 {
        return Err(reject("CANDIDATE_HISTORY_LIMIT"));
    }

    for input in inputs {
        let merged = repository.simulate(&left, &input.oid, false);
        // Even when a fast-forward was possible, the coordinator may have
        // retained a merge commit. Verify its parents and tree before using
        // that commit as the left parent of the next step.
        let position = history.iter().find_map(|entry| match entry.as_slice() {
            [oid, parent, input_parent] if *parent == left && *input_parent == input.oid => {
                Some(*oid)
            }
            _ => None,
        });
        let Some(position) = position else {
            if let Some(oid) = merged.result_oid {
                left = oid;
                continue;
            }
            return Err(reject(if merged.status == Status::Unknown {
                merged.reason
            } else {
                "CANDIDATE_ORDER_OR_PARENTS_MISMATCH"
            }));
        };
        let expected_tree = match merged.status {
            Status::Clean => merged.result_tree,
            Status::Conflict => merged.conflict_tree,
            _ => return Err(reject(merged.reason)),
        }
        .ok_or_else(|| reject("CANDIDATE_EXPECTED_TREE_UNAVAILABLE"))?;
        let changes = diff_paths(repository.path(), &expected_tree, position)
            .map_err(|_| reject("CANDIDATE_PATHS_UNAVAILABLE"))?;
        actual_extras.extend(changes);
        actual_extras.extend(merged.conflict_paths);
        left = position.to_owned();
    }

    if left != candidate {
        // Accept linear follow-up edits after the composed head, with no
        // hidden merges and exactly the explicit path acknowledgement.
        let mut expected = candidate;
        for entry in &history {
            if expected == left {
                break;
            }
            match entry.as_slice() {
                [oid, parent] if *oid == expected => expected = parent,
                _ => return Err(reject("CANDIDATE_ORDER_OR_PARENTS_MISMATCH")),
            }
        }
        if expected != left {
            return Err(reject("CANDIDATE_ORDER_OR_PARENTS_MISMATCH"));
        }
        actual_extras.extend(
            diff_paths(root, &left, candidate)
                .map_err(|_| reject("CANDIDATE_PATHS_UNAVAILABLE"))?,
        );
    }
    if &actual_extras != acknowledged {
        return Err(reject("CANDIDATE_EXTRA_PATHS_MISMATCH"));
    }
    repository.tree(candidate).map_err(reject)
}

pub(super) fn resolve(root: &Path, oid: &str) -> Option<String> {
    if !full_oid(oid) {
        return None;
    }
    revision(root, oid).filter(|resolved| resolved.eq_ignore_ascii_case(oid))
}

pub(super) fn tree(root: &Path, oid: &str) -> Option<String> {
    full_oid(oid).then_some(())?;
    git(
        root,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{oid}^{{tree}}"),
        ],
    )
    .and_then(|output| output.text())
    .ok()
    .filter(|tree| full_oid(tree))
}

pub(super) fn ancestor(root: &Path, ancestor: &str, descendant: &str) -> Option<bool> {
    if git(root, &["rev-parse", "--is-shallow-repository"])
        .and_then(|output| output.text())
        .ok()?
        .as_str()
        != "false"
    {
        return None;
    }
    if !full_oid(ancestor) || !full_oid(descendant) {
        return None;
    }
    match git(root, &["merge-base", "--is-ancestor", ancestor, descendant])
        .ok()?
        .status
        .code()
    {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => None,
    }
}

pub(super) fn root(repo: &Repo, local: &Local) -> Result<PathBuf, &'static str> {
    let binding = local.repos.get(&repo.id).ok_or("REPO_UNBOUND")?;
    let root = binding
        .root
        .canonicalize()
        .map_err(|_| "REPO_UNAVAILABLE")?;
    let common = git_path(&root, "--git-common-dir").map_err(|_| "REPO_UNAVAILABLE")?;
    if git_path(&root, "--show-toplevel").as_ref().ok() != Some(&root)
        && (root != common
            || git(&root, &["rev-parse", "--is-bare-repository"])
                .and_then(|output| output.text())
                .as_deref()
                .ok()
                != Some("true"))
    {
        return Err("REPO_UNAVAILABLE");
    }
    let remote = git(&root, &["remote", "get-url", &binding.remote])
        .and_then(|output| output.text())
        .map_err(|_| "REPO_REMOTE_UNAVAILABLE")?;
    authorized_transport(repo, &remote, true)?;
    Ok(root)
}

pub(super) fn relative_path(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(['\\', ':'])
        && !path.chars().any(char::is_control)
        && Path::new(path)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        && !path.split('/').any(|part| part.is_empty() || part == ".")
}

pub(super) fn blob(root: &Path, oid: &str, path: &str) -> Result<Vec<u8>, &'static str> {
    if !full_oid(oid) || !relative_path(path) {
        return Err("INVALID_CANDIDATE_PATH");
    }
    git(root, &["cat-file", "blob", &format!("{oid}:{path}")])
        .and_then(|output| output.success())
        .map(|output| output.stdout)
        .map_err(|_| "CANDIDATE_FILE_UNAVAILABLE")
}
