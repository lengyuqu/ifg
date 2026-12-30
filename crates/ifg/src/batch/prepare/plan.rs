use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::batch::observe::git::authorized_transport;
use crate::batch::observe::records::{full_oid, parse_manifest};
use crate::batch::{Batch, Item, Repo};
use crate::error::AppError;

use super::{files, git, invalid};

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Spec {
    pub schema: String,
    pub manifest: Value,
    pub record_root: PathBuf,
    pub worktree_root: PathBuf,
    pub repos: BTreeMap<String, Binding>,
    #[serde(default)]
    pub worktree_dirs: BTreeMap<String, PathBuf>,
    #[serde(default)]
    pub shared_paths: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Binding {
    pub root: PathBuf,
    pub remote: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct Plan {
    pub batch: PathBuf,
    pub record_root: PathBuf,
    pub worktree_root: PathBuf,
    pub manifest: Value,
    pub repos: BTreeMap<String, BoundRepo>,
    pub worktrees: Vec<Action>,
    pub shared_paths: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct BoundRepo {
    #[serde(flatten)]
    pub binding: Binding,
    pub common: PathBuf,
    pub common_identity: String,
    pub target_ref: String,
    pub target: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Action {
    pub resource: Resource,
    pub items: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Resource {
    pub batch_id: String,
    pub batch: PathBuf,
    pub group: String,
    pub repo: String,
    pub common: PathBuf,
    pub common_identity: String,
    pub branch: String,
    pub start: String,
    pub path: PathBuf,
}

pub(super) fn remote_url(root: &Path, remote: &str) -> Result<String, AppError> {
    if remote.is_empty()
        || remote.starts_with('-')
        || remote.starts_with("refs/")
        || remote == "@"
        || remote.contains(['~', '^', ':', '?', '*', '[', '\\'])
        || remote.contains("..")
        || remote.contains("@{")
        || remote.bytes().any(|byte| byte <= b' ' || byte == 0x7f)
        || remote
            .split('/')
            .any(|part| part.is_empty() || part.starts_with('.') || part.ends_with(".lock"))
        || remote.ends_with('.')
        || remote.len() > 255
    {
        return Err(invalid("invalid configured remote name"));
    }
    git::text(root, &["remote", "get-url", remote]).map_err(|_| {
        invalid(format!(
            "configured remote {remote} is required in {}",
            root.display()
        ))
    })
}

pub(super) fn file_id(path: &Path) -> Result<String, AppError> {
    let metadata = fs::metadata(path).map_err(|error| files::io_error(path, error))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(format!("{}:{}", metadata.dev(), metadata.ino()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        Ok(metadata.creation_time().to_string())
    }
}

pub(super) fn bind(repo: &Repo, binding: &Binding) -> Result<BoundRepo, AppError> {
    let root = files::existing_dir(&binding.root)?;
    let common = git::common(&root)?;
    git::verify_root(&root, &common)?;
    let url = remote_url(&root, &binding.remote)?;
    authorized_transport(repo, &url, true)
        .map_err(|_| invalid(format!("REPO_IDENTITY_MISMATCH: {}", repo.id)))?;
    let target = git::commit(&root, &repo.target_ref)?;
    let base = git::commit(&root, &repo.base_oid)?;
    if !full_oid(&target) || !base.eq_ignore_ascii_case(&repo.base_oid) {
        return Err(invalid(format!("base is not a full commit in {}", repo.id)));
    }
    let common_identity = file_id(&common)?;
    Ok(BoundRepo {
        binding: Binding {
            root,
            remote: binding.remote.clone(),
        },
        common,
        common_identity,
        target_ref: repo.target_ref.clone(),
        target,
    })
}

pub(super) fn path_key(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/").to_lowercase()
}

fn within(path: &Path, root: &Path) -> bool {
    let root = path_key(root);
    let root = root.trim_end_matches('/');
    let path = path_key(path);
    path == root
        || path
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn overlap(first: &Path, second: &Path) -> bool {
    within(first, second) || within(second, first)
}

fn relative_path(path: &Path) -> bool {
    path.to_str().is_some_and(|path| {
        !path.is_empty()
            && path.split('/').all(|part| {
                !part.is_empty()
                    && !part.starts_with('.')
                    && !part.ends_with('.')
                    && part
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
                    && !matches!(
                        part.split('.')
                            .next()
                            .unwrap_or_default()
                            .to_ascii_uppercase()
                            .as_str(),
                        "CON"
                            | "PRN"
                            | "AUX"
                            | "NUL"
                            | "COM0"
                            | "COM1"
                            | "COM2"
                            | "COM3"
                            | "COM4"
                            | "COM5"
                            | "COM6"
                            | "COM7"
                            | "COM8"
                            | "COM9"
                            | "LPT0"
                            | "LPT1"
                            | "LPT2"
                            | "LPT3"
                            | "LPT4"
                            | "LPT5"
                            | "LPT6"
                            | "LPT7"
                            | "LPT8"
                            | "LPT9"
                    )
            })
    })
}

pub(super) fn active(item: &Item) -> bool {
    item.disposition.as_deref().unwrap_or("active") == "active"
}

fn validate_graph(batch: &Batch) -> Result<(), AppError> {
    // Each delivery has two graph nodes. Every combine node already depends
    // on its own handoff. Checking the item graph alone would reject valid
    // cross-item dependencies between combine and handoff.
    let indices: BTreeMap<_, _> = batch
        .items
        .iter()
        .enumerate()
        .map(|(index, item)| (item.id.as_str(), index))
        .collect();
    let mut graph = vec![Vec::new(); batch.items.len() * 2];
    for (index, item) in batch.items.iter().enumerate() {
        graph[index * 2 + 1].push(index * 2);
        for dep in &item.dependencies {
            let other = indices.get(dep.item.as_str()).ok_or_else(|| {
                invalid(format!("{} depends on missing item {}", item.id, dep.item))
            })?;
            let from = index * 2 + usize::from(dep.at == "combine");
            let to = other * 2 + usize::from(dep.requires == "combine");
            if graph[from].contains(&to) {
                return Err(invalid(format!(
                    "{} has a duplicate dependency on {}",
                    item.id, dep.item
                )));
            }
            graph[from].push(to);
        }
    }
    let mut pending = graph.iter().map(Vec::len).collect::<Vec<_>>();
    let mut ready = (0..graph.len())
        .filter(|node| pending[*node] == 0)
        .collect::<Vec<_>>();
    while let Some(done) = ready.pop() {
        for (node, edges) in graph.iter().enumerate() {
            if edges.contains(&done) {
                pending[node] -= 1;
                if pending[node] == 0 {
                    ready.push(node);
                }
            }
        }
    }
    if let Some(node) = pending.iter().position(|edges| *edges != 0) {
        return Err(invalid(format!(
            "dependency cycle blocks {}",
            batch.items[node / 2].id
        )));
    }
    Ok(())
}

pub(super) fn validate_shared(
    batch: &Batch,
    shared: &BTreeMap<String, String>,
) -> Result<(), AppError> {
    let mut owners = BTreeMap::new();
    for (key, owner) in shared {
        let (repo, path) = key
            .split_once(':')
            .ok_or_else(|| invalid("expected REPO:PATH=OWNER"))?;
        let path = path.trim_end_matches('/');
        if !batch.repos.iter().any(|row| row.id == repo)
            || path.is_empty()
            || path.contains(['\\', ':'])
            || path.chars().any(char::is_control)
            || path.split('/').any(|part| matches!(part, "" | "." | ".."))
            || (owner != "coordinator"
                && !batch
                    .items
                    .iter()
                    .any(|item| active(item) && item.group == *owner))
        {
            return Err(invalid(format!("invalid shared path or owner: {key}")));
        }
        if owners.insert((repo, path.to_lowercase()), owner).is_some() {
            return Err(invalid(format!("duplicate shared path: {key}")));
        }
    }
    for (index, first) in batch
        .items
        .iter()
        .enumerate()
        .filter(|(_, item)| active(item))
    {
        for second in batch
            .items
            .iter()
            .skip(index + 1)
            .filter(|item| active(item) && item.repo == first.repo && item.group != first.group)
        {
            for left in &first.paths {
                for right in &second.paths {
                    let left = Path::new(left.trim_end_matches('/'));
                    let right = Path::new(right.trim_end_matches('/'));
                    if overlap(left, right) {
                        let common = if within(left, right) { left } else { right };
                        if !owners.keys().any(|(repo, path)| {
                            *repo == first.repo && within(common, Path::new(path))
                        }) {
                            return Err(invalid(format!(
                                "SHARED_PATH_OWNER_REQUIRED: {} and {} overlap at {}:{}",
                                first.id,
                                second.id,
                                first.repo,
                                common.display()
                            )));
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

impl Plan {
    pub(super) fn build(spec: Spec, path: &Path) -> Result<(Self, Batch), AppError> {
        if spec.schema != "ifg.collab.prepare-spec/1" {
            return Err(invalid("unsupported prepare spec schema"));
        }
        let batch = parse_manifest(spec.manifest.clone())?;
        validate_graph(&batch)?;
        validate_shared(&batch, &spec.shared_paths)?;
        let record_root = files::resolved(&spec.record_root)?;
        let worktree_root = files::resolved(&spec.worktree_root)?;
        let path = files::resolved(path)?;
        files::check_spelling(&path)?;
        if path == record_root || !path.starts_with(&record_root) || overlap(&path, &worktree_root)
        {
            return Err(invalid(format!(
                "batch directory {} must be below the records root and disjoint from the worktree root",
                path.display()
            )));
        }
        if spec.repos.len() != batch.repos.len() {
            return Err(invalid("repository bindings must match the manifest IDs"));
        }
        let mut repos = BTreeMap::<String, BoundRepo>::new();
        for repo in &batch.repos {
            let binding = spec
                .repos
                .get(&repo.id)
                .ok_or_else(|| invalid(format!("missing repository binding for {}", repo.id)))?;
            let binding = bind(repo, binding)?;
            for (id, other) in &repos {
                if binding.common_identity == other.common_identity
                    || path_key(&binding.common) == path_key(&other.common)
                {
                    return Err(invalid(format!(
                        "repository aliases {} and {id} share a Git common directory",
                        repo.id
                    )));
                }
            }
            if overlap(&path, &binding.binding.root) || overlap(&path, &binding.common) {
                return Err(invalid(format!(
                    "batch directory overlaps repository {}",
                    repo.id
                )));
            }
            repos.insert(repo.id.clone(), binding);
        }
        for id in spec.worktree_dirs.keys() {
            if !batch
                .items
                .iter()
                .any(|item| item.id == *id && active(item))
            {
                return Err(invalid(format!("unknown or inactive worktree item {id}")));
            }
        }
        let mut groups = BTreeSet::new();
        for item in batch.items.iter().filter(|item| active(item)) {
            if groups.iter().any(|group: &String| {
                group != &item.group && group.eq_ignore_ascii_case(&item.group)
            }) {
                return Err(invalid(format!("case-equivalent group {}", item.group)));
            }
            groups.insert(item.group.clone());
        }
        let mut worktrees = Vec::<Action>::new();
        let mut item_ids = BTreeSet::<String>::new();
        for item in batch.items.iter().filter(|item| active(item)) {
            if !item_ids.insert(item.id.to_ascii_lowercase()) {
                return Err(invalid(format!("case-equivalent item {}", item.id)));
            }
            if let Some(existing) = worktrees.iter_mut().find(|action| {
                action.resource.repo == item.repo
                    && action.resource.branch.eq_ignore_ascii_case(&item.branch)
            }) {
                let resource = &existing.resource;
                if item.group != resource.group || item.branch != resource.branch {
                    return Err(invalid(format!(
                        "branch collision for {} and {} in {}: {} / {}",
                        existing.items.join(", "),
                        item.id,
                        item.repo,
                        resource.branch,
                        item.branch
                    )));
                }
                if let Some(override_dir) = spec.worktree_dirs.get(&item.id) {
                    if !relative_path(override_dir)
                        || worktree_root.join(override_dir) != resource.path
                    {
                        return Err(invalid(format!(
                            "conflicting worktree directory for {}",
                            item.id
                        )));
                    }
                }
                existing.items.push(item.id.clone());
                continue;
            }
            let repo = &repos[&item.repo];
            let default_dir =
                PathBuf::from(format!("{}/{}-{}", batch.batch_id, item.group, item.repo));
            let dirname = spec.worktree_dirs.get(&item.id).unwrap_or(&default_dir);
            if !relative_path(dirname) {
                return Err(invalid(format!(
                    "unsafe worktree directory for {}: {}",
                    item.id,
                    dirname.display()
                )));
            }
            let mut tree = worktree_root.clone();
            for part in dirname.components() {
                tree.push(part);
                files::check_spelling(&tree)?;
            }
            let normalized = files::resolved(&tree)?;
            if normalized != tree || !tree.starts_with(&worktree_root) {
                return Err(invalid(format!(
                    "worktree for {} escapes its root",
                    item.id
                )));
            }
            if repos
                .values()
                .any(|repo| overlap(&tree, &repo.binding.root) || overlap(&tree, &repo.common))
                || overlap(&tree, &path)
            {
                return Err(invalid(format!(
                    "worktree for {} overlaps a repository or batch directory",
                    item.id
                )));
            }
            for earlier in &worktrees {
                if overlap(&tree, &earlier.resource.path) {
                    return Err(invalid(format!(
                        "worktree collision for {} and {}",
                        earlier.items.join(", "),
                        item.id
                    )));
                }
                if item.repo == earlier.resource.repo
                    && ref_collision(&item.branch, &earlier.resource.branch)
                {
                    return Err(invalid(format!(
                        "branch namespace collision for {} and {}",
                        earlier.items.join(", "),
                        item.id
                    )));
                }
            }
            let base = batch
                .repos
                .iter()
                .find(|repo| repo.id == item.repo)
                .expect("validated repository");
            worktrees.push(Action {
                resource: Resource {
                    batch_id: batch.batch_id.clone(),
                    batch: path.clone(),
                    group: item.group.clone(),
                    repo: item.repo.clone(),
                    common: repo.common.clone(),
                    common_identity: repo.common_identity.clone(),
                    branch: item.branch.clone(),
                    start: base.base_oid.to_ascii_lowercase(),
                    path: tree,
                },
                items: vec![item.id.clone()],
            });
        }
        Ok((
            Self {
                batch: path,
                record_root,
                worktree_root,
                manifest: spec.manifest,
                repos,
                worktrees,
                shared_paths: spec.shared_paths,
            },
            batch,
        ))
    }

    pub(super) fn local(&self, batch: &Batch) -> Value {
        let repos: BTreeMap<_, _> = self
            .repos
            .iter()
            .map(|(id, repo)| (id, &repo.binding))
            .collect();
        let worktrees: BTreeMap<_, _> = self
            .worktrees
            .iter()
            .flat_map(|action| action.items.iter().map(|id| (id, &action.resource.path)))
            .collect();
        json!({
            "schema": "ifg.collab.local/1",
            "batch_id": batch.batch_id,
            "repos": repos,
            "worktrees": worktrees,
        })
    }

    pub(super) fn order(&self) -> Value {
        let mut repos = BTreeMap::<&str, Vec<&str>>::new();
        for action in &self.worktrees {
            repos
                .entry(&action.resource.repo)
                .or_default()
                .push(&action.items[0]);
        }
        json!({"schema": "ifg.collab.preflight-order/1", "repos": repos})
    }
}

pub(super) fn ref_collision(first: &str, second: &str) -> bool {
    overlap(Path::new(first), Path::new(second))
}
