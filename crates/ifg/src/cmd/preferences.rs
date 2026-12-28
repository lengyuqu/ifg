//! Local settings, aliases and browser shortcuts. Never serialize the credential store.
use crate::{
    cli::{AliasCommand, Cli, ConfigCommand},
    config::{self, ConfigError},
    context,
    error::AppError,
    output, web,
};
use clap::CommandFactory;
use serde_json::json;
use std::ffi::OsString;

mod alias_import;

fn host_key(cli: &Cli, cfg: &config::Config) -> Result<String, AppError> {
    context::resolve_host(cli.host.as_deref(), None, None, cfg)?
        .name
        .filter(|k| cfg.hosts.contains_key(k))
        .ok_or_else(|| AppError::Usage("select a configured host with --host".into()))
}

pub fn settings(cli: &Cli, cmd: &ConfigCommand) -> Result<(), AppError> {
    let cfg = config::load_stored()?;
    if let ConfigCommand::Set { key, value } = cmd {
        let host = if key == "git_protocol" {
            Some(host_key(cli, &cfg)?)
        } else {
            None
        };
        config::update(|cfg| {
            match (key.as_str(), value.as_str()) {
                ("default_host", name) if cfg.hosts.contains_key(name) => {
                    cfg.default_host = Some(name.into())
                }
                ("token_store", "file" | "keyring") => {
                    if value == "file"
                        && cfg.uses_keyring()
                        && (!cfg.hosts.is_empty() || !cfg.accounts.is_empty())
                    {
                        return Err(ConfigError::Invalid("log out of keyring accounts first; credentials are never exported to a file".into()));
                    }
                    cfg.token_store = Some(value.clone());
                }
                ("git_protocol", "https" | "ssh") => {
                    let entry = host
                        .as_ref()
                        .and_then(|k| cfg.hosts.get_mut(k))
                        .ok_or_else(|| ConfigError::Invalid("unknown host".into()))?;
                    entry.git_protocol = Some(value.clone());
                }
                _ => {
                    return Err(ConfigError::Invalid(
                        "unsupported setting or value; see ifg config set --help".into(),
                    ))
                }
            }
            Ok(())
        })?;
        return Ok(());
    }
    let protocol = host_key(cli, &cfg)
        .ok()
        .and_then(|k| cfg.hosts[&k].git_protocol.as_deref())
        .unwrap_or("https");
    let mut values = json!({
        "default_host": cfg.default_host.as_deref().unwrap_or(""),
        "git_protocol": protocol,
        "token_store": cfg.token_store.as_deref().unwrap_or("file"),
    });
    if let ConfigCommand::Get { key } = cmd {
        let value = values
            .get(key)
            .ok_or_else(|| AppError::Usage("unknown setting".into()))?;
        if !cli.structured() {
            output::line!("{}", output::sanitize(value.as_str().unwrap_or_default()));
            return Ok(());
        }
        values = json!({key:value});
    }
    show(cli, &values);
    Ok(())
}

fn show(cli: &Cli, values: &serde_json::Value) {
    if cli.structured() {
        super::show(cli, values);
    } else if let Some(map) = values.as_object() {
        for (k, v) in map {
            output::line!(
                "{} = {}",
                output::sanitize(k),
                output::sanitize(v.as_str().unwrap_or_default())
            );
        }
    }
}

pub fn alias(cli: &Cli, cmd: &AliasCommand) -> Result<(), AppError> {
    match cmd {
        AliasCommand::List => show(cli, &json!(config::load_stored()?.aliases)),
        AliasCommand::Set { name, expansion } => {
            if !valid_alias(&Cli::command(), name, expansion) {
                return Err(AppError::Usage("choose a new alias and a built-in command, e.g. ifg alias set co 'pr checkout'".into()));
            }
            config::update(|cfg| {
                cfg.aliases.insert(name.clone(), expansion.clone());
                Ok(())
            })?;
        }
        AliasCommand::Import { file, clobber } => alias_import::run(cli, file, *clobber)?,
        AliasCommand::Delete { name } => config::update(|cfg| {
            cfg.aliases
                .remove(name)
                .ok_or_else(|| ConfigError::Invalid("alias not found".into()))?;
            Ok(())
        })?,
    }
    Ok(())
}

fn valid_alias(root: &clap::Command, name: &str, expansion: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
        && name != "help"
        && root.find_subcommand(name).is_none()
        && expansion
            .split_whitespace()
            .next()
            .is_some_and(|first| root.find_subcommand(first).is_some())
}

const RUN_ALIAS_MIGRATION: &str = "rename the existing `run` alias: use `ifg alias list` to find its expansion, `ifg alias set <new-name> '<original-expansion>'` to copy it, then `ifg alias delete run`";

/// Keep legacy invocations of the alias working until it is renamed. A word
/// that also names a built-in run subcommand is ambiguous, so neither runs.
pub fn migrate_run_alias(
    mut args: Vec<OsString>,
    command_words: &[usize],
) -> Result<Option<Vec<OsString>>, AppError> {
    let Some((&index, subcommand)) = command_words.split_first() else {
        return Ok(None);
    };
    if args[index] != "run" {
        return Ok(None);
    }
    let aliases = config::load_aliases()?;
    let Some(expansion) = aliases.get("run") else {
        return Ok(None);
    };
    let root = Cli::command();
    let builtin = root.find_subcommand("run").expect("the built-in run group");
    let ambiguous = subcommand
        .first()
        .is_some_and(|&leaf| builtin.find_subcommand(&args[leaf]).is_some());
    if ambiguous {
        return Err(AppError::Usage(format!(
            "`run` matches both a built-in command and a stored alias; {RUN_ALIAS_MIGRATION}"
        )));
    }
    eprintln!("ifg: {RUN_ALIAS_MIGRATION}");
    Ok(expand_at(&root, &mut args, index, expansion).map(|()| args))
}

/// Only try expansion after clap rejects a top-level command. Never evaluate
/// shell syntax or replace argument values, and never recurse.
pub fn expand(args: &[OsString], root: &clap::Command) -> Option<Vec<OsString>> {
    let i = command_index(args, root);
    let name = args.get(i)?.to_str()?;
    if root.find_subcommand(name).is_some() {
        return None;
    }
    let cfg = config::load().ok()?;
    let expansion = cfg.aliases.get(name)?;
    let mut expanded = args.to_vec();
    expand_at(root, &mut expanded, i, expansion)?;
    Some(expanded)
}

fn expand_at(
    root: &clap::Command,
    args: &mut Vec<OsString>,
    index: usize,
    expansion: &str,
) -> Option<()> {
    root.find_subcommand(expansion.split_whitespace().next()?)?;
    args.splice(
        index..=index,
        expansion.split_whitespace().map(OsString::from),
    );
    Some(())
}

/// Split the command line into the extension name and the arguments that
/// belong to it, when the first non-flag word is not a built-in command.
///
/// Global flags before the name are ifg's and are skipped, exactly as
/// [`expand`] does; everything from the name onward is the program's argv and
/// is never reinterpreted, so a value such as `--json` after the name reaches
/// the program instead of changing ifg's own output. Returns `None` when there
/// is no such word, or when the word names a built-in command.
pub fn extension_invocation() -> Option<(String, Vec<OsString>)> {
    let args = std::env::args_os().collect::<Vec<_>>();
    let root = Cli::command();
    let i = command_index(&args, &root);
    let name = args.get(i)?.to_str()?.to_string();
    if root.find_subcommand(&name).is_some() {
        return None;
    }
    Some((name, args[i + 1..].to_vec()))
}

fn command_index(args: &[OsString], root: &clap::Command) -> usize {
    let mut i = 1;
    while let Some(word) = args.get(i).and_then(|s| s.to_str()) {
        if matches!(word, "-" | "--") || !word.starts_with('-') {
            break;
        }
        let following_value = if let Some(long) = word.strip_prefix("--") {
            root.get_arguments()
                .any(|arg| arg.get_long() == Some(long) && arg.get_action().takes_values())
        } else {
            let mut shorts = word[1..].chars();
            shorts
                .find(|short| {
                    root.get_arguments().any(|arg| {
                        arg.get_short() == Some(*short) && arg.get_action().takes_values()
                    })
                })
                .is_some()
                && shorts.as_str().is_empty()
        };
        i += 1 + usize::from(following_value);
    }
    i
}

pub struct BrowseOptions<'a> {
    pub issue: Option<i64>,
    pub pr: Option<i64>,
    pub releases: bool,
    pub settings: bool,
    pub wiki: bool,
    pub actions: bool,
    pub blame: bool,
    pub commit: Option<&'a str>,
    pub file: Option<&'a str>,
    pub dir: Option<&'a str>,
    pub git_ref: Option<&'a str>,
    pub lines: Option<&'a str>,
    pub no_browser: bool,
}

/// `encodeURIComponent` semantics used by the IronForge web routes.
fn encode_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        let ch = *byte as char;
        if ch.is_ascii_alphanumeric()
            || matches!(ch, '-' | '_' | '.' | '!' | '~' | '*' | '\'' | '(' | ')')
        {
            out.push(ch);
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

fn encode_repo_path(path: &str) -> String {
    path.split('/')
        .map(encode_component)
        .collect::<Vec<_>>()
        .join("/")
}

fn repo_query(git_ref: Option<&str>, path: Option<&str>) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    if let Some(git_ref) = git_ref {
        serializer.append_pair("ref", git_ref);
    }
    if let Some(path) = path.filter(|value| !value.is_empty()) {
        serializer.append_pair("path", path);
    }
    let query = serializer.finish();
    if query.is_empty() {
        String::new()
    } else {
        format!("?{query}")
    }
}

fn parse_lines(raw: &str) -> Result<String, AppError> {
    let raw = raw.trim();
    let (start, end) = match raw.split_once('-') {
        Some((start, end)) => (start, end),
        None => (raw, raw),
    };
    let parse = |value: &str| -> Result<u64, AppError> {
        if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(AppError::Usage(format!(
                "invalid --lines range '{raw}': use START or START-END (1-based line numbers)"
            )));
        }
        value
            .parse::<u64>()
            .ok()
            .filter(|value| *value >= 1)
            .ok_or_else(|| {
                AppError::Usage(format!(
                    "invalid --lines range '{raw}': line numbers start at 1"
                ))
            })
    };
    let start = parse(start)?;
    let end = parse(end)?;
    if end < start {
        return Err(AppError::Usage(format!(
            "invalid --lines range '{raw}': end line is before the start line"
        )));
    }
    Ok(if start == end {
        format!("#L{start}")
    } else {
        format!("#L{start}-L{end}")
    })
}

fn validate_selector_value(value: &str, flag: &str) -> Result<(), AppError> {
    if value.is_empty() || value.chars().any(char::is_control) {
        return Err(AppError::Usage(format!(
            "{flag} must not be empty or contain control characters"
        )));
    }
    Ok(())
}

/// Build the SPA URL for a browse request using IronForge's actual web
/// routes: tree at `/{owner}/{repo}?ref=&path=`, blob at
/// `/{owner}/{repo}/blob/{path}?ref=#L..`, commits at
/// `/{owner}/{repo}/commits/{sha}?ref=`, and line anchors `#Lstart[-Lend]`.
fn build_browse_url(
    base: &str,
    repo: &context::RepoContext,
    options: &BrowseOptions<'_>,
) -> Result<String, AppError> {
    if let Some(git_ref) = options.git_ref {
        validate_selector_value(git_ref, "--ref")?;
    }
    let repo_root = web::repo_url(base, repo);
    for (open, route) in [
        (options.settings, "settings"),
        (options.wiki, "wiki"),
        (options.actions, "pipelines"),
    ] {
        if open {
            return Ok(format!("{repo_root}/{route}"));
        }
    }
    if let Some(issue) = options.issue {
        if options.git_ref.is_some() {
            return Err(AppError::Usage(
                "--ref applies to repository, file, directory and commit pages, not issues".into(),
            ));
        }
        return Ok(web::issue_url(base, repo, issue));
    }
    if let Some(pr) = options.pr {
        if options.git_ref.is_some() {
            return Err(AppError::Usage(
                "--ref applies to repository, file, directory and commit pages, not pull requests"
                    .into(),
            ));
        }
        return Ok(web::pr_url(base, repo, pr));
    }
    if options.releases {
        if options.git_ref.is_some() {
            return Err(AppError::Usage(
                "--ref applies to repository, file, directory and commit pages, not release lists"
                    .into(),
            ));
        }
        return Ok(web::releases_url(base, repo));
    }
    if let Some(commit) = options.commit {
        validate_selector_value(commit, "--commit")?;
        return Ok(format!(
            "{repo_root}/commits/{}{}",
            encode_component(commit),
            repo_query(options.git_ref, None)
        ));
    }
    if let Some(file) = options.file {
        validate_selector_value(file, "--file")?;
        let mut url = format!(
            "{repo_root}/blob/{}{}",
            encode_repo_path(file),
            repo_query(options.git_ref, None)
        );
        if options.blame {
            url.push_str(if options.git_ref.is_some() {
                "&blame=1"
            } else {
                "?blame=1"
            });
        }
        if let Some(lines) = options.lines {
            url.push_str(&parse_lines(lines)?);
        }
        return Ok(url);
    }
    if options.lines.is_some() {
        return Err(AppError::Usage("--lines requires --file".into()));
    }
    if let Some(dir) = options.dir {
        if dir.chars().any(char::is_control) {
            return Err(AppError::Usage(
                "--dir must not contain control characters".into(),
            ));
        }
        let path = dir.trim_start_matches('/');
        let path = if path == "." { "" } else { path };
        return Ok(format!(
            "{repo_root}{}",
            repo_query(options.git_ref, Some(path))
        ));
    }
    Ok(format!("{repo_root}{}", repo_query(options.git_ref, None)))
}

pub fn browse(cli: &Cli, options: BrowseOptions<'_>) -> Result<(), AppError> {
    let ctx = super::bootstrap(cli)?;
    let repo = context::resolve_repo(cli.repo.as_deref(), &ctx.host)?;
    let url = build_browse_url(&ctx.host.url, &repo, &options)?;
    if options.no_browser {
        output::line!("{url}");
        Ok(())
    } else {
        web::open(&url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> context::RepoContext {
        context::RepoContext {
            owner: "alice".into(),
            name: "demo".into(),
        }
    }

    fn options<'a>() -> BrowseOptions<'a> {
        BrowseOptions {
            issue: None,
            pr: None,
            releases: false,
            settings: false,
            wiki: false,
            actions: false,
            blame: false,
            commit: None,
            file: None,
            dir: None,
            git_ref: None,
            lines: None,
            no_browser: true,
        }
    }

    #[test]
    fn browse_builds_tree_blob_commit_and_line_urls_with_route_encoding() {
        let base = "https://forge.test/forge";
        let mut opts = options();
        opts.git_ref = Some("feature/中文 ref");
        assert_eq!(
            build_browse_url(base, &repo(), &opts).unwrap(),
            "https://forge.test/forge/alice/demo?ref=feature%2F%E4%B8%AD%E6%96%87+ref"
        );
        opts.dir = Some("docs/a b");
        assert_eq!(
            build_browse_url(base, &repo(), &opts).unwrap(),
            "https://forge.test/forge/alice/demo?ref=feature%2F%E4%B8%AD%E6%96%87+ref&path=docs%2Fa+b"
        );
        opts.dir = None;
        opts.file = Some("docs/a b#c?.md");
        opts.lines = Some("3-7");
        assert_eq!(
            build_browse_url(base, &repo(), &opts).unwrap(),
            "https://forge.test/forge/alice/demo/blob/docs/a%20b%23c%3F.md?ref=feature%2F%E4%B8%AD%E6%96%87+ref#L3-L7"
        );
        opts.lines = Some("9");
        assert!(build_browse_url(base, &repo(), &opts)
            .unwrap()
            .ends_with("#L9"));
        opts.file = None;
        opts.lines = None;
        opts.git_ref = None;
        opts.commit = Some("abc123");
        assert_eq!(
            build_browse_url(base, &repo(), &opts).unwrap(),
            "https://forge.test/forge/alice/demo/commits/abc123"
        );
    }

    #[test]
    fn browse_rejects_bad_ranges_and_ref_on_other_pages() {
        let mut opts = options();
        opts.file = Some("a.txt");
        for bad in ["0", "3-2", "a-b", "1-", "-2", "1-2-3"] {
            opts.lines = Some(bad);
            assert!(
                build_browse_url("http://h", &repo(), &opts).is_err(),
                "{bad}"
            );
        }
        let mut opts = options();
        opts.issue = Some(1);
        opts.git_ref = Some("main");
        assert!(build_browse_url("http://h", &repo(), &opts).is_err());
        let opts = options();
        assert_eq!(
            build_browse_url("http://h", &repo(), &opts).unwrap(),
            "http://h/alice/demo"
        );
    }
}
