//! Server-side forks and local Git clone and remote setup.

use std::path::Path;
use std::process::Stdio;

use serde::Deserialize;
use serde_json::{json, Value};

use super::{display_owner, http_clone_url, CommandContext, Owner};
use crate::cli::Cli;
use crate::cmd::repo_publish::shell_quote;
use crate::context::{resolve_repo, RepoContext};
use crate::error::AppError;
use crate::output;

pub(super) struct ForkArgs<'a> {
    pub org: Option<&'a str>,
    pub remote: Option<&'a str>,
    pub name: Option<&'a str>,
    pub default_branch_only: bool,
    pub clone: bool,
}

pub(super) async fn fork(
    ctx: &CommandContext,
    cli: &Cli,
    source: &RepoContext,
    args: ForkArgs<'_>,
) -> Result<(), AppError> {
    if args.org.is_some_and(|org| {
        org.is_empty() || org.chars().any(|c| c.is_control() || c.is_whitespace())
    }) {
        return Err(AppError::Usage("provide a valid organization name".into()));
    }
    let desired_name = args.name.unwrap_or(&source.name);
    if args.name.is_some()
        && (desired_name.is_empty()
            || desired_name.len() > 100
            || matches!(desired_name, "." | "..")
            || !desired_name
                .chars()
                .all(|character| character.is_alphanumeric() || "-_.".contains(character)))
    {
        return Err(AppError::Usage("provide a valid --fork-name".into()));
    }

    let destination = Path::new(desired_name);
    if args.clone {
        reject_existing_destination(destination)?;
        validate_remote_pair(args.remote, "upstream")?;
    } else if let Some(remote) = args.remote {
        validate_new_remote(remote)?;
    }

    let account = if (args.clone || args.remote.is_some()) && args.org.is_none() {
        Some(ctx.client.users().me().await?)
    } else {
        None
    };
    let namespace = args
        .org
        .or_else(|| account.as_ref().map(|user| user.username.as_str()));
    // Validate both Git URLs before the remote write, including the host or
    // SSH configuration needed by a new clone.
    let target = namespace
        .map(|owner| resolve_repo(Some(&format!("{owner}/{desired_name}")), &ctx.host))
        .transpose()?;
    let urls = if args.clone {
        let target = target
            .as_ref()
            .expect("clone namespace resolved before the write");
        Some((
            clone_url(ctx, target, false)?,
            clone_url(ctx, source, false)?,
        ))
    } else {
        None
    };

    let repos = ctx.client.repos();
    let fork_options = args.name.is_some() || args.default_branch_only;
    if args.org.is_some() || fork_options {
        let capabilities = repos.get_raw(&source.owner, &source.name).await?;
        if args.org.is_some() && capabilities["supports_org_fork"] != true {
            return Err(AppError::Other(
                "server does not advertise organization forks; upgrade IronForge before using --org (no fork was requested)".into()
            ));
        }
        if fork_options && capabilities["supports_fork_options"] != true {
            return Err(AppError::Other(
                "server does not advertise named or default-branch-only forks; upgrade IronForge (no fork was requested)".into()
            ));
        }
    }
    let value = if fork_options {
        let mut options = json!({"default_branch_only": args.default_branch_only});
        if let Some(org) = args.org {
            options["org"] = json!(org);
        }
        if let Some(name) = args.name {
            options["name"] = json!(name);
        }
        repos
            .fork_with_options(&source.owner, &source.name, &options)
            .await?
    } else if let Some(org) = args.org {
        repos.fork_into(&source.owner, &source.name, org).await?
    } else {
        repos.fork(&source.owner, &source.name).await?
    };
    let name = value["name"].as_str().ok_or_else(|| {
        AppError::Other("fork was accepted, but its response lacks a name; check the destination before retrying".into())
    })?;
    if let Some(org) = args.org {
        if value["org_id"].as_i64().is_none() {
            return Err(AppError::Other(format!(
                "server did not place the fork in organization '{}'; check where it landed before retrying",
                output::sanitize(org)
            )));
        }
    }
    if (fork_options || target.is_some()) && name != desired_name {
        return Err(AppError::Other(format!(
            "server created fork '{}', expected '{}'; check where it landed before retrying",
            output::sanitize(name),
            output::sanitize(desired_name)
        )));
    }
    if args.default_branch_only && value["default_branch_only"] != true {
        return Err(AppError::Other(
            "fork was accepted, but its branch scope was not confirmed; inspect the destination before retrying".into()
        ));
    }
    if account
        .as_ref()
        .is_some_and(|account| value["owner_id"].as_i64() != Some(account.id))
    {
        return Err(AppError::Other(
            "fork was accepted, but its response does not identify the authenticated account; check where it landed before retrying".into(),
        ));
    }

    if let (Some(target), Some((url, upstream))) = (&target, urls) {
        let options = CloneArgs {
            origin: args.remote,
            ..Default::default()
        };
        if let Err(error) = clone_git(ctx, &url, destination, options, !cli.structured()) {
            let origin = args.remote.map_or_else(String::new, |name| {
                format!(" --origin {}", shell_quote(name))
            });
            let recovery = format!(
                "ifg --host {} repo clone{origin} -- {} {}",
                shell_quote(&ctx.host.url),
                shell_quote(&target.to_string()),
                shell_quote(name),
            );
            return Err(AppError::Other(format!(
                "fork {target} was created, but cloning failed: {error}. Check the clone directory, then run {recovery}"
            )));
        }
        add_clone_upstream(destination, "upstream", &upstream)
            .map_err(|error| AppError::Other(format!("fork {target} was created. {error}")))?;
        if !cli.structured() {
            output::line!("Created fork {target}, cloned it into {name}, and added upstream.");
        }
    } else if let (Some(remote), Some(target)) = (args.remote, &target) {
        let url = http_clone_url(&ctx.host.url, target);
        add_remote(Path::new("."), remote, &url).map_err(|error| {
            AppError::Other(format!(
                "fork {target} was created, but adding Git remote '{}' failed: {error}. Run git remote add -- {} {} with an unused remote name",
                output::sanitize(remote), shell_quote(remote), shell_quote(&url)
            ))
        })?;
        if !cli.structured() {
            output::line!(
                "Created fork {target} and added remote {}.",
                output::sanitize(remote)
            );
        }
    } else if !cli.structured() {
        let owner = match args.org {
            Some(org) => Owner::Known(org.to_owned()),
            None => display_owner(ctx, None).await,
        };
        match owner {
            Owner::Known(owner) => output::line!(
                "Created fork {}/{}.",
                output::sanitize(&owner),
                output::sanitize(name)
            ),
            Owner::Unknown => {
                output::line!("Created fork {} in your account.", output::sanitize(name))
            }
        }
    }
    if cli.structured() {
        crate::cmd::show(cli, &value);
    }
    Ok(())
}

#[derive(Clone, Copy, Default)]
pub(super) struct CloneArgs<'a> {
    pub ssh: bool,
    pub depth: Option<u32>,
    pub branch: Option<&'a str>,
    pub single_branch: bool,
    pub no_checkout: bool,
    pub no_tags: bool,
    pub origin: Option<&'a str>,
    pub no_upstream: bool,
    pub upstream_name: Option<&'a str>,
}

#[derive(Deserialize)]
struct Upstream {
    owner: String,
    name: String,
}

pub(super) async fn clone(
    ctx: &CommandContext,
    target: &str,
    dir: Option<&str>,
    options: CloneArgs<'_>,
) -> Result<(), AppError> {
    let repo = resolve_repo(Some(target), &ctx.host)?;
    let url = clone_url(ctx, &repo, options.ssh)?;
    let path = Path::new(dir.unwrap_or(&repo.name));
    let upstream = if options.no_upstream {
        None
    } else {
        discover_upstream(ctx, &repo, options.upstream_name.is_some()).await?
    };
    let upstream = upstream
        .map(|upstream| {
            let name = match options.upstream_name {
                Some("@owner") => upstream.owner.as_str(),
                Some(name) => name,
                None => "upstream",
            };
            validate_remote_pair(options.origin, name)?;
            let source = resolve_repo(
                Some(&format!("{}/{}", upstream.owner, upstream.name)),
                &ctx.host,
            )?;
            Ok::<_, AppError>((name.to_owned(), clone_url(ctx, &source, options.ssh)?))
        })
        .transpose()?;
    clone_git(ctx, &url, path, options, true)?;
    if let Some((name, url)) = upstream {
        add_clone_upstream(path, &name, &url)?;
    }
    Ok(())
}

async fn discover_upstream(
    ctx: &CommandContext,
    repo: &RepoContext,
    explicit: bool,
) -> Result<Option<Upstream>, AppError> {
    let value = match ctx
        .client
        .repos()
        .get_with_upstream(&repo.owner, &repo.name)
        .await
    {
        Ok(value) => value,
        // Git may have its own credentials. An ordinary clone still works
        // when the API cannot discover an upstream for those credentials.
        Err(error) if !explicit && matches!(error.status(), Some(401 | 403 | 404)) => {
            return Ok(None)
        }
        Err(error) => return Err(error.into()),
    };
    match value.get("upstream") {
        Some(Value::Null) if explicit && value["origin_repo_id"].as_i64().is_some() => Err(
            AppError::Other("cannot read this fork's upstream repository".into()),
        ),
        Some(Value::Null) => Ok(None),
        Some(upstream) => serde_json::from_value(upstream.clone())
            .map(Some)
            .map_err(|_| AppError::Other("server returned invalid fork upstream metadata".into())),
        None if explicit => Err(AppError::Other(
            "server does not expose fork upstream metadata; upgrade IronForge or use --no-upstream"
                .into(),
        )),
        None => Ok(None),
    }
}

fn clone_url(ctx: &CommandContext, repo: &RepoContext, ssh: bool) -> Result<String, AppError> {
    let configured_ssh = ctx
        .host
        .name
        .as_ref()
        .and_then(|key| ctx.config.hosts.get(key))
        .and_then(|host| host.git_protocol.as_deref())
        == Some("ssh");
    if ssh || configured_ssh {
        ssh_clone_url(&ctx.host.url, repo)
    } else {
        Ok(http_clone_url(&ctx.host.url, repo))
    }
}

fn clone_git(
    ctx: &CommandContext,
    url: &str,
    path: &Path,
    options: CloneArgs<'_>,
    progress: bool,
) -> Result<(), AppError> {
    if progress {
        output::line!("Cloning {url}");
    }
    let mut command = crate::git::command();
    command.arg("clone");
    if let Some(depth) = options.depth {
        command.arg(format!("--depth={depth}"));
    }
    if let Some(branch) = options.branch {
        command.arg(format!("--branch={branch}"));
    }
    if options.single_branch {
        command.arg("--single-branch");
    }
    if options.no_checkout {
        command.arg("--no-checkout");
    }
    if options.no_tags {
        command.arg("--no-tags");
    }
    if let Some(origin) = options.origin {
        command.arg(format!("--origin={origin}"));
    }
    if url.starts_with("http://") || url.starts_with("https://") {
        if let Some(token) = &ctx.host.token {
            // Restrict the transient bearer header to this repository URL,
            // including when a user's Git config rewrites the remote.
            let count = std::env::var("GIT_CONFIG_COUNT").ok();
            command.envs(crate::git::scoped_bearer_header_env(
                token.expose(),
                count.as_deref(),
                url,
            ));
        }
    }
    let status = command
        .args(["--", url])
        .arg(path)
        .status()
        .map_err(|error| AppError::Other(format!("could not run git clone: {error}")))?;
    if !status.success() {
        return Err(AppError::Other(format!("git clone failed for {url}")));
    }
    Ok(())
}

fn reject_existing_destination(path: &Path) -> Result<(), AppError> {
    match path.symlink_metadata() {
        Ok(_) => Err(AppError::Usage(format!(
            "clone target already exists: {}",
            path.display()
        ))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(AppError::Io(format!(
            "cannot inspect clone destination {}: {error}",
            path.display()
        ))),
    }
}

fn validate_remote_name(name: &str) -> Result<(), AppError> {
    if name.is_empty() || name.starts_with('-') || name.chars().any(char::is_control) {
        return Err(AppError::Usage("provide a valid Git remote name".into()));
    }
    let valid = crate::git::command()
        .args(["check-ref-format", &format!("refs/remotes/{name}/HEAD")])
        .output()
        .map_err(|error| AppError::Other(format!("could not check Git remote name: {error}")))?;
    if !valid.status.success() {
        return Err(AppError::Usage("provide a valid Git remote name".into()));
    }
    Ok(())
}

fn validate_remote_pair(origin: Option<&str>, upstream: &str) -> Result<(), AppError> {
    validate_remote_name(upstream)?;
    let configured = crate::git::command()
        .args(["config", "--get", "clone.defaultRemoteName"])
        .output()
        .map_err(|error| {
            AppError::Other(format!("could not check Git clone remote name: {error}"))
        })?;
    let default = String::from_utf8_lossy(&configured.stdout);
    let default = default.trim();
    let origin = origin.unwrap_or(if default.is_empty() {
        "origin"
    } else {
        default
    });
    validate_remote_name(origin)?;
    if origin == upstream {
        return Err(AppError::Usage(format!(
            "clone and upstream remote names both resolve to '{}'; choose another remote name",
            output::sanitize(origin)
        )));
    }
    Ok(())
}

fn validate_new_remote(name: &str) -> Result<(), AppError> {
    validate_remote_name(name)?;
    let remotes = crate::git::command()
        .arg("remote")
        .output()
        .map_err(|error| AppError::Other(format!("could not list Git remotes: {error}")))?;
    if !remotes.status.success() {
        return Err(AppError::Usage(
            "adding a fork remote requires a local Git checkout".into(),
        ));
    }
    if String::from_utf8_lossy(&remotes.stdout)
        .lines()
        .any(|remote| remote == name)
    {
        return Err(AppError::Usage(format!(
            "Git remote '{}' already exists",
            output::sanitize(name)
        )));
    }
    Ok(())
}

fn add_remote(path: &Path, name: &str, url: &str) -> Result<(), AppError> {
    let status = crate::git::command()
        .arg("-C")
        .arg(path)
        .args(["remote", "add", "--", name, url])
        .stdout(Stdio::null())
        .status()
        .map_err(|error| AppError::Other(format!("could not run git remote add: {error}")))?;
    if !status.success() {
        return Err(AppError::Other(format!(
            "git remote add exited with {status}"
        )));
    }
    Ok(())
}

fn add_clone_upstream(path: &Path, name: &str, url: &str) -> Result<(), AppError> {
    add_remote(path, name, url).map_err(|error| {
        AppError::Other(format!(
            "cloned into {}, but upstream setup failed: {error}. Run git -C {} remote add -- {} {} with an unused remote name",
            output::sanitize(&path.display().to_string()),
            shell_quote(&path.display().to_string()),
            shell_quote(name),
            shell_quote(url)
        ))
    })
}

/// `ssh://git@HOST:PORT/OWNER/NAME` — the server's SSH clone form
/// (IronForge serves git over SSH with the `git` user; port defaults to
/// 2222, override with `IRONFORGE_SSH_PORT`).
fn ssh_clone_url(host_url: &str, repo: &RepoContext) -> Result<String, AppError> {
    let parsed = url::Url::parse(host_url)
        .map_err(|e| AppError::Other(format!("invalid host URL {host_url}: {e}")))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| AppError::Other("host URL has no host".into()))?;
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]") // IPv6 literal
    } else {
        host.to_string()
    };
    let port = std::env::var("IRONFORGE_SSH_PORT").unwrap_or_else(|_| "2222".into());
    let port_part = if port.is_empty() {
        String::new()
    } else {
        format!(":{port}")
    };
    Ok(format!(
        "ssh://git@{host}{port_part}/{}/{}",
        repo.owner, repo.name
    ))
}
