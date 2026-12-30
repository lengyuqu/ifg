use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::batch::changes;
use crate::batch::checks::execute::{capture, cargo_command};
use crate::batch::observe::records::RecordError;
use crate::batch::run_record::hash;
use crate::batch::Repo;
use crate::cli::resources_args::{Phase, ResourceAction, ResourcesArgs};
use crate::error::AppError;

use super::{git_text, usage, value, Context};

const LOCK: &str = ".ifg-p1.lock";
pub(super) const SCHEMA: &str = "ifg.collab.resource-snapshot/1";

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Inventory {
    pub extra: Vec<PathBuf>,
    pub before: Option<Value>,
    pub after: Option<Value>,
}

pub(super) fn run(args: &ResourcesArgs) -> Result<(), AppError> {
    if args.advice && args.action.is_some() {
        return Err(usage(
            "--advice is only available when reading saved resources",
        ));
    }
    if args.budget.is_some() && (args.action.is_some() || !(args.advice || args.summary)) {
        return Err(usage(
            "--budget requires --advice or --summary on the resource read",
        ));
    }
    let ctx = Context::open(&args.batch)?;
    let budget = args
        .budget
        .as_deref()
        .map(|path| super::budget::Input::load(&ctx, path))
        .transpose()?;
    match &args.action {
        Some(ResourceAction::Register { repo_id, path }) => {
            let repo = ctx.repo(repo_id)?;
            ctx.root(repo)?;
            if !path.is_absolute() {
                return Err(usage("extra directory must use an absolute path"));
            }
            let path = path
                .canonicalize()
                .map_err(|_| usage("extra directory is unavailable"))?;
            if !path.is_dir() || !valid_build_root(&ctx, &path) {
                return Err(usage("use a separate existing build directory"));
            }
            let writer = ctx.writer()?;
            let _lock = writer.lock(LOCK)?;
            ctx.current()?;
            let (mut inventory, _) = load(&ctx, repo)?;
            if !inventory.extra.contains(&path) {
                if inventory.extra.len() >= 32 {
                    return Err(usage("at most 32 extra directories per repository"));
                }
                inventory.extra.push(path.clone());
                inventory.extra.sort();
                save(&ctx, repo, &inventory)?;
            }
            show(
                &json!({"schema":"ifg.collab.resources/1","repository":repo_id,"registered":path}),
                args.summary,
            );
        }
        Some(ResourceAction::Collect {
            repo_id,
            phase,
            sizes,
            reserve_bytes,
            estimate_bytes,
            peak_sample,
        }) => {
            if *estimate_bytes == Some(0) {
                return Err(usage("a build estimate must be greater than zero"));
            }
            let repo = ctx.repo(repo_id)?;
            ctx.root(repo)?;
            if let Some(path) = peak_sample {
                if !matches!(phase, Phase::After)
                    || *sizes
                    || *reserve_bytes != 0
                    || estimate_bytes.is_some()
                {
                    return Err(usage(
                        "--peak-sample requires --phase after and its own sampling input",
                    ));
                }
                return super::peaks::collect(&ctx, repo, path, args.summary);
            }
            let (mut inventory, previous) = load(&ctx, repo)?;
            let snapshot = collect(
                &ctx,
                repo,
                &inventory.extra,
                *phase,
                *sizes,
                *reserve_bytes,
                *estimate_bytes,
            )?;
            match phase {
                Phase::Before => inventory.before = Some(snapshot.clone()),
                Phase::After => inventory.after = Some(snapshot.clone()),
            }
            let writer = ctx.writer()?;
            let _lock = writer.lock(LOCK)?;
            ctx.current()?;
            if load(&ctx, repo)?.1 != previous {
                return Err(usage(
                    "RESOURCE_CHANGED: registration or inventory changed during collection",
                ));
            }
            save(&ctx, repo, &inventory)?;
            show(&snapshot, args.summary);
        }
        None if args.advice => super::advice::run(&ctx, budget.as_ref())?,
        None if args.summary => super::advice::summary(&ctx, budget.as_ref())?,
        None => {
            let mut repositories = BTreeMap::new();
            for repo in &ctx.batch.repos {
                let (inventory, _) = load(&ctx, repo)?;
                repositories.insert(&repo.id, inventory);
            }
            show(
                &json!({
                    "schema":"ifg.collab.resources/1","batch_id":ctx.batch.batch_id,
                    "revision":ctx.batch.revision,"repositories":repositories,
                }),
                args.summary,
            );
        }
    }
    Ok(())
}

fn show(report: &Value, summary: bool) {
    if summary {
        if report["registered"].is_string() {
            println!(
                "{} · registered {}",
                report["repository"], report["registered"]
            );
        } else {
            println!(
                "{} · {} · {}",
                report["repository"], report["phase"], report["recommendation"]
            );
            for conflict in report["conflicts"].as_array().into_iter().flatten() {
                println!(
                    "  {} and {} share or overlap writable build directories",
                    conflict["left"], conflict["right"]
                );
            }
        }
    } else {
        crate::output::print_json(report);
    }
}

pub(super) struct SavedInventory {
    pub revision: Value,
    pub manifest: Value,
    pub seal: String,
    pub file_digest: String,
    pub inventory: Inventory,
}

#[derive(Debug)]
pub(super) enum ReadError {
    Record(RecordError),
    Digest,
    Identity,
    Payload,
}

impl ReadError {
    pub fn reason(&self) -> &'static str {
        match self {
            Self::Record(RecordError::Unavailable) => "RESOURCE_RECORD_UNAVAILABLE",
            Self::Record(_) | Self::Payload => "RESOURCE_RECORD_INVALID",
            Self::Digest => "RESOURCE_RECORD_DIGEST_MISMATCH",
            Self::Identity => "RESOURCE_RECORD_IDENTITY_MISMATCH",
        }
    }

    fn legacy(self) -> AppError {
        match self {
            Self::Record(error) => error.input("resource inventory"),
            Self::Digest | Self::Identity => {
                usage("RESOURCE_RECORD_INVALID: digest or identity differs")
            }
            Self::Payload => usage("invalid resource inventory"),
        }
    }
}

pub(super) fn read(ctx: &Context, repo: &Repo) -> Result<Option<SavedInventory>, ReadError> {
    let (mut record, bytes) =
        match ctx
            .directory
            .read(&["p1", "resources", &repo.id, "inventory.json"])
        {
            Ok(record) => record,
            Err(RecordError::Missing) => return Ok(None),
            Err(error) => return Err(ReadError::Record(error)),
        };
    let seal = record
        .as_object_mut()
        .and_then(|map| map.remove("record_digest"))
        .and_then(|value| value.as_str().map(str::to_owned))
        .ok_or(ReadError::Digest)?;
    let payload = serde_json::to_vec(&record).map_err(|_| ReadError::Payload)?;
    if seal != hash(&payload) {
        return Err(ReadError::Digest);
    }
    if record["schema"] != SCHEMA
        || record["repository"] != repo.id
        || record["batch_id"] != ctx.batch.batch_id
    {
        return Err(ReadError::Identity);
    }
    Ok(Some(SavedInventory {
        revision: record["revision"].take(),
        manifest: record["manifest_digest"].take(),
        seal,
        file_digest: hash(&bytes),
        inventory: serde_json::from_value(record["inventory"].take())
            .map_err(|_| ReadError::Payload)?,
    }))
}

fn load(ctx: &Context, repo: &Repo) -> Result<(Inventory, Option<String>), AppError> {
    let Some(record) = read(ctx, repo).map_err(ReadError::legacy)? else {
        return Ok((Inventory::default(), None));
    };
    let mut inventory = record.inventory;
    if record.revision != ctx.batch.revision || record.manifest != ctx.manifest_digest {
        // Extra paths are local registrations. Snapshots belong to one manifest.
        inventory.before = None;
        inventory.after = None;
    }
    Ok((inventory, Some(record.file_digest)))
}

fn save(ctx: &Context, repo: &Repo, inventory: &Inventory) -> Result<(), AppError> {
    let mut record = json!({
        "schema":SCHEMA,"batch_id":ctx.batch.batch_id,"revision":ctx.batch.revision,
        "manifest_digest":ctx.manifest_digest,"repository":repo.id,"inventory":value(inventory)?,
    });
    record["record_digest"] = json!(hash(
        &serde_json::to_vec(&record).map_err(|_| usage("invalid inventory"))?
    ));
    ctx.writer()?
        .child("p1")?
        .child("resources")?
        .child(&repo.id)?
        .save("inventory.json", &record, true)?;
    Ok(())
}

#[derive(Serialize)]
struct Worktree {
    items: Vec<String>,
    path: Option<PathBuf>,
    target: Option<Location>,
    build_dir: Option<Location>,
    merged: Option<bool>,
    dirty: Option<bool>,
    issues: Vec<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    layout_digest: Option<String>,
}

#[derive(Clone, Serialize)]
struct Location {
    configured: PathBuf,
    resolved: PathBuf,
    identity: Option<(u64, u64)>,
    filesystem: Option<u64>,
    allocated_bytes: Option<u64>,
    exists: bool,
    active: Option<bool>,
    source: &'static str,
}

#[derive(Serialize)]
pub(super) struct Capacity {
    total_bytes: u64,
    pub available_bytes: u64,
}

fn collect(
    ctx: &Context,
    repo: &Repo,
    registered: &[PathBuf],
    phase: Phase,
    sizes: bool,
    reserve: u64,
    estimate: Option<u64>,
) -> Result<Value, AppError> {
    let mut by_path = BTreeMap::<PathBuf, Vec<&crate::batch::Item>>::new();
    let mut rows = Vec::new();
    for item in ctx.batch.items.iter().filter(|item| {
        item.repo == repo.id && item.disposition.as_deref().unwrap_or("active") == "active"
    }) {
        match ctx.local.worktrees.get(&item.id) {
            Some(path) => {
                let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
                by_path.entry(canonical).or_default().push(item);
            }
            None => rows.push(Worktree {
                items: vec![item.id.clone()],
                path: None,
                target: None,
                build_dir: None,
                merged: None,
                dirty: None,
                issues: vec!["WORKTREE_UNBOUND"],
                layout_digest: None,
            }),
        }
    }
    let mut sizes_by_path = BTreeMap::new();
    let mut capacities = BTreeMap::new();
    for (path, items) in by_path {
        let mut row = Worktree {
            items: items.iter().map(|item| item.id.clone()).collect(),
            path: Some(path.clone()),
            target: None,
            build_dir: None,
            merged: None,
            dirty: None,
            issues: Vec::new(),
            layout_digest: None,
        };
        if ctx.checkout(repo, &path).is_err() {
            row.issues.push("WORKTREE_BINDING_MISMATCH");
            rows.push(row);
            continue;
        }
        let head = git_text(&path, &["symbolic-ref", "--quiet", "HEAD"]).ok();
        if items
            .iter()
            .any(|item| head.as_ref() != Some(&format!("refs/heads/{}", item.branch)))
        {
            row.issues.push("WORKTREE_BRANCH_MISMATCH");
            rows.push(row);
            continue;
        }
        row.dirty = changes::collect(&path, &repo.base_oid)
            .ok()
            .filter(|state| state.complete)
            .map(|state| state.dirty);
        row.merged = changes::git(
            &path,
            &["merge-base", "--is-ancestor", "HEAD", &repo.target_ref],
        )
        .ok()
        .and_then(|out| match out.status.code() {
            Some(0) => Some(true),
            Some(1) => Some(false),
            _ => None,
        });
        let layout_before = layout_digest(&path);
        match cargo_paths(&path) {
            Some((target, build)) => {
                row.layout_digest =
                    layout_before.filter(|digest| layout_digest(&path).as_ref() == Some(digest));
                row.target = location(
                    target,
                    "cargo_metadata",
                    ctx,
                    sizes,
                    &mut sizes_by_path,
                    &mut capacities,
                );
                row.build_dir = location(
                    build,
                    "cargo_metadata",
                    ctx,
                    sizes,
                    &mut sizes_by_path,
                    &mut capacities,
                );
                if row.target.is_none() || row.build_dir.is_none() {
                    row.issues.push("BUILD_PATH_UNSAFE_OR_UNAVAILABLE");
                }
            }
            None => row.issues.push("CARGO_METADATA_UNAVAILABLE"),
        }
        rows.push(row);
    }
    let extra: Vec<_> = registered
        .iter()
        .map(|path| {
            location(
                path.clone(),
                "registered",
                ctx,
                sizes,
                &mut sizes_by_path,
                &mut capacities,
            )
        })
        .collect();
    let mut conflicts = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        for other in rows.iter().skip(index + 1) {
            for left in [&row.target, &row.build_dir].into_iter().flatten() {
                for right in [&other.target, &other.build_dir].into_iter().flatten() {
                    if overlaps(&left.resolved, &right.resolved)
                        || left.identity.is_some() && left.identity == right.identity
                    {
                        let conflict = json!({"left":row.items,"right":other.items,
                            "left_path":left.resolved,"right_path":right.resolved});
                        if !conflicts.contains(&conflict) {
                            conflicts.push(conflict);
                        }
                    }
                }
            }
        }
    }
    let can_fit = estimate.and_then(|estimate| {
        let builds = rows
            .iter()
            .map(|row| {
                [&row.target, &row.build_dir]
                    .into_iter()
                    .map(|entry| entry.as_ref()?.filesystem)
                    .collect::<Option<BTreeSet<_>>>()
            })
            .collect::<Option<Vec<_>>>()?;
        if builds.is_empty() {
            return None;
        }
        let mut slots = BTreeMap::new();
        for device in builds.iter().flatten() {
            let available = capacities
                .get(device)?
                .available_bytes
                .saturating_sub(reserve);
            slots.entry(*device).or_insert(available / estimate);
        }
        let mut concurrent = 0;
        for filesystems in builds {
            if filesystems
                .iter()
                .all(|device| slots.get(device).is_some_and(|slots| *slots > 0))
            {
                for device in filesystems {
                    *slots.get_mut(&device).expect("known filesystem") -= 1;
                }
                concurrent += 1;
            }
        }
        Some(concurrent)
    });
    let recommendation = if can_fit == Some(0) {
        "insufficient_estimated_space"
    } else if !conflicts.is_empty() {
        "serialize_overlapping_builds"
    } else if can_fit.is_some_and(|count| count < rows.len() as u64) {
        "split_builds"
    } else if can_fit.is_some() {
        "parallel_builds_fit_estimate"
    } else {
        "measure_one_build_first"
    };
    let cargoy = version(ctx, repo, "cargoy");
    let sccache = version(ctx, repo, "sccache");
    let overrides = [
        "CARGO_TARGET_DIR",
        "CARGO_BUILD_TARGET_DIR",
        "CARGO_BUILD_BUILD_DIR",
    ]
    .into_iter()
    .filter_map(|key| std::env::var_os(key).map(|value| (key, PathBuf::from(value))))
    .collect::<BTreeMap<_, _>>();
    Ok(json!({
        "schema":SCHEMA,"batch_id":ctx.batch.batch_id,"revision":ctx.batch.revision,"repository":repo.id,
        "phase":match phase { Phase::Before => "before", Phase::After => "after" },
        "observed_at":crate::batch::integration::timestamp()?,"source":"local_cargo_metadata_and_filesystem","worktrees":rows,
        "extra":extra,"conflicts":conflicts,"filesystems":capacities,"reserve_bytes":reserve,
        "estimate_bytes":estimate,
        "cargo_directory_overrides":overrides,"suggested_parallel_builds":if !conflicts.is_empty() { Some(can_fit.unwrap_or(1).min(1)) } else { can_fit },
        "recommendation":recommendation,"sizes_requested":sizes,"cargoy_version":cargoy,
        "shared_sccache":{"version":sccache,"configured_directory":std::env::var_os("SCCACHE_DIR").map(PathBuf::from)},
        "docker_images":null,"docker_build_cache":null,
    }))
}

fn version(ctx: &Context, repo: &Repo, name: &str) -> Option<String> {
    let root = &ctx.local.repos.get(&repo.id)?.root;
    let mut command = cargo_command(root, name);
    command.arg("--version");
    let (status, output) = capture(command, Duration::from_secs(3))?;
    let text = String::from_utf8(output).ok()?.trim().to_owned();
    (status.success()
        && text.starts_with(name)
        && text.len() <= 128
        && !text.chars().any(char::is_control))
    .then_some(text)
}

/// Check only Cargo's known layout inputs. Included config can introduce
/// further files, so a collection cannot certify its layout with this check.
pub(super) fn layout_digest(root: &Path) -> Option<String> {
    use std::io::Read;

    const LIMIT: u64 = 256 * 1024;
    let cargo_home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|path| PathBuf::from(path).join(".cargo")))
        .map(|path| root.join(path));
    let configs = root
        .ancestors()
        .map(|path| path.join(".cargo"))
        .chain(cargo_home.iter().cloned())
        .flat_map(|path| [path.join("config"), path.join("config.toml")]);
    let toolchain = root.ancestors().flat_map(|path| {
        [
            path.join("rust-toolchain"),
            path.join("rust-toolchain.toml"),
        ]
    });
    let mut inputs = Vec::new();
    for path in configs.chain(toolchain).chain([root.join("Cargo.toml")]) {
        let fingerprint = match fs::metadata(&path) {
            Ok(metadata) if metadata.is_file() && metadata.len() <= LIMIT => {
                let mut bytes = Vec::new();
                let path = path.canonicalize().ok()?;
                let file = crate::batch::checks::storage::readonly(&path).ok()?;
                if !file.metadata().ok()?.is_file() {
                    return None;
                }
                file.take(LIMIT + 1).read_to_end(&mut bytes).ok()?;
                if bytes.len() as u64 > LIMIT {
                    return None;
                }
                if matches!(path.file_name()?.to_str()?, "config" | "config.toml") {
                    let config = std::str::from_utf8(&bytes)
                        .ok()?
                        .parse::<toml::Table>()
                        .ok()?;
                    if config.contains_key("include") {
                        return None;
                    }
                }
                hash(&bytes)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            _ => return None,
        };
        inputs.push((path, fingerprint));
    }
    let inputs = serde_json::to_vec(&(
        inputs,
        cargo_home,
        std::env::var_os("RUSTUP_TOOLCHAIN").map(PathBuf::from),
        std::env::var_os("RUSTUP_HOME").map(PathBuf::from),
        std::env::var_os("CARGO_BUILD_TARGET").map(PathBuf::from),
    ))
    .ok()?;
    Some(hash(&inputs))
}

pub(super) fn cargo_paths(root: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut command = cargo_command(root, "cargo");
    for key in [
        "CARGO_TARGET_DIR",
        "CARGO_BUILD_TARGET_DIR",
        "CARGO_BUILD_BUILD_DIR",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command.args([
        "metadata",
        "--no-deps",
        "--locked",
        "--offline",
        "--format-version",
        "1",
    ]);
    let (status, output) = capture(command, Duration::from_secs(15))?;
    let value: Value = serde_json::from_slice(&output).ok()?;
    let target = PathBuf::from(value["target_directory"].as_str()?);
    let build = value["build_directory"]
        .as_str()
        .map_or_else(|| target.clone(), PathBuf::from);
    let workspace = Path::new(value["workspace_root"].as_str()?)
        .canonicalize()
        .ok()?;
    (status.success() && workspace == root && target.is_absolute() && build.is_absolute())
        .then_some((target, build))
}

pub(super) fn overlaps(left: &Path, right: &Path) -> bool {
    left.starts_with(right) || right.starts_with(left)
}

pub(super) fn valid_build_root(ctx: &Context, path: &Path) -> bool {
    path.parent().is_some()
        && !overlaps(path, &ctx.dir)
        && !ctx
            .local
            .worktrees
            .values()
            .chain(ctx.local.repos.values().map(|repo| &repo.root))
            .any(|root| {
                root.canonicalize()
                    .unwrap_or_else(|_| root.clone())
                    .starts_with(path)
            })
}

fn location(
    configured: PathBuf,
    source: &'static str,
    ctx: &Context,
    sizes: bool,
    known_sizes: &mut BTreeMap<PathBuf, Option<u64>>,
    capacities: &mut BTreeMap<u64, Capacity>,
) -> Option<Location> {
    let (resolved, existing) = resolve(&configured)?;
    if !valid_build_root(ctx, &resolved) {
        return None;
    }
    let metadata = fs::metadata(&existing).ok()?;
    if !metadata.is_dir() {
        return None;
    }
    let exists = resolved == existing;
    let identity = exists.then(|| file_identity(&metadata)).flatten();
    let filesystem = file_identity(&metadata).map(|identity| identity.0);
    if let Some((device, stat)) = filesystem.zip(capacity(&existing)) {
        capacities.entry(device).or_insert(stat);
    }
    let allocated_bytes = if sizes && exists {
        *known_sizes
            .entry(resolved.clone())
            .or_insert_with(|| allocated(&resolved, filesystem))
    } else {
        None
    };
    Some(Location {
        active: busy(&resolved),
        configured,
        resolved,
        identity,
        filesystem,
        allocated_bytes,
        exists,
        source,
    })
}

// Resolve existing symlinks and any remaining components using the deepest
// existing parent. A broken alias is unknown rather than an independent target.
pub(super) fn resolve(path: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut current = path;
    let mut missing = VecDeque::new();
    loop {
        match current.canonicalize() {
            Ok(existing) => {
                let resolved = missing
                    .into_iter()
                    .fold(existing.clone(), |root, name| root.join(name));
                return Some((resolved, existing));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if fs::symlink_metadata(current).is_ok() {
                    return None;
                }
                missing.push_front(current.file_name()?);
                current = current.parent()?;
            }
            Err(_) => return None,
        }
    }
}

#[cfg(unix)]
pub(super) fn file_identity(metadata: &fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
pub(super) fn file_identity(_: &fs::Metadata) -> Option<(u64, u64)> {
    None
}

#[cfg(unix)]
pub(super) fn capacity(path: &Path) -> Option<Capacity> {
    let stat = rustix::fs::statvfs(path).ok()?;
    Some(Capacity {
        total_bytes: stat.f_blocks.checked_mul(stat.f_frsize)?,
        available_bytes: stat.f_bavail.checked_mul(stat.f_frsize)?,
    })
}

#[cfg(not(unix))]
pub(super) fn capacity(_: &Path) -> Option<Capacity> {
    None
}

#[cfg(unix)]
fn allocated(root: &Path, filesystem: Option<u64>) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    let mut total = 0u64;
    let mut paths = vec![root.to_owned()];
    let mut seen = BTreeSet::new();
    let mut visited = 0usize;
    while let Some(path) = paths.pop() {
        visited += 1;
        if visited > 200_000 {
            return None;
        }
        let metadata = fs::symlink_metadata(&path).ok()?;
        if metadata.file_type().is_symlink()
            || Some(metadata.dev()) != filesystem
            || !seen.insert((metadata.dev(), metadata.ino()))
        {
            continue;
        }
        total = total.checked_add(metadata.blocks().checked_mul(512)?)?;
        if metadata.is_dir() {
            for entry in fs::read_dir(path).ok()? {
                paths.push(entry.ok()?.path());
                if paths.len() > 200_000 {
                    return None;
                }
            }
        }
    }
    Some(total)
}

#[cfg(not(unix))]
fn allocated(_: &Path, _: Option<u64>) -> Option<u64> {
    None
}

#[cfg(unix)]
fn busy(path: &Path) -> Option<bool> {
    use rustix::fs::{open, FlockOperation, Mode, OFlags};
    for name in [".cargo-lock", "debug/.cargo-lock", "release/.cargo-lock"] {
        let file = open(
            path.join(name),
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::empty(),
        );
        if let Ok(file) = file {
            if rustix::fs::flock(&file, FlockOperation::NonBlockingLockExclusive)
                == Err(rustix::io::Errno::WOULDBLOCK)
            {
                return Some(true);
            }
        }
    }
    None
}

#[cfg(not(unix))]
fn busy(_: &Path) -> Option<bool> {
    None
}
