use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::AppError;

use super::plan::{path_key, ref_collision, Action, Plan, Resource};
use super::{digest, files, git, invalid, json_bytes, observed_at};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    schema: String,
    resource: Resource,
    token: String,
    state: State,
    verified_head: Option<String>,
    admin: Option<PathBuf>,
    observed_at: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Intended,
    BranchCreated,
    Verified,
}

enum Worktree {
    Missing,
    Present {
        head: String,
        admin: PathBuf,
        dirty: bool,
        locked: bool,
    },
}

struct Observation {
    branch_created: bool,
    worktree: Worktree,
}

impl Observation {
    fn report(&self, receipt: Option<&Receipt>) -> Value {
        match &self.worktree {
            Worktree::Missing => {
                let state = if self.branch_created {
                    "branch_created"
                } else {
                    "pending"
                };
                json!({"state": state})
            }
            Worktree::Present {
                head,
                dirty,
                locked,
                ..
            } => {
                let state = if receipt.is_some_and(|receipt| receipt.state == State::Verified) {
                    "verified"
                } else {
                    "worktree_created"
                };
                json!({
                    "state": state, "head": head, "dirty": dirty, "locked": locked,
                    "advanced": receipt.is_some_and(|receipt| receipt.resource.start != *head),
                })
            }
        }
    }
}

fn receipt_path(plan: &Plan, action: &Action) -> Result<PathBuf, AppError> {
    let id = digest(&json_bytes(&action.resource)?);
    Ok(plan.batch.join("p1/actions").join(format!("{id}.json")))
}

fn token_valid(token: &str) -> bool {
    token.len() == 64 && token.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn load(path: &Path, resource: &Resource) -> Result<Option<Receipt>, AppError> {
    let Some(value) = files::json_file(path)? else {
        return Ok(None);
    };
    let receipt: Receipt = serde_json::from_value(value)
        .map_err(|_| invalid(format!("invalid action receipt {}", path.display())))?;
    if receipt.schema != "ifg.collab.prepare-action/1"
        || receipt.resource != *resource
        || !token_valid(&receipt.token)
    {
        return Err(invalid(format!(
            "action receipt does not match {}",
            path.display()
        )));
    }
    Ok(Some(receipt))
}

fn persist(path: &Path, receipt: &Receipt) -> Result<(), AppError> {
    let previous = files::bytes(path)?;
    files::publish(path, &json_bytes(receipt)?, previous.as_deref())
}

fn inspect(
    plan: &Plan,
    action: &Action,
    receipt: Option<&Receipt>,
) -> Result<Observation, AppError> {
    let resource = &action.resource;
    let root = &plan.repos[&resource.repo].binding.root;
    if git::common(root)? != resource.common
        || super::plan::file_id(&resource.common)? != resource.common_identity
    {
        return Err(invalid(format!("REPO_IDENTITY_CHANGED: {}", resource.repo)));
    }
    let branch = format!("refs/heads/{}", resource.branch);
    let refs = git::references(root, "refs/heads")?;
    if let Some(other) = refs
        .keys()
        .find(|other| **other != branch && ref_collision(other, &branch))
    {
        return Err(invalid(format!("BRANCH_COLLISION: {branch} and {other}")));
    }
    let oid = refs.get(&branch);
    let marker = receipt
        .map(|receipt| -> Result<_, AppError> {
            let name = marker_ref(receipt);
            Ok(git::references(root, &name)?.remove(&name))
        })
        .transpose()?
        .flatten();
    match (oid, marker.as_deref(), receipt) {
        (None, None, None) => {}
        (None, None, Some(receipt)) if receipt.state == State::Intended => {}
        (Some(_), None, _) => {
            return Err(invalid(format!(
                "UNKNOWN_BRANCH_OWNER: {branch} for {}",
                action.items.join(", ")
            )));
        }
        (Some(oid), Some(marker), Some(receipt)) if marker == resource.start && !oid.is_empty() => {
            let expected = receipt.verified_head.as_deref().unwrap_or(&resource.start);
            let stable = if receipt.state == State::Verified {
                git::includes(root, expected, oid)?
            } else {
                oid == expected
            };
            if !stable {
                return Err(invalid(format!(
                    "BRANCH_MOVED: {branch} from {expected} to {oid}"
                )));
            }
        }
        _ => return Err(invalid(format!("UNKNOWN_BRANCH_STATE: {branch}"))),
    }

    let normalized = files::resolved(&resource.path)?;
    if normalized != resource.path {
        return Err(invalid(format!(
            "WORKTREE_PATH_CHANGED: {}",
            resource.path.display()
        )));
    }
    let mut checkout = None;
    for entry in git::worktrees(root)? {
        let entry_path = files::absolute(&entry.path)?;
        let at_path = path_key(&entry_path) == path_key(&resource.path);
        let on_branch = entry.branch.as_deref() == Some(branch.as_str());
        if at_path || on_branch {
            if !at_path
                || !on_branch
                || entry_path != resource.path
                || entry.prunable
                || checkout.is_some()
            {
                return Err(invalid(format!(
                    "WORKTREE_IN_USE: {branch} at {}",
                    entry.path.display()
                )));
            }
            checkout = Some(entry);
        }
    }
    let Some(checkout) = checkout else {
        if files::dir(&resource.path, false)?
            || receipt.is_some_and(|receipt| receipt.state == State::Verified)
        {
            return Err(invalid(format!(
                "UNKNOWN_WORKTREE_OWNER: {}",
                resource.path.display()
            )));
        }
        return Ok(Observation {
            branch_created: oid.is_some(),
            worktree: Worktree::Missing,
        });
    };
    let receipt = receipt.ok_or_else(|| {
        invalid(format!(
            "UNKNOWN_WORKTREE_OWNER: {}",
            resource.path.display()
        ))
    })?;
    let path = &resource.path;
    let common = git::common(path)?;
    git::verify_root(path, &common)?;
    let admin = git::admin(path)?;
    let actual_branch = git::branch(path)?;
    let actual_oid = git::commit(path, "HEAD")?;
    if common != resource.common
        || admin == common
        || !admin.starts_with(common.join("worktrees"))
        || actual_branch != branch
        || oid != Some(&actual_oid)
    {
        return Err(invalid(format!(
            "WORKTREE_BINDING_MISMATCH: {}",
            path.display()
        )));
    }
    let marker = files::bytes(&admin.join("ifg-prepare-owner"))?;
    let ours = checkout.lock.as_deref() == Some(receipt.token.as_str());
    let proven = receipt.state == State::Verified
        && receipt.admin.as_ref() == Some(&admin)
        && marker.as_deref() == Some(receipt.token.as_bytes());
    if (receipt.state == State::Verified && !proven) || (!ours && !proven) {
        return Err(invalid(format!(
            "UNKNOWN_WORKTREE_OWNER: {}",
            path.display()
        )));
    }
    if !proven && checkout.lock.is_some() && !ours {
        return Err(invalid(format!("WORKTREE_LOCKED: {}", path.display())));
    }
    let dirty = git::dirty(path, &admin)?;
    Ok(Observation {
        branch_created: true,
        worktree: Worktree::Present {
            head: actual_oid,
            admin,
            dirty,
            locked: ours,
        },
    })
}

fn marker_ref(receipt: &Receipt) -> String {
    format!("refs/ifg/prepare/{}", receipt.token)
}

pub(super) fn observations(plan: &Plan) -> Vec<Value> {
    plan.worktrees
        .iter()
        .map(|action| {
            let result = receipt_path(plan, action)
                .and_then(|path| load(&path, &action.resource))
                .and_then(|receipt| {
                    inspect(plan, action, receipt.as_ref())
                        .map(|info| info.report(receipt.as_ref()))
                });
            let observation = match result {
                Ok(observation) => observation,
                Err(error) => json!({"state": "blocked", "reason": error.to_string()}),
            };
            json!({
                "resource": action.resource, "items": action.items, "observation": observation,
                "default_build_directory": action.resource.path.join("target"),
            })
        })
        .collect()
}

pub(super) fn apply(plan: &Plan, action: &Action, writes: &mut bool) -> Result<(), AppError> {
    let path = receipt_path(plan, action)?;
    let existing = load(&path, &action.resource)?;
    let observation = inspect(plan, action, existing.as_ref())?;
    let mut receipt = if let Some(receipt) = existing {
        receipt
    } else {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let token = digest(format!("{}:{}:{now}", path.display(), std::process::id()).as_bytes());
        let receipt = Receipt {
            schema: "ifg.collab.prepare-action/1".into(),
            resource: action.resource.clone(),
            token,
            state: State::Intended,
            admin: None,
            verified_head: None,
            observed_at: observed_at(),
        };
        *writes = true;
        persist(&path, &receipt)?;
        receipt
    };
    let resource = &action.resource;
    let root = &plan.repos[&resource.repo].binding.root;
    if !observation.branch_created {
        *writes = true;
        git::create_branch(
            root,
            &format!("refs/heads/{}", resource.branch),
            &marker_ref(&receipt),
            &resource.start,
        )?;
    }
    let current = inspect(plan, action, Some(&receipt))?;
    if receipt.state == State::Intended {
        receipt.state = State::BranchCreated;
        receipt.observed_at = observed_at();
        *writes = true;
        persist(&path, &receipt)?;
    }
    if matches!(current.worktree, Worktree::Missing) {
        let parent = resource
            .path
            .parent()
            .ok_or_else(|| invalid("invalid worktree path"))?;
        *writes = true;
        files::dir(parent, true)?;
        files::check_spelling(&resource.path)?;
        if files::dir(&resource.path, false)? {
            return Err(invalid(format!(
                "unexpected worktree directory: {}",
                resource.path.display()
            )));
        }
        git::add_worktree(root, &resource.path, &resource.branch, &receipt.token)?;
    }
    let current = inspect(plan, action, Some(&receipt))?;
    let Worktree::Present {
        head,
        admin,
        locked,
        ..
    } = current.worktree
    else {
        return Err(AppError::Other(format!(
            "WORKTREE_UNCONFIRMED: {}",
            resource.path.display()
        )));
    };
    if receipt.state != State::Verified {
        let marker = admin.join("ifg-prepare-owner");
        match files::bytes(&marker)? {
            Some(value) if value == receipt.token.as_bytes() => {}
            Some(_) => {
                return Err(invalid(format!(
                    "unexpected ownership marker at {}",
                    admin.display()
                )))
            }
            None => {
                *writes = true;
                files::publish(&marker, receipt.token.as_bytes(), None)?;
            }
        }
        receipt.state = State::Verified;
        receipt.admin = Some(admin);
    }
    if receipt.verified_head.as_ref() != Some(&head) {
        receipt.verified_head = Some(head);
        receipt.observed_at = observed_at();
        *writes = true;
        persist(&path, &receipt)?;
    }
    if locked {
        *writes = true;
        git::unlock(root, &resource.path)?;
    }
    inspect(plan, action, Some(&receipt))?;
    Ok(())
}
