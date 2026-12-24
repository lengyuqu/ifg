//! `ifg extension …`: install, list, run, upgrade and remove user-chosen
//! `ifg-<name>` extensions.
//!
//! An extension is a program the user chose to trust. ifg never verifies,
//! signs or endorses one: installing is the moment the trust decision is made.
//! What ifg does guarantee is that only a program inside
//! `<config>/extensions/<name>/` runs, that it receives the arguments exactly
//! as typed (no shell ever sees them), that it inherits stdin/stdout/stderr and
//! its exit status becomes ifg's, and that a failed install or upgrade leaves
//! the working version in place.
//!
//! Nothing is injected into the child's environment: no token, no
//! `IRONFORGE_*` variable and no session key. A program that wants to call
//! IronForge runs `ifg` itself, which applies the usual credential rules.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use ifg_client::SearchQuery;
use serde_json::{json, Value};

use super::extension_asset;
use crate::cli::{Cli, ExtensionCommand};
use crate::context;
use crate::error::AppError;
use crate::extensions::{self, Metadata, Source, Staging};
use crate::output;
use crate::web;

pub async fn run(command: &ExtensionCommand, cli: &Cli) -> Result<(), AppError> {
    match command {
        ExtensionCommand::Search {
            query,
            owner,
            page,
            limit,
        } => search(cli, query.as_deref(), owner.as_deref(), *page, *limit).await,
        ExtensionCommand::Browse {
            query,
            owner,
            no_browser,
        } => browse(cli, query.as_deref(), owner.as_deref(), *no_browser).await,
        ExtensionCommand::List => list(cli),
        ExtensionCommand::Install {
            source,
            name,
            tag,
            force,
        } => install(cli, source, name.as_deref(), tag.as_deref(), *force).await,
        ExtensionCommand::Exec { name, args } => {
            let installed = extensions::load(name)?;
            let program = extensions::executable_path(&installed)?;
            let args: Vec<std::ffi::OsString> = args.iter().map(std::ffi::OsString::from).collect();
            let code = super::extension_exec::run_program(&program, &args)?;
            if code == 0 {
                Ok(())
            } else {
                Err(AppError::Exit(code))
            }
        }
        ExtensionCommand::Remove { name, yes } => remove(name, *yes),
        ExtensionCommand::Create { name } => create(name),
        ExtensionCommand::Upgrade {
            name,
            all,
            tag,
            dry_run,
        } => upgrade(cli, name.as_deref(), *all, tag.as_deref(), *dry_run).await,
    }
}

/// One row per installed extension. A broken directory is listed with its
/// `error`, so it can be seen and removed rather than silently disappearing.
fn list(cli: &Cli) -> Result<(), AppError> {
    let installed = extensions::list()?;
    if cli.structured() {
        let items: Vec<serde_json::Value> = installed.iter().map(row).collect();
        super::show(cli, &serde_json::Value::Array(items));
        return Ok(());
    }
    if installed.is_empty() {
        output::line!("No extensions installed.");
        output::line!("Install one with `ifg extension install ./ifg-hello` or `ifg extension install OWNER/ifg-hello`.");
        return Ok(());
    }
    let rows: Vec<Vec<String>> = installed
        .iter()
        .map(|entry| {
            vec![
                entry.name.clone(),
                entry
                    .metadata
                    .as_ref()
                    .map(|metadata| metadata.version.clone())
                    .unwrap_or_else(|| "-".into()),
                entry
                    .metadata
                    .as_ref()
                    .map(|metadata| metadata.source.as_str().to_string())
                    .unwrap_or_else(|| "-".into()),
                entry
                    .metadata
                    .as_ref()
                    .and_then(|metadata| metadata.origin.clone())
                    .unwrap_or_else(|| "-".into()),
                entry.error.clone().unwrap_or_default(),
            ]
        })
        .collect();
    output::print_table(&["NAME", "VERSION", "SOURCE", "ORIGIN", "PROBLEM"], &rows);
    Ok(())
}

/// The structured shape of one entry. `error` is `null` for a usable
/// extension and a message for a directory ifg will not run.
fn row(entry: &extensions::Installed) -> serde_json::Value {
    let metadata = entry.metadata.as_ref();
    json!({
        "name": entry.name,
        "version": metadata.map(|metadata| metadata.version.clone()),
        "source": metadata.map(|metadata| metadata.source.as_str()),
        "origin": metadata.and_then(|metadata| metadata.origin.clone()),
        "tag": metadata.and_then(|metadata| metadata.tag.clone()),
        "executable": metadata.map(|metadata| metadata.executable.clone()),
        "path": entry.dir.display().to_string(),
        "error": entry.error,
    })
}
// --- install ----------------------------------------------------------------

/// Install from a local path or from `OWNER/REPO`. The two differ in one
/// way that matters to the user: a remote install records its origin and tag
/// and can be upgraded; a local install is a copy and never phones home.
async fn install(
    cli: &Cli,
    source: &str,
    name: Option<&str>,
    tag: Option<&str>,
    force: bool,
) -> Result<(), AppError> {
    let remote = RemoteSource::parse(source);
    match remote {
        Some(remote) => {
            let name = match name {
                Some(name) => {
                    extensions::validate_name(name)?;
                    name.to_string()
                }
                None => extensions::name_from_repo(&remote.repo)?,
            };
            install_remote(cli, &remote, &name, tag, force).await
        }
        None => {
            if tag.is_some() {
                return Err(AppError::Usage(
                    "--tag names a release and only applies to OWNER/REPO installs".into(),
                ));
            }
            install_local(source, name, force)
        }
    }
}

/// An `OWNER/REPO` source. A path (anything that exists, starts with `.`/`/`
/// or carries a separator and no `OWNER/REPO` shape) is never treated as one,
/// so a local file can never be mistaken for a download.
struct RemoteSource {
    owner: String,
    repo: String,
}

impl RemoteSource {
    fn parse(source: &str) -> Option<RemoteSource> {
        if source.starts_with(['.', '/', '~', '\\']) || source.contains("://") {
            return None;
        }
        if Path::new(source).exists() {
            return None;
        }
        let (owner, repo) = source.split_once('/')?;
        if owner.is_empty() || repo.is_empty() || repo.contains('/') {
            return None;
        }
        let ok = |part: &str| {
            part.bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        };
        if ok(owner) && ok(repo) {
            Some(RemoteSource {
                owner: owner.to_string(),
                repo: repo.to_string(),
            })
        } else {
            None
        }
    }

    fn label(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }
}

/// Install a single file or an explicitly selected package directory.
fn install_local(source: &str, name: Option<&str>, force: bool) -> Result<(), AppError> {
    let path = PathBuf::from(source);
    let meta = std::fs::symlink_metadata(&path).map_err(|error| {
        AppError::Usage(format!(
            "could not read {source}: {error}; pass an existing file or OWNER/REPO"
        ))
    })?;
    // A directory is a prepared extension: `extension create` writes one, and
    // so does anyone developing an extension in a checkout. Its metadata
    // decides the name, version and program.
    let (filename, prepared) = if meta.is_dir() {
        let prepared = prepared_extension(&path)?;
        (prepared.executable.clone(), Some(prepared))
    } else {
        let filename = path
            .file_name()
            .map(|file| file.to_string_lossy().into_owned())
            .ok_or_else(|| AppError::Usage(format!("{source} has no file name")))?;
        (filename, None)
    };
    let name = match name {
        Some(name) => {
            extensions::validate_name(name)?;
            name.to_string()
        }
        None => match &prepared {
            Some(prepared) => prepared.name.clone(),
            None => extensions::name_from_filename(&filename).ok_or_else(|| {
                AppError::Usage(format!(
                    "{filename} does not start with `ifg-`; pass --name NAME to choose the command name"
                ))
            })?,
        },
    };
    extensions::reject_builtin(&name)?;
    let source_dir = if meta.is_dir() {
        path.clone()
    } else {
        path.parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."))
    };
    extensions::check_installable_executable(&name, &source_dir.join(&filename))?;
    let _lock = extensions::lock()?;
    refuse_existing(&name, force)?;

    let metadata = match &prepared {
        Some(prepared) => Metadata {
            name: name.clone(),
            ..prepared.clone()
        },
        None => Metadata {
            name: name.clone(),
            version: "0.0.0".into(),
            executable: filename.clone(),
            source: Source::Local,
            origin: None,
            tag: None,
        },
    };
    let staging = Staging::new(&name)?;
    if prepared.is_some() {
        let canonical = |path: &Path| {
            path.canonicalize()
                .map_err(|e| AppError::Io(format!("could not resolve {}: {e}", path.display())))
        };
        if canonical(staging.path())?.starts_with(canonical(&source_dir)?) {
            return Err(AppError::Usage(
                "the extension source directory contains the installation directory".into(),
            ));
        }
        extensions::copy_tree(&source_dir, staging.path())?;
    } else {
        // Selecting a file does not grant permission to copy its siblings.
        std::fs::copy(&path, staging.path().join(&filename))
            .map_err(|e| AppError::Io(format!("could not copy {}: {e}", path.display())))?;
    }
    // The metadata is rewritten after the copy: `--name` may have renamed the
    // command, and the installed copy must describe itself, not the source.
    std::fs::write(
        staging.path().join(extensions::METADATA_FILE),
        extensions::metadata_text(&metadata)?,
    )
    .map_err(|error| AppError::Io(format!("could not write the metadata: {error}")))?;
    staging.commit(&name)?;
    output::line!("Installed {name} {} from {source}.", metadata.version);
    output::line!("Run it with `ifg {name} …` or `ifg extension exec {name} -- …`.");
    Ok(())
}

/// Read the metadata of a prepared extension directory (`extension create`
/// output, or a checkout being developed). The program must be inside it.
fn prepared_extension(dir: &Path) -> Result<Metadata, AppError> {
    let path = dir.join(extensions::METADATA_FILE);
    let text = std::fs::read_to_string(&path).map_err(|error| {
        AppError::Usage(format!(
            "{} is a directory without a {}: {error}; pass the executable file instead",
            dir.display(),
            extensions::METADATA_FILE
        ))
    })?;
    let metadata = extensions::parse_metadata(&text).map_err(|error| {
        AppError::Usage(format!("invalid {}: {error}", extensions::METADATA_FILE))
    })?;
    extensions::validate_name(&metadata.name)?;
    if !extensions::is_plain_file_name(&metadata.executable) {
        return Err(AppError::Usage(format!(
            "executable '{}' must be a plain file name inside the extension directory",
            metadata.executable
        )));
    }
    Ok(metadata)
}

/// Refuse to replace an installed extension unless `--force` was passed.
fn refuse_existing(name: &str, force: bool) -> Result<(), AppError> {
    if force {
        return Ok(());
    }
    let dir = extensions::extension_dir(name)?;
    if dir.exists() {
        return Err(AppError::Other(format!(
            "{name} is already installed; pass --force to replace it"
        )));
    }
    Ok(())
}
/// Download and install one release asset. Everything that can fail — the
/// release lookup, the asset choice, the download, the checksum — happens in
/// the staging directory, so the installed version is untouched on any error.
async fn install_remote(
    cli: &Cli,
    remote: &RemoteSource,
    name: &str,
    tag: Option<&str>,
    force: bool,
) -> Result<(), AppError> {
    extensions::reject_builtin(name)?;
    let _lock = extensions::lock()?;
    refuse_existing(name, force)?;
    let fetched = fetch(cli, remote, name, tag).await?;
    output::line!(
        "Installed {name} {} from {} ({}).",
        fetched.version,
        remote.label(),
        fetched.tag
    );
    output::line!("Run it with `ifg {name} …` or `ifg extension exec {name} -- …`.");
    Ok(())
}

/// What a successful download produced.
struct Fetched {
    version: String,
    tag: String,
    asset: String,
    asset_sha256: Option<String>,
}

/// The release-asset pipeline: find the release, choose this platform's
/// asset, download it, verify it, unpack it and move it into place.
async fn fetch(
    cli: &Cli,
    remote: &RemoteSource,
    name: &str,
    tag: Option<&str>,
) -> Result<Fetched, AppError> {
    let ctx = super::bootstrap(cli)?;
    let releases = ctx.client.releases(&remote.owner, &remote.repo);
    let release = match tag {
        Some(tag) => releases
            .get_by_tag(tag)
            .await?
            .ok_or_else(|| AppError::NotFound(release_missing(remote, tag)))?,
        None => releases
            .list()
            .limit(1)
            .collect()
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| {
                AppError::NotFound(format!(
                    "{} has no releases; publish a release with an ifg-{name}-<target> asset first",
                    remote.label()
                ))
            })?,
    };
    if release.is_draft {
        return Err(AppError::NotFound(format!(
            "release {} in {} is a draft; publish it before installing",
            release.tag_name,
            remote.label()
        )));
    }
    let assets = releases.assets(release.id).await?;
    let filenames: Vec<String> = assets.iter().map(|asset| asset.filename.clone()).collect();
    let chosen = extension_asset::select(name, &filenames)?;
    let asset = assets
        .iter()
        .find(|asset| asset.filename == chosen.filename)
        .expect("select only returns names that are in the list");
    let asset_name = asset.filename.clone();
    let expected = asset.sha256.clone();

    let staging = Staging::new(name)?;
    let archive = staging.path().join(".download");
    save_asset(&ctx, remote, asset.id, &archive).await?;
    verify(&archive, expected.as_deref(), &asset.filename)?;
    extension_asset::unpack(name, chosen.packing, &archive, staging.path())?;
    let _ = std::fs::remove_file(&archive);

    let metadata = Metadata {
        name: name.to_string(),
        version: extension_asset::version_from_tag(&release.tag_name),
        executable: extension_asset::executable_name(name),
        source: Source::Remote,
        origin: Some(remote.label()),
        tag: Some(release.tag_name.clone()),
    };
    std::fs::write(
        staging.path().join(extensions::METADATA_FILE),
        extensions::metadata_text(&metadata)?,
    )
    .map_err(|error| AppError::Io(format!("could not write the metadata: {error}")))?;
    staging.commit(name)?;
    Ok(Fetched {
        version: metadata.version,
        tag: release.tag_name,
        asset: asset_name,
        asset_sha256: expected,
    })
}

fn release_missing(remote: &RemoteSource, tag: &str) -> String {
    format!("release {tag} not found in {}", remote.label())
}

/// Stream one asset to `target`. The body goes to disk incrementally, so a
/// large binary never sits in memory.
async fn save_asset(
    ctx: &super::CommandContext,
    remote: &RemoteSource,
    asset: i64,
    target: &Path,
) -> Result<(), AppError> {
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;
    let response = ctx
        .client
        .releases(&remote.owner, &remote.repo)
        .download(asset)
        .await?;
    let mut file = tokio::fs::File::create(target)
        .await
        .map_err(|error| AppError::Io(format!("could not create {}: {error}", target.display())))?;
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk =
            chunk.map_err(|error| AppError::Other(format!("download interrupted: {error}")))?;
        file.write_all(&chunk).await.map_err(|error| {
            AppError::Io(format!("could not write {}: {error}", target.display()))
        })?;
    }
    file.flush()
        .await
        .map_err(|error| AppError::Io(format!("could not write {}: {error}", target.display())))?;
    Ok(())
}

/// Check the downloaded bytes against the digest the server recorded. A
/// release asset with no recorded digest is refused: an unverifiable binary is
/// not something to install silently.
fn verify(path: &Path, expected: Option<&str>, filename: &str) -> Result<(), AppError> {
    let Some(expected) = expected else {
        return Err(AppError::Other(format!(
            "release asset {filename} has no recorded SHA-256, so it cannot be verified; \
             re-upload it so the server records a digest"
        )));
    };
    let actual = extension_asset::sha256_file(path)?;
    if !expected.eq_ignore_ascii_case(&actual) {
        return Err(AppError::Other(format!(
            "SHA-256 mismatch for {filename}: expected {expected}, got {actual}; nothing was installed"
        )));
    }
    Ok(())
}
// --- remove, create, upgrade ------------------------------------------------

fn remove(name: &str, yes: bool) -> Result<(), AppError> {
    // Validate before asking: a bad name is a usage error, not a question.
    let dir = extensions::extension_dir(name)?;
    if !dir.is_dir() {
        return Err(AppError::NotFound(format!(
            "extension '{name}' is not installed; run `ifg extension list`"
        )));
    }
    if !yes && !super::confirm(&format!("Remove extension '{name}'?"))? {
        output::line!("Aborted.");
        return Ok(());
    }
    extensions::remove(name)?;
    output::line!("Removed {name}.");
    Ok(())
}

/// Write a minimal, runnable extension into `./ifg-<name>`: a program that
/// echoes its arguments, a metadata file and a README. Nothing is installed
/// and nothing is executed.
fn create(name: &str) -> Result<(), AppError> {
    extensions::validate_name(name)?;
    extensions::reject_builtin(name)?;
    let dir = PathBuf::from(format!("ifg-{name}"));
    if dir.exists() {
        return Err(AppError::Other(format!(
            "{} already exists; choose another name or remove it",
            dir.display()
        )));
    }
    let executable = if cfg!(windows) {
        format!("ifg-{name}.exe")
    } else {
        format!("ifg-{name}")
    };
    std::fs::create_dir(&dir)
        .map_err(|error| AppError::Io(format!("could not create {}: {error}", dir.display())))?;
    let metadata = Metadata {
        name: name.to_string(),
        version: "0.1.0".into(),
        executable: executable.clone(),
        source: Source::Local,
        origin: None,
        tag: None,
    };
    write_file(
        &dir.join(extensions::METADATA_FILE),
        &extensions::metadata_text(&metadata)?,
    )?;
    write_file(&dir.join("README.md"), &readme(name))?;
    #[cfg(windows)]
    {
        write_file(
            &dir.join("main.rs"),
            r#"fn main() {
    for argument in std::env::args_os().skip(1) {
        println!("{}", argument.to_string_lossy());
    }
}
"#,
        )?;
        output::line!(
            "Build the Windows template first: rustc ifg-{name}/main.rs -o ifg-{name}/{executable}"
        );
    }
    #[cfg(not(windows))]
    let program = dir.join(&executable);
    #[cfg(not(windows))]
    write_file(&program, &template_program(name))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).map_err(
            |error| {
                AppError::Io(format!(
                    "could not make {} executable: {error}",
                    program.display()
                ))
            },
        )?;
    }
    output::line!(
        "Created {}. Run `ifg extension install ./{}`, then `ifg {name} one two`.",
        dir.display(),
        dir.display()
    );
    Ok(())
}

fn write_file(path: &Path, text: &str) -> Result<(), AppError> {
    std::fs::write(path, text)
        .map_err(|error| AppError::Io(format!("could not write {}: {error}", path.display())))
}

/// The shell template. It prints each argument on its own line so the first
/// run shows exactly what arrived, and never evaluates an argument.
#[cfg(not(windows))]
fn template_program(name: &str) -> String {
    let mut out = String::new();
    out.push_str("#!/bin/sh\n");
    out.push_str("# ifg extension template. Replace the body with your program; ifg runs\n");
    out.push_str("# it directly, so $@ arrives exactly as the user typed it.\n");
    out.push_str("set -eu\n");
    out.push_str("if [ \"$#\" -eq 0 ]; then\n");
    out.push_str(&format!("\tprintf 'ifg-{name} (no arguments)\\n'\n"));
    out.push_str("\texit 0\n");
    out.push_str("fi\n");
    out.push_str("for arg in \"$@\"; do\n");
    out.push_str("\tprintf '%s\\n' \"$arg\"\n");
    out.push_str("done\n");
    out
}

fn readme(name: &str) -> String {
    let mut out = String::new();
    out.push_str(&format!("# ifg-{name}\n\n"));
    out.push_str("An ifg extension. `ifg` runs the executable directly, so arguments arrive\n");
    out.push_str("exactly as typed and the exit status is passed through.\n\n");
    out.push_str("```bash\n");
    #[cfg(windows)]
    out.push_str(&format!(
        "rustc ifg-{name}/main.rs -o ifg-{name}/ifg-{name}.exe\n"
    ));
    out.push_str(&format!("ifg extension install ./ifg-{name}\n"));
    out.push_str(&format!("ifg {name} one two\n"));
    out.push_str("ifg extension remove ");
    out.push_str(name);
    out.push_str("\n```\n\n");
    out.push_str("`extension.toml` names the program ifg runs. Keep the executable inside\n");
    out.push_str("this directory: nothing outside it is ever discovered.\n");
    out
}
/// One resolved release asset that an upgrade would install.
#[derive(Debug, Clone)]
struct UpgradeTarget {
    tag: String,
    version: String,
    asset: String,
    asset_sha256: Option<String>,
}

impl UpgradeTarget {
    fn json(&self) -> Value {
        json!({
            "tag": self.tag,
            "version": self.version,
            "asset": self.asset,
            "asset_sha256": self.asset_sha256,
        })
    }
}

/// Details shared by every outcome of one upgrade attempt.
#[derive(Debug, Clone)]
struct UpgradeInfo {
    from_version: String,
    to_version: Option<String>,
    source: &'static str,
    origin: Option<String>,
    installed_tag: Option<String>,
    target: Option<UpgradeTarget>,
    source_verification: Value,
    reason: Option<String>,
}

/// Structured row for one extension in `extension upgrade --json`.
#[allow(clippy::too_many_arguments)]
fn upgrade_row(
    name: &str,
    action: &str,
    ok: bool,
    dry_run: bool,
    info: Option<&UpgradeInfo>,
    reason: Option<&str>,
    error: Option<&AppError>,
) -> Value {
    let verification = match info {
        Some(info) => super::distribution::verification(info.source_verification.clone()),
        None => super::distribution::verification(super::distribution::source_report(
            "not_checked",
            None,
            "the extension metadata could not be read, so no source was inspected",
        )),
    };
    json!({
        "name": name,
        "ok": ok,
        "action": action,
        "dry_run": dry_run,
        "from_version": info.map(|i| i.from_version.clone()),
        "to_version": info.and_then(|i| i.to_version.clone()),
        "source": info.map(|i| i.source),
        "origin": info.and_then(|i| i.origin.clone()),
        "installed_tag": info.and_then(|i| i.installed_tag.clone()),
        "target": info.and_then(|i| i.target.as_ref().map(UpgradeTarget::json)),
        "verification": verification,
        "reason": reason.or_else(|| info.and_then(|i| i.reason.as_deref())),
        "error": error.map(|error| error.json_report()["error"].clone()),
    })
}

/// Upgrade one extension, or every remote one with `--all`. A local install
/// has no release to fetch from, so it is reported and skipped rather than
/// silently re-copied from a path that may be gone.
async fn upgrade(
    cli: &Cli,
    name: Option<&str>,
    all: bool,
    tag: Option<&str>,
    dry_run: bool,
) -> Result<(), AppError> {
    let names: Vec<String> = if all {
        if name.is_some() {
            return Err(AppError::Usage(
                "--all upgrades every extension; do not also name one".into(),
            ));
        }
        let mut names = Vec::new();
        for entry in extensions::list()? {
            if entry.error.is_none() {
                names.push(entry.name);
            }
        }
        names
    } else {
        let name = name.ok_or_else(|| AppError::Usage("name an extension or pass --all".into()))?;
        vec![name.to_string()]
    };
    if names.is_empty() {
        if cli.structured() {
            super::show(cli, &Value::Array(Vec::new()));
        } else {
            output::line!("No extensions installed.");
        }
        return Ok(());
    }
    let structured = cli.structured();
    let mut upgraded = 0usize;
    let mut skipped = 0usize;
    let mut failed: Vec<String> = Vec::new();
    let mut rows: Vec<Value> = Vec::new();
    let mut local_refusal: Option<AppError> = None;
    for name in &names {
        match upgrade_one(cli, name, tag, dry_run).await {
            Ok(Outcome::Upgraded(info)) => {
                let to = info.to_version.clone().unwrap_or_default();
                if !structured {
                    output::line!("Upgraded {name} {} -> {to}.", info.from_version);
                }
                upgraded += 1;
                rows.push(upgrade_row(
                    name,
                    "upgraded",
                    true,
                    dry_run,
                    Some(&info),
                    None,
                    None,
                ));
            }
            Ok(Outcome::WouldUpgrade(info)) => {
                let to = info.to_version.clone().unwrap_or_default();
                if !structured {
                    output::line!(
                        "{name} {} -> {to} would be installed (--dry-run).",
                        info.from_version
                    );
                }
                upgraded += 1;
                rows.push(upgrade_row(
                    name,
                    "would_upgrade",
                    true,
                    dry_run,
                    Some(&info),
                    None,
                    None,
                ));
            }
            Ok(Outcome::Current(info)) => {
                let version = info.from_version.clone();
                if !structured {
                    output::line!("{name} {version} is already the newest release.");
                }
                skipped += 1;
                rows.push(upgrade_row(
                    name,
                    "current",
                    true,
                    dry_run,
                    Some(&info),
                    None,
                    None,
                ));
            }
            Ok(Outcome::Local(info)) => {
                // Naming one local extension is a mistake worth failing on;
                // `--all` just reports it and moves on.
                if !all && !structured {
                    return Err(AppError::Other(format!(
                        "{name} was installed from a local path, so there is no release to upgrade from; reinstall it from that path instead"
                    )));
                }
                if !structured {
                    output::line!(
                        "Skipped {name}: installed from a local path, so there is nothing to fetch."
                    );
                } else if !all {
                    local_refusal = Some(AppError::Other(format!(
                        "{name} was installed from a local path, so there is no release to upgrade from; reinstall it from that path instead"
                    )));
                }
                skipped += 1;
                rows.push(upgrade_row(
                    name,
                    "skipped",
                    true,
                    dry_run,
                    Some(&info),
                    None,
                    None,
                ));
            }
            // One failure does not stop `--all`; it is reported, the rest
            // still upgrade, and the command ends non-zero so a partial run
            // is never mistaken for a complete one. A single named extension
            // fails the command immediately (unless structured output needs
            // the row, which is still followed by a non-zero exit).
            Err(error) if all || structured => {
                if !structured {
                    eprintln!("ifg: {name}: {error}");
                }
                failed.push(name.clone());
                let info = extensions::load(name)
                    .ok()
                    .and_then(|installed| installed.metadata)
                    .map(|metadata| UpgradeInfo {
                        from_version: metadata.version,
                        to_version: None,
                        source: metadata.source.as_str(),
                        origin: metadata.origin,
                        installed_tag: metadata.tag,
                        target: None,
                        source_verification: super::distribution::source_report(
                            "not_verified",
                            Some(false),
                            "the upgrade failed before source verification completed",
                        ),
                        reason: Some(error.to_string()),
                    });
                rows.push(upgrade_row(
                    name,
                    "failed",
                    false,
                    dry_run,
                    info.as_ref(),
                    Some(&error.to_string()),
                    Some(&error),
                ));
            }
            Err(error) => return Err(error),
        }
    }
    if structured {
        super::show(cli, &Value::Array(rows));
        if let Some(error) = local_refusal {
            return Err(error);
        }
        if !failed.is_empty() {
            return Err(AppError::Other(format!(
                "{} of {} extensions could not be upgraded: {}; the installed versions still run",
                failed.len(),
                names.len(),
                failed.join(", ")
            )));
        }
        return Ok(());
    }
    if all {
        if !structured {
            output::line!(
                "{upgraded} upgraded, {skipped} skipped, {} failed.",
                failed.len()
            );
        }
        if !failed.is_empty() {
            return Err(AppError::Other(format!(
                "{} of {} extensions could not be upgraded: {}; the installed versions still run",
                failed.len(),
                names.len(),
                failed.join(", ")
            )));
        }
    }
    Ok(())
}

enum Outcome {
    Upgraded(UpgradeInfo),
    /// A dry run: the release and asset resolved, nothing was downloaded.
    WouldUpgrade(UpgradeInfo),
    Current(UpgradeInfo),
    Local(UpgradeInfo),
}

async fn upgrade_one(
    cli: &Cli,
    name: &str,
    tag: Option<&str>,
    dry_run: bool,
) -> Result<Outcome, AppError> {
    let installed = extensions::load(name)?;
    let metadata = installed.metadata()?;
    if metadata.source != Source::Remote {
        return Ok(Outcome::Local(UpgradeInfo {
            from_version: metadata.version.clone(),
            to_version: None,
            source: "local",
            origin: None,
            installed_tag: metadata.tag.clone(),
            target: None,
            source_verification: super::distribution::source_report(
                "not_applicable",
                None,
                "installed from a local path; there is no remote source to verify",
            ),
            reason: Some(
                "installed from a local path, so there is no release to upgrade from; reinstall it from that path instead"
                    .to_string(),
            ),
        }));
    }
    let origin = metadata.origin.clone().ok_or_else(|| {
        AppError::Other(format!(
            "extension '{name}' records no origin repository, so it cannot be upgraded; \
             reinstall it from OWNER/REPO"
        ))
    })?;
    let remote = RemoteSource::parse(&origin).ok_or_else(|| {
        AppError::Other(format!(
            "extension '{name}' records an origin ({origin}) that is not OWNER/REPO"
        ))
    })?;
    if dry_run {
        // A dry run only reads: it resolves the release and the asset but
        // never downloads or swaps anything.
        let ctx = super::bootstrap(cli)?;
        let release = resolve_release(&ctx, &remote, name, tag).await?;
        if release.asset_sha256.is_none() {
            return Err(AppError::Other(format!(
                "release asset {} has no recorded SHA-256, so it cannot be verified; re-upload it so the server records a digest",
                release.asset
            )));
        }
        let verification = super::distribution::source_report(
            "digest_recorded_not_verified",
            None,
            "preview resolved the release asset and its recorded SHA-256 without downloading anything; a real upgrade verifies the downloaded bytes against it",
        );
        let same = release.version == metadata.version;
        let info = UpgradeInfo {
            from_version: metadata.version.clone(),
            to_version: Some(release.version.clone()),
            source: "remote",
            origin: Some(origin),
            installed_tag: metadata.tag.clone(),
            target: Some(release),
            source_verification: verification,
            reason: same.then(|| "resolved release is the installed version".to_string()),
        };
        return Ok(if same {
            Outcome::Current(info)
        } else {
            Outcome::WouldUpgrade(info)
        });
    }
    // Hold the store lock across the download and the swap. Two concurrent
    // upgrades must serialize: without the lock the second one's backup
    // rename can strand a `.backup-*` directory and lose the installed
    // version. `install_remote` takes the same lock.
    let _lock = extensions::lock()?;
    // Re-read under the lock: another process may have upgraded already, and
    // the version we compared above may be stale.
    let previous = extensions::load(name)?
        .metadata()
        .map(|metadata| metadata.version.clone())
        .unwrap_or_else(|_| metadata.version.clone());
    let fetched = fetch(cli, &remote, name, tag).await?;
    let verification = super::distribution::source_report(
        "digest_verified",
        Some(true),
        "downloaded release asset matched the SHA-256 recorded on the release",
    );
    let target = UpgradeTarget {
        tag: fetched.tag.clone(),
        version: fetched.version.clone(),
        asset: fetched.asset.clone(),
        asset_sha256: fetched.asset_sha256.clone(),
    };
    let same = fetched.version == previous;
    let info = UpgradeInfo {
        from_version: previous.clone(),
        to_version: Some(fetched.version.clone()),
        source: "remote",
        origin: Some(origin),
        installed_tag: metadata.tag.clone(),
        target: Some(target),
        source_verification: verification,
        reason: same.then(|| "already at the resolved release version".to_string()),
    };
    Ok(if same {
        Outcome::Current(info)
    } else {
        Outcome::Upgraded(info)
    })
}

/// Resolve the release an upgrade would use, without downloading it.
async fn resolve_release(
    ctx: &super::CommandContext,
    remote: &RemoteSource,
    name: &str,
    tag: Option<&str>,
) -> Result<UpgradeTarget, AppError> {
    let releases = ctx.client.releases(&remote.owner, &remote.repo);
    let release = match tag {
        Some(tag) => releases
            .get_by_tag(tag)
            .await?
            .ok_or_else(|| AppError::NotFound(release_missing(remote, tag)))?,
        None => releases
            .list()
            .limit(1)
            .collect()
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| AppError::NotFound(format!("{} has no releases", remote.label())))?,
    };
    let assets = releases.assets(release.id).await?;
    let filenames: Vec<String> = assets.iter().map(|asset| asset.filename.clone()).collect();
    let chosen = extension_asset::select(name, &filenames)?;
    let asset_sha256 = assets
        .iter()
        .find(|asset| asset.filename == chosen.filename)
        .and_then(|asset| asset.sha256.clone())
        .filter(|value| !value.is_empty());
    Ok(UpgradeTarget {
        version: extension_asset::version_from_tag(&release.tag_name),
        tag: release.tag_name,
        asset: chosen.filename,
        asset_sha256,
    })
}

// --- discovery: search and browse -------------------------------------------

/// Default and maximum number of candidates `extension search` reports.
const SEARCH_DEFAULT_LIMIT: u64 = 30;
const SEARCH_MAX_LIMIT: u64 = 100;
/// Repository topics that mark an extension candidate.
const EXTENSION_TOPICS: &[&str] = &["ifg-extension", "ifg"];

/// The extension name a repository name suggests, when it is `ifg-<name>`
/// with a valid extension name after the prefix.
fn extension_name_from_repo(repo: &str) -> Option<String> {
    let name = repo.strip_prefix("ifg-")?;
    extensions::validate_name(name)
        .ok()
        .map(|()| name.to_string())
}

/// One repository's detail fields that matter for discovery, or the reason
/// they could not be read.
struct RepoDetail {
    description: String,
    topics: Vec<String>,
    archived: bool,
    error: Option<String>,
}

async fn fetch_repo_detail(ctx: &super::CommandContext, owner: &str, repo: &str) -> RepoDetail {
    match ctx.client.repos().get_raw(owner, repo).await {
        Ok(value) => RepoDetail {
            description: value["description"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            topics: value["topics"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
            archived: value["archived"].as_bool().unwrap_or(false),
            error: None,
        },
        Err(error) => RepoDetail {
            description: String::new(),
            topics: Vec::new(),
            archived: false,
            error: Some(error.to_string()),
        },
    }
}

/// A valid repository owner/name pair from one search hit.
fn repo_from_hit(hit: &Value) -> Option<(String, String)> {
    let owner = hit["repo_owner"].as_str()?.trim();
    let repo = hit["repo_name"]
        .as_str()
        .or_else(|| hit["title"].as_str())?
        .trim();
    let valid = |part: &str| {
        !part.is_empty()
            && part.len() <= 255
            && !part
                .chars()
                .any(|c| c.is_control() || matches!(c, '/' | '\\' | '?' | '#') || c.is_whitespace())
    };
    (valid(owner) && valid(repo)).then(|| (owner.to_string(), repo.to_string()))
}

fn matched_topic(topics: &[String]) -> Option<String> {
    topics
        .iter()
        .find(|topic| {
            EXTENSION_TOPICS
                .iter()
                .any(|known| topic.eq_ignore_ascii_case(known))
        })
        .cloned()
}

/// Build one discovery row: combine the name convention, topics and release
/// information, and say whether compatibility is confirmed or the repository
/// is only a candidate.
async fn evaluate_candidate(
    ctx: &super::CommandContext,
    owner: &str,
    repo: &str,
    detail: &RepoDetail,
) -> Value {
    let triple = extension_asset::target_triple();
    let name = extension_name_from_repo(repo);
    let ifg_prefix = name.is_some();
    let starts_ifg = repo.starts_with("ifg-");
    let topic = matched_topic(&detail.topics);
    let extension_topic = topic.is_some();

    let mut reasons: Vec<String> = Vec::new();
    if ifg_prefix {
        reasons.push("name starts with ifg-".to_string());
    } else if starts_ifg {
        reasons.push(
            "name after ifg- is not a valid extension name (1-64 of a-z, 0-9, '.', '_' or '-')"
                .to_string(),
        );
    } else {
        reasons.push("name does not start with ifg-".to_string());
    }
    if let Some(topic) = &topic {
        reasons.push(format!("topic {topic}"));
    }
    if detail.archived {
        reasons.push("repository is archived".to_string());
    }
    if let Some(error) = &detail.error {
        reasons.push(format!("repository details unavailable: {error}"));
    }

    let mut release_found = false;
    let mut release_published = false;
    let mut asset_match = false;
    let mut digest_recorded = false;
    let mut release_tag: Option<String> = None;
    let mut release_prerelease = false;
    let mut release_draft = false;
    let mut asset_name: Option<String> = None;
    let mut asset_sha256: Option<String> = None;

    match ctx
        .client
        .releases(owner, repo)
        .list()
        .limit(1)
        .collect()
        .await
    {
        Ok(releases) => match releases.into_iter().next() {
            Some(release) => {
                release_found = true;
                release_tag = Some(release.tag_name.clone());
                release_prerelease = release.is_prerelease;
                release_draft = release.is_draft;
                if release.is_draft {
                    reasons.push(format!("newest release {} is a draft", release.tag_name));
                } else {
                    release_published = true;
                    match ctx.client.releases(owner, repo).assets(release.id).await {
                        Ok(assets) => {
                            if let Some(extension_name) = &name {
                                let filenames: Vec<String> =
                                    assets.iter().map(|asset| asset.filename.clone()).collect();
                                match extension_asset::select(extension_name, &filenames) {
                                    Ok(chosen) => {
                                        asset_match = true;
                                        let asset = assets
                                            .iter()
                                            .find(|asset| asset.filename == chosen.filename)
                                            .expect("select returns a name from the list");
                                        let sha =
                                            asset.sha256.clone().filter(|value| !value.is_empty());
                                        if let Some(sha) = &sha {
                                            digest_recorded = true;
                                            reasons.push(format!(
                                                "release asset {} matches {triple}",
                                                chosen.filename
                                            ));
                                            reasons.push("SHA-256 recorded".to_string());
                                            asset_sha256 = Some(sha.clone());
                                        } else {
                                            reasons.push(format!(
                                                "release asset {} has no recorded SHA-256",
                                                chosen.filename
                                            ));
                                        }
                                        asset_name = Some(chosen.filename);
                                    }
                                    Err(error) => reasons.push(error.to_string()),
                                }
                            } else {
                                reasons.push(
                                    "cannot match release assets without a valid ifg-<name> repository name"
                                        .to_string(),
                                );
                            }
                        }
                        Err(error) => {
                            reasons.push(format!("release assets unavailable: {error}"));
                        }
                    }
                }
            }
            None => reasons.push("no published release".to_string()),
        },
        Err(error) => reasons.push(format!("release information unavailable: {error}")),
    }

    let compatible =
        ifg_prefix && release_found && release_published && asset_match && digest_recorded;
    let release = if release_found {
        json!({
            "tag_name": release_tag,
            "is_draft": release_draft,
            "is_prerelease": release_prerelease,
            "asset": asset_name,
            "asset_sha256": asset_sha256,
        })
    } else {
        Value::Null
    };
    json!({
        "owner": owner,
        "repo": repo,
        "repository": format!("{owner}/{repo}"),
        "name": name,
        "description": detail.description,
        "topics": detail.topics,
        "status": if compatible { "compatible" } else { "candidate" },
        "compatible": compatible,
        "checks": {
            "ifg_prefix": ifg_prefix,
            "extension_topic": extension_topic,
            "release_found": release_found,
            "release_published": release_published,
            "asset_match": asset_match,
            "digest_recorded": digest_recorded,
            "archived": detail.archived,
        },
        "release": release,
        "target": triple,
        "reasons": reasons,
    })
}

fn search_limit(limit: Option<u64>) -> Result<u64, AppError> {
    let limit = limit.unwrap_or(SEARCH_DEFAULT_LIMIT);
    if limit == 0 || limit > SEARCH_MAX_LIMIT {
        return Err(AppError::Usage(format!(
            "--limit must be between 1 and {SEARCH_MAX_LIMIT}"
        )));
    }
    Ok(limit)
}

/// `ifg extension search`: read-only discovery. It reads repository search,
/// each candidate's detail and its releases; it never installs or runs a
/// program.
async fn search(
    cli: &Cli,
    query: Option<&str>,
    owner: Option<&str>,
    page: Option<u64>,
    limit: Option<u64>,
) -> Result<(), AppError> {
    let page = page.unwrap_or(1);
    if page == 0 {
        return Err(AppError::Usage("--page must be 1 or greater".into()));
    }
    let limit = search_limit(limit)?;
    let ctx = super::bootstrap(cli)?;
    let repo_filter = match cli.repo.as_deref() {
        Some(raw) => Some(context::resolve_repo(Some(raw), &ctx.host)?),
        None => None,
    };
    if let (Some(repo), Some(owner)) = (&repo_filter, owner) {
        if !repo.owner.eq_ignore_ascii_case(owner) {
            return Err(AppError::Usage(format!(
                "-R targets {}/{}, which is not under --owner {owner}",
                repo.owner, repo.name
            )));
        }
    }

    let mut rows: Vec<Value> = Vec::new();
    if let Some(repo) = repo_filter {
        if query.is_some_and(|text| !text.trim().is_empty()) {
            return Err(AppError::Usage(
                "a search query cannot be combined with -R; -R inspects one repository".into(),
            ));
        }
        if page == 1 {
            let detail = fetch_repo_detail(&ctx, &repo.owner, &repo.name).await;
            rows.push(evaluate_candidate(&ctx, &repo.owner, &repo.name, &detail).await);
        }
    } else {
        let skip = (page - 1).saturating_mul(limit);
        let need = skip.saturating_add(limit) as usize;
        let per_page = limit.min(SEARCH_MAX_LIMIT);
        let owner_filter = owner.map(|value| value.to_ascii_lowercase());
        let text = query
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .unwrap_or("ifg");
        let mut seen: HashSet<String> = HashSet::new();
        let mut page_no = 1u64;
        let mut fetched_pages = 0u32;
        'pages: loop {
            if fetched_pages >= 100 {
                break;
            }
            fetched_pages += 1;
            let filters = SearchQuery {
                q: text.to_string(),
                kind: Some("repos".to_string()),
                author: owner.map(str::to_string),
                ..Default::default()
            };
            let envelope = ctx
                .client
                .search()
                .page(&filters, page_no, per_page)
                .await
                .map_err(|error| {
                    super::map_unavailable(error, "repository search", "extension search")
                })?;
            let results = envelope["results"].as_array().cloned().unwrap_or_default();
            let received = results.len();
            for hit in &results {
                let Some((hit_owner, hit_repo)) = repo_from_hit(hit) else {
                    continue;
                };
                if let Some(wanted) = &owner_filter {
                    if !hit_owner.eq_ignore_ascii_case(wanted) {
                        continue;
                    }
                }
                let key = format!(
                    "{}/{}",
                    hit_owner.to_ascii_lowercase(),
                    hit_repo.to_ascii_lowercase()
                );
                if !seen.insert(key) {
                    continue;
                }
                let detail = fetch_repo_detail(&ctx, &hit_owner, &hit_repo).await;
                let is_candidate = extension_name_from_repo(&hit_repo).is_some()
                    || matched_topic(&detail.topics).is_some();
                if !is_candidate {
                    continue;
                }
                let row = evaluate_candidate(&ctx, &hit_owner, &hit_repo, &detail).await;
                rows.push(row);
                if rows.len() >= need {
                    break 'pages;
                }
            }
            if received == 0 || received < per_page as usize {
                break;
            }
            page_no += 1;
        }
        rows = rows
            .into_iter()
            .skip(skip as usize)
            .take(limit as usize)
            .collect();
    }

    if cli.structured() {
        super::show(cli, &Value::Array(rows));
        return Ok(());
    }
    if rows.is_empty() {
        output::line!("No extension candidates found.");
        return Ok(());
    }
    let table: Vec<Vec<String>> = rows
        .iter()
        .map(|row| {
            let status = row["status"].as_str().unwrap_or("candidate");
            let name = row["name"].as_str().unwrap_or("-");
            let repository = row["repository"].as_str().unwrap_or("-");
            let release = row["release"]["tag_name"].as_str().unwrap_or("-");
            let reasons: Vec<String> = row["reasons"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            vec![
                status.to_string(),
                name.to_string(),
                repository.to_string(),
                release.to_string(),
                reasons.join("; "),
            ]
        })
        .collect();
    output::print_table(
        &["STATUS", "EXTENSION", "REPOSITORY", "RELEASE", "DETAILS"],
        &table,
    );
    Ok(())
}

fn url_segment(value: &str) -> String {
    ifg_client::path_segment(value)
}

/// `ifg extension browse`: open the web search page, or one repository's
/// releases page with `-R`. With `--no-browser` only the URL is printed.
async fn browse(
    cli: &Cli,
    query: Option<&str>,
    owner: Option<&str>,
    no_browser: bool,
) -> Result<(), AppError> {
    let ctx = super::bootstrap(cli)?;
    let base = ctx.host.url.trim_end_matches('/').to_string();
    let url = if cli.repo.is_some() {
        if query.is_some_and(|text| !text.trim().is_empty()) {
            return Err(AppError::Usage(
                "a search query cannot be combined with -R; -R opens one repository".into(),
            ));
        }
        let repo = context::resolve_repo(cli.repo.as_deref(), &ctx.host)?;
        if let Some(owner) = owner {
            if !repo.owner.eq_ignore_ascii_case(owner) {
                return Err(AppError::Usage(format!(
                    "-R targets {}/{}, which is not under --owner {owner}",
                    repo.owner, repo.name
                )));
            }
        }
        format!(
            "{base}/{}/{}/releases",
            url_segment(&repo.owner),
            url_segment(&repo.name)
        )
    } else {
        let text = query
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .unwrap_or("ifg-");
        let combined = match owner {
            Some(owner) => format!("{text} author:{owner}"),
            None => text.to_string(),
        };
        let mut url = url::Url::parse(&format!("{base}/search"))
            .map_err(|error| AppError::Other(format!("could not build the search URL: {error}")))?;
        url.query_pairs_mut()
            .append_pair("q", &combined)
            .append_pair("type", "repos");
        url.to_string()
    };

    if cli.structured() {
        let opened = if no_browser {
            false
        } else {
            match web::launch(&url) {
                Ok(()) => true,
                Err(error) => {
                    eprintln!("ifg: could not open a browser ({error}); visit the URL above");
                    false
                }
            }
        };
        super::show(cli, &json!({"url": url, "opened": opened}));
        return Ok(());
    }
    if no_browser {
        output::line!("{url}");
        Ok(())
    } else {
        web::open(&url)
    }
}
