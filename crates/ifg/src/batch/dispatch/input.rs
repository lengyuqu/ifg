use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ifg_client::SessionCredentials;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{digest, invalid, json_digest};
use crate::batch::observe::records::{self, Directory};
use crate::batch::prepare::files;
use crate::batch::Item;
pub(super) use crate::batch::PlatformBinding as Binding;
use crate::cli::dispatch_args::DispatchArgs;
use crate::error::AppError;

const MAPPING_SCHEMA: &str = "ifg.collab.dispatch-mapping/1";

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Repository {
    pub name: String,
    pub id: i64,
}

impl Repository {
    pub fn parts(&self) -> (&str, &str) {
        self.name.split_once('/').expect("validated repository")
    }
}

pub(super) fn repository_name(name: &str) -> bool {
    name.split_once('/').is_some_and(|(owner, repo)| {
        [owner, repo].iter().all(|part| {
            !part.is_empty()
                && !matches!(*part, "." | "..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
    })
}

pub(super) fn object_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Mapping {
    schema: String,
    binding: Binding,
    anchor_repo_id: i64,
    group_title: String,
    #[serde(default)]
    items: Vec<TemplateMapping>,
    #[serde(default)]
    group_owners: Vec<GroupOwner>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct GroupOwner {
    repo: String,
    group: String,
    owner_session_id: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TemplateMapping {
    pub item: String,
    pub template_id: String,
    pub version: i64,
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    pub rules_ref: Option<String>,
    // Preserve the definition digest of existing mappings without overrides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_session_id: Option<String>,
}

pub(super) struct Target {
    pub repo: Repository,
    pub item: Item,
    pub template: TemplateMapping,
    pub observed_owner: std::sync::OnceLock<String>,
}

impl Target {
    pub fn owner<'a>(&'a self, actor: &'a str) -> &'a str {
        self.template.owner_session_id.as_deref().unwrap_or(actor)
    }
}

pub(super) struct Inputs {
    pub batch_id: String,
    pub revision: u64,
    pub previous_revision: Option<u64>,
    pub manifest_digest: String,
    pub definition_digest: String,
    pub root: PathBuf,
    mapping: PathBuf,
    mapping_digest: String,
    pub anchor: Repository,
    pub anchor_key: Option<String>,
    pub group_title: String,
    pub binding: Binding,
    pub targets: Vec<Target>,
    pub existing_group: Option<String>,
}

impl Inputs {
    pub fn load(
        root: PathBuf,
        anchor: &str,
        mapping: &Path,
        instance: &url::Url,
    ) -> Result<Self, AppError> {
        let (manifest, bytes) = read_manifest(&root)?;
        let batch = records::parse_manifest(manifest)?;
        let mapping = files::absolute(mapping)?;
        let map_bytes = files::bytes(&mapping)?
            .ok_or_else(|| AppError::NotFound("dispatch mapping was not found".into()))?;
        let data: Mapping =
            serde_json::from_slice(&map_bytes).map_err(|_| invalid("invalid dispatch mapping"))?;
        if data.schema != MAPPING_SCHEMA
            || !repository_name(anchor)
            || data.anchor_repo_id <= 0
            || data.group_title.trim() != data.group_title
            || !(1..=200).contains(&data.group_title.chars().count())
            || data.group_title.chars().any(char::is_control)
            || data.items.is_empty()
        {
            return Err(invalid("invalid dispatch anchor, group title, or mapping"));
        }

        if batch
            .platform_binding
            .is_some_and(|binding| binding != data.binding)
        {
            return Err(invalid(
                "dispatch mapping binding differs from the manifest platform_binding",
            ));
        }

        let origin = crate::config::host_key_for_url(instance.as_str())
            .ok_or_else(|| invalid("invalid IRONFORGE_URL"))?;
        let prefix = format!("{origin}{}/", instance.path().trim_end_matches('/'));
        let repo_for = |key: &str| {
            let repo = batch
                .repos
                .iter()
                .find(|repo| repo.id == key && repo.kind == "ironforge")?;
            let name = repo
                .identity
                .strip_prefix(&prefix)
                .filter(|s| repository_name(s))?;
            let id = repo.repo_id.filter(|id| *id > 0)?;
            Some(Repository {
                name: name.into(),
                id,
            })
        };
        let anchor = Repository {
            name: anchor.into(),
            id: data.anchor_repo_id,
        };
        if let Some(key) = &batch.anchor {
            if repo_for(key).as_ref() != Some(&anchor) {
                return Err(invalid(
                    "dispatch anchor does not match the IronForge batch anchor",
                ));
            }
        }
        let anchor_key = match batch.anchor.clone() {
            Some(key) => Some(key),
            None => {
                let mut matches = batch
                    .repos
                    .iter()
                    .filter(|repo| repo_for(&repo.id).as_ref() == Some(&anchor));
                let key = matches.next().map(|repo| repo.id.clone());
                if matches.next().is_some() {
                    return Err(invalid(
                        "dispatch anchor has multiple aliases; select one in the batch manifest",
                    ));
                }
                key
            }
        };
        if data.binding == Binding::Required && anchor_key.is_none() {
            return Err(invalid(
                "required dispatch must bind the anchor to a manifest repository",
            ));
        }
        let mut targets = Vec::new();
        let mut items = BTreeSet::new();
        let mut owners = BTreeMap::new();
        for owner in data.group_owners {
            if !object_id(&owner.owner_session_id)
                || owners
                    .insert((owner.repo, owner.group), owner.owner_session_id)
                    .is_some()
            {
                return Err(invalid(
                    "invalid or duplicate repository/group owner mapping",
                ));
            }
        }
        let mut used = BTreeSet::new();
        for mut template in data.items {
            if !object_id(&template.template_id)
                || template.version <= 0
                || template.params.len() > 64
                || template.rules_ref.as_ref().is_some_and(|reference| {
                    reference.is_empty()
                        || reference.len() > 256
                        || reference.chars().any(char::is_control)
                })
                || !items.insert(template.item.clone())
            {
                return Err(invalid("invalid or duplicate dispatch template mapping"));
            }
            let item = batch
                .items
                .iter()
                .find(|item| {
                    item.id == template.item
                        && item.disposition.as_deref().unwrap_or("active") == "active"
                })
                .ok_or_else(|| invalid("dispatch mapping must name an active batch item"))?;
            let repo = repo_for(&item.repo).ok_or_else(|| {
                invalid(
                    "dispatch item requires a bound IronForge repository on the selected instance",
                )
            })?;
            let key = (item.repo.clone(), item.group.clone());
            if let Some(owner) = owners.get(&key) {
                used.insert(key);
                template
                    .owner_session_id
                    .get_or_insert_with(|| owner.clone());
            }
            if template
                .owner_session_id
                .as_deref()
                .is_some_and(|id| !object_id(id))
            {
                return Err(invalid("invalid owner_session_id for dispatch item"));
            }
            targets.push(Target {
                observed_owner: Default::default(),
                repo,
                item: item.clone(),
                template,
            });
        }
        if used.len() != owners.len() {
            return Err(invalid(
                "group_owners must refer to mapped items in the named batch repository",
            ));
        }
        if data.binding == Binding::Required
            && batch.items.iter().any(|item| {
                item.required
                    && item.disposition.as_deref().unwrap_or("active") == "active"
                    && batch
                        .repos
                        .iter()
                        .any(|repo| repo.id == item.repo && repo.kind == "ironforge")
                    && !items.contains(&item.id)
            })
        {
            return Err(invalid(
                "required dispatch mapping is missing an active required IronForge item",
            ));
        }
        let mut by_name = BTreeMap::new();
        let mut by_id = BTreeMap::new();
        for repo in std::iter::once(&anchor).chain(targets.iter().map(|target| &target.repo)) {
            if by_name
                .insert(repo.name.to_ascii_lowercase(), repo)
                .is_some_and(|x| x != repo)
                || by_id.insert(repo.id, repo).is_some_and(|x| x != repo)
            {
                return Err(invalid(
                    "dispatch repository IDs and names must be unique and consistent",
                ));
            }
        }

        let definition_digest = json_digest(&serde_json::json!({
            "anchor": anchor, "group_title": data.group_title, "binding": data.binding,
            "targets": targets.iter().map(|target| serde_json::json!([
                target.repo, target.item.id, target.item.branch, target.item.paths, target.template
            ])).collect::<Vec<_>>()
        }));
        Ok(Self {
            batch_id: batch.batch_id,
            revision: batch.revision,
            previous_revision: batch.previous_revision,
            manifest_digest: digest(&bytes),
            definition_digest,
            root,
            mapping,
            mapping_digest: digest(&map_bytes),
            anchor,
            anchor_key,
            group_title: data.group_title,
            binding: data.binding,
            targets,
            existing_group: batch.group_id,
        })
    }

    /// Used under the shared lock before persisting intent for any remote write.
    pub fn check_current(&self) -> Result<(), AppError> {
        let (_, current) = read_manifest(&self.root)?;
        if digest(&current) != self.manifest_digest
            || files::bytes(&self.mapping)?.as_deref().map(digest).as_ref()
                != Some(&self.mapping_digest)
        {
            return Err(super::changed());
        }
        Ok(())
    }

    pub fn sessions(
        &self,
        args: &DispatchArgs,
        host: &str,
    ) -> Result<BTreeMap<String, SessionCredentials>, AppError> {
        let mut sessions = BTreeMap::new();
        for entry in &args.sessions {
            let (name, path) = entry
                .split_once('=')
                .filter(|(_, path)| !path.is_empty())
                .ok_or_else(|| invalid("--session requires OWNER/REPO=FILE"))?;
            if (name != self.anchor.name
                && self.targets.iter().all(|target| target.repo.name != name))
                || sessions.contains_key(name)
            {
                return Err(invalid("unknown or duplicate dispatch session repository"));
            }
            let session =
                crate::cmd::collab::load_session(Path::new(path), host, name).map_err(|_| {
                    AppError::Auth("could not load the bound private dispatch session".into())
                })?;
            if !object_id(&session.id) {
                return Err(AppError::Auth("invalid dispatch session identifier".into()));
            }
            sessions.insert(name.into(), session);
        }
        Ok(sessions)
    }
}

pub(super) fn read_manifest(root: &Path) -> Result<(Value, Vec<u8>), AppError> {
    Directory::open(root)
        .map_err(|error| error.input("batch directory"))?
        .read(&["batch.json"])
        .map_err(|error| error.input("batch.json"))
}
