//! `ifg skill …`: search, inspect, install, update, remove and publish skills
//! through the IronForge skill registry.
//!
//! A skill is a content bundle (`SKILL.md` plus supporting files). It is
//! always treated as data: ifg never executes a skill, never runs an install
//! script and never follows instructions found in a repository description,
//! manifest, preview text or archive.
//!
//! Trust and installation boundary: skills live under their own controlled
//! root (`<config>/skills`, or `--dir DIR`), separate from extension programs
//! under `<config>/extensions/`. ifg never writes to Codex, Claude or another
//! agent's global skill directory. Every install is verified against the
//! resolved version, the server-built manifest and the archive digest headers,
//! unpacked in an isolated staging directory and swapped into place with a
//! rename, so a failed install or update leaves the previous version intact.
//! Removal only touches directories recorded in ifg's own registry.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ifg_client::SkillDiscoveryQuery;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::cli::{Cli, SkillCommand};
use crate::context::{self, RepoContext};
use crate::error::AppError;
use crate::output;

/// Limits mirrored from the server's bundle format. A client that accepts
/// more than the server would let an archive exhaust local resources.
const MAX_SKILL_FILES: usize = 200;
const MAX_SKILL_UNPACKED: u64 = 20 * 1024 * 1024;
const MAX_SKILL_ARCHIVE: usize = 5 * 1024 * 1024;
const MAX_SKILL_MD: usize = 256 * 1024;
const MAX_SKILL_PATH: usize = 255;
/// Upper bound on the decompressed tar stream (payload plus header overhead).
const TAR_STREAM_LIMIT: u64 = MAX_SKILL_UNPACKED + (MAX_SKILL_FILES as u64) * 2048 + 1024 * 1024;
/// Hidden registry file inside the controlled skill root. Skill names cannot
/// start with a dot, so it can never collide with an installed skill.
const REGISTRY_FILE: &str = ".ifg-skills.json";
const LOCK_FILE: &str = ".ifg-skills.lock";

pub async fn run(command: &SkillCommand, cli: &Cli) -> Result<(), AppError> {
    match command {
        SkillCommand::Search {
            query,
            owner,
            limit,
            cursor,
            dir,
        } => {
            search(
                cli,
                query.as_deref(),
                owner.as_deref(),
                *limit,
                cursor.as_deref(),
                dir.as_deref(),
            )
            .await
        }
        SkillCommand::List { registry, dir, .. } => list(cli, *registry, dir.as_deref()).await,
        SkillCommand::Preview {
            repository,
            skill,
            version,
            dir,
        } => preview(cli, repository, skill, version.as_deref(), dir.as_deref()).await,
        SkillCommand::Install {
            repository,
            skill,
            version,
            constraint,
            dir,
            force,
        } => {
            install(
                cli,
                repository,
                skill,
                version.as_deref(),
                constraint.as_deref(),
                dir.as_deref(),
                *force,
            )
            .await
        }
        SkillCommand::Update {
            names,
            all,
            version,
            constraint,
            dry_run,
            dir,
        } => {
            update(
                cli,
                names,
                *all,
                version.as_deref(),
                constraint.as_deref(),
                *dry_run,
                dir.as_deref(),
            )
            .await
        }
        SkillCommand::Remove { name, dir, yes } => remove(cli, name, dir.as_deref(), *yes),
        SkillCommand::Publish {
            repository,
            path,
            git_ref,
            version,
        } => {
            publish(
                cli,
                repository.as_deref(),
                path,
                git_ref,
                version.as_deref(),
            )
            .await
        }
    }
}

// ── Names, versions, digests ────────────────────────────────────────────────

/// A valid skill name: 1-64 chars of `a-z`, `0-9` and `-`, not starting or
/// ending with `-` and without `--`, matching the registry's rules.
fn valid_skill_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
}

/// A canonical semantic version without build metadata: `X.Y.Z` with an
/// optional `-prerelease`.
fn valid_version(version: &str) -> bool {
    if version.is_empty() || version.len() > 128 || version.contains('+') {
        return false;
    }
    let (core, prerelease) = match version.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (version, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3 {
        return false;
    }
    for part in parts {
        if part.is_empty()
            || !part.bytes().all(|byte| byte.is_ascii_digit())
            || (part.len() > 1 && part.starts_with('0'))
        {
            return false;
        }
    }
    if let Some(pre) = prerelease {
        if pre.is_empty() {
            return false;
        }
        for id in pre.split('.') {
            if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                return false;
            }
            if id.len() > 1 && id.starts_with('0') && id.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
        }
    }
    true
}

/// `sha256:<64 hex>` in lowercase.
fn parse_sha256_digest(raw: &str) -> Option<String> {
    let hex = raw.trim().strip_prefix("sha256:")?;
    if hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Some(format!("sha256:{}", hex.to_ascii_lowercase()))
    } else {
        None
    }
}

/// 64 hex characters, with an optional `sha256:` prefix, in lowercase.
fn parse_hex_digest(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix("sha256:").unwrap_or(trimmed);
    if hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Some(hex.to_ascii_lowercase())
    } else {
        None
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn validate_constraint(constraint: &str) -> Result<(), AppError> {
    let trimmed = constraint.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 200 || trimmed.chars().any(char::is_control)
    {
        return Err(AppError::Usage(
            "--constraint must be a non-empty semantic-version requirement".into(),
        ));
    }
    Ok(())
}

/// Split `NAME[@VERSION]` and reconcile it with `--version`.
fn parse_skill_spec(
    spec: &str,
    version_flag: Option<&str>,
) -> Result<(String, Option<String>), AppError> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err(AppError::Usage("a skill name is required".into()));
    }
    let (name, at_version) = match trimmed.split_once('@') {
        Some((name, rest)) => {
            if rest.is_empty() || rest.contains('@') {
                return Err(AppError::Usage(format!(
                    "invalid skill '{spec}': use NAME or NAME@VERSION"
                )));
            }
            (name, Some(rest.to_string()))
        }
        None => (trimmed, None),
    };
    if !valid_skill_name(name) {
        return Err(AppError::Usage(format!(
            "invalid skill name '{name}': use 1-64 characters of a-z, 0-9 and '-', not starting or ending with '-' and without '--'"
        )));
    }
    if let Some(flag) = version_flag {
        if !valid_version(flag) {
            return Err(AppError::Usage(format!(
                "invalid version '{flag}': use a canonical semantic version like 1.2.3"
            )));
        }
    }
    let version = match (at_version, version_flag) {
        (Some(at), Some(flag)) if at != flag => {
            return Err(AppError::Usage(format!(
                "@{at} and --version {flag} disagree"
            )))
        }
        (Some(at), _) => Some(at),
        (None, Some(flag)) => Some(flag.to_string()),
        (None, None) => None,
    };
    if let Some(version) = &version {
        if !valid_version(version) {
            return Err(AppError::Usage(format!(
                "invalid version '{version}': use a canonical semantic version like 1.2.3"
            )));
        }
    }
    Ok((name.to_string(), version))
}

/// Resolve the target repository from a positional value and/or `-R`.
fn resolve_target(
    ctx: &super::CommandContext,
    repository: Option<&str>,
    cli_repo: Option<&str>,
) -> Result<RepoContext, AppError> {
    match (repository, cli_repo) {
        (Some(positional), Some(flag)) => {
            let from_positional = context::resolve_repo(Some(positional), &ctx.host)?;
            let from_flag = context::resolve_repo(Some(flag), &ctx.host)?;
            if from_positional.owner != from_flag.owner || from_positional.name != from_flag.name {
                return Err(AppError::Usage(
                    "the repository was given twice with different values; pass OWNER/REPO positionally or with -R, not both"
                        .into(),
                ));
            }
            Ok(from_positional)
        }
        (Some(positional), None) => context::resolve_repo(Some(positional), &ctx.host),
        (None, Some(flag)) => context::resolve_repo(Some(flag), &ctx.host),
        (None, None) => context::resolve_repo(None, &ctx.host),
    }
}

// ── Error mapping ───────────────────────────────────────────────────────────

fn unavailable(error: ifg_client::Error, what: &str) -> AppError {
    super::map_unavailable(error, "the skill registry API", what)
}

fn search_unavailable(error: ifg_client::Error) -> AppError {
    if error.is_forbidden() {
        return AppError::Auth(format!(
            "skill search was refused (HTTP 403): a repository-restricted token cannot use the cross-repository registry; use `ifg skill list --registry -R OWNER/REPO`; server said: {error}"
        ));
    }
    super::map_unavailable(
        error,
        "the skill registry API (GET /skills)",
        "skill search",
    )
}

// ── Controlled skill root, registry and lock ────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
struct InstallRecord {
    owner: String,
    repo: String,
    skill: String,
    version: String,
    content_digest: String,
    archive_digest: String,
    commit: String,
    #[serde(default)]
    git_ref: String,
    #[serde(default)]
    source_path: String,
    #[serde(default)]
    installed_at: u64,
}

fn default_schema() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Registry {
    #[serde(default = "default_schema")]
    schema: u32,
    #[serde(default)]
    skills: BTreeMap<String, InstallRecord>,
}

impl Default for Registry {
    fn default() -> Self {
        Registry {
            schema: 1,
            skills: BTreeMap::new(),
        }
    }
}

/// The configured root, without creating it: `--dir`, else
/// `<config>/skills`. It is ifg-owned and separate from agent directories.
fn configured_root(dir: Option<&Path>) -> Result<PathBuf, AppError> {
    match dir {
        Some(dir) => Ok(dir.to_path_buf()),
        None => {
            let config = crate::config::config_dir().ok_or_else(|| {
                AppError::Io(if cfg!(windows) {
                    "neither XDG_CONFIG_HOME nor APPDATA is set".into()
                } else {
                    "neither XDG_CONFIG_HOME nor HOME is set".into()
                })
            })?;
            Ok(config.join("skills"))
        }
    }
}

/// Create (when needed) and canonicalize the controlled installation root.
fn writable_root(dir: Option<&Path>) -> Result<PathBuf, AppError> {
    let root = configured_root(dir)?;
    fs::create_dir_all(&root)
        .map_err(|error| AppError::Io(format!("could not create {}: {error}", root.display())))?;
    let canonical = root
        .canonicalize()
        .map_err(|error| AppError::Io(format!("could not resolve {}: {error}", root.display())))?;
    if !canonical.is_dir() {
        return Err(AppError::Other(format!(
            "{} is not a directory",
            canonical.display()
        )));
    }
    Ok(canonical)
}

/// Canonical root for read-only commands; `None` when it does not exist yet.
fn read_root(dir: Option<&Path>) -> Result<Option<PathBuf>, AppError> {
    let root = configured_root(dir)?;
    match fs::canonicalize(&root) {
        Ok(canonical) if canonical.is_dir() => Ok(Some(canonical)),
        Ok(_) => Err(AppError::Other(format!(
            "{} is not a directory",
            root.display()
        ))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(AppError::Io(format!(
            "could not resolve {}: {error}",
            root.display()
        ))),
    }
}

fn load_registry(root: &Path) -> Result<Registry, AppError> {
    let path = root.join(REGISTRY_FILE);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Registry::default())
        }
        Err(error) => {
            return Err(AppError::Io(format!(
                "could not read {}: {error}",
                path.display()
            )))
        }
    };
    let registry: Registry = serde_json::from_str(&text).map_err(|error| {
        AppError::Other(format!(
            "skill registry {} is not valid JSON: {error}; repair or remove it before retrying",
            path.display()
        ))
    })?;
    if registry.schema != 1 {
        return Err(AppError::Other(format!(
            "skill registry {} has unsupported schema {}",
            path.display(),
            registry.schema
        )));
    }
    Ok(registry)
}

fn save_registry(root: &Path, registry: &Registry) -> Result<(), AppError> {
    let text = serde_json::to_string_pretty(registry).map_err(|error| {
        AppError::Other(format!("could not encode the skill registry: {error}"))
    })?;
    let tmp = root.join(format!(".ifg-skills-{}.tmp", unique()));
    {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        let mut file = options
            .open(&tmp)
            .map_err(|error| AppError::Io(format!("could not write {}: {error}", tmp.display())))?;
        file.write_all(text.as_bytes())
            .map_err(|error| AppError::Io(format!("could not write {}: {error}", tmp.display())))?;
    }
    let target = root.join(REGISTRY_FILE);
    if let Err(error) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(AppError::Io(format!(
            "could not update {}: {error}",
            target.display()
        )));
    }
    Ok(())
}

fn lock_root(root: &Path) -> Result<fs::File, AppError> {
    let path = root.join(LOCK_FILE);
    let file = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .map_err(|error| AppError::Io(format!("could not open {}: {error}", path.display())))?;
    file.lock()
        .map_err(|error| AppError::Io(format!("could not lock {}: {error}", path.display())))?;
    Ok(file)
}

fn unique() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    format!(
        "{}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed),
        nanos
    )
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// Whether an installed record's directory is present and a plain directory.
fn record_problem(root: &Path, name: &str) -> Option<String> {
    let path = root.join(name);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Some("installed path is a symlink; refusing to use it".into())
        }
        Ok(meta) if !meta.is_dir() => Some("installed path is not a directory".into()),
        Ok(_) => None,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Some("installed directory is missing".into())
        }
        Err(error) => Some(format!(
            "could not inspect the installed directory: {error}"
        )),
    }
}

fn installed_view(root: Option<&Path>, registry: &Registry, name: &str) -> Value {
    match registry.skills.get(name) {
        Some(record) => {
            let problem = root.and_then(|root| record_problem(root, name));
            json!({
                "version": record.version,
                "content_digest": record.content_digest,
                "path": root
                    .map(|root| root.join(name).display().to_string())
                    .unwrap_or_default(),
                "error": problem,
            })
        }
        None => Value::Null,
    }
}

// ── Archive validation and atomic placement ─────────────────────────────────

struct ArchiveFile {
    path: String,
    executable: bool,
    data: Vec<u8>,
}

struct ManifestFile {
    path: String,
    size: u64,
    sha256: String,
    executable: bool,
}

struct VerifiedManifest {
    name: String,
    version: String,
    content_digest: String,
    archive_digest: String,
    commit: String,
    git_ref: String,
    source_path: String,
    files: Vec<ManifestFile>,
}

struct ResolvedInfo {
    version: String,
    content_digest: String,
    archive_digest: String,
    commit: String,
}

struct PreparedSkill {
    name: String,
    version: String,
    content_digest: String,
    archive_digest: String,
    commit: String,
    git_ref: String,
    source_path: String,
    files: Vec<ArchiveFile>,
}

fn reject_path(path: &str, why: &str) -> AppError {
    AppError::Other(format!("refusing unsafe path {path:?}: {why}"))
}

fn is_windows_device_name(segment: &str) -> bool {
    let base = segment
        .split('.')
        .next()
        .unwrap_or(segment)
        .trim_end_matches([' ', '.'])
        .to_ascii_uppercase();
    if matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    base.len() == 4
        && (base.starts_with("COM") || base.starts_with("LPT"))
        && base.as_bytes()[3].is_ascii_digit()
        && base.as_bytes()[3] != b'0'
}

/// Validate one relative bundle path before it can reach the filesystem.
fn validate_archive_path(path: &str) -> Result<(), AppError> {
    if path.is_empty() {
        return Err(reject_path(path, "empty"));
    }
    if path.len() > MAX_SKILL_PATH {
        return Err(reject_path(path, "longer than 255 bytes"));
    }
    if path.starts_with('/') {
        return Err(reject_path(path, "absolute"));
    }
    if path.contains('\\') {
        return Err(reject_path(path, "contains a backslash"));
    }
    if path.chars().any(char::is_control) {
        return Err(reject_path(path, "contains a control character"));
    }
    for segment in path.split('/') {
        match segment {
            "" => return Err(reject_path(path, "empty segment")),
            "." | ".." => return Err(reject_path(path, "'.' or '..' segment")),
            ".git" => return Err(reject_path(path, "'.git' segment")),
            _ => {}
        }
        if segment.contains(':') {
            return Err(reject_path(path, "contains ':'"));
        }
        if segment.ends_with('.') || segment.ends_with(' ') {
            return Err(reject_path(path, "segment ends with a dot or space"));
        }
        if is_windows_device_name(segment) {
            return Err(reject_path(path, "reserved device name"));
        }
    }
    Ok(())
}

fn parse_resolved(
    value: &Value,
    skill: &str,
    expected_version: Option<&str>,
) -> Result<ResolvedInfo, AppError> {
    let name = value["name"].as_str().unwrap_or_default();
    if name != skill {
        return Err(AppError::Other(format!(
            "resolve returned skill {name:?}, expected {skill:?}"
        )));
    }
    let version = value["version"].as_str().unwrap_or_default().to_string();
    if !valid_version(&version) {
        return Err(AppError::Other(format!(
            "resolve returned a non-semantic version {version:?}"
        )));
    }
    if let Some(expected) = expected_version {
        if version != expected {
            return Err(AppError::Other(format!(
                "resolve chose version {version}, expected {expected}"
            )));
        }
    }
    if value["yanked"].as_bool() == Some(true) {
        return Err(AppError::Other(format!(
            "skill {name} {version} is yanked; refusing to use it"
        )));
    }
    let content_digest = value["content_digest"]
        .as_str()
        .and_then(parse_sha256_digest)
        .ok_or_else(|| AppError::Other("resolve response has no valid content_digest".into()))?;
    let archive_digest = value["archive_digest"]
        .as_str()
        .and_then(parse_sha256_digest)
        .ok_or_else(|| AppError::Other("resolve response has no valid archive_digest".into()))?;
    let commit = value["commit"]
        .as_str()
        .filter(|commit| !commit.is_empty())
        .ok_or_else(|| AppError::Other("resolve response has no source commit".into()))?
        .to_string();
    Ok(ResolvedInfo {
        version,
        content_digest,
        archive_digest,
        commit,
    })
}

fn parse_manifest(
    value: &Value,
    skill: &str,
    resolved: &ResolvedInfo,
) -> Result<VerifiedManifest, AppError> {
    let name = value["name"].as_str().unwrap_or_default();
    if name != skill || !valid_skill_name(name) {
        return Err(AppError::Other(format!(
            "manifest names skill {name:?}, expected {skill:?}"
        )));
    }
    let version = value["version"].as_str().unwrap_or_default();
    if version != resolved.version {
        return Err(AppError::Other(format!(
            "manifest is for version {version:?}, expected {:?}",
            resolved.version
        )));
    }
    if value["yanked"].as_bool() == Some(true) {
        return Err(AppError::Other(format!(
            "skill {name} {version} is yanked; refusing to install it"
        )));
    }
    if value["source_verified"].as_bool() != Some(true)
        || value["source"]["built_by"].as_str() != Some("server")
    {
        return Err(AppError::Other(format!(
            "skill {name} {version} is not verified as built by the server from a commit; refusing to install it"
        )));
    }
    if let Some(frontmatter_name) = value["frontmatter"]["name"].as_str() {
        if frontmatter_name != name {
            return Err(AppError::Other(format!(
                "SKILL.md frontmatter names {frontmatter_name:?} but the manifest names {name:?}"
            )));
        }
    }
    if let Some(declared_version) = value["frontmatter"]["metadata"]["version"].as_str() {
        if declared_version != version {
            return Err(AppError::Other(format!(
                "SKILL.md metadata.version is {declared_version:?} but the manifest is version {version:?}"
            )));
        }
    }
    let content_digest = value["content_digest"]
        .as_str()
        .and_then(parse_sha256_digest)
        .ok_or_else(|| AppError::Other("manifest has no valid content_digest".into()))?;
    let archive_digest = value["archive_digest"]
        .as_str()
        .and_then(parse_sha256_digest)
        .ok_or_else(|| AppError::Other("manifest has no valid archive_digest".into()))?;
    if content_digest != resolved.content_digest || archive_digest != resolved.archive_digest {
        return Err(AppError::Other(format!(
            "manifest digests do not match resolve for {name} {version}"
        )));
    }
    let commit = value["source"]["commit"]
        .as_str()
        .filter(|commit| !commit.is_empty())
        .ok_or_else(|| AppError::Other("manifest has no source commit".into()))?;
    if commit != resolved.commit {
        return Err(AppError::Other(format!(
            "manifest commit {commit} does not match resolve commit {}",
            resolved.commit
        )));
    }
    let git_ref = value["source"]["git_ref"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let source_path = value["source"]["path"]
        .as_str()
        .unwrap_or_default()
        .to_string();

    let entries = value["files"]
        .as_array()
        .ok_or_else(|| AppError::Other("manifest files must be an array".into()))?;
    if entries.is_empty() || entries.len() > MAX_SKILL_FILES {
        return Err(AppError::Other(format!(
            "manifest lists {} files; a skill may hold 1-{MAX_SKILL_FILES} files",
            entries.len()
        )));
    }
    let mut files: Vec<ManifestFile> = Vec::with_capacity(entries.len());
    let mut seen: HashSet<String> = HashSet::new();
    let mut seen_folded: HashSet<String> = HashSet::new();
    let mut total: u64 = 0;
    for entry in entries {
        let path = entry["path"].as_str().unwrap_or_default();
        validate_archive_path(path)?;
        let size = entry["size"]
            .as_u64()
            .ok_or_else(|| AppError::Other(format!("manifest file {path:?} has no size")))?;
        let sha256 = entry["sha256"]
            .as_str()
            .and_then(|raw| {
                let raw = raw.trim();
                (raw.len() == 64 && raw.bytes().all(|byte| byte.is_ascii_hexdigit()))
                    .then(|| raw.to_ascii_lowercase())
            })
            .ok_or_else(|| {
                AppError::Other(format!("manifest file {path:?} has no valid sha256"))
            })?;
        let executable = entry["executable"].as_bool().unwrap_or(false);
        if !seen.insert(path.to_string()) {
            return Err(AppError::Other(format!(
                "manifest lists duplicate path {path:?}"
            )));
        }
        if !seen_folded.insert(path.to_lowercase()) {
            return Err(AppError::Other(format!(
                "manifest path {path:?} differs from another only by case"
            )));
        }
        total = total.saturating_add(size);
        if total > MAX_SKILL_UNPACKED {
            return Err(AppError::Other(format!(
                "manifest files exceed {MAX_SKILL_UNPACKED} bytes"
            )));
        }
        if path == "SKILL.md" && size > MAX_SKILL_MD as u64 {
            return Err(AppError::Other(format!(
                "SKILL.md is larger than {MAX_SKILL_MD} bytes"
            )));
        }
        files.push(ManifestFile {
            path: path.to_string(),
            size,
            sha256,
            executable,
        });
    }
    if !seen.contains("SKILL.md") {
        return Err(AppError::Other(
            "manifest has no SKILL.md at the bundle root".into(),
        ));
    }
    for file in &files {
        let mut end = 0;
        while let Some(index) = file.path[end..].find('/') {
            end += index;
            if seen.contains(&file.path[..end]) {
                return Err(AppError::Other(format!(
                    "manifest uses {:?} both as a file and as a directory",
                    &file.path[..end]
                )));
            }
            end += 1;
        }
    }
    Ok(VerifiedManifest {
        name: name.to_string(),
        version: version.to_string(),
        content_digest,
        archive_digest,
        commit: commit.to_string(),
        git_ref,
        source_path,
        files,
    })
}

/// Verify the archive headers, both digests, every tar entry and the manifest
/// file list, returning the files to write. Nothing touches the filesystem.
fn verify_and_unpack(
    archive: &ifg_client::SkillArchive,
    manifest: &VerifiedManifest,
) -> Result<Vec<ArchiveFile>, AppError> {
    if archive.bytes.len() > MAX_SKILL_ARCHIVE {
        return Err(AppError::Other(format!(
            "skill archive is larger than {MAX_SKILL_ARCHIVE} bytes; refusing to install it"
        )));
    }
    let header_checksum = archive
        .checksum_sha256
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AppError::Other(
                "skill archive has no x-checksum-sha256 header, so its bytes cannot be verified; refusing to install it".into(),
            )
        })?;
    let header_checksum = parse_hex_digest(header_checksum).ok_or_else(|| {
        AppError::Other("skill archive has an invalid x-checksum-sha256 header".into())
    })?;
    let expected_archive_hex = manifest
        .archive_digest
        .strip_prefix("sha256:")
        .expect("manifest digests are normalised");
    if header_checksum != expected_archive_hex {
        return Err(AppError::Other(format!(
            "skill archive digest header {header_checksum} does not match the recorded archive digest {expected_archive_hex}"
        )));
    }
    let actual_archive = sha256_hex(&archive.bytes);
    if actual_archive != header_checksum {
        return Err(AppError::Other(format!(
            "SHA-256 mismatch for the skill archive: expected {header_checksum}, got {actual_archive}; nothing was installed"
        )));
    }
    let header_content = archive
        .content_digest
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AppError::Other(
                "skill archive has no x-content-digest header, so its content cannot be verified; refusing to install it".into(),
            )
        })?;
    let header_content = parse_sha256_digest(header_content).ok_or_else(|| {
        AppError::Other("skill archive has an invalid x-content-digest header".into())
    })?;
    if header_content != manifest.content_digest {
        return Err(AppError::Other(format!(
            "skill archive content digest {header_content} does not match the manifest digest {}",
            manifest.content_digest
        )));
    }

    let mut tar_bytes = Vec::new();
    flate2::read::GzDecoder::new(archive.bytes.as_slice())
        .take(TAR_STREAM_LIMIT + 1)
        .read_to_end(&mut tar_bytes)
        .map_err(|error| {
            AppError::Other(format!("skill archive is not a valid gzip stream: {error}"))
        })?;
    if tar_bytes.len() as u64 > TAR_STREAM_LIMIT {
        return Err(AppError::Other(
            "skill archive decompresses beyond the size limit".into(),
        ));
    }
    let actual_content = format!("sha256:{}", sha256_hex(&tar_bytes));
    if actual_content != manifest.content_digest {
        return Err(AppError::Other(format!(
            "SHA-256 mismatch for the unpacked skill content: expected {}, got {actual_content}; nothing was installed",
            manifest.content_digest
        )));
    }

    let bad_tar =
        |error: std::io::Error| AppError::Other(format!("corrupt skill archive: {error}"));
    let mut files: Vec<ArchiveFile> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut seen_folded: HashSet<String> = HashSet::new();
    let mut total: u64 = 0;
    let mut tar = tar::Archive::new(tar_bytes.as_slice());
    for entry in tar.entries().map_err(bad_tar)? {
        let mut entry = entry.map_err(bad_tar)?;
        let kind = entry.header().entry_type();
        let raw_path = entry
            .path()
            .map_err(bad_tar)?
            .to_str()
            .map(str::to_string)
            .ok_or_else(|| AppError::Other("skill archive has a non-UTF-8 entry path".into()))?;
        if kind.is_dir() {
            let trimmed = raw_path.trim_end_matches('/');
            validate_archive_path(trimmed)?;
            continue;
        }
        if !kind.is_file() {
            return Err(AppError::Other(format!(
                "refusing archive entry {raw_path:?}: only regular files are allowed (links and devices are refused)"
            )));
        }
        validate_archive_path(&raw_path)?;
        if files.len() >= MAX_SKILL_FILES {
            return Err(AppError::Other(format!(
                "skill archive holds more than {MAX_SKILL_FILES} files"
            )));
        }
        if !seen.insert(raw_path.clone()) {
            return Err(AppError::Other(format!(
                "skill archive contains duplicate entry {raw_path:?}"
            )));
        }
        if !seen_folded.insert(raw_path.to_lowercase()) {
            return Err(AppError::Other(format!(
                "skill archive path {raw_path:?} differs from another only by case"
            )));
        }
        let size = entry.size();
        total = total.saturating_add(size);
        if total > MAX_SKILL_UNPACKED {
            return Err(AppError::Other(format!(
                "skill archive unpacks to more than {MAX_SKILL_UNPACKED} bytes"
            )));
        }
        if size > usize::MAX as u64 {
            return Err(AppError::Other("skill archive entry is too large".into()));
        }
        let mode = entry.header().mode().unwrap_or(0o644);
        let mut data = Vec::with_capacity(size as usize);
        entry.read_to_end(&mut data).map_err(bad_tar)?;
        if data.len() as u64 != size {
            return Err(AppError::Other(format!(
                "skill archive entry {raw_path:?} is truncated"
            )));
        }
        files.push(ArchiveFile {
            path: raw_path,
            executable: mode & 0o111 != 0,
            data,
        });
    }
    // A path may not be both a file and a directory.
    let file_paths: HashSet<&str> = files.iter().map(|file| file.path.as_str()).collect();
    for file in &files {
        let mut end = 0;
        while let Some(index) = file.path[end..].find('/') {
            end += index;
            if file_paths.contains(&file.path[..end]) {
                return Err(AppError::Other(format!(
                    "skill archive uses {:?} both as a file and as a directory",
                    &file.path[..end]
                )));
            }
            end += 1;
        }
    }
    if !file_paths.contains("SKILL.md") {
        return Err(AppError::Other(
            "skill archive has no SKILL.md at the bundle root".into(),
        ));
    }
    // The archive must contain exactly the files the manifest lists, byte for
    // byte (size, SHA-256 and executable bit).
    if files.len() != manifest.files.len() {
        return Err(AppError::Other(format!(
            "skill archive holds {} files but the manifest lists {}",
            files.len(),
            manifest.files.len()
        )));
    }
    let by_path: BTreeMap<&str, &ArchiveFile> = files
        .iter()
        .map(|file| (file.path.as_str(), file))
        .collect();
    for expected in &manifest.files {
        let Some(actual) = by_path.get(expected.path.as_str()) else {
            return Err(AppError::Other(format!(
                "skill archive is missing manifest file {:?}",
                expected.path
            )));
        };
        if actual.data.len() as u64 != expected.size {
            return Err(AppError::Other(format!(
                "skill archive file {:?} has size {}, manifest says {}",
                expected.path,
                actual.data.len(),
                expected.size
            )));
        }
        if sha256_hex(&actual.data) != expected.sha256 {
            return Err(AppError::Other(format!(
                "skill archive file {:?} does not match its manifest SHA-256",
                expected.path
            )));
        }
        if actual.executable != expected.executable {
            return Err(AppError::Other(format!(
                "skill archive file {:?} executable bit does not match the manifest",
                expected.path
            )));
        }
        if expected.path == "SKILL.md" {
            if actual.data.len() > MAX_SKILL_MD {
                return Err(AppError::Other(format!(
                    "SKILL.md is larger than {MAX_SKILL_MD} bytes"
                )));
            }
            std::str::from_utf8(&actual.data)
                .map_err(|_| AppError::Other("SKILL.md is not valid UTF-8".into()))?;
        }
    }
    Ok(files)
}

fn write_skill_files(root: &Path, files: &[ArchiveFile]) -> Result<(), AppError> {
    for file in files {
        validate_archive_path(&file.path)?;
        let mut target = root.to_path_buf();
        for segment in file.path.split('/') {
            target.push(segment);
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                AppError::Io(format!("could not create {}: {error}", parent.display()))
            })?;
        }
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        let mut handle = options.open(&target).map_err(|error| {
            AppError::Io(format!("could not write {}: {error}", target.display()))
        })?;
        handle.write_all(&file.data).map_err(|error| {
            AppError::Io(format!("could not write {}: {error}", target.display()))
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if file.executable { 0o755 } else { 0o644 };
            fs::set_permissions(&target, fs::Permissions::from_mode(mode)).map_err(|error| {
                AppError::Io(format!(
                    "could not set permissions on {}: {error}",
                    target.display()
                ))
            })?;
        }
    }
    Ok(())
}

/// Swap a verified, staged skill into `root/<name>` under the lock. The caller
/// must have loaded `registry` under the same lock; `place_skill` re-checks
/// that an existing target is a registered plain directory and rewrites the
/// registry atomically, restoring the previous version if any step fails.
fn place_skill(
    root: &Path,
    registry: &mut Registry,
    files: &[ArchiveFile],
    entry: &InstallRecord,
) -> Result<PathBuf, AppError> {
    let name = entry.skill.as_str();
    let target = root.join(name);
    let existed = match fs::symlink_metadata(&target) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(AppError::Other(format!(
                    "refusing to install {name}: {} exists and is not a plain directory",
                    target.display()
                )));
            }
            if !registry.skills.contains_key(name) {
                return Err(AppError::Other(format!(
                    "refusing to install {name}: {} already exists and was not installed by ifg",
                    target.display()
                )));
            }
            true
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            return Err(AppError::Io(format!(
                "could not inspect {}: {error}",
                target.display()
            )))
        }
    };
    let staging = root.join(format!(".ifg-staging-{name}-{}", unique()));
    fs::create_dir(&staging).map_err(|error| {
        AppError::Io(format!("could not create {}: {error}", staging.display()))
    })?;
    if let Err(error) = write_skill_files(&staging, files) {
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }
    let backup = root.join(format!(".ifg-backup-{name}-{}", unique()));
    if existed {
        if let Err(error) = fs::rename(&target, &backup) {
            let _ = fs::remove_dir_all(&staging);
            return Err(AppError::Io(format!(
                "could not replace the installed skill {name}: {error}"
            )));
        }
    }
    if let Err(error) = fs::rename(&staging, &target) {
        let _ = fs::remove_dir_all(&staging);
        if existed {
            let _ = fs::rename(&backup, &target);
        }
        return Err(AppError::Io(format!(
            "could not install skill {name}: {error}; the previous version was restored"
        )));
    }
    let previous = registry.skills.insert(name.to_string(), entry.clone());
    if let Err(error) = save_registry(root, registry) {
        let _ = fs::remove_dir_all(&target);
        if existed {
            let _ = fs::rename(&backup, &target);
        }
        match previous {
            Some(previous) => {
                registry.skills.insert(name.to_string(), previous);
            }
            None => {
                registry.skills.remove(name);
            }
        }
        return Err(error);
    }
    if existed {
        let _ = fs::remove_dir_all(&backup);
    }
    Ok(target)
}

// ── Registry operations ─────────────────────────────────────────────────────

async fn resolve_for(
    ctx: &super::CommandContext,
    owner: &str,
    repo: &str,
    skill: &str,
    constraint: Option<&str>,
    expected_version: Option<&str>,
) -> Result<ResolvedInfo, AppError> {
    let value = ctx
        .client
        .skills()
        .resolve(owner, repo, skill, constraint)
        .await
        .map_err(|error| unavailable(error, "skill resolve"))?;
    parse_resolved(&value, skill, expected_version)
}

async fn prepare_skill(
    ctx: &super::CommandContext,
    owner: &str,
    repo: &str,
    skill: &str,
    constraint: Option<&str>,
    expected_version: Option<&str>,
) -> Result<PreparedSkill, AppError> {
    let resolved = resolve_for(ctx, owner, repo, skill, constraint, expected_version).await?;
    let manifest_raw = ctx
        .client
        .skills()
        .manifest(owner, repo, skill, &resolved.version)
        .await
        .map_err(|error| unavailable(error, "skill manifest"))?;
    let manifest = parse_manifest(&manifest_raw, skill, &resolved)?;
    let archive = ctx
        .client
        .skills()
        .archive(owner, repo, skill, &resolved.version)
        .await
        .map_err(|error| unavailable(error, "skill archive"))?;
    let files = verify_and_unpack(&archive, &manifest)?;
    Ok(PreparedSkill {
        name: manifest.name,
        version: manifest.version,
        content_digest: manifest.content_digest,
        archive_digest: manifest.archive_digest,
        commit: manifest.commit,
        git_ref: manifest.git_ref,
        source_path: manifest.source_path,
        files,
    })
}

fn record_for(owner: &str, repo: &str, prepared: &PreparedSkill) -> InstallRecord {
    InstallRecord {
        owner: owner.to_string(),
        repo: repo.to_string(),
        skill: prepared.name.clone(),
        version: prepared.version.clone(),
        content_digest: prepared.content_digest.clone(),
        archive_digest: prepared.archive_digest.clone(),
        commit: prepared.commit.clone(),
        git_ref: prepared.git_ref.clone(),
        source_path: prepared.source_path.clone(),
        installed_at: now_unix(),
    }
}

// ── search ──────────────────────────────────────────────────────────────────

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

async fn search(
    cli: &Cli,
    query: Option<&str>,
    owner: Option<&str>,
    limit: Option<u64>,
    cursor: Option<&str>,
    dir: Option<&Path>,
) -> Result<(), AppError> {
    let limit = limit.unwrap_or(20);
    if limit == 0 || limit > 100 {
        return Err(AppError::Usage("--limit must be between 1 and 100".into()));
    }
    let ctx = super::bootstrap(cli)?;
    let repo_filter = match cli.repo.as_deref() {
        Some(raw) => Some(context::resolve_repo(Some(raw), &ctx.host)?),
        None => None,
    };
    let owner_filter: Option<String> = match (&repo_filter, owner) {
        (Some(repo), Some(owner)) => {
            if !repo.owner.eq_ignore_ascii_case(owner) {
                return Err(AppError::Usage(format!(
                    "-R targets {}/{}, which is not under --owner {owner}",
                    repo.owner, repo.name
                )));
            }
            Some(repo.owner.clone())
        }
        (Some(repo), None) => Some(repo.owner.clone()),
        (None, Some(owner)) => Some(owner.to_string()),
        (None, None) => None,
    };
    let repo_name_filter = repo_filter.as_ref().map(|repo| repo.name.clone());
    if owner_filter
        .as_deref()
        .is_some_and(|value| value.trim().is_empty())
    {
        return Err(AppError::Usage("--owner must not be empty".into()));
    }
    let root = read_root(dir)?;
    let registry = match &root {
        Some(root) => load_registry(root)?,
        None => Registry::default(),
    };

    let mut entries: Vec<Value> = Vec::new();
    let mut next_cursor: Option<String> = cursor
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let mut warned_filter = false;
    let mut pages = 0u32;
    loop {
        if entries.len() >= limit as usize {
            break;
        }
        let remaining = limit as usize - entries.len();
        let discovery = SkillDiscoveryQuery {
            q: query.map(str::trim).filter(|value| !value.is_empty()),
            owner: owner_filter.as_deref(),
            repo: repo_name_filter.as_deref(),
            limit: Some(remaining.min(100)),
            cursor: next_cursor.as_deref(),
        };
        let page = ctx
            .client
            .skills()
            .discover(&discovery)
            .await
            .map_err(search_unavailable)?;
        let page_entries = page["entries"].as_array().ok_or_else(|| {
            AppError::Other("invalid skill search response: entries must be an array".into())
        })?;
        // A server predating the owner/repo filters ignores unknown query
        // parameters. Never present an unfiltered page as filtered: warn once
        // and filter locally while continuing through the cursor.
        let filters_requested = owner_filter.is_some() || repo_name_filter.is_some();
        if filters_requested {
            let confirmed = page["applied_filters"]
                .as_array()
                .map(|keys| {
                    let keys: Vec<&str> = keys.iter().filter_map(Value::as_str).collect();
                    (owner_filter.is_none() || keys.contains(&"owner"))
                        && (repo_name_filter.is_none() || keys.contains(&"repo"))
                })
                .unwrap_or(false);
            if !confirmed && !warned_filter {
                warned_filter = true;
                eprintln!(
                    "ifg: warning: the server did not confirm the owner/repo filter (it may be older); filtering results locally"
                );
            }
        }
        for entry in page_entries {
            let entry_owner = entry["owner"].as_str().unwrap_or_default();
            let entry_repo = entry["repo"].as_str().unwrap_or_default();
            if let Some(wanted) = &owner_filter {
                if !entry_owner.eq_ignore_ascii_case(wanted) {
                    continue;
                }
            }
            if let Some(wanted) = &repo_name_filter {
                if !entry_repo.eq_ignore_ascii_case(wanted) {
                    continue;
                }
            }
            let mut item = entry.clone();
            let name = entry["name"].as_str().unwrap_or_default();
            item["installed"] = installed_view(root.as_deref(), &registry, name);
            entries.push(item);
            if entries.len() >= limit as usize {
                break;
            }
        }
        let next = page["next_cursor"]
            .as_str()
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        match next {
            Some(next) if Some(&next) != next_cursor.as_ref() => {
                next_cursor = Some(next);
            }
            _ => break,
        }
        pages += 1;
        if pages > 500 {
            return Err(AppError::Other(
                "skill search pagination did not terminate (the server repeated cursors)".into(),
            ));
        }
    }

    if cli.structured() {
        super::show(cli, &Value::Array(entries));
        return Ok(());
    }
    if entries.is_empty() {
        output::line!("No skills found.");
        return Ok(());
    }
    let rows: Vec<Vec<String>> = entries
        .iter()
        .map(|entry| {
            let installed = entry["installed"]["version"]
                .as_str()
                .map(|version| format!("installed {version}"))
                .unwrap_or_else(|| "-".to_string());
            vec![
                installed,
                entry["name"].as_str().unwrap_or("-").to_string(),
                format!(
                    "{}/{}",
                    entry["owner"].as_str().unwrap_or("-"),
                    entry["repo"].as_str().unwrap_or("-")
                ),
                entry["latest_version"].as_str().unwrap_or("-").to_string(),
                truncate(entry["description"].as_str().unwrap_or_default(), 70),
            ]
        })
        .collect();
    output::print_table(
        &["LOCAL", "SKILL", "REPOSITORY", "LATEST", "DESCRIPTION"],
        &rows,
    );
    Ok(())
}

// ── list ────────────────────────────────────────────────────────────────────

async fn list(cli: &Cli, registry_mode: bool, dir: Option<&Path>) -> Result<(), AppError> {
    let root = read_root(dir)?;
    let local_registry = match &root {
        Some(root) => load_registry(root)?,
        None => Registry::default(),
    };
    if registry_mode {
        let ctx = super::bootstrap(cli)?;
        let repo = context::resolve_repo(cli.repo.as_deref(), &ctx.host)?;
        let response = ctx
            .client
            .skills()
            .list_repo(&repo.owner, &repo.name)
            .await
            .map_err(|error| unavailable(error, "skill registry listing"))?;
        let skills = response["skills"].as_array().cloned().ok_or_else(|| {
            AppError::Other("invalid skill listing: skills must be an array".into())
        })?;
        let items: Vec<Value> = skills
            .into_iter()
            .map(|mut summary| {
                let name = summary["name"].as_str().unwrap_or_default();
                summary["installed"] = installed_view(root.as_deref(), &local_registry, name);
                summary["repository"] = Value::String(repo.to_string());
                summary
            })
            .collect();
        if cli.structured() {
            super::show(cli, &Value::Array(items));
            return Ok(());
        }
        if items.is_empty() {
            output::line!("No skills are published in {repo}.");
            return Ok(());
        }
        let rows: Vec<Vec<String>> = items
            .iter()
            .map(|item| {
                let installed = item["installed"]["version"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| "-".to_string());
                vec![
                    item["name"].as_str().unwrap_or("-").to_string(),
                    item["latest_version"].as_str().unwrap_or("-").to_string(),
                    item["version_count"]
                        .as_u64()
                        .map(|count| count.to_string())
                        .unwrap_or_else(|| "-".to_string()),
                    installed,
                    truncate(item["description"].as_str().unwrap_or_default(), 70),
                ]
            })
            .collect();
        output::print_table(
            &["SKILL", "LATEST", "VERSIONS", "LOCAL", "DESCRIPTION"],
            &rows,
        );
        return Ok(());
    }

    let root_display = root
        .as_ref()
        .map(|root| root.display().to_string())
        .unwrap_or_else(|| {
            configured_root(dir)
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        });
    let items: Vec<Value> = local_registry
        .skills
        .iter()
        .map(|(name, record)| {
            let path = root
                .as_ref()
                .map(|root| root.join(name).display().to_string())
                .unwrap_or_default();
            json!({
                "name": name,
                "version": record.version,
                "owner": record.owner,
                "repo": record.repo,
                "source": format!("{}/{}", record.owner, record.repo),
                "content_digest": record.content_digest,
                "archive_digest": record.archive_digest,
                "commit": record.commit,
                "git_ref": record.git_ref,
                "source_path": record.source_path,
                "path": path,
                "installed_at": record.installed_at,
                "error": root.as_ref().and_then(|root| record_problem(root, name)),
            })
        })
        .collect();
    if cli.structured() {
        super::show(cli, &Value::Array(items));
        return Ok(());
    }
    if items.is_empty() {
        output::line!("No skills installed in {root_display}.");
        return Ok(());
    }
    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|item| {
            vec![
                item["name"].as_str().unwrap_or("-").to_string(),
                item["version"].as_str().unwrap_or("-").to_string(),
                item["source"].as_str().unwrap_or("-").to_string(),
                item["content_digest"]
                    .as_str()
                    .unwrap_or("-")
                    .trim_start_matches("sha256:")
                    .chars()
                    .take(12)
                    .collect(),
                item["error"].as_str().unwrap_or_default().to_string(),
            ]
        })
        .collect();
    output::print_table(&["NAME", "VERSION", "SOURCE", "DIGEST", "PROBLEM"], &rows);
    Ok(())
}

// ── preview ─────────────────────────────────────────────────────────────────

async fn preview(
    cli: &Cli,
    repository: &str,
    skill_spec: &str,
    version_flag: Option<&str>,
    dir: Option<&Path>,
) -> Result<(), AppError> {
    let (skill, version) = parse_skill_spec(skill_spec, version_flag)?;
    let ctx = super::bootstrap(cli)?;
    let repo = resolve_target(&ctx, Some(repository), None)?;
    let constraint = version.as_ref().map(|value| format!("={value}"));
    let resolved = resolve_for(
        &ctx,
        &repo.owner,
        &repo.name,
        &skill,
        constraint.as_deref(),
        version.as_deref(),
    )
    .await?;
    let manifest = ctx
        .client
        .skills()
        .manifest(&repo.owner, &repo.name, &skill, &resolved.version)
        .await
        .map_err(|error| unavailable(error, "skill manifest"))?;
    // Validate the manifest's digests/source even though preview installs
    // nothing; a mismatched manifest is reported instead of shown as trusted.
    let _ = parse_manifest(&manifest, &skill, &resolved)?;
    let detail = ctx
        .client
        .skills()
        .get(&repo.owner, &repo.name, &skill)
        .await
        .map_err(|error| unavailable(error, "skill versions"))?;
    if detail["name"].as_str() != Some(skill.as_str()) {
        return Err(AppError::Other(format!(
            "skill detail names {:?}, expected {skill:?}",
            detail["name"].as_str().unwrap_or_default()
        )));
    }
    let versions: Vec<String> = detail["versions"]
        .as_array()
        .ok_or_else(|| {
            AppError::Other("invalid skill detail response: versions must be an array".into())
        })?
        .iter()
        .filter_map(|item| item["version"].as_str().map(str::to_string))
        .collect();
    let content = ctx
        .client
        .skills()
        .content(&repo.owner, &repo.name, &skill, &resolved.version)
        .await
        .map_err(|error| unavailable(error, "SKILL.md preview"))?;
    if content["content"].as_str().is_none() {
        return Err(AppError::Other(
            "invalid SKILL.md response: content must be a string".into(),
        ));
    }
    let content_digest = content["content_digest"].as_str().unwrap_or_default();
    if content_digest != resolved.content_digest {
        return Err(AppError::Other(format!(
            "SKILL.md content digest {content_digest:?} does not match the resolved digest {}",
            resolved.content_digest
        )));
    }
    let root = read_root(dir)?;
    let registry = match &root {
        Some(root) => load_registry(root)?,
        None => Registry::default(),
    };
    let installed = installed_view(root.as_deref(), &registry, &skill);

    if cli.structured() {
        super::show(
            cli,
            &json!({
                "repository": repo.to_string(),
                "owner": repo.owner,
                "repo": repo.name,
                "skill": skill,
                "version": resolved.version,
                "installed": installed,
                "detail": detail,
                "manifest": manifest,
                "skill_md": content,
            }),
        );
        return Ok(());
    }

    let description = manifest["description"].as_str().unwrap_or_default();
    let files: Vec<String> = manifest["files"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item["path"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let source = &manifest["source"];
    output::line!("Skill: {}", output::sanitize(&skill));
    output::line!("Version: {}", output::sanitize(&resolved.version));
    output::line!("Versions: {}", versions.join(", "));
    if !description.is_empty() {
        output::line!("Description: {}", output::sanitize(description));
    }
    output::line!(
        "Source repository: {} (commit {}, ref {}, path {})",
        repo,
        output::sanitize(source["commit"].as_str().unwrap_or("-")),
        output::sanitize(source["git_ref"].as_str().unwrap_or("-")),
        output::sanitize(source["path"].as_str().unwrap_or("-")),
    );
    output::line!("Content digest: {}", resolved.content_digest);
    output::line!("Archive digest: {}", resolved.archive_digest);
    output::line!("Files ({}): {}", files.len(), files.join(", "));
    match &installed {
        Value::Null => output::line!("Installed: no"),
        other => output::line!(
            "Installed: version {}",
            other["version"].as_str().unwrap_or("-")
        ),
    }
    output::line!();
    output::line!("--- SKILL.md (publisher content, shown as data) ---");
    output::line!(
        "{}",
        output::sanitize(content["content"].as_str().unwrap_or_default())
    );
    Ok(())
}

// ── install ─────────────────────────────────────────────────────────────────

async fn install(
    cli: &Cli,
    repository: &str,
    skill_spec: &str,
    version_flag: Option<&str>,
    constraint: Option<&str>,
    dir: Option<&Path>,
    force: bool,
) -> Result<(), AppError> {
    let (skill, version) = parse_skill_spec(skill_spec, version_flag)?;
    if version.is_some() && constraint.is_some() {
        return Err(AppError::Usage(
            "an exact version cannot be combined with --constraint".into(),
        ));
    }
    if let Some(constraint) = constraint {
        validate_constraint(constraint)?;
    }
    let ctx = super::bootstrap(cli)?;
    let repo = resolve_target(&ctx, Some(repository), None)?;
    let effective_constraint = version
        .as_ref()
        .map(|value| format!("={value}"))
        .or_else(|| constraint.map(str::to_string));
    let prepared = prepare_skill(
        &ctx,
        &repo.owner,
        &repo.name,
        &skill,
        effective_constraint.as_deref(),
        version.as_deref(),
    )
    .await?;

    let root = writable_root(dir)?;
    let _lock = lock_root(&root)?;
    let mut registry = load_registry(&root)?;
    let target = root.join(&prepared.name);
    let mut replaced: Option<String> = None;
    let mut already_installed = false;
    if fs::symlink_metadata(&target).is_ok() {
        let meta = fs::symlink_metadata(&target).map_err(|error| {
            AppError::Io(format!("could not inspect {}: {error}", target.display()))
        })?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(AppError::Other(format!(
                "refusing to install {}: {} exists and is not a plain directory",
                prepared.name,
                target.display()
            )));
        }
        let Some(existing) = registry.skills.get(&prepared.name) else {
            return Err(AppError::Other(format!(
                "refusing to install {}: {} already exists and was not installed by ifg",
                prepared.name,
                target.display()
            )));
        };
        let same_install = existing.owner.eq_ignore_ascii_case(&repo.owner)
            && existing.repo.eq_ignore_ascii_case(&repo.name)
            && existing.version == prepared.version
            && existing.content_digest == prepared.content_digest
            && existing.archive_digest == prepared.archive_digest;
        if same_install && !force {
            already_installed = true;
        } else if !same_install && !force {
            return Err(AppError::Other(format!(
                "{} {} is already installed from {}/{}; pass --force to replace it with {} from {}/{} or run `ifg skill update {}`",
                prepared.name,
                existing.version,
                existing.owner,
                existing.repo,
                prepared.version,
                repo.owner,
                repo.name,
                prepared.name
            )));
        } else {
            replaced = Some(existing.version.clone());
        }
    }
    let path = if already_installed {
        target.clone()
    } else {
        let entry = record_for(&repo.owner, &repo.name, &prepared);
        place_skill(&root, &mut registry, &prepared.files, &entry)?
    };

    if cli.structured() {
        super::show(
            cli,
            &json!({
                "name": prepared.name,
                "version": prepared.version,
                "owner": repo.owner,
                "repo": repo.name,
                "source": format!("{}/{}", repo.owner, repo.name),
                "path": path.display().to_string(),
                "content_digest": prepared.content_digest,
                "archive_digest": prepared.archive_digest,
                "commit": prepared.commit,
                "git_ref": prepared.git_ref,
                "source_path": prepared.source_path,
                "already_installed": already_installed,
                "replaced": replaced,
            }),
        );
        return Ok(());
    }
    if already_installed {
        output::line!(
            "{} {} from {}/{} is already installed at {}.",
            prepared.name,
            prepared.version,
            repo.owner,
            repo.name,
            path.display()
        );
    } else if let Some(previous) = &replaced {
        output::line!(
            "Replaced skill {} {} -> {} from {}/{} at {}.",
            prepared.name,
            previous,
            prepared.version,
            repo.owner,
            repo.name,
            path.display()
        );
    } else {
        output::line!(
            "Installed skill {} {} from {}/{} at {}.",
            prepared.name,
            prepared.version,
            repo.owner,
            repo.name,
            path.display()
        );
    }
    output::line!("Content digest: {}", prepared.content_digest);
    output::line!("Archive digest: {}", prepared.archive_digest);
    output::line!("Nothing in the skill was executed; its files are data.");
    Ok(())
}

// ── update ──────────────────────────────────────────────────────────────────

async fn update(
    cli: &Cli,
    names: &[String],
    all: bool,
    version_flag: Option<&str>,
    constraint: Option<&str>,
    dry_run: bool,
    dir: Option<&Path>,
) -> Result<(), AppError> {
    if all && !names.is_empty() {
        return Err(AppError::Usage(
            "--all updates every installed skill; do not also name skills".into(),
        ));
    }
    if version_flag.is_some() && constraint.is_some() {
        return Err(AppError::Usage(
            "--version and --constraint are mutually exclusive".into(),
        ));
    }
    if let Some(version) = version_flag {
        if !valid_version(version) {
            return Err(AppError::Usage(format!(
                "invalid version '{version}': use a canonical semantic version like 1.2.3"
            )));
        }
    }
    if let Some(constraint) = constraint {
        validate_constraint(constraint)?;
    }
    let effective_constraint = version_flag
        .map(|value| format!("={value}"))
        .or_else(|| constraint.map(str::to_string));
    let expected_version = version_flag;

    let root = writable_root(dir)?;
    let ctx = super::bootstrap(cli)?;
    // A dry run never writes local files: it needs no lock file either.
    let _lock = if dry_run {
        None
    } else {
        Some(lock_root(&root)?)
    };
    let mut registry = load_registry(&root)?;
    if registry.skills.is_empty() {
        if cli.structured() {
            super::show(cli, &Value::Array(Vec::new()));
        } else {
            output::line!("No skills installed in {}.", root.display());
        }
        return Ok(());
    }
    for name in names {
        if !valid_skill_name(name) {
            return Err(AppError::Usage(format!("invalid skill name '{name}'")));
        }
        if !registry.skills.contains_key(name) {
            return Err(AppError::NotFound(format!(
                "skill '{name}' is not installed in {}",
                root.display()
            )));
        }
    }
    let targets: Vec<String> = if names.is_empty() {
        registry.skills.keys().cloned().collect()
    } else {
        names.to_vec()
    };

    let mut results: Vec<Value> = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    for name in &targets {
        let record = registry
            .skills
            .get(name)
            .expect("targets were checked against the registry")
            .clone();
        enum UpdateOutcome {
            Current {
                version: String,
                prepared: Option<PreparedSkill>,
                resolved: Option<ResolvedInfo>,
            },
            Updated {
                prepared: Option<PreparedSkill>,
                resolved: Option<ResolvedInfo>,
            },
        }
        let outcome: Result<UpdateOutcome, AppError> = async {
            if dry_run {
                let resolved = resolve_for(
                    &ctx,
                    &record.owner,
                    &record.repo,
                    name,
                    effective_constraint.as_deref(),
                    expected_version,
                )
                .await?;
                let same = resolved.version == record.version
                    && resolved.content_digest == record.content_digest
                    && resolved.archive_digest == record.archive_digest;
                if same {
                    Ok(UpdateOutcome::Current {
                        version: resolved.version.clone(),
                        prepared: None,
                        resolved: Some(resolved),
                    })
                } else {
                    Ok(UpdateOutcome::Updated {
                        prepared: None,
                        resolved: Some(resolved),
                    })
                }
            } else {
                let prepared = prepare_skill(
                    &ctx,
                    &record.owner,
                    &record.repo,
                    name,
                    effective_constraint.as_deref(),
                    expected_version,
                )
                .await?;
                let same = prepared.version == record.version
                    && prepared.content_digest == record.content_digest
                    && prepared.archive_digest == record.archive_digest;
                if same {
                    Ok(UpdateOutcome::Current {
                        version: prepared.version.clone(),
                        prepared: Some(prepared),
                        resolved: None,
                    })
                } else {
                    Ok(UpdateOutcome::Updated {
                        prepared: Some(prepared),
                        resolved: None,
                    })
                }
            }
        }
        .await;

        match outcome {
            Ok(UpdateOutcome::Current {
                version,
                prepared,
                resolved,
            }) => {
                let verification =
                    update_verification(dry_run, prepared.as_ref(), resolved.as_ref());
                let target = update_target(prepared.as_ref(), resolved.as_ref());
                let reason = "already at the resolved version with matching digests";
                lines.push(format!("{name} {version} is already up to date."));
                results.push(json!({
                    "name": name,
                    "ok": true,
                    "action": "current",
                    "dry_run": dry_run,
                    "from_version": record.version,
                    "to_version": record.version,
                    "owner": record.owner,
                    "repo": record.repo,
                    "target": target,
                    "verification": verification,
                    "reason": reason,
                }));
            }
            Ok(UpdateOutcome::Updated { prepared, resolved }) => {
                let verification =
                    update_verification(dry_run, prepared.as_ref(), resolved.as_ref());
                let target = update_target(prepared.as_ref(), resolved.as_ref());
                if dry_run {
                    let to_version = resolved
                        .as_ref()
                        .map(|item| item.version.clone())
                        .unwrap_or_default();
                    lines.push(format!(
                        "{name} {} -> {to_version} would update (--dry-run).",
                        record.version
                    ));
                    results.push(json!({
                        "name": name,
                        "ok": true,
                        "action": "updated",
                        "dry_run": true,
                        "from_version": record.version,
                        "to_version": to_version,
                        "owner": record.owner,
                        "repo": record.repo,
                        "target": target,
                        "verification": verification,
                    }));
                } else {
                    let prepared = prepared.expect("a real update prepared the skill");
                    let entry = record_for(&record.owner, &record.repo, &prepared);
                    match place_skill(&root, &mut registry, &prepared.files, &entry) {
                        Ok(path) => {
                            lines.push(format!(
                                "Updated {name} {} -> {} from {}/{} at {}.",
                                record.version,
                                prepared.version,
                                record.owner,
                                record.repo,
                                path.display()
                            ));
                            results.push(json!({
                                "name": name,
                                "ok": true,
                                "action": "updated",
                                "dry_run": false,
                                "from_version": record.version,
                                "to_version": prepared.version,
                                "owner": record.owner,
                                "repo": record.repo,
                                "path": path.display().to_string(),
                                "content_digest": prepared.content_digest,
                                "archive_digest": prepared.archive_digest,
                                "commit": prepared.commit,
                                "target": target,
                                "verification": verification,
                            }));
                        }
                        Err(error) => {
                            failed.push((*name).clone());
                            lines.push(format!("Failed skill '{name}': {error}"));
                            let report = error.json_report();
                            results.push(json!({
                                "name": name,
                                "ok": false,
                                "action": "failed",
                                "dry_run": false,
                                "from_version": record.version,
                                "to_version": null,
                                "owner": record.owner,
                                "repo": record.repo,
                                "reason": error.to_string(),
                                "verification": update_verification(false, Some(&prepared), None),
                                "error": report["error"],
                            }));
                        }
                    }
                }
            }
            Err(error) => {
                failed.push((*name).clone());
                lines.push(format!("Failed skill '{name}': {error}"));
                let report = error.json_report();
                results.push(json!({
                    "name": name,
                    "ok": false,
                    "action": "failed",
                    "dry_run": dry_run,
                    "from_version": record.version,
                    "to_version": null,
                    "owner": record.owner,
                    "repo": record.repo,
                    "reason": error.to_string(),
                    "verification": update_verification(dry_run, None, None),
                    "error": report["error"],
                }));
            }
        }
    }

    if cli.structured() {
        super::show(cli, &Value::Array(results));
    } else {
        for line in &lines {
            output::line!("{line}");
        }
    }
    if !failed.is_empty() {
        return Err(AppError::Other(format!(
            "{} of {} skills could not be updated: {}; the previous versions are still installed",
            failed.len(),
            targets.len(),
            failed.join(", ")
        )));
    }
    Ok(())
}

// ── update diagnostics ──────────────────────────────────────────────────────

/// The resolved or verified target of one update attempt.
fn update_target(prepared: Option<&PreparedSkill>, resolved: Option<&ResolvedInfo>) -> Value {
    match (prepared, resolved) {
        (Some(prepared), _) => json!({
            "version": prepared.version,
            "commit": prepared.commit,
            "content_digest": prepared.content_digest,
            "archive_digest": prepared.archive_digest,
        }),
        (None, Some(resolved)) => json!({
            "version": resolved.version,
            "commit": resolved.commit,
            "content_digest": resolved.content_digest,
            "archive_digest": resolved.archive_digest,
        }),
        (None, None) => Value::Null,
    }
}

/// Source verification and signature availability, stated separately.
fn update_verification(
    dry_run: bool,
    prepared: Option<&PreparedSkill>,
    resolved: Option<&ResolvedInfo>,
) -> Value {
    let source = if let Some(_prepared) = prepared {
        super::distribution::source_report(
            "server_built_from_commit",
            Some(true),
            "manifest declared source_verified=true and the downloaded archive matched the resolved content_digest and archive_digest",
        )
    } else if let Some(_resolved) = resolved {
        let detail = if dry_run {
            "preview resolved the version and digests without downloading the manifest or archive; run without --dry-run to verify source_verified and digests"
        } else {
            "the update resolved the version but did not verify the downloaded source"
        };
        super::distribution::source_report("resolved_not_verified", None, detail)
    } else {
        super::distribution::source_report(
            "not_verified",
            Some(false),
            "the update failed before source verification completed",
        )
    };
    super::distribution::verification(source)
}

// ── remove ──────────────────────────────────────────────────────────────────

fn remove(cli: &Cli, name: &str, dir: Option<&Path>, yes: bool) -> Result<(), AppError> {
    if !valid_skill_name(name) {
        return Err(AppError::Usage(format!(
            "invalid skill name '{name}': use 1-64 characters of a-z, 0-9 and '-', not starting or ending with '-' and without '--'"
        )));
    }
    let Some(root) = read_root(dir)? else {
        return Err(AppError::NotFound(format!(
            "skill '{name}' is not installed"
        )));
    };
    let _lock = lock_root(&root)?;
    let mut registry = load_registry(&root)?;
    let target = root.join(name);
    if !registry.skills.contains_key(name) {
        if fs::symlink_metadata(&target).is_ok() {
            return Err(AppError::Other(format!(
                "refusing to remove '{name}': {} exists but was not installed by ifg",
                target.display()
            )));
        }
        return Err(AppError::NotFound(format!(
            "skill '{name}' is not installed in {}",
            root.display()
        )));
    }
    let record = registry.skills.get(name).expect("checked above").clone();
    if !yes
        && !super::confirm(&format!(
            "Remove skill '{name}' ({}) from {}?",
            record.version,
            target.display()
        ))?
    {
        if cli.structured() {
            super::show(
                cli,
                &json!({"name": name, "removed": false, "path": target.display().to_string()}),
            );
        } else {
            output::line!("Aborted.");
        }
        return Ok(());
    }
    let exists = match fs::symlink_metadata(&target) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(AppError::Other(format!(
                    "refusing to remove {name}: {} is not a plain directory",
                    target.display()
                )));
            }
            true
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            return Err(AppError::Io(format!(
                "could not inspect {}: {error}",
                target.display()
            )))
        }
    };
    let backup = root.join(format!(".ifg-remove-{name}-{}", unique()));
    if exists {
        fs::rename(&target, &backup)
            .map_err(|error| AppError::Io(format!("could not remove {name}: {error}")))?;
    }
    registry.skills.remove(name);
    if let Err(error) = save_registry(&root, &registry) {
        if exists {
            let _ = fs::rename(&backup, &target);
        }
        return Err(AppError::Other(format!(
            "could not update the skill registry after removing {name}: {error}; the skill was restored"
        )));
    }
    if exists {
        let _ = fs::remove_dir_all(&backup);
    }
    if cli.structured() {
        super::show(
            cli,
            &json!({
                "name": name,
                "removed": true,
                "path": target.display().to_string(),
            }),
        );
    } else {
        output::line!("Removed {name}.");
    }
    Ok(())
}

// ── publish ─────────────────────────────────────────────────────────────────

fn validate_git_ref(git_ref: &str) -> Result<(), AppError> {
    let bytes = git_ref.as_bytes();
    let valid = !bytes.is_empty()
        && bytes.len() <= 255
        && bytes[0].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'))
        && !git_ref.contains("..");
    if !valid {
        return Err(AppError::Usage(format!(
            "invalid --ref '{git_ref}': use a branch name, tag name or commit id (letters, digits, '.', '_', '/', '-')"
        )));
    }
    Ok(())
}

fn validate_publish_path(path: &str) -> Result<String, AppError> {
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() || trimmed == "." {
        return Ok(String::new());
    }
    validate_archive_path(trimmed)
        .map_err(|error| AppError::Usage(format!("invalid --path: {error}")))?;
    Ok(trimmed.to_string())
}

async fn publish(
    cli: &Cli,
    repository: Option<&str>,
    path: &str,
    git_ref: &str,
    version: Option<&str>,
) -> Result<(), AppError> {
    validate_git_ref(git_ref)?;
    let normalized_path = validate_publish_path(path)?;
    if let Some(version) = version {
        if !valid_version(version) {
            return Err(AppError::Usage(format!(
                "invalid --version '{version}': use a canonical semantic version like 1.2.3"
            )));
        }
    }
    let ctx = super::bootstrap(cli)?;
    let repo = resolve_target(&ctx, repository, cli.repo.as_deref())?;
    let response = ctx
        .client
        .skills()
        .publish(&repo.owner, &repo.name, &normalized_path, git_ref, version)
        .await
        .map_err(|error| unavailable(error, "skill publish"))?;
    if cli.structured() {
        super::show(cli, &response);
        return Ok(());
    }
    let name = response["name"].as_str().unwrap_or("-");
    let published = response["version"].as_str().unwrap_or("-");
    let existing = response["existing"].as_bool().unwrap_or(false);
    if existing {
        output::line!(
            "Skill {name} {published} was already published in {repo} with identical content."
        );
    } else {
        output::line!(
            "Published skill {name} {published} in {repo} from {} (commit {}).",
            if normalized_path.is_empty() {
                "the repository root".to_string()
            } else {
                format!("path {normalized_path}")
            },
            output::sanitize(response["commit"].as_str().unwrap_or("-")),
        );
    }
    output::line!(
        "Content digest: {}",
        response["content_digest"].as_str().unwrap_or("-")
    );
    output::line!(
        "Archive digest: {}",
        response["archive_digest"].as_str().unwrap_or("-")
    );
    Ok(())
}
