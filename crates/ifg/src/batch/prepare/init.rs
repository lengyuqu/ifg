use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::batch::observe::records::parse_manifest;
use crate::batch::scope::{IntegrationScope, Profile, Role};
use crate::cli::prepare_args::{InitArgs, Preset};
use crate::error::AppError;

use super::plan::{self, Binding, Plan, Spec};
use super::{files, git, invalid, json_bytes, observed_at};

const DOCS_CHECK: &str = "docs";

pub(super) fn run(args: &InitArgs, no_input: bool) -> Result<Value, AppError> {
    let input = Input {
        interactive: !no_input && io::stdin().is_terminal() && io::stderr().is_terminal(),
    };
    let imported = args
        .import
        .as_ref()
        .map(|path| -> Result<_, AppError> { files::require_json(&files::absolute(path)?) })
        .transpose()?;
    let imported_batch = imported.clone().map(parse_manifest).transpose()?;
    let preset = if imported.is_none() {
        Some(match args.preset {
            Some(preset) => preset,
            None => match input
                .required(
                    None,
                    "--preset",
                    "Example (single-repo, server-only or dual-repo)",
                )?
                .as_str()
            {
                "single-repo" => Preset::SingleRepo,
                "dual-repo" => Preset::DualRepo,
                "server-only" => Preset::ServerOnly,
                _ => return Err(invalid("choose single-repo, server-only or dual-repo")),
            },
        })
    } else {
        None
    };
    let id = if let Some(batch) = &imported_batch {
        if args.id.as_ref().is_some_and(|id| *id != batch.batch_id) {
            return Err(invalid("--id must match the imported batch"));
        }
        batch.batch_id.clone()
    } else {
        input.required(args.id.clone(), "--id", "Batch ID")?
    };
    let out =
        files::absolute(&input.path(args.out.as_deref(), "--out", "New specification file")?)?;
    let record_root = files::resolved(&input.path(
        args.record_root.as_deref(),
        "--record-root",
        "Records root",
    )?)?;
    let worktree_root = files::resolved(&input.path(
        args.worktree_root.as_deref(),
        "--worktree-root",
        "Worktree root",
    )?)?;
    let roots = assignments(&args.repo_root, "--repo-root")?;
    let remotes = assignments(&args.remote, "--remote")?;
    let targets = assignments(&args.target, "--target")?;
    let mut owners = assignments(&args.owner, "--owner")?;
    let shared_paths = assignments(&args.shared_path, "--shared-path")?;
    let worktree_dirs = assignments(&args.worktree_dir, "--worktree-dir")?
        .into_iter()
        .map(|(item, path)| (item, PathBuf::from(path)))
        .collect();
    let preset_ids: &[&str] = match preset {
        Some(Preset::SingleRepo) => &["cli"],
        Some(Preset::ServerOnly) => &["srv"],
        Some(Preset::DualRepo) => &["srv", "cli"],
        None => &[],
    };
    if args.contract_unchanged && !matches!(preset, Some(Preset::DualRepo)) {
        return Err(invalid(
            "--contract-unchanged requires the dual-repo preset",
        ));
    }
    let aliases = assignments(&args.repo_alias, "--repo-alias")?;
    if let Some(id) = aliases.keys().find(|id| !preset_ids.contains(&id.as_str())) {
        return Err(invalid(format!(
            "unknown preset repository {id} in --repo-alias"
        )));
    }
    let alias = |id| aliases.get(id).map_or(id, String::as_str);
    let ids: Vec<&str> = if let Some(batch) = &imported_batch {
        batch.repos.iter().map(|repo| repo.id.as_str()).collect()
    } else {
        preset_ids.iter().map(|id| alias(id)).collect()
    };
    if ids.iter().collect::<BTreeSet<_>>().len() != ids.len() {
        return Err(invalid("--repo-alias must assign distinct repository IDs"));
    }
    for (option, values) in [
        ("--repo-root", &roots),
        ("--remote", &remotes),
        ("--target", &targets),
    ] {
        if let Some(key) = values.keys().find(|key| !ids.contains(&key.as_str())) {
            return Err(invalid(format!("unknown repository {key} in {option}")));
        }
    }
    let mut repos = BTreeMap::new();
    let mut entries = Vec::new();
    for (index, id) in ids.into_iter().enumerate() {
        let path = input.required(
            roots.get(id).cloned(),
            "--repo-root",
            &format!("Git repository root for {id}"),
        )?;
        let root = files::existing_dir(Path::new(&path))?;
        let remote = remotes.get(id).map_or("origin", String::as_str);
        let remote_url = plan::remote_url(&root, remote)?;
        if preset.is_some() {
            let target = targets
                .get(id)
                .cloned()
                .map_or_else(|| git::branch(&root), Ok)?;
            let target = if target.starts_with("refs/heads/") {
                target
            } else {
                format!("refs/heads/{target}")
            };
            let oid = git::commit(&root, &target)?;
            let identity = git_identity(&remote_url)?;
            let (role, profile) = if preset_ids[index] == "srv" {
                (Role::Server, Profile::Ironforge)
            } else {
                (Role::Client, Profile::Ifg)
            };
            let mut entry = json!({
                "id": id, "kind": "git", "identity": identity, "target_ref": target, "base_oid": oid,
                "role": role, "validation_profile": profile,
            });
            if role == Role::Client && matches!(preset, Some(Preset::DualRepo)) {
                entry["contract"] = json!({
                    "server": alias("srv"), "baseline": !args.contract_unchanged,
                    "combined_e2e": !args.contract_unchanged,
                });
            }
            entries.push(entry);
        }
        repos.insert(
            id.to_owned(),
            Binding {
                root,
                remote: remote.to_owned(),
            },
        );
    }
    if input.interactive && preset.is_some() {
        for group in ["A", "B", "C"] {
            if !owners.contains_key(group) {
                let answer = input.prompt(&format!("Owner for group {group} (optional)"))?;
                if !answer.is_empty() {
                    owners.insert(group.to_owned(), answer);
                }
            }
        }
    }
    if let Some(group) = owners
        .keys()
        .find(|key| !matches!(key.as_str(), "A" | "B" | "C"))
    {
        return Err(invalid(format!("unknown group {group} in --owner")));
    }
    let mut manifest = imported.unwrap_or_else(|| {
        example(
            preset.expect("preset for new manifest"),
            &id,
            entries,
            &owners,
            alias,
        )
    });
    customize(&mut manifest, args)?;
    let spec = Spec {
        schema: "ifg.collab.prepare-spec/1".into(),
        manifest,
        record_root: record_root.clone(),
        worktree_root,
        repos,
        worktree_dirs,
        shared_paths,
    };
    let contents = json_bytes(&spec)?;
    let (plan, batch) = Plan::build(spec, &record_root.join(&id))?;
    let integration_scope = json!(IntegrationScope::resolve(&batch));
    if input.interactive {
        for line in crate::batch::scope::summary(&integration_scope) {
            eprintln!("{line}");
        }
        for item in &batch.items {
            eprintln!(
                "{} {} · {} · {} · owner {} · checks {} · dependencies {}",
                item.id,
                item.title,
                item.repo,
                item.branch,
                item.owner.as_deref().unwrap_or("unassigned"),
                item.required_checks.join(", "),
                item.dependencies
                    .iter()
                    .map(|dep| format!("{} at {} needs {}", dep.item, dep.at, dep.requires))
                    .collect::<Vec<_>>()
                    .join(", "),
            );
        }
        if !matches!(
            input
                .prompt(&format!("Write {}? [y/N]", out.display()))?
                .as_str(),
            "y" | "Y" | "yes" | "YES"
        ) {
            return Err(invalid("specification was declined"));
        }
    }
    files::check_spelling(&out)?;
    if files::bytes(&out)?.is_some() {
        return Err(invalid(format!(
            "specification already exists: {}",
            out.display()
        )));
    }
    files::publish(&out, &contents, None)?;
    let groups: BTreeSet<_> = plan
        .worktrees
        .iter()
        .map(|action| &action.resource.group)
        .collect();
    Ok(json!({
        "schema": "ifg.collab.batch-init/1", "observed_at": observed_at(),
        "batch_id": id, "revision": batch.revision, "spec": out,
        "items": batch.items.len(), "worktrees": plan.worktrees.len(), "groups": groups,
        "integration_scope": integration_scope, "writes_performed": true,
    }))
}

fn assignment<'a>(value: &'a str, option: &str) -> Result<(&'a str, &'a str), AppError> {
    value
        .split_once('=')
        .filter(|(key, value)| {
            !key.is_empty() && !value.trim().is_empty() && !value.chars().any(char::is_control)
        })
        .ok_or_else(|| invalid(format!("{option} expects a nonempty KEY=VALUE")))
}

fn grouped(values: &[String], option: &str) -> Result<BTreeMap<String, Vec<String>>, AppError> {
    let mut entries = BTreeMap::<String, Vec<String>>::new();
    for value in values {
        let (key, value) = assignment(value, option)?;
        let list = entries.entry(key.to_owned()).or_default();
        if list.iter().any(|entry| entry == value) {
            return Err(invalid(format!("duplicate {option} entry for {key}")));
        }
        list.push(value.to_owned());
    }
    Ok(entries)
}

fn customize(manifest: &mut Value, args: &InitArgs) -> Result<(), AppError> {
    if args.import.is_some() {
        return Ok(());
    }
    let mut titles = assignments(&args.item_title, "--item-title")?;
    let mut paths = grouped(&args.item_path, "--item-path")?;
    let mut tests = grouped(&args.item_test, "--item-test")?;
    let mut policies = BTreeMap::new();
    let mut docs_required = false;
    for item in manifest["items"].as_array_mut().expect("example items") {
        let id = item["id"].as_str().expect("example item id").to_owned();
        if let Some(title) = titles.remove(&id) {
            item["title"] = json!(title);
        }
        if let Some(paths) = paths.remove(&id) {
            item["paths"] = json!(paths);
        }
        if let Some(names) = tests.remove(&id) {
            let mut checks = Vec::new();
            for name in names {
                let (package, target) = name
                    .split_once(':')
                    .filter(|pair| crate::batch::targets::TESTS.contains(pair))
                    .ok_or_else(|| {
                        invalid(format!(
                            "--item-test for {id} requires a supported PACKAGE:TARGET selection"
                        ))
                    })?;
                let check = format!("test-{package}-{target}");
                policies.entry(check.clone()).or_insert(json!({
                    "id": check, "kind": "test", "accepts": ["local_review"], "expected": {"selection": name},
                }));
                checks.push(check);
            }
            item["required_checks"] = json!(checks);
        } else {
            if item["paths"]
                .as_array()
                .expect("example scope")
                .iter()
                .any(|path| {
                    !path
                        .as_str()
                        .is_some_and(|path| path.ends_with(".md") || path.ends_with(".markdown"))
                })
            {
                return Err(invalid(format!(
                    "non-documentation scope for {id} requires --item-test"
                )));
            }
            docs_required = true;
        }
    }
    if let Some(id) = titles.keys().chain(paths.keys()).chain(tests.keys()).next() {
        return Err(invalid(format!("unknown sample item {id}")));
    }
    let checks = manifest["checks"].as_array_mut().expect("example checks");
    if !docs_required {
        checks.clear();
    }
    checks.extend(policies.into_values());
    Ok(())
}

fn assignments(values: &[String], option: &str) -> Result<BTreeMap<String, String>, AppError> {
    let mut pairs = BTreeMap::new();
    for value in values {
        let (key, value) = assignment(value, option)?;
        if pairs.insert(key.to_owned(), value.to_owned()).is_some() {
            return Err(invalid(format!("duplicate {option} for {key}")));
        }
    }
    Ok(pairs)
}

fn git_identity(url: &str) -> Result<String, AppError> {
    let malformed =
        || invalid("remote must be an absolute path, file URL, or a Git owner/repository URL");
    let local = Path::new(url);
    if local.is_absolute() {
        return Ok(files::resolved(local)?.to_string_lossy().into());
    }
    let (host, path) = if url.contains("://") {
        let remote = url::Url::parse(url).map_err(|_| malformed())?;
        if remote.scheme() == "file" {
            let path = remote.to_file_path().map_err(|_| malformed())?;
            return Ok(files::resolved(&path)?.to_string_lossy().into());
        }
        let mut host = remote
            .host_str()
            .ok_or_else(malformed)?
            .to_ascii_lowercase();
        if let Some(port) = remote.port() {
            host.push_str(&format!(":{port}"));
        }
        (host, remote.path().trim_matches('/').to_owned())
    } else {
        let (authority, path) = if let Some((authority, path)) = url.split_once("]:") {
            (&url[..authority.len() + 1], path)
        } else {
            url.split_once(':').ok_or_else(malformed)?
        };
        (
            authority
                .rsplit('@')
                .next()
                .ok_or_else(malformed)?
                .to_ascii_lowercase(),
            path.trim_matches('/').to_owned(),
        )
    };
    Ok(format!(
        "{host}/{}",
        path.strip_suffix(".git").unwrap_or(&path)
    ))
}

fn example<'a>(
    preset: Preset,
    id: &str,
    repos: Vec<Value>,
    owners: &BTreeMap<String, String>,
    alias: impl Fn(&'static str) -> &'a str,
) -> Value {
    let (title, layout, dual) = match preset {
        Preset::SingleRepo => (
            "Single-repository documentation example",
            &[
                ("A1", "A", "cli", "Document the primary workflow"),
                ("B1", "B", "cli", "Document the command usage"),
                ("C1", "C", "cli", "Document verification"),
            ][..],
            false,
        ),
        Preset::ServerOnly => (
            "Server-repository documentation example",
            &[
                ("A1", "A", "srv", "Document the server workflow"),
                ("B1", "B", "srv", "Document server verification"),
                ("C1", "C", "srv", "Document server recovery"),
            ][..],
            false,
        ),
        Preset::DualRepo => (
            "Server-first, two-repository documentation example",
            &[
                ("A1", "A", "srv", "Document the server workflow"),
                ("B1", "B", "cli", "Document the client workflow"),
                ("B2", "B", "cli", "Document the server-to-client handoff"),
                ("C1", "C", "cli", "Document the client verification"),
                ("C2", "C", "cli", "Document recovery"),
            ][..],
            true,
        ),
    };
    let items: Vec<_> = layout
        .iter()
        .map(|(item, group, repo, title)| {
            let mut entry = json!({
                "id": item, "group": group, "repo": alias(repo), "title": title,
                "branch": format!("collab/{id}/{}", group.to_ascii_lowercase()),
                "delivery": "local", "required": true, "required_checks": [DOCS_CHECK],
                "paths": [format!("docs/group-{}.md", item.to_ascii_lowercase())],
                "dependencies": [],
            });
            if let Some(owner) = owners.get(*group) {
                entry["owner"] = json!(owner);
            }
            if dual && *item == "B2" {
                entry["dependencies"] =
                    json!([{"item": "A1", "at": "combine", "requires": "handoff"}]);
            }
            entry
        })
        .collect();
    json!({
        "schema": "ifg.collab.batch/1", "batch_id": id, "revision": 1, "title": title,
        "repos": repos, "items": items,
        "checks": [{"id": DOCS_CHECK, "kind": "docs", "accepts": ["local_review"], "expected": {"selection": DOCS_CHECK}}],
    })
}

struct Input {
    interactive: bool,
}

impl Input {
    fn prompt(&self, label: &str) -> Result<String, AppError> {
        eprint!("{label}: ");
        io::stderr()
            .flush()
            .map_err(|error| AppError::Io(error.to_string()))?;
        let mut line = String::new();
        io::stdin()
            .read_line(&mut line)
            .map_err(|error| AppError::Io(error.to_string()))?;
        Ok(line.trim().to_owned())
    }

    fn required(
        &self,
        value: Option<String>,
        option: &str,
        label: &str,
    ) -> Result<String, AppError> {
        let value = match value {
            Some(value) => value,
            None if self.interactive => self.prompt(label)?,
            None => {
                return Err(invalid(format!(
                    "{option} is required without interactive input"
                )))
            }
        };
        if value.trim().is_empty() {
            return Err(invalid(format!("{option} must not be empty")));
        }
        Ok(value)
    }

    fn path(&self, value: Option<&Path>, option: &str, label: &str) -> Result<PathBuf, AppError> {
        match value {
            Some(value) => Ok(value.to_owned()),
            None => self.required(None, option, label).map(PathBuf::from),
        }
    }
}
