//! `ifg`: command-line client for IronForge.
//!
//! M1 surface: `auth login|status|logout|token` and `api`. The flow follows
//! design doc §5.1: parse → resolve context → run command → render → map
//! the error to an exit code. `repo`/`issue`/`pr`/`ci`/`release` land in
//! M2/M3.

pub mod batch;
mod cli;
mod cmd;
mod config;
mod context;
mod error;
mod extensions;
mod git;
mod input;
mod keyring;
mod output;
mod secure_file;
mod strict_gh;
mod template;
mod time;
mod version;
mod web;

use clap::{ArgMatches, CommandFactory, FromArgMatches};
use cli::{Cli, Command, RepoCommand, RepoTemplateCommand};

/// Stack for the thread that runs the CLI. Building the full command tree
/// (`completions`, `schema`) needs more than the 1 MiB Windows gives the main
/// thread, which overflowed in debug builds.
const MAIN_STACK_BYTES: usize = 16 * 1024 * 1024;

/// Clap's generated parser and command tree also run in unit tests, where
/// the default test thread stack can be smaller than the CLI thread's.
#[cfg(test)]
fn on_cli_stack<T: Send>(run: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(MAIN_STACK_BYTES)
            .spawn_scoped(scope, run)
            .expect("spawn CLI test thread")
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

fn main() -> std::process::ExitCode {
    // Named "main" so panic messages read as before.
    let spawned = std::thread::Builder::new()
        .name("main".into())
        .stack_size(MAIN_STACK_BYTES)
        .spawn(real_main);
    match spawned {
        Ok(handle) => match handle.join() {
            Ok(code) => code,
            Err(panic) => std::panic::resume_unwind(panic),
        },
        // Could not reserve the larger stack: run on the process main thread.
        Err(_) => real_main(),
    }
}

fn real_main() -> std::process::ExitCode {
    // Parse through `ArgMatches` so the leaf command path stays available to
    // `validate_output`; this is what `Cli::parse()` does internally, except
    // that a refusal goes through `parse_failure` instead of exiting here.
    let root = Cli::command();
    let argv = std::env::args_os().collect::<Vec<_>>();
    let command_words = command_word_indices(&root, &argv);
    let args = preprocess_args(argv.clone(), &command_words);
    let parsed = match root.try_get_matches_from(&args) {
        Err(error)
            if matches!(
                error.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) =>
        {
            return parse_failure(error);
        }
        parsed => parsed,
    };
    let matches = match cmd::preferences::migrate_run_alias(argv, &command_words) {
        Ok(Some(expanded)) => match Cli::command().try_get_matches_from(&expanded) {
            Ok(matches) => matches,
            Err(error) => return parse_failure_with_migration_hint(error, &expanded),
        },
        Ok(None) => match parsed {
            Ok(matches) => matches,
            Err(error) if error.kind() == clap::error::ErrorKind::InvalidSubcommand => {
                // A built-in wins over a user alias, and an alias wins over an installed extension.
                let Some(expanded) = cmd::preferences::expand(&args, &Cli::command()) else {
                    return run_extension_fallback(error, &args);
                };
                match Cli::command().try_get_matches_from(&expanded) {
                    Ok(matches) => matches,
                    Err(error) => return parse_failure_with_migration_hint(error, &expanded),
                }
            }
            Err(error) => return parse_failure_with_migration_hint(error, &args),
        },
        Err(error) => {
            report_error(&error, json_requested());
            return std::process::ExitCode::from(error.exit_code() as u8);
        }
    };
    let cli = match Cli::from_arg_matches(&matches) {
        Ok(cli) => cli,
        Err(error) => return parse_failure(error.format(&mut Cli::command())),
    };
    let machine_error_json = cli.machine_error_json();
    if let Err(error) = strict_gh::validate(&cli, &matches) {
        return report_migration_error(&error, machine_error_json);
    }
    input::set(input::resolve(
        cli.no_input,
        std::env::var(input::ENV_VAR).ok().as_deref(),
    ));
    output::init(cli.no_color);
    // Batch reports omit raw response data. HTTP tracing could expose
    // that data through request URLs, cursors, or response headers.
    if cli.batch_collab_summary().is_none() {
        init_tracing(cli.verbose);
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to build the tokio runtime");
    let mut code = runtime.block_on(run(cli, &matches));
    if let Err(error) = output::finish() {
        eprintln!("ifg: could not write stdout: {error}");
        if machine_error_json {
            let error = error::AppError::Io(format!("could not write stdout: {error}"));
            eprintln!("{}", error.json_report());
        }
        if code == 0 {
            code = error::EXIT_GENERAL;
        }
    }
    let code = u8::try_from(code.max(0)).unwrap_or(1);
    std::process::ExitCode::from(code)
}

/// Find the first two command words, skipping values of global options before
/// and between them. Short options can be grouped (for example, `-vR OWNER/REPO`).
fn command_word_indices(root: &clap::Command, args: &[std::ffi::OsString]) -> Vec<usize> {
    command_word_indices_up_to(root, args, 2)
}

fn command_word_indices_up_to(
    root: &clap::Command,
    args: &[std::ffi::OsString],
    count: usize,
) -> Vec<usize> {
    let mut words: Vec<usize> = Vec::with_capacity(count);
    let mut index = 1;
    while let Some(word) = args.get(index).and_then(|arg| arg.to_str()) {
        if matches!(word, "-" | "--") {
            break;
        }
        if let Some(long) = word.strip_prefix("--") {
            let takes_next = root
                .get_arguments()
                .any(|arg| arg.get_action().takes_values() && arg.get_long() == Some(long))
                || (long == "session-file"
                    && words.first().is_some_and(|&index| args[index] == "collab"));
            index += if takes_next { 2 } else { 1 };
            continue;
        }
        if let Some(short) = word.strip_prefix('-') {
            let value_option = short.char_indices().find(|&(_, flag)| {
                root.get_arguments()
                    .any(|arg| arg.get_action().takes_values() && arg.get_short() == Some(flag))
            });
            let takes_next =
                value_option.is_some_and(|(offset, flag)| offset + flag.len_utf8() == short.len());
            index += if takes_next { 2 } else { 1 };
            continue;
        }
        words.push(index);
        if words.len() == count {
            break;
        }
        index += 1;
    }
    words
}

/// `repo create --template OWNER/NAME` selects a source template, while the
/// global `-q/--template` formats output. clap cannot give one command two
/// `--template` long flags, so a non-format value after `--template` on
/// `repo create` is rewritten to the command's `--template-repo` argument.
/// Values containing `{{` stay the global output template.
fn preprocess_args(
    args: Vec<std::ffi::OsString>,
    command_words: &[usize],
) -> Vec<std::ffi::OsString> {
    if !matches!(command_words, [group, subcommand] if args[*group] == "repo" && args[*subcommand] == "create")
    {
        return args;
    }
    let mut out = Vec::with_capacity(args.len());
    let mut index = 0usize;
    while index < args.len() {
        let text = args[index].to_string_lossy().into_owned();
        if text == "--" {
            out.extend_from_slice(&args[index..]);
            break;
        }
        if text == "--template" {
            if let Some(value) = args.get(index + 1) {
                let value_text = value.to_string_lossy();
                if value_text.contains("{{") {
                    out.push(args[index].clone());
                    out.push(value.clone());
                } else {
                    out.push(std::ffi::OsString::from("--template-repo"));
                    out.push(value.clone());
                }
                index += 2;
                continue;
            }
        } else if let Some(rest) = text.strip_prefix("--template=") {
            if !rest.contains("{{") {
                out.push(std::ffi::OsString::from(format!("--template-repo={rest}")));
                index += 1;
                continue;
            }
        }
        out.push(args[index].clone());
        index += 1;
    }
    out
}

/// Run `ifg NAME ARGS...` when `NAME` is an installed extension.
///
/// This is the last step of resolution, after clap's built-ins and the user's
/// aliases, so a misspelt command stays a usage error instead of running
/// something. The word after the global flags is looked up in the extension
/// store only; nothing on `PATH` is ever considered.
fn run_extension_fallback(
    error: clap::Error,
    builtin_args: &[std::ffi::OsString],
) -> std::process::ExitCode {
    let Some((name, args)) = cmd::preferences::extension_invocation() else {
        return parse_failure_with_migration_hint(error, builtin_args);
    };
    if !crate::extensions::is_installed(&name) {
        return parse_failure_with_migration_hint(error, builtin_args);
    }
    // `--json` after the name belongs to the program, so only a flag before
    // the command word asks ifg for its own error object.
    let json = json_before_command();
    let installed = match crate::extensions::load(&name) {
        Ok(installed) => installed,
        Err(error) => {
            report_error(&error, json);
            return std::process::ExitCode::from(error.exit_code() as u8);
        }
    };
    let program = match crate::extensions::executable_path(&installed) {
        Ok(program) => program,
        Err(error) => {
            report_error(&error, json);
            return std::process::ExitCode::from(error.exit_code() as u8);
        }
    };
    // The program owns the terminal from here: nothing of ours may be printed
    // before or after it, so its own output and status pass through unchanged.
    let _ = crate::output::finish();
    match cmd::extension_exec::run_program(&program, &args) {
        Ok(code) => std::process::ExitCode::from(u8::try_from(code).unwrap_or(1)),
        Err(error) => {
            report_error(&error, false);
            std::process::ExitCode::from(error.exit_code() as u8)
        }
    }
}

fn parse_failure_with_migration_hint(
    error: clap::Error,
    args: &[std::ffi::OsString],
) -> std::process::ExitCode {
    if error.use_stderr() {
        let words = command_word_indices_up_to(&Cli::command(), args, 3);
        if let [group, leaf, rest @ ..] = words.as_slice() {
            let command = if args[*group] != "collab" {
                None
            } else {
                match (
                    args[*leaf].to_str(),
                    rest.first().and_then(|&index| args[index].to_str()),
                ) {
                    (Some("resume"), _) => Some("resume"),
                    (Some("verify"), _) => Some("verify"),
                    (Some("batch"), Some("list")) => Some("batch list"),
                    (Some("batch"), Some("dispatch")) => Some("batch dispatch"),
                    (Some("batch"), Some("init")) => Some("batch init"),
                    (Some("batch"), Some("prepare")) => Some("batch prepare"),
                    (Some("batch"), Some("resources")) => Some("batch resources"),
                    (Some("batch"), Some("runs")) => Some("batch runs"),
                    (Some("batch"), Some("check")) => Some("batch check"),
                    (Some("batch"), Some("submit")) => Some("batch submit"),
                    (Some("batch"), Some("review")) => Some("batch review"),
                    (Some("batch"), Some("integration")) => Some("batch integration"),
                    (Some("batch"), Some("preflight")) => Some("batch preflight"),
                    (Some("group"), Some("list")) => Some("group list"),
                    (Some("task"), Some("context")) => Some("task context"),
                    (Some("task"), Some("overlaps")) => Some("task overlaps"),
                    _ => None,
                }
            };
            if let Some(command) = command {
                // Parser errors may include values such as local paths or server URLs.
                let problem = match error.kind() {
                    clap::error::ErrorKind::ArgumentConflict => "conflicting arguments",
                    clap::error::ErrorKind::MissingRequiredArgument => "missing required arguments",
                    clap::error::ErrorKind::InvalidValue => "invalid argument value",
                    _ => "invalid arguments",
                };
                let diagnostic =
                    error::AppError::Usage(format!("{problem}; see `ifg collab {command} --help`"));
                let summary = args
                    .iter()
                    .skip(*leaf + 1)
                    .take_while(|arg| *arg != "--")
                    .any(|arg| arg == "--summary");
                let new_discovery = !matches!(command, "resume" | "verify");
                return report_migration_error(
                    &diagnostic,
                    new_discovery || !summary || json_requested(),
                );
            }
        }
    }
    if let Some(diagnostic) = strict_gh::json_fields_error(args, &error) {
        return report_migration_error(&diagnostic, true);
    }
    parse_failure(error)
}

/// A command line clap refused (or `--help`/`--version`). Output and exit
/// code match `Cli::parse()`; under `--json` a failure also ends with the
/// error object on stderr.
fn parse_failure(error: clap::Error) -> std::process::ExitCode {
    let _ = error.print();
    if error.use_stderr() && json_requested() {
        let report = error::AppError::Usage(error.to_string().trim_end().to_owned());
        eprintln!("{}", report.json_report());
    }
    let code = u8::try_from(error.exit_code().max(0)).unwrap_or(error::EXIT_USAGE as u8);
    std::process::ExitCode::from(code)
}

/// Whether `--json` appears before any `--`. Clap has not produced a `Cli`
/// yet, so this is a textual check; it only decides whether an extra line is
/// printed, never which exit code is used.
fn json_requested() -> bool {
    let args = std::env::args_os().skip(1);
    for arg in args {
        let text = arg.to_string_lossy();
        if text == "--" {
            break;
        }
        if matches!(
            text.as_ref(),
            "--json"
                | "--jsonl"
                | "--fields"
                | "--jq"
                | "--list-fields"
                | "--strict-fields"
                | "--items"
        ) {
            return true;
        }
        if text.starts_with("--fields=") || text.starts_with("--jq=") {
            return true;
        }
    }
    false
}

/// Whether `--json` is one of ifg's own flags, i.e. it appears before the
/// command word. Everything from that word onward belongs to the program, so
/// `ifg hello --json` passes the flag to the extension instead of asking ifg
/// for machine output.
fn json_before_command() -> bool {
    std::env::args_os()
        .skip(1)
        .take_while(|arg| arg != "--")
        .take_while(|arg| arg.to_str().is_none_or(|word| word.starts_with('-')))
        .any(|arg| arg == "--json")
}

/// Print a failure for the user. The `ifg:` line and the optional `hint:`
/// line are the human output; under `--json` the error object follows as the
/// last stderr line.
fn report_error(error: &error::AppError, json: bool) {
    // A child process already reported its own failure; adding an `ifg:` line
    // would put words in its mouth and break a caller that parses its stderr.
    if matches!(error, error::AppError::Exit(_)) {
        return;
    }
    eprintln!("ifg: {error}");
    if let Some(hint) = error.hint() {
        eprintln!("hint: {hint}");
    }
    if json {
        eprintln!("{}", error.json_report());
    }
}

fn report_migration_error(error: &error::AppError, json: bool) -> std::process::ExitCode {
    report_error(error, json);
    std::process::ExitCode::from(error::EXIT_USAGE as u8)
}

/// The repository target a `repo` subcommand received as a positional
/// argument. Only full URLs matter here: `OWNER/NAME` does not name an
/// instance, so it must keep using the ambient host.
fn positional_target(command: &Command) -> Option<String> {
    if let Some(url) = crate::cmd::pr::resolve::positional_url(command) {
        return Some(url);
    }
    let Command::Repo { command } = command else {
        return None;
    };
    match command {
        RepoCommand::SetDefault { target, .. } => target.clone(),
        RepoCommand::Sync { source, .. } => source.clone(),
        RepoCommand::View { target, .. }
        | RepoCommand::Edit { target, .. }
        | RepoCommand::Fork { target, .. }
        | RepoCommand::Archive { target, .. }
        | RepoCommand::Unarchive { target, .. }
        | RepoCommand::Delete { target, .. } => target.clone(),
        RepoCommand::Template {
            command: RepoTemplateCommand::Set { target, .. },
        } => target.clone(),
        RepoCommand::Clone { target, .. } => Some(target.clone()),
        _ => None,
    }
}

async fn run(mut cli: Cli, matches: &ArgMatches) -> i32 {
    let json = cli.json;
    // The schema describes this binary only: no config, token or network.
    if let Command::Schema { command_path } = &cli.command {
        return match cmd::schema::run(command_path) {
            Ok(()) => 0,
            Err(error) => {
                report_error(&error, json);
                error.exit_code()
            }
        };
    }
    if let Err(error) =
        cmd::resolve_create_template(&mut cli).and_then(|()| cmd::validate_output(&cli, matches))
    {
        report_error(&error, cli.machine_error_json());
        return error.exit_code();
    }
    output::configure(&cli);
    let machine_json = cli.machine_error_json();
    // An idempotency key is refused here, before any request, when the command
    // cannot use it.
    match cmd::validate_idempotency(&cli, matches) {
        Ok(key) => cli.idempotency = key,
        Err(error) => {
            report_error(&error, machine_json);
            return error.exit_code();
        }
    }
    // A full URL in a positional target (`repo view <URL>`) must decide the
    // instance before `bootstrap` picks a host, so hand it to the resolver.
    let target = positional_target(&cli.command);
    cli.target_hint = target;
    if let Command::Completions { shell } = &cli.command {
        // Render into a buffer first: piping the script into `head` closes
        // stdout early, and clap_complete panics on write errors.
        let mut command = Cli::command();
        let mut buffer = Vec::new();
        clap_complete::generate(*shell, &mut command, "ifg", &mut buffer);
        output::print_bytes(&buffer);
        return 0;
    }
    let result = match &cli.command {
        Command::Config { command } => cmd::preferences::settings(&cli, command),
        Command::Alias { command } => cmd::preferences::alias(&cli, command),
        Command::Browse {
            issue,
            pr,
            releases,
            settings, wiki, actions, blame,
            commit,
            file,
            dir,
            git_ref,
            lines,
            no_browser,
        } => cmd::preferences::browse(
            &cli,
            cmd::preferences::BrowseOptions {
                issue: *issue,
                pr: *pr,
                releases: *releases,
                settings:*settings,wiki:*wiki,actions:*actions,blame:*blame,
                commit: commit.as_deref(),
                file: file.as_deref(),
                dir: dir.as_deref(),
                git_ref: git_ref.as_deref(),
                lines: lines.as_deref(),
                no_browser: *no_browser,
            },
        ),
        Command::Auth { command } => cmd::auth::run(command, &cli).await,
        Command::SshKey { command } => cmd::ssh_key::run(command, &cli).await,
        Command::Api { args } => cmd::api::run(args, &cli).await,
        Command::Repo { command } => cmd::repo::run(command, &cli).await,
        Command::Issue { command } => cmd::issue::run(command, &cli).await,
        Command::Pr { command } => cmd::pr::run(command, &cli).await,
        Command::Commit { command } => cmd::commit::run(command, &cli).await,
        Command::Branch { command } => cmd::branch::run(command, &cli).await,
        Command::Tag { command } => cmd::branch::run_tag(command, &cli).await,
        Command::Ruleset { command } => cmd::ruleset::run(command, &cli).await,
        Command::Webhook { command } => cmd::webhook::run(command, &cli).await,
        Command::Run { command } => cmd::ci::run_history(command, &cli).await,
        Command::Ci { command } => cmd::ci::run(command, &cli).await,
        Command::Secret { command, org, environment } => {
            cmd::secret::run(command, org.as_deref(), environment.as_deref(), &cli).await
        }
        Command::Variable { command, org } => cmd::variable::run(command, org.as_deref(), &cli).await,
        Command::Cache { command } => cmd::cache::run(command, &cli).await,
        Command::Workflow { command } => cmd::workflow::run(command, &cli).await,
        Command::Events { command } => cmd::events::run(command, &cli).await,
        Command::Collab {
            command,
            session_file,
        } => cmd::collab::run(command, session_file.as_deref(), &cli).await,
        Command::Release { command } => cmd::release::run(command, &cli).await,
        Command::Label { command } => cmd::label::run(command, &cli).await,
        Command::Milestone { command } => cmd::milestone::run(command, &cli).await,
        Command::Board { command, board_by } => cmd::board::run(command, &cli, *board_by, false).await,
        Command::Project { command, board_by } => cmd::board::run(command, &cli, *board_by, true).await,
        Command::Projects { org, command } => cmd::projects::run(command, &cli, org.as_deref()).await,
        Command::Wiki { command } => cmd::wiki::run(command, &cli).await,
        Command::Status { .. } => cmd::status::run(&cli).await,
        Command::Search {
            command,
            query,
            search_type,
            limit,
            author,
            state,
            label,
            sort,
            order,
        } => match (command, query) {
            (Some(_), _) => cmd::search::run(command.as_deref(), &cli).await,
            (None, Some(query)) => {
                cmd::search::run_legacy(
                    &cli,
                    cmd::search::LegacySearch {
                        query,
                        search_type,
                        limit: *limit,
                        author: author.as_deref(),
                        state: state.as_deref(),
                        label,
                        sort: sort.as_deref(),
                        order: order.as_deref(),
                    },
                )
                .await
            }
            // Clap reports a missing required argument; this is the belt to
            // that braces, so a future edit cannot silently search for "".
            (None, None) => Err(crate::error::AppError::Usage(
                "ifg search needs a QUERY or a subcommand (repos, issues, prs, wiki, code, commits)"
                    .to_string(),
            )),
        },
        Command::Context { command } => cmd::ai_context::run(command, &cli).await,
        Command::Agent { command } => cmd::agent::run(command, &cli).await,
        Command::Draft { command } => cmd::draft::run(command, &cli).await,
        Command::Notifications { command } => cmd::notifications::run(command, &cli).await,
        Command::Org { command } => cmd::org::run(command, &cli).await,
        Command::Extension { command } => cmd::extension::run(command, &cli).await,
        Command::Skill { command } => cmd::skill::run(command, &cli).await,
        Command::Version => cmd::version::run(&cli).await,
        Command::Capabilities { has } => cmd::capabilities::run(has.as_deref(), &cli).await,
        Command::Mcp { command } => cmd::mcp::run(command, &cli).await,
        Command::Doctor => cmd::doctor::run(&cli).await,
        Command::Completions { .. } => unreachable!("handled before dispatch"),
        Command::Schema { .. } => unreachable!("handled before dispatch"),
    };
    match result {
        Ok(()) => {
            if let Some(error) = output::take_tool_error() {
                report_error(&error, machine_json);
                error.exit_code()
            } else {
                0
            }
        }
        Err(err) => {
            report_error(&err, machine_json);
            err.exit_code()
        }
    }
}

/// `-v` logs every request, `-vv` additionally logs headers (§5.6). Logs go
/// to stderr so `--json` stdout stays parseable. `RUST_LOG` overrides.
fn init_tracing(verbosity: u8) {
    use tracing_subscriber::EnvFilter;
    let default_directive = match verbosity {
        0 => "warn",
        1 => "info",
        _ => "debug",
    };
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_directive));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();
}
