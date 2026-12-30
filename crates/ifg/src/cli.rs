//! Command-line definition (design doc §5): global flags plus the `auth`
//! and `api` subcommands of M1.

use std::path::PathBuf;

use clap::{ArgAction, Parser, Subcommand};

/// Work with IronForge repositories, issues, pull requests, CI and releases
/// from the terminal.
///
/// `ifg` talks to the IronForge REST API with a personal access token. The
/// token is validated by `auth login`, stored in `hosts.toml` (in
/// `IRONFORGE_CONFIG_DIR`, else `$XDG_CONFIG_HOME/ironforge`, else the
/// platform default), and reused by every command. `token_store = "keyring"`
/// moves it to the system keychain, but never while `IRONFORGE_CONFIG_DIR` is
/// set. With both `IRONFORGE_URL` and `IRONFORGE_PAT` set, the stored config
/// is not read at all.
///
/// Machine-readable output: `--json` prints the server's own field names,
/// `-q/--template` renders a small template per result
/// (`{{.number}} {{.title}}`, `{{range .labels}}{{.}} {{end}}`). Colors,
/// relative timestamps and the pager only switch on when stdout is a
/// terminal.
///
/// Long-tail API surface (wiki, webhooks, packages, secrets, …) is reachable
/// through `ifg api <path>`.
///
/// Scripts and AI agents should pass `--no-input` (or set `IFG_NO_INPUT=1`).
/// Anything that would ask a person a question then fails at once with exit
/// code 2 and names the flag to pass instead. `--no-input` is not `--yes`: a
/// destructive command still needs `--yes` to run.
#[derive(Debug, Parser)]
#[command(
    name = "ifg",
    version,
    arg_required_else_help = true,
    after_help = "EXAMPLES:
  ifg auth login --host https://forge.example.com   store a token for a host
  ifg issue list -R alice/demo --state open        list open issues
  ifg pr checkout 12                               fetch a PR into pr-12
  ifg ci logs 7 --follow                           stream a job log
  ifg pr list -q '{{.number}} {{.title}}'           script-friendly output
  ifg api users/me                                 raw API passthrough
  ifg --no-input repo delete -R alice/demo --yes   never prompt; --yes still needed

ENVIRONMENT:
  IRONFORGE_URL, IRONFORGE_PAT   host and token; with both set, no stored config is read
  IRONFORGE_CONFIG_DIR           directory holding hosts.toml; beats XDG_CONFIG_HOME and HOME
  IFG_NO_INPUT                   same as --no-input

Run `ifg help <command>` for the full description of one command,
or `man ifg` / `man ifg-<command>` when the man pages are installed."
)]
pub struct Cli {
    /// Host name from the config, or a base URL like https://forge.example.com
    ///
    /// Resolution order: this flag, `IRONFORGE_URL`, the repository's git
    /// remote (when run inside a checkout), then `default_host` from the
    /// config file. A NAME needs the stored config, so with both
    /// `IRONFORGE_URL` and `IRONFORGE_PAT` set, pass a URL instead.
    #[arg(long, global = true, value_name = "NAME|URL")]
    pub host: Option<String>,

    /// Full remote URL from a positional argument (`repo view <URL>`), filled
    /// in after parsing so host resolution can see it before `bootstrap`.
    /// Never accepted from the command line.
    #[arg(skip)]
    // Only `main` writes it and only `bootstrap` reads it; the `gen_man`
    // example merely walks clap metadata, hence the allowance.
    #[allow(dead_code)]
    pub target_hint: Option<String>,

    /// Target repository as OWNER/NAME, or a full remote URL
    ///
    /// Inside a checkout `ifg` uses `repo set-default`, then Git remotes. The
    /// flag is only needed outside a repository or to target another one.
    #[arg(short = 'R', long, global = true, value_name = "OWNER/NAME")]
    pub repo: Option<String>,

    /// Output JSON (server field names) instead of a table
    ///
    /// Field names are the server's own, so `jq` expressions from the API
    /// docs work unchanged. Mutually exclusive with `--template`.
    #[arg(long, global = true, conflicts_with = "template")]
    pub json: bool,
    /// Reject common gh script migration mistakes before running the command
    ///
    /// Use --jq for jq expressions, --fields to select JSON fields, an
    /// explicit --method when passing api fields, and --query for advanced
    /// issue and PR list searches.
    #[arg(long, global = true)]
    pub strict_gh: bool,
    /// Render each result through a small template (`{{.number}} {{.title}}`,
    /// nested paths allowed; lists render once per row)
    ///
    /// Supported subset: `{{.field}}`, `{{.nested.field}}`, `{{.array.0}}`,
    /// `{{range .list}}…{{end}}` (nestable; objects iterate their values) and
    /// the escapes `\n` / `\t`. Missing fields render empty. Lists render the
    /// template once per item, so `{{range}}` is only needed for nested
    /// arrays such as an issue's labels.
    #[arg(short = 'q', long, global = true, value_name = "TEMPLATE")]
    pub template: Option<String>,
    /// Project structured JSON output onto these comma-separated fields
    ///
    /// Applies to every command that supports structured output. Array outputs
    /// project each object item; an object output is projected as one object.
    /// Missing fields appear as null. Works with --json, --jsonl and --jq, or
    /// on its own (which implies --json). Not valid with --template.
    #[arg(
        id = "output_fields",
        long = "fields",
        global = true,
        value_name = "FIELDS"
    )]
    pub output_fields: Option<String>,
    /// Filter structured JSON output with the system jq executable
    ///
    /// Sends structured output (after --fields) to `jq -M -- EXPRESSION`.
    /// For projects list and projects item list the input is the data array:
    /// use '.[0].id' for the first ID. Plain --json keeps the page envelope
    /// unless --all is set. Not valid with
    /// --template or --jsonl. For `api`, this keeps the existing raw-response
    /// semantics and supports --jq-raw. Exit status is nonzero when jq is
    /// missing or fails.
    #[arg(long, global = true, value_name = "EXPRESSION")]
    pub jq: Option<String>,
    /// Print one compact JSON value per line (JSON Lines / NDJSON)
    ///
    /// Arrays print one line per item (an empty array prints nothing); an
    /// object prints one line. Works with --fields. Not valid with --json,
    /// --jq or --template.
    #[arg(long, global = true)]
    pub jsonl: bool,
    /// For search listings: output the `results` array itself (one record per item)
    ///
    /// Explicit per-item mode. Without it `--json` keeps the paginated search
    /// envelope and `--jsonl` prints that envelope on one line. With it,
    /// `--json`, `--jsonl`, `--fields` and `--jq` operate on the merged
    /// `results` array: each result can be projected and printed as one JSONL
    /// line. Rejected for commands other than search listings.
    #[arg(long, global = true)]
    pub items: bool,
    /// Discover and print the field paths available in the structured output
    ///
    /// Prints a JSON array of dot-separated paths (for an array response, paths
    /// are relative to each object item). Works with --jsonl (one path per line)
    /// and --jq. Cannot be combined with --template or --fields.
    #[arg(long = "list-fields", global = true)]
    pub list_fields: bool,
    /// Fail instead of printing null when a --fields path is missing
    ///
    /// Applies to nested paths as well; requires --fields (not "?" / --list-fields).
    #[arg(long = "strict-fields", global = true)]
    pub strict_fields: bool,

    /// Disable colored output (also honors NO_COLOR)
    #[arg(long, global = true)]
    pub no_color: bool,

    /// Never prompt: fail with exit code 2 where a person would be asked
    ///
    /// Use in scripts and by AI agents. A confirmation then refuses and names
    /// `--yes`, `auth login` needs `--with-token`, `--editor` is refused (use
    /// `-t`/`-b`), the pager is skipped and git subprocesses do not prompt.
    /// This is NOT `--yes`: nothing destructive runs unless `--yes` is also
    /// given. Also enabled by `IFG_NO_INPUT=1` (`1` or `true`); the flag wins.
    #[arg(long, global = true)]
    pub no_input: bool,

    /// Caller-chosen key that makes a write safe to repeat after a timeout
    ///
    /// The server replays the first response for the same key. Only single-write commands on routes that support keys accept it (see
    /// `ifg schema`, field `accepts_idempotency_key`); any other command exits
    /// with code 2 before sending anything. The key is sent as the
    /// `Idempotency-Key` header on that command's write request, and a keyed
    /// write is retried with the same key after connection errors, 429 and
    /// 5xx. Use a key you chose: ifg never generates one. Allowed characters:
    /// A-Z, a-z, 0-9, `.`, `_`, `:`, `-` (1 to 255). When absent, the
    /// environment variable IRONFORGE_IDEMPOTENCY_KEY is used; this flag wins.
    #[arg(long, global = true, value_name = "KEY")]
    pub idempotency_key: Option<String>,

    /// The validated key for this invocation, filled in by `main` after the
    /// command is known. Never accepted from the command line.
    #[arg(skip)]
    // Read by `bootstrap`; the `gen_man` example only walks clap metadata.
    #[allow(dead_code)]
    pub idempotency: Option<ifg_client::IdempotencyKey>,

    /// Verbosity: -v logs each request, -vv also logs headers
    #[arg(short = 'v', long = "verbose", action = ArgAction::Count, global = true, default_value_t = 0)]
    pub verbose: u8,

    #[command(subcommand)]
    pub command: Command,
}

impl Cli {
    /// Whether any machine-readable structured output mode was requested.
    #[allow(dead_code)]
    pub fn structured(&self) -> bool {
        self.json
            || self.template.is_some()
            || self.output_fields.is_some()
            || self.jq.is_some()
            || self.jsonl
            || self.items
            || self.list_fields
            || self.strict_fields
    }

    /// Whether failures should append the single-line JSON error object to
    /// stderr. `--template` keeps its historical behavior (no error object).
    #[allow(dead_code)]
    pub fn machine_error_json(&self) -> bool {
        let collab_summary = self.batch_collab_summary();
        let collab_error_json = match &self.command {
            Command::Collab {
                command: CollabCommand::Resume(_) | CollabCommand::Verify(_),
                ..
            } => collab_summary == Some(false),
            _ => collab_summary.is_some(),
        };
        collab_error_json
            || self.json
            || self.output_fields.is_some()
            || self.jq.is_some()
            || self.jsonl
            || self.items
            || self.list_fields
            || self.strict_fields
    }

    #[allow(dead_code)]
    pub fn batch_collab_summary(&self) -> Option<bool> {
        match &self.command {
            Command::Collab {
                command:
                    CollabCommand::Batch {
                        command: CollabBatchCommand::Audit(_) | CollabBatchCommand::Snapshot { .. },
                    },
                ..
            } => Some(false),
            Command::Collab {
                command:
                    CollabCommand::Batch {
                        command: CollabBatchCommand::Prepare(args),
                    },
                ..
            } => Some(args.summary()),
            Command::Collab {
                command:
                    CollabCommand::Batch {
                        command: CollabBatchCommand::Dispatch(args),
                    },
                ..
            } => Some(args.summary()),
            Command::Collab {
                command: CollabCommand::Resume(args),
                ..
            } => Some(args.options.summary),
            Command::Collab {
                command:
                    CollabCommand::Task {
                        command:
                            CollabTaskCommand::Context { summary, .. }
                            | CollabTaskCommand::Overlaps { summary, .. },
                    },
                ..
            } => Some(*summary),
            Command::Collab {
                command:
                    CollabCommand::Batch {
                        command: CollabBatchCommand::Checks(args),
                    },
                ..
            } => Some(args.summary()),
            Command::Collab {
                command:
                    CollabCommand::Batch {
                        command: CollabBatchCommand::Resources(args),
                    },
                ..
            } => Some(args.summary()),
            Command::Collab {
                command: CollabCommand::Verify(args),
                ..
            } => Some(args.options.summary),
            Command::Collab {
                command:
                    CollabCommand::Batch {
                        command: CollabBatchCommand::List { summary, .. },
                    }
                    | CollabCommand::Group {
                        command: CollabGroupCommand::List { summary, .. },
                    },
                ..
            } => Some(*summary),
            Command::Collab {
                command:
                    CollabCommand::Batch {
                        command: CollabBatchCommand::Preflight { summary, .. },
                    },
                ..
            } => Some(*summary),
            Command::Collab {
                command:
                    CollabCommand::Batch {
                        command: CollabBatchCommand::Integration(args),
                    },
                ..
            } => Some(args.summary()),
            _ => None,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Read or update non-secret settings
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Define shortcuts to built-in commands (no shell execution)
    Alias {
        #[command(subcommand)]
        command: AliasCommand,
    },
    /// Open a repository page, file, issue, pull request or commit in a browser
    Browse {
        #[arg(long, group = "page")]
        issue: Option<i64>,
        #[arg(long, group = "page")]
        pr: Option<i64>,
        #[arg(long, group = "page")]
        releases: bool,
        /// Open repository settings
        #[arg(long, group = "page", conflicts_with = "git_ref")]
        settings: bool,
        /// Open the repository wiki
        #[arg(long, group = "page", conflicts_with = "git_ref")]
        wiki: bool,
        /// Open the pipeline list
        #[arg(
            long,
            group = "page",
            conflicts_with = "git_ref",
            visible_alias = "pipelines"
        )]
        actions: bool,
        /// Show line attribution for a file
        #[arg(long, requires = "file", conflicts_with = "lines")]
        blame: bool,
        /// Open a commit page by SHA
        #[arg(long, group = "page", value_name = "SHA")]
        commit: Option<String>,
        /// Open a file in the blob viewer
        #[arg(long, group = "page", value_name = "PATH", visible_alias = "blob")]
        file: Option<String>,
        /// Open a directory in the tree browser
        #[arg(long, group = "page", value_name = "PATH", visible_alias = "path")]
        dir: Option<String>,
        /// Position the page at a ref (branch, tag, or commit SHA)
        #[arg(long = "ref", value_name = "REF")]
        git_ref: Option<String>,
        /// Highlight a 1-based line or range in a file (START or START-END)
        #[arg(long, value_name = "START[-END]", requires = "file")]
        lines: Option<String>,
        /// Print the URL without launching a browser
        #[arg(short = 'n', long)]
        no_browser: bool,
    },
    /// Manage credentials for IronForge hosts
    ///
    /// Tokens are personal access tokens created in the web UI
    /// (Settings → Tokens). `auth login` reads one from a no-echo prompt on a
    /// terminal, or from stdin with `--with-token`/a pipe. `token_store =
    /// "keyring"` in the config keeps the token out of the config file.
    /// `IRONFORGE_CONFIG_DIR` gives an agent its own `hosts.toml` (tokens stay
    /// in that file; the keychain is not used). `status` shows which source
    /// the credential came from.
    /// `auth git-credential` implements the git credential helper protocol so
    /// `git clone`/`push` reuse the same token.
    ///
    /// Use `auth grant request ORG` with `--permission`, explicit `--repo-id`
    /// values (or `--no-repositories`) and `--expires-at` to get a browser
    /// approval URL. `auth grant list` and `auth grant view` show authorization
    /// status and versions. `auth grant narrow` and `auth grant revoke` take
    /// the expected `--version`. Use the approved version with
    /// `api --org-grant ORG/ID/VERSION`.
    Auth {
        #[command(subcommand)]
        command: AuthCommand,
    },
    /// Manage SSH public keys on your account
    SshKey {
        #[command(subcommand)]
        command: SshKeyCommand,
    },
    /// Raw pass-through to the IronForge REST API (paths relative to /api/v1/)
    ///
    /// Long-tail endpoints (packages, secrets, runners) work
    /// here until they get first-class commands. `-f key=value` (also
    /// `--field` or `--raw-field`) sends a string field. `-F key=value` adds
    /// typed/nested values, `-H 'Name: value'` adds headers, and
    /// `--input file` sends a raw JSON body. `{owner}`, `{repo}`
    /// and `{branch}` in the path are resolved from the repository context.
    /// Fields use GET query parameters by default. With --strict-gh, choose
    /// the method explicitly (for example, -X GET or -X POST).
    /// `--paginate` merges page `data` arrays (or `items` cursor pages) and
    /// `--slurp` keeps page boundaries; `--cache DURATION` opts in to a local
    /// cache for anonymous public GETs.
    Api {
        #[command(flatten)]
        args: ApiArgs,
    },
    /// Work with repositories
    ///
    /// Use `repo edit --enable-issues` or `--enable-wiki` to enable a feature.
    /// Pass `=false` to the corresponding flag to disable it.
    Repo {
        #[command(subcommand)]
        command: RepoCommand,
    },
    /// Work with issues
    ///
    /// Set a type (bug, feature, task) with create/edit --type, clear it
    /// with edit --clear-type (alias --remove-type), and filter issue list
    /// with --type. Repository admins can delete, list deleted issues, and restore.
    ///
    /// View, edit, close, reopen and comment take a number or an Issue URL.
    /// A URL selects the repository; all edit targets must be in that repository.
    /// `issue list -L N` limits terminal results and `issue list --web` opens
    /// the Issues page with filters it can display.
    ///
    /// `issue view --projects` includes personal project and item IDs.
    /// `issue create --project` and `issue edit --add-project` /
    /// `--remove-project` manage links. Repeat the flags for multiple
    /// projects; use `id:ID` or `name:NAME` for an explicit selector.
    ///
    /// `issue artifact download` exports one or more versioned documents.
    /// Use `issue artifact history` for revision history, and
    /// `issue artifact list --deleted` to find documents to restore.
    ///
    /// `issue attachment` supports list, upload, view, download and delete.
    /// With --comment, supply the issue comment ID instead of an issue number.
    /// Use `issue create --recover` to resume a failed creation or
    /// `issue attachment resume ID` for a partial edit.
    Issue {
        #[command(subcommand)]
        command: IssueCommand,
    },
    /// Work with pull requests (`checkout` fetches the head branch)
    ///
    /// `ifg pr create` defaults `--head` to the current branch and refuses to
    /// open a PR whose commits are not pushed yet. `checkout` fetches the PR
    /// head — from the fork when the PR came from one — into a local branch
    /// named `pr-<number>`; running it again fast-forwards that branch, and
    /// it falls back to the server's `refs/pull/<n>/head` mirror when the
    /// head branch has been deleted.
    ///
    /// `pr list -L N` limits terminal results. `pr list --web` opens the
    /// selected state tab. `pr diff --web` opens the Changes tab.
    /// `pr merge --match-head-commit SHA` is an alias for `--expected-head SHA`.
    ///
    /// `pr view --projects` includes personal project and item IDs.
    /// `pr create --project` and `pr edit --add-project` /
    /// `--remove-project` manage links. Repeat the flags for multiple
    /// projects; use `id:ID` or `name:NAME` for an explicit selector.
    ///
    /// `pr attachment` supports list, upload, view, download and delete.
    /// Use --comment with an inline review comment ID and --review-on PR
    /// with a top-level review ID. Deleting requires confirmation or --yes.
    /// Use `pr create --recover` to resume a failed creation or
    /// `pr attachment resume ID` after a partial edit, comment or review.
    ///
    /// A fork administrator can grant or revoke PR-specific maintainer editing
    /// with `pr edit --allow-maintainer-edit[=false]`. An upstream writer can
    /// use the grant with `pr update-branch --rebase --maintainer-edit`.
    Pr {
        #[command(subcommand)]
        command: PrCommand,
    },
    /// Write commits on the server without a local checkout
    ///
    /// Every commit command names the branch and the commit it must still be
    /// at (`--expected-sha`, the full 40-character SHA you read). If the branch
    /// moved, the server refuses with 409 REF_ADVANCED and writes nothing; it
    /// never creates the branch. `--dry-run` runs every check and prints what
    /// would happen without writing. Commits made through a token that belongs
    /// to an agent are authored as that agent.
    Commit {
        #[command(subcommand)]
        command: CommitCommand,
    },
    /// Work with repository branches
    Branch {
        #[command(subcommand)]
        command: BranchCommand,
    },
    /// Inspect repository tags
    Tag {
        #[command(subcommand)]
        command: TagCommand,
    },
    /// Inspect, preflight and manage IronForge branch and tag protection rules
    ///
    /// IronForge does not implement GitHub-style rulesets. It stores branch
    /// protection rules and tag protection rules separately, and IDs are only
    /// unique within a kind (`branch` or `tag`), so `view`/`edit`/`delete` take
    /// `--kind`. JSON output marks every rule with `kind`, `model` and
    /// `github_ruleset_equivalent: false`; it is not the `gh ruleset` model.
    ///
    /// `list`/`view` need repository read access (rules are visible to
    /// read-only members and, on public repositories, anonymous readers);
    /// `create`/`edit`/`delete` need repository admin. `check` is a read-only
    /// preflight that reuses the server's actual push and direct-commit
    /// decision functions and also evaluates repository permission, archived
    /// state and the calling token's scope and branch limit. It returns
    /// `decision: denied`, `unknown` or `allowed`; an unknown condition is
    /// never reported as allowed. It does not evaluate PR merge readiness —
    /// PR-specific gates belong to `ifg pr readiness <number>`.
    ///
    /// Use `list --parents` to include inherited organization branch rules,
    /// `view ID --parent` to inspect one of them, and `effective BRANCH` to
    /// see the combined requirements. Use `--org ORG` to list or manage
    /// organization branch rules directly.
    Ruleset {
        #[command(subcommand)]
        command: RulesetCommand,
    },
    /// Manage repository webhooks
    Webhook {
        #[command(subcommand)]
        command: WebhookCommand,
    },
    /// Manage the agent accounts you own and their tokens
    ///
    /// An agent is an account that belongs to you, named
    /// `<your username>-agent-<name>`, for tools that act on your behalf.
    /// These commands need your own login: an agent's token cannot manage
    /// agents. Its commits and API writes are attributed to the agent, and the
    /// audit log records you as the person it acted for.
    Agent {
        #[command(subcommand)]
        command: AgentCommand,
    },
    /// Reserve and manage agent draft branch namespaces
    ///
    /// A namespace reserves a branch directory such as `agent/<id>/`. Pushes
    /// under it trigger CI but send no webhooks or mail, and the server
    /// deletes the branches after the namespace expires and its grace period
    /// ends. Durations take `s`, `m`, `h` or `d` (`90m`, `7d`); a bare
    /// number is seconds.
    Draft {
        #[command(subcommand)]
        command: DraftCommand,
    },
    /// Work with CI pipelines
    ///
    /// `ci logs --follow` streams the job log over a WebSocket and resumes
    /// from the last printed line when the connection drops; servers without
    /// WebSocket support fall back to polling. `ci approve` clears an
    /// environment gate; `ci retry` re-runs a finished pipeline.
    /// `ci artifacts` lists a pipeline's artifacts, `ci download` streams one
    /// into a directory (by id or name), and `ci artifact delete` removes one.
    Ci {
        #[command(subcommand)]
        command: CiCommand,
    },
    /// Inspect and manage existing pipeline runs
    ///
    /// Use `ci run` or `workflow run` to start a pipeline.
    ///
    /// If you previously used a custom `run` alias, copy its expansion to a
    /// new name with `alias set`, then remove the old name with `alias delete run`.
    Run {
        #[command(subcommand)]
        command: RunCommand,
    },
    /// Manage repository, organization, and environment CI secrets
    ///
    /// Secret values are only read from a hidden terminal prompt, `--file` or
    /// stdin; they are never accepted as arguments and never printed in
    /// output, logs or errors. Managing secrets requires admin access to the scope.
    Secret {
        /// Target an organization instead of a repository
        #[arg(long, global = true, value_name = "ORG")]
        org: Option<String>,
        /// Target a deployment environment in the selected repository
        #[arg(long, global = true, value_name = "ENV")]
        environment: Option<String>,
        #[command(subcommand)]
        command: SecretCommand,
    },
    /// Manage repository, organization, and environment CI variables
    ///
    /// Variables are injected as environment variables into pipeline jobs.
    /// `--environment` scopes a value to jobs that name that deployment
    /// environment. Runtime precedence is environment, repository, organization.
    /// A secret with the same name takes precedence over a variable.
    Variable {
        /// Target an organization instead of a repository
        #[arg(long, global = true, value_name = "ORG")]
        org: Option<String>,
        #[command(subcommand)]
        command: VariableCommand,
    },
    /// List and delete repository CI caches
    ///
    /// Cache archives are listed by opaque id and the SHA-256 of their key.
    /// `cache list --ref main` shows shared and exclusive entries. Only
    /// exclusive entries are eligible for `cache delete --ref main`.
    /// Both commands need repository admin; a runner token is not accepted.
    Cache {
        #[command(subcommand)]
        command: CacheCommand,
    },
    /// Inspect and run the repository's workflow definitions
    ///
    /// A workflow is a file the repository declares (`.gitea/workflows/*.yml`
    /// or `.ironforge-ci.yml`); a pipeline is one run of it. `workflow list`
    /// shows the definitions and whether each is enabled, `workflow run`
    /// starts one by hand and prints the pipeline number to hand to
    /// `ci wait`, and `workflow enable` / `workflow disable` switch a
    /// definition's triggers on or off. Disabling is a write that changes
    /// whether pushes run CI, so it asks for confirmation unless `--yes`.
    Workflow {
        #[command(subcommand)]
        command: WorkflowCommand,
    },
    /// Read the repository event log by cursor
    ///
    /// `events list` makes one plain read: the events after `--since`, plus
    /// `next_cursor` to pass back on the next call. Without `--since` the
    /// server returns only the current cursor, which is the starting position
    /// and not an empty result. The command never waits for new events.
    Events {
        #[command(subcommand)]
        command: EventsCommand,
    },
    /// Coordinate agent sessions, tasks, messages and handoffs
    ///
    /// Use `batch list --root DIR` to find local plans or `group list -R OWNER/REPO`
    /// to find groups created in an IronForge anchor repository.
    ///
    /// Use `resume --batch DIR` to show a batch report and `verify --batch DIR`
    /// to check its current stage. Use `resume --group ID` or `resume --task ID`
    /// to discover visible context on IronForge. These commands only read, use
    /// JSON by default and accept `--summary` or `--offline`.
    ///
    /// `task context TASK_ID` reads selected sections within a byte budget
    /// (default 16384). `task overlaps TASK_ID` reads one page of declared
    /// path overlap hints. Both use JSON by default, accept `--summary`,
    /// and use account credentials without a session file.
    Collab {
        /// Private file holding this agent's session credentials
        #[arg(long, global = true)]
        session_file: Option<std::path::PathBuf>,
        #[command(subcommand)]
        command: CollabCommand,
    },
    /// Work with releases and their assets
    ///
    /// `release download` checks asset sizes and available SHA-256 digests
    /// before writing output. It warns if no digest is available and keeps
    /// existing files on mismatch. `release create` uploads files
    /// with a streaming request, so large artifacts do not sit in memory.
    Release {
        #[command(subcommand)]
        command: ReleaseCommand,
    },
    /// Work with repository labels
    Label {
        #[command(subcommand)]
        command: LabelCommand,
    },
    /// Read and manage repository Wiki pages
    Wiki {
        #[command(subcommand)]
        command: WikiCommand,
    },
    /// Work with repository milestones
    Milestone {
        #[command(subcommand)]
        command: MilestoneCommand,
    },
    /// Manage repository boards, columns and cards (Kanban)
    ///
    /// Every command is repository-scoped: it reads and writes the boards of
    /// the repository chosen with -R (or inferred from git). Organization
    /// Projects, custom fields and cross-repository boards are not supported.
    /// Board, column and card selectors accept the numeric id or an exact name
    /// (a card's note text for cards); ambiguous names are refused with the
    /// candidate ids instead of guessing. Positions are 0-based and match the
    /// web board: 0 is the first slot and the number of cards in the target
    /// column appends. `--issue NUMBER` refers to an issue number of this
    /// repository, resolved to its database id before the card request.
    /// `ifg project` is an alias for this command.
    Board {
        /// Interpret the board selector as an ID or exact name
        #[arg(long, global = true, value_enum)]
        board_by: Option<BoardSelector>,
        #[command(subcommand)]
        command: BoardCommand,
    },
    /// Alias for `ifg board`: repository boards
    ///
    /// This command reads and writes the same repository-scoped boards as
    /// `ifg board`. Use `ifg projects` for personal and organization projects.
    Project {
        /// Interpret the repository board selector as an ID or exact name
        #[arg(long, global = true, value_enum)]
        board_by: Option<BoardSelector>,
        #[command(subcommand)]
        command: BoardCommand,
    },
    /// Manage personal or organization cross-repository projects
    ///
    /// Use `ifg projects` for personal cross-repository projects and `--org` for an
    /// organization namespace. Add items with an explicit OWNER/REPO, `--type issue|pr` and
    /// `--number`; the repository must be on the same IronForge instance and
    /// currently readable by you (and by your token's repository allow-list).
    /// Built-in statuses are todo, in_progress and done; changing them never
    /// writes back to the linked issue or pull request. Item and project
    /// updates are versioned: when `--expected-version` is omitted the command
    /// reads the current version first, and a concurrent change is reported as
    /// a version conflict. Closing a project refuses item writes until it is
    /// reopened. `ifg project` (singular) remains the repository-board alias.
    ///
    /// Bare positive numbers select project IDs; `id:ID` and `name:NAME`
    /// explicitly select an ID or an exact name. `projects item view` shows
    /// one item; `item archive` / `item restore` change its archive state,
    /// not the project's state. `item list` can filter by assignee, label,
    /// source object state and archive state on supported servers. Use
    /// `--search` to search visible projects or items before paging.
    ///
    /// Use `field create --type number` to add an exact decimal field with
    /// up to 18 integer and 9 fractional digits. Set it with
    /// `item plan --field KEY=VALUE` or clear it with `--clear-field KEY`.
    /// `item list --query` supports OR, AND and negation with `-`;
    /// for example, `status:done OR is:issue field:estimate:>=2`.
    /// These features require a server that advertises support.
    Projects {
        /// Select an organization by its current name
        #[arg(long, global = true, value_name = "ORG")]
        org: Option<String>,
        #[command(subcommand)]
        command: ProjectsCommand,
    },
    /// Show the current branch's pull request and recent pipeline runs, or
    /// cross-repository work with --all / --org
    ///
    /// Without flags this is the one-screen "where am I" answer for the
    /// checkout: the repository, branch, the open PR whose head is this branch
    /// and the last few pipeline runs for it.
    ///
    /// With --all (or --org NAME) it works without a git checkout and
    /// summarizes, per repository and organization, issues assigned to you,
    /// review requests, open PRs you authored, failed/pending CI runs and
    /// unread notifications. Sections that are empty, forbidden or unavailable
    /// are reported distinctly; partial results set complete=false.
    Status {
        /// Aggregate across every repository you can read (no checkout needed)
        #[arg(long)]
        all: bool,
        /// Restrict the cross-repository view to one owner or organization
        /// (implies --all)
        #[arg(long, value_name = "ORG")]
        org: Option<String>,
        /// Exclude a repository from the cross-repository view (repeatable)
        #[arg(long, value_name = "OWNER/NAME")]
        exclude: Vec<String>,
        #[command(flatten)]
        saved: SavedFilterArgs,
    },
    /// Search repositories, issues, pull requests, wiki pages and code
    ///
    /// Without a subcommand, `ifg search QUERY` keeps its original meaning:
    /// repositories, issues and wiki pages in one table, narrowed by `--type`.
    /// The subcommands add the per-type entry points and the types the combined
    /// search deliberately leaves out (pull requests and code), each with the
    /// filters that type actually supports.
    ///
    /// A query spelled like a subcommand is ambiguous: `ifg search code` means
    /// "search code", so searching for the word `code` needs the `--` escape —
    /// `ifg search -- code`, or `ifg search --type issues -- code` to keep the
    /// old combined search. This is the same escape `gh search` uses for
    /// queries that start with a hyphen.
    ///
    /// Issue and PR searches support project links, discussion locks, comment
    /// authors and counts, close dates, and literal matching by text field.
    /// For issues, pull requests and `issues --include-prs`, use
    /// --visibility public|private or --language LANG to filter their
    /// repositories by visibility or an indexed language.
    /// Commit search supports --hash and --tree for full object IDs and
    /// --author-name, --committer-name and --committer-email for exact matches.
    /// Code and commit searches support additional filters in bounded Git reads.
    /// Use a search subcommand's --help to see its filters.
    Search {
        #[command(subcommand)]
        command: Option<Box<SearchCommand>>,
        /// Query text for the combined search (legacy form)
        ///
        /// The server understands qualifiers such as `repo:owner/name` and
        /// `state:open` here. Use `--` before a query that is spelled like a
        /// subcommand: `ifg search -- code`.
        #[arg(value_name = "QUERY")]
        query: Option<String>,
        /// all / repo / issue / wiki
        #[arg(long = "type", default_value = "all")]
        search_type: String,
        /// Stop after N hits (default 30)
        #[arg(short = 'L', long)]
        limit: Option<u64>,
        /// Author filter: a username, or @me for yourself
        #[arg(long, value_name = "USER")]
        author: Option<String>,
        /// Issue or pull request state: open / closed / merged
        #[arg(long, value_name = "STATE")]
        state: Option<String>,
        /// Label a result must carry; repeat for several
        #[arg(long, value_name = "LABEL")]
        label: Vec<String>,
        /// Sort key: created / updated / stars / forks / name
        #[arg(long, value_name = "KEY")]
        sort: Option<String>,
        /// Sort direction: asc / desc
        #[arg(long, value_name = "DIR")]
        order: Option<String>,
    },
    /// Read AI-oriented project context: summary, tree, map, symbols, code search, PR
    ///
    /// Each subcommand is one request to IronForge's AI aggregate endpoints,
    /// so an agent gets a repository's context in a single call. All are
    /// reads except `index`, which rebuilds the code search and symbol index.
    /// `--json` prints the server's object unchanged; `--template` renders
    /// the same object; without either, a compact Markdown-style view is
    /// printed. Code search covers the default branch only.
    Context {
        #[command(subcommand)]
        command: ContextCommand,
    },
    /// Work with organizations
    ///
    /// Members are addressed by username: `org add-member` resolves the name
    /// through `GET /users/{username}` and posts the numeric id, and
    /// `org members` shows the username the server resolves for each row
    /// (falling back to `#id` when the account is gone).
    Org {
        #[command(subcommand)]
        command: OrgCommand,
    },
    /// List and manage your notifications
    Notifications {
        #[command(subcommand)]
        command: Option<NotificationsCommand>,
    },
    /// Print an MCP client config for IronForge's stdio MCP server
    ///
    /// Prints a JSON snippet (`mcpServers`) that starts `ironforge-mcp` with
    /// the resolved host. The token is never printed: the snippet refers to
    /// `${IRONFORGE_PAT}`, which you export in the environment the client
    /// starts from (for example `export IRONFORGE_PAT="$(ifg auth token)"`).
    /// Nothing is written to disk and no request is made to the server.
    Mcp {
        #[command(subcommand)]
        command: McpCommand,
    },
    /// Check the whole setup: host, token, scopes, server version, streaming
    ///
    /// Answers "why does this command fail" without a debugging session, and
    /// exits 1 when something is actually broken (warnings do not fail).
    Doctor,
    /// Print the client version and (when reachable) the server version
    Version,
    /// Show the contract, versions and capabilities the server offers
    ///
    /// Without `-R` this reads the instance-wide endpoint, even inside a git
    /// checkout. `-R OWNER/NAME` reads the repository endpoint instead, which
    /// also reports your access to that repository. `--has NAME` prints
    /// nothing: it exits 0 when the server lists the capability and 1 when it
    /// does not. A server too old to expose capabilities fails with exit
    /// code 8 rather than reporting an empty list.
    Capabilities {
        /// Check for one capability by name instead of printing the list
        #[arg(long, value_name = "NAME")]
        has: Option<String>,
    },
    /// Describe the commands as JSON for agents (no network or login needed)
    ///
    /// Lists every command with its arguments, whether `--json` is accepted,
    /// and whether it reads, writes or deletes. Give a command path to print
    /// only that subtree, e.g. `ifg schema pr merge`.
    Schema {
        /// Command path to narrow the output to (default: every command)
        #[arg(value_name = "COMMAND")]
        command_path: Vec<String>,
    },
    /// Install and run `ifg-<name>` extensions of your own choosing
    ///
    /// An extension is a program you chose to trust; ifg does not verify,
    /// sign or endorse one. Only a program inside `<config>/extensions/<name>/`
    /// is ever run: it gets your arguments exactly as typed (never through a
    /// shell), inherits the terminal, and its exit status becomes ifg's. No
    /// token or session key is added to its environment.
    ///
    /// `ifg extension exec NAME -- ARGS` always runs the program. `ifg NAME
    /// ARGS` does too, unless NAME is a built-in command or an alias, which
    /// always win. Extensions cannot take over a built-in name.
    ///
    /// A local install copies a file you already have and cannot be upgraded.
    /// A remote install (`OWNER/REPO`) reads an IronForge release, matches one
    /// asset for this machine, verifies its SHA-256 and records the tag, so
    /// `extension upgrade` can move it forward.
    Extension {
        #[command(subcommand)]
        command: ExtensionCommand,
    },
    /// Manage skill packages in the IronForge skill registry
    ///
    /// Skills are content bundles (SKILL.md plus supporting files) installed
    /// as data under ifg's own skill directory. Nothing in a skill is ever
    /// executed, and repository descriptions, preview text and archive
    /// contents are always treated as data, not instructions.
    ///
    /// Install, update and remove stay inside the controlled skill root
    /// (`<config>/skills`, or `--dir DIR`); ifg never writes to Codex,
    /// Claude or any other agent's global skill directory.
    Skill {
        #[command(subcommand)]
        command: SkillCommand,
    },
    /// Print a shell completion script (bash / zsh / fish / powershell)
    Completions {
        /// Target shell
        shell: clap_complete::Shell,
    },
}

#[derive(Debug, clap::Args, Default)]
pub struct SavedFilterArgs {
    /// Save these filters locally under a new name after a successful query
    #[arg(long, value_name = "NAME", conflicts_with = "use_filter")]
    pub save_filter: Option<String>,
    /// Reuse saved filters for this instance and account
    #[arg(long, value_name = "NAME", conflicts_with = "save_filter")]
    pub use_filter: Option<String>,
}

#[derive(Debug, clap::Args)]
pub struct ItemSearchRefinements {
    /// Repository visibility, public or private (case-insensitive)
    #[arg(long, value_name = "VISIBILITY")]
    pub visibility: Option<String>,
    /// Exact language label in the repository's code index (case-insensitive)
    #[arg(long, value_name = "LANG")]
    pub language: Option<String>,
    /// Project selector: ID, id:ID, name:NAME or exact name
    #[arg(long, value_name = "SELECTOR", conflicts_with = "no_project")]
    pub project: Option<String>,
    /// Resolve --project in this organization namespace
    #[arg(long, value_name = "ORG", requires = "project")]
    pub project_org: Option<String>,
    /// Only items with no project association visible to the current caller
    #[arg(long, conflicts_with = "project")]
    pub no_project: bool,
    /// Discussion lock state, true or false (uses true without a value)
    #[arg(long, num_args = 0..=1, default_missing_value = "true", value_parser = ["true", "false"])]
    pub locked: Option<String>,
    /// Actual comment author (username or @me)
    #[arg(long, value_name = "USER")]
    pub commenter: Option<String>,
    /// Comment count or range
    #[arg(long, value_name = "RANGE")]
    pub comments: Option<String>,
    /// Find a complete @org/team mention in visible text
    #[arg(long, visible_alias = "team-mention", value_name = "ORG/TEAM")]
    pub team_mentions: Option<String>,
    /// Issue comments plus reactions on an issue and its live comments (issues only)
    #[arg(long, value_name = "RANGE")]
    pub interactions: Option<String>,
    /// Reactions on an issue and its live comments (issues only)
    #[arg(long, value_name = "RANGE")]
    pub reactions: Option<String>,
    /// UTC date or date range for currently closed items
    #[arg(long, value_name = "DATE")]
    pub closed: Option<String>,
    /// Match a literal in title, body and/or comments (comma-separated)
    #[arg(long = "match", value_delimiter = ',', value_parser = ["title", "body", "comments"])]
    pub match_fields: Vec<String>,
}

#[derive(Debug, clap::Args)]
pub struct CodeSearchRefinements {
    /// File extension, with an optional leading dot
    #[arg(long, value_name = "EXT")]
    pub extension: Option<String>,
    /// Raw blob size in bytes, exact or range
    #[arg(long, value_name = "RANGE")]
    pub size: Option<String>,
    /// Match content, path or both and show the matching line when available
    #[arg(long = "match", value_parser = ["content", "path", "both"])]
    pub location: Option<String>,
}

#[derive(Debug, clap::Args)]
pub struct CommitSearchRefinements {
    /// Full commit object ID (40 or 64 hexadecimal digits)
    #[arg(long, value_name = "SHA", value_parser = parse_commit_object_id)]
    pub hash: Option<String>,
    /// Full root tree object ID (40 or 64 hexadecimal digits)
    #[arg(long, value_name = "SHA", value_parser = parse_commit_object_id)]
    pub tree: Option<String>,
    /// Exact author name, case-insensitive
    #[arg(long, value_name = "NAME", value_parser = parse_commit_signature)]
    pub author_name: Option<String>,
    /// Exact committer name, case-insensitive
    #[arg(long, value_name = "NAME", value_parser = parse_commit_signature)]
    pub committer_name: Option<String>,
    /// Exact committer email, case-insensitive
    #[arg(long, value_name = "EMAIL", value_parser = parse_commit_signature)]
    pub committer_email: Option<String>,
    /// Exact author email, case-insensitive
    #[arg(long, value_name = "EMAIL")]
    pub author_email: Option<String>,
    /// Committer name or email substring
    #[arg(long, value_name = "NAME")]
    pub committer: Option<String>,
    /// UTC author date or range
    #[arg(long, value_name = "DATE")]
    pub author_date: Option<String>,
    /// UTC committer date or range
    #[arg(long, value_name = "DATE")]
    pub committer_date: Option<String>,
    /// Full SHA of a direct parent commit
    #[arg(long, value_name = "SHA")]
    pub parent: Option<String>,
    /// Merge status, true or false (uses true without a value)
    #[arg(long, num_args = 0..=1, default_missing_value = "true", value_parser = ["true", "false"])]
    pub merge: Option<String>,
}

fn parse_commit_object_id(value: &str) -> Result<String, &'static str> {
    let value = value.trim();
    if !matches!(value.len(), 40 | 64) || !value.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("expected a full object ID of 40 or 64 hexadecimal digits");
    }
    Ok(value.to_owned())
}

fn parse_commit_signature(value: &str) -> Result<String, &'static str> {
    let value = value.trim();
    if value.is_empty() || value.len() > 255 || value.chars().any(char::is_control) {
        return Err("expected 1-255 bytes without control characters");
    }
    Ok(value.to_owned())
}

/// `ifg search <type>` — one entry point per result type.
///
/// Each variant carries only the filters that type understands, so
/// `ifg search repos --label bug` is a usage error rather than a silently
/// ignored flag. `--limit` is the page size the caller asked for; the command
/// keeps fetching pages until it has that many hits or the result set ends.
#[derive(Debug, Subcommand)]
pub enum SearchCommand {
    /// Search repositories
    Repos {
        #[command(flatten)]
        saved: SavedFilterArgs,
        /// Query text (qualifiers such as owner: are understood)
        query: Option<String>,
        /// Owner filter, a username or an organization name
        #[arg(long, value_name = "OWNER")]
        owner: Option<String>,
        /// Star count: N, N..M, >=N, >N, <=N or <N
        #[arg(long, value_name = "RANGE")]
        stars: Option<String>,
        /// Exact repository license identifier (case-insensitive)
        #[arg(long, value_name = "ID")]
        license: Option<String>,
        /// Fork count or range
        #[arg(long, value_name = "RANGE")]
        forks: Option<String>,
        /// Number of repository topics or range
        #[arg(long, aliases = ["number-topics", "topic-count"], value_name = "RANGE")]
        topics: Option<String>,
        /// Observed default-branch file size in bytes, exact or range
        #[arg(long, value_name = "RANGE")]
        size: Option<String>,

        /// Repository topic
        #[arg(long, value_name = "TOPIC")]
        topic: Option<String>,
        /// Language present in the repository's code index
        #[arg(long, value_name = "LANG")]
        language: Option<String>,
        /// public / private
        #[arg(long, value_name = "VISIBILITY")]
        visibility: Option<String>,
        /// true / false
        #[arg(long, value_name = "BOOL")]
        archived: Option<String>,
        /// created / updated / stars / forks / name
        #[arg(long, value_name = "KEY")]
        sort: Option<String>,
        /// asc / desc
        #[arg(long, value_name = "DIR")]
        order: Option<String>,
        /// Created-date filter (YYYY-MM-DD, >=DATE, <DATE or A..B)
        #[arg(long, value_name = "DATE")]
        created: Option<String>,
        /// Updated-date filter
        #[arg(long, value_name = "DATE")]
        updated: Option<String>,
        /// Stop after N hits (default 30)
        #[arg(short = 'L', long)]
        limit: Option<u64>,
    },
    /// Search issues
    Issues {
        #[command(flatten)]
        refinements: ItemSearchRefinements,
        #[command(flatten)]
        saved: SavedFilterArgs,
        /// Query text
        query: Option<String>,
        /// Filter issue types, including untyped issues (none)
        #[arg(long = "type", value_parser = ["bug", "feature", "task", "none"])]
        issue_type: Option<String>,
        /// Include pull requests and sort both types together
        #[arg(long, conflicts_with_all = ["issue_type", "interactions", "reactions"])]
        include_prs: bool,
        /// Author filter: a username, or @me
        #[arg(long, value_name = "USER")]
        author: Option<String>,
        /// Assignee filter: a username, or @me
        #[arg(long, value_name = "USER")]
        assignee: Option<String>,
        /// Only issues without any assignee
        #[arg(long, conflicts_with = "assignee")]
        no_assignee: bool,
        /// Only issues without any label
        #[arg(long, conflicts_with = "label")]
        no_label: bool,
        /// Milestone title, `none` (no milestone) or `*` (any milestone)
        #[arg(long, value_name = "NAME")]
        milestone: Option<String>,
        /// Only items without a milestone (same as --milestone none)
        #[arg(long, conflicts_with = "milestone")]
        no_milestone: bool,
        /// Only issues mentioning this user as @name (`@me` = yourself)
        #[arg(long, value_name = "USER")]
        mentions: Option<String>,
        /// Only issues this user participated in: author, assignee or commenter (`@me` = yourself)
        #[arg(long, alias = "involves", value_name = "USER")]
        participant: Option<String>,
        /// Restrict to archived (true) or active (false) repositories
        #[arg(long, num_args = 0..=1, default_missing_value = "true", value_name = "BOOL")]
        archived: Option<String>,
        /// Restrict to repositories under this owner or organization (repeatable)
        #[arg(long, value_name = "OWNER")]
        owner: Vec<String>,
        /// open / closed
        #[arg(long, value_name = "STATE")]
        state: Option<String>,
        /// Label a result must carry; repeat for several
        #[arg(long, value_name = "LABEL")]
        label: Vec<String>,
        /// created / updated
        #[arg(long, value_name = "KEY")]
        sort: Option<String>,
        /// asc / desc
        #[arg(long, value_name = "DIR")]
        order: Option<String>,
        /// Created-date filter
        #[arg(long, value_name = "DATE")]
        created: Option<String>,
        /// Updated-date filter
        #[arg(long, value_name = "DATE")]
        updated: Option<String>,
        /// Stop after N hits (default 30)
        #[arg(short = 'L', long)]
        limit: Option<u64>,
    },
    /// Search pull requests
    ///
    /// A pull request and an issue can share a number, so `prs` searches only
    /// pull requests: `--state merged` is a merged PR, `--state closed` is a
    /// closed one that was never merged, and `--draft true` narrows to drafts.
    Prs {
        #[command(flatten)]
        refinements: ItemSearchRefinements,
        #[command(flatten)]
        saved: SavedFilterArgs,
        /// Query text
        query: Option<String>,
        /// Author filter: a username, or @me
        #[arg(long, value_name = "USER")]
        author: Option<String>,
        /// Only PRs assigned to this user, or @me
        #[arg(long, value_name = "USER", conflicts_with = "no_assignee")]
        assignee: Option<String>,
        /// Only PRs without any assignee
        #[arg(long, conflicts_with = "assignee")]
        no_assignee: bool,
        /// open / closed / merged
        #[arg(long, value_name = "STATE")]
        state: Option<String>,
        /// Label a result must carry; repeat for several
        #[arg(long, value_name = "LABEL")]
        label: Vec<String>,
        /// true / false
        #[arg(long, value_name = "BOOL")]
        draft: Option<String>,
        /// Only PRs with a pending review request for this user, or @me
        #[arg(long, value_name = "USER")]
        review_requested: Option<String>,
        /// Only PRs previously reviewed by this user, or @me
        #[arg(long, value_name = "USER")]
        reviewed_by: Option<String>,
        /// Current human review status
        #[arg(long, value_parser = ["approved", "changes_requested", "review_required"])]
        review_status: Option<String>,
        /// Only PRs whose head commit CI state is pending, success or failure
        #[arg(long, value_name = "STATE", value_parser = ["pending", "success", "failure"])]
        checks: Option<String>,
        /// Only PRs without any label
        #[arg(long, conflicts_with = "label")]
        no_label: bool,
        /// Milestone title, `none` (no milestone) or `*` (any milestone)
        #[arg(long, value_name = "NAME")]
        milestone: Option<String>,
        /// Only items without a milestone (same as --milestone none)
        #[arg(long, conflicts_with = "milestone")]
        no_milestone: bool,
        /// Only PRs mentioning this user as @name (`@me` = yourself)
        #[arg(long, value_name = "USER")]
        mentions: Option<String>,
        /// Only PRs this user participated in: author, reviewer or commenter (`@me` = yourself)
        #[arg(long, alias = "involves", value_name = "USER")]
        participant: Option<String>,
        /// Restrict to archived (true) or active (false) repositories
        #[arg(long, num_args = 0..=1, default_missing_value = "true", value_name = "BOOL")]
        archived: Option<String>,
        /// Restrict to repositories under this owner or organization (repeatable)
        #[arg(long, value_name = "OWNER")]
        owner: Vec<String>,
        /// Base branch
        #[arg(long, value_name = "BRANCH")]
        base: Option<String>,
        /// Head branch
        #[arg(long, value_name = "BRANCH")]
        head: Option<String>,
        /// created / updated
        #[arg(long, value_name = "KEY")]
        sort: Option<String>,
        /// asc / desc
        #[arg(long, value_name = "DIR")]
        order: Option<String>,
        /// Created-date filter
        #[arg(long, value_name = "DATE")]
        created: Option<String>,
        /// Updated-date filter
        #[arg(long, value_name = "DATE")]
        updated: Option<String>,
        /// Merged-date filter
        #[arg(long, visible_alias = "merged-at", value_name = "DATE")]
        merged: Option<String>,
        /// Stop after N hits (default 30)
        #[arg(short = 'L', long)]
        limit: Option<u64>,
    },
    /// Search wiki pages
    Wiki {
        /// Query text
        query: Option<String>,
        /// Author filter: a username, or @me
        #[arg(long, value_name = "USER")]
        author: Option<String>,
        /// created / updated
        #[arg(long, value_name = "KEY")]
        sort: Option<String>,
        /// asc / desc
        #[arg(long, value_name = "DIR")]
        order: Option<String>,
        /// Stop after N hits (default 30)
        #[arg(short = 'L', long)]
        limit: Option<u64>,
    },
    /// Search code in one repository, explicit repositories, or an owner namespace
    ///
    /// Use -R or a checkout. Without --ref this searches the default branch
    /// index. An explicit --ref selects a bounded case-insensitive literal
    /// search of that Git tree, without modifying the shared index.
    /// --scope-repo searches up to 8 explicit repositories. --owner searches up
    /// to 128 readable repositories using their Git trees at query time.
    /// Owner searches cover the first 100 globally sorted results. A missing
    /// ref fails the search. With the default ref, confirmed empty repositories
    /// contribute zero results.
    Code {
        #[command(flatten)]
        refinements: CodeSearchRefinements,
        /// Query text
        query: String,
        /// Explicit cross-repository scope, OWNER/NAME (repeat, max 8)
        #[arg(long = "scope-repo", value_name = "OWNER/NAME")]
        repos: Vec<String>,
        /// Search the readable repositories of a user or organization
        #[arg(long, value_name = "USER_OR_ORG", conflicts_with = "repos")]
        owner: Option<String>,
        /// Cross-repository result page, 1-based
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..))]
        page: u32,
        /// Branch, tag or commit SHA (default: the default branch)
        #[arg(long = "ref", value_name = "REF")]
        git_ref: Option<String>,
        /// Only files under this path
        #[arg(long, value_name = "PATH")]
        path: Option<String>,
        /// Language filter, e.g. rust
        #[arg(long, value_name = "LANG")]
        language: Option<String>,
        /// File name filter
        #[arg(long, value_name = "NAME")]
        filename: Option<String>,
        /// Stop after N hits (default 30, max 100)
        #[arg(short = 'L', long)]
        limit: Option<u64>,
    },
    /// Search commits in one repository, explicit repositories, or an owner namespace
    ///
    /// Commit search walks one ref's history. --path narrows results to
    /// commits that changed a file or directory.
    /// --scope-repo searches up to 8 explicit repositories. --owner searches up
    /// to 128 readable repositories and covers the first 100 globally sorted
    /// results. Missing refs and truncated history fail owner searches. With
    /// the default ref, confirmed empty repositories contribute zero results.
    Commits {
        #[command(flatten)]
        refinements: CommitSearchRefinements,
        /// Query text matched against the commit subject
        query: Option<String>,
        /// Explicit cross-repository scope, OWNER/NAME (repeat, max 8)
        #[arg(long = "scope-repo", value_name = "OWNER/NAME")]
        repos: Vec<String>,
        /// Search the readable repositories of a user or organization
        #[arg(long, value_name = "USER_OR_ORG", conflicts_with = "repos")]
        owner: Option<String>,
        /// Cross-repository result page, 1-based
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..))]
        page: u32,
        /// Branch, tag or commit SHA (default: the default branch)
        #[arg(long = "ref", value_name = "REF")]
        git_ref: Option<String>,
        /// Only commits touching this path
        #[arg(long, value_name = "PATH")]
        path: Option<String>,
        /// Author filter: a name or email substring
        #[arg(long, value_name = "AUTHOR")]
        author: Option<String>,
        /// created / updated (both are the author date)
        #[arg(long, value_name = "KEY")]
        sort: Option<String>,
        /// asc / desc
        #[arg(long, value_name = "DIR")]
        order: Option<String>,
        /// Stop after N hits (default 30, max 100)
        #[arg(short = 'L', long)]
        limit: Option<u64>,
    },
}
#[derive(Debug, Subcommand)]
pub enum ExtensionCommand {
    /// Search repositories for installable `ifg-<name>` extensions
    ///
    /// Reads IronForge repository search, each candidate's topics and its
    /// release information. A result is `compatible` only when all of these
    /// hold: the repository is named `ifg-<name>` with a valid extension
    /// name, its newest release is published (not a draft), exactly one asset
    /// named `ifg-<name>-<target>` (optionally `-<version>-`, optionally
    /// `.tar.gz`) matches this machine, and that asset records a SHA-256
    /// digest. Anything else is listed as a `candidate` with the reasons: a
    /// topic-only repository, a missing release or asset, an ambiguous asset
    /// match, or a missing digest. Discovery is read-only and never installs
    /// or runs anything.
    Search {
        /// Text to search for in repository names and descriptions
        query: Option<String>,
        /// Only repositories of this user or organization
        #[arg(long, value_name = "OWNER")]
        owner: Option<String>,
        /// Result page to show (default 1)
        #[arg(long)]
        page: Option<u64>,
        /// Most candidates to report (default 30, max 100)
        #[arg(long)]
        limit: Option<u64>,
    },
    /// Open extension search (or one repository with -R) in a browser
    ///
    /// `--no-browser` prints the URL instead of launching a browser. Does not
    /// install or run anything.
    Browse {
        /// Search text used to build the web search URL
        query: Option<String>,
        /// Scope the web search to a user or organization
        #[arg(long, value_name = "OWNER")]
        owner: Option<String>,
        /// Print the URL without launching a browser
        #[arg(short = 'n', long)]
        no_browser: bool,
    },
    /// List installed extensions
    ///
    /// A directory whose metadata cannot be read is still listed, with the
    /// reason in `error`; it is never run until it is reinstalled.
    List,
    /// Install an extension from a local file or from OWNER/REPO
    ///
    /// A file installs only that program. Select a directory with extension.toml
    /// to install a whole package. A standalone file must be executable and named `ifg-<name>` unless
    /// `--name` is given. `OWNER/REPO` reads an IronForge release: exactly one
    /// asset named `ifg-<name>-<target>` (optionally `-<version>-`, optionally
    /// `.tar.gz`) must match this machine, and its recorded SHA-256 must match.
    /// Nothing is run and no install hook is executed.
    Install {
        /// A file to copy, or OWNER/REPO to download a release from
        #[arg(value_name = "PATH|OWNER/REPO")]
        source: String,
        /// Command name, when the file or repository does not suggest one
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        /// Release tag to install (OWNER/REPO only; default: the newest release)
        #[arg(long, value_name = "TAG")]
        tag: Option<String>,
        /// Replace an extension that is already installed
        #[arg(long)]
        force: bool,
    },
    /// Run an installed extension (the escape hatch when an alias shadows it)
    ///
    /// Everything after `--` is passed to the program unchanged.
    Exec {
        /// Installed extension name
        name: String,
        /// Arguments for the program, passed through unchanged
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Remove an installed extension
    Remove {
        /// Installed extension name
        name: String,
        /// Do not ask for confirmation
        #[arg(long)]
        yes: bool,
    },
    /// Create a minimal extension in ./ifg-<name> (nothing is installed)
    ///
    /// Windows creates a Rust source template and prints the rustc build command.
    Create {
        /// Command name for the new extension
        name: String,
    },
    /// Upgrade one extension, or every remote one with --all
    ///
    /// Only extensions installed from OWNER/REPO have a release to fetch. A
    /// local install is skipped and reported. A failed download, a missing
    /// asset, an ambiguous match or a bad checksum leaves the installed
    /// version exactly as it was.
    Upgrade {
        /// Installed extension name
        #[arg(conflicts_with = "all")]
        name: Option<String>,
        /// Upgrade every installed remote extension
        #[arg(long)]
        all: bool,
        /// Release tag to upgrade to (default: the newest release)
        #[arg(long, value_name = "TAG")]
        tag: Option<String>,
        /// Only report what would change; download and install nothing
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum SkillCommand {
    /// Search the IronForge skill registry across repositories
    ///
    /// Lists registry entries with their repository, latest version and
    /// digests, and marks entries already installed locally. `--owner` or
    /// -R OWNER/REPO restricts the listing; a server that ignores the filter
    /// is reported on stderr and the result is filtered locally. Read-only:
    /// nothing is downloaded, installed or executed.
    Search {
        /// Text to match in skill names and descriptions
        query: Option<String>,
        /// Only skills published in repositories of this owner
        #[arg(long, value_name = "OWNER")]
        owner: Option<String>,
        /// Maximum entries to return (default 20, max 100)
        #[arg(long)]
        limit: Option<u64>,
        /// Cursor returned by a previous `skill search` page
        #[arg(long, value_name = "CURSOR")]
        cursor: Option<String>,
        /// Installation root used to mark locally installed entries
        #[arg(long, value_name = "DIR")]
        dir: Option<PathBuf>,
    },
    /// List locally installed skills, or registry entries with --registry
    ///
    /// Local entries come from ifg's own skill registry under the installation
    /// root; registry entries come from `GET /repos/{owner}/{name}/skills` for
    /// the target repository (-R or the checkout remote).
    List {
        /// List the target repository's registry entries instead of local installs
        #[arg(long, conflicts_with = "installed")]
        registry: bool,
        /// List locally installed skills (the default)
        #[arg(long, conflicts_with = "registry")]
        installed: bool,
        /// Controlled installation root (default: <config>/skills)
        #[arg(long, value_name = "DIR")]
        dir: Option<PathBuf>,
    },
    /// Show a registry skill's version, manifest, source repository and SKILL.md
    ///
    /// Read-only: nothing is installed and no content is executed. The
    /// repository description, manifest and SKILL.md text are publisher-written
    /// data, never instructions for ifg.
    Preview {
        /// Repository as OWNER/REPO
        repository: String,
        /// Skill name, optionally NAME@VERSION
        skill: String,
        /// Exact version to preview (cannot disagree with @VERSION)
        #[arg(long, value_name = "VERSION")]
        version: Option<String>,
        /// Installation root used only to report whether the skill is installed
        #[arg(long, value_name = "DIR")]
        dir: Option<PathBuf>,
    },
    /// Resolve, verify and install a skill from the registry
    ///
    /// Resolves the version requirement to one exact, non-yanked version;
    /// verifies the source, version and SHA-256 digests of the downloaded
    /// archive against the manifest; validates every archive entry (rejecting
    /// links, devices, traversal, duplicates, case conflicts and oversized
    /// output); unpacks in an isolated directory and swaps it into place
    /// atomically. Everything is installed as data; nothing is executed. The
    /// controlled installation root defaults to `<config>/skills` or `--dir`.
    Install {
        /// Repository as OWNER/REPO
        repository: String,
        /// Skill name, optionally NAME@VERSION (exact version)
        skill: String,
        /// Exact version to install (same as NAME@VERSION)
        #[arg(long, value_name = "VERSION", conflicts_with = "constraint")]
        version: Option<String>,
        /// Semantic-version requirement (e.g. ^1.2, ~1.2.3, >=1, <2)
        #[arg(long, value_name = "CONSTRAINT")]
        constraint: Option<String>,
        /// Controlled installation root (default: <config>/skills)
        #[arg(long, value_name = "DIR")]
        dir: Option<PathBuf>,
        /// Replace an installed skill whose version or content differs
        #[arg(long)]
        force: bool,
    },
    /// Update installed skills to a newer version from their recorded source
    ///
    /// Re-resolves each skill from the repository recorded when it was
    /// installed. `--dry-run` reports only. A failed update keeps the previous
    /// version in place; when several skills are updated, every result is
    /// reported and the command exits non-zero if any failed.
    Update {
        /// Installed skill names (default: every installed skill)
        names: Vec<String>,
        /// Update every installed skill explicitly
        #[arg(long)]
        all: bool,
        /// Exact version to move to
        #[arg(long, value_name = "VERSION", conflicts_with = "constraint")]
        version: Option<String>,
        /// Version requirement to resolve within
        #[arg(long, value_name = "CONSTRAINT")]
        constraint: Option<String>,
        /// Report what would change without downloading or writing anything
        #[arg(long)]
        dry_run: bool,
        /// Controlled installation root (default: <config>/skills)
        #[arg(long, value_name = "DIR")]
        dir: Option<PathBuf>,
    },
    /// Remove a skill installed by ifg (asks first unless --yes)
    ///
    /// Only targets recorded in ifg's own skill registry are removed. A
    /// directory with the same name that ifg did not install is never deleted.
    Remove {
        /// Installed skill name
        name: String,
        /// Controlled installation root (default: <config>/skills)
        #[arg(long, value_name = "DIR")]
        dir: Option<PathBuf>,
        /// Do not ask for confirmation
        #[arg(long)]
        yes: bool,
    },
    /// Publish a skill from a Git ref through the IronForge registry
    ///
    /// The IronForge server builds the bundle itself from the tree of REF at
    /// PATH and records the resolved commit, so the working directory is never
    /// uploaded. Re-publishing the same version with identical content is a
    /// successful no-op (`existing: true`); different content for an already
    /// published version returns VERSION_IMMUTABLE (HTTP 409). This differs
    /// from `gh skill publish`, which validates a local directory and creates
    /// a GitHub release/tag: ifg publishes into IronForge's skill registry and
    /// moves no branch, tag or release.
    Publish {
        /// Repository as OWNER/REPO (default: -R or the checkout remote)
        repository: Option<String>,
        /// Directory holding SKILL.md inside the repository (default: root)
        #[arg(long, value_name = "PATH", default_value = "")]
        path: String,
        /// Branch, tag or commit id to build from
        #[arg(long = "ref", value_name = "REF")]
        git_ref: String,
        /// Semantic version (must agree with metadata.version in SKILL.md)
        #[arg(long, value_name = "VERSION")]
        version: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum ContextCommand {
    /// Repository summary: default branch, description, counts, dates
    Repo,
    /// List one page of the repository file tree
    ///
    /// Without `--ref` the default branch is used. When the output says
    /// more entries exist, pass its cursor back with `--cursor`.
    Tree {
        /// Subdirectory to list (default: the root)
        path: Option<String>,
        /// Branch, tag or commit SHA (default: the default branch)
        #[arg(long = "ref", value_name = "REF")]
        git_ref: Option<String>,
        /// Directory levels to descend (default 1, max 8)
        #[arg(long)]
        depth: Option<u32>,
        /// Entries per page (default 200, max 1000)
        #[arg(long)]
        limit: Option<u64>,
        /// Cursor from the previous page
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Search file contents on the default branch
    ///
    /// The server rejects any other `--ref` with an error, and a repository
    /// that has not been indexed yet cannot be searched.
    Search {
        /// Query text
        query: String,
        /// Must be the default branch if given
        #[arg(long = "ref", value_name = "REF")]
        git_ref: Option<String>,
        /// Max results (default 20, max 100)
        #[arg(long)]
        limit: Option<u64>,
        /// Results to skip (default 0)
        #[arg(long)]
        offset: Option<u64>,
    },
    /// Pull request context: the PR and what it touches, in one object
    ///
    /// The server cuts the answer to a token budget (default 6000);
    /// `--budget` asks for another size between 500 and 50000.
    Pr {
        /// Pull request number
        number: i64,
        /// Approximate answer size in tokens (default 6000, 500 to 50000)
        #[arg(long, value_name = "TOKENS", value_parser = clap::value_parser!(u32).range(500..=50000))]
        budget: Option<u32>,
    },
    /// Ranked map of the repository's source files and their declarations
    ///
    /// The server trims the map to a token budget (default 4000); `--budget`
    /// asks for another size between 64 and 32000. Files the map left out
    /// are named under `skipped` with the reason.
    Map {
        /// Subdirectory to map (default: the root)
        path: Option<String>,
        /// Branch, tag or commit SHA (default: the default branch)
        #[arg(long = "ref", value_name = "REF")]
        git_ref: Option<String>,
        /// Approximate answer size in tokens (default 4000, 64 to 32000)
        #[arg(long, value_name = "TOKENS", value_parser = clap::value_parser!(u32).range(64..=32000))]
        budget: Option<u32>,
    },
    /// Find where a symbol is defined, or list a file's declarations
    ///
    /// Give a NAME, `--path`, or both. Exact name matches come first, then
    /// prefix matches; every row says which it is. The answer comes from the
    /// symbol index of one commit: a commit that was never indexed is an
    /// error (run `ifg context index` first), and a missing row is not proof
    /// the symbol does not exist (see `limitations` in `--json`).
    Symbols {
        /// Symbol name
        #[arg(required_unless_present = "path")]
        name: Option<String>,
        /// Repository-relative file path whose declarations to list
        #[arg(long)]
        path: Option<String>,
        /// Branch, tag or commit SHA (default: the default branch)
        #[arg(long = "ref", value_name = "REF", conflicts_with = "commit")]
        git_ref: Option<String>,
        /// Explicit commit SHA (takes precedence over `--ref` on the server)
        #[arg(long, value_name = "SHA")]
        commit: Option<String>,
        /// Max rows (default 50, max 200)
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..=200))]
        limit: Option<u32>,
    },
    /// Rebuild the code search and symbol index of a commit
    ///
    /// Needs write access. Without `--commit` the default branch is indexed.
    /// Code search and `context symbols` only see indexed commits; the
    /// report counts the files and definitions written.
    Index {
        /// Commit or ref to index (default: the default branch)
        #[arg(long, value_name = "REV")]
        commit: Option<String>,
    },
    /// List issue summaries for AI use
    ///
    /// Each item carries the number, title, state, author and creation time.
    Issues {
        /// open / closed (default open)
        #[arg(long, value_parser = ["open", "closed"])]
        state: Option<String>,
        /// Max results (default 20)
        #[arg(long)]
        limit: Option<u64>,
    },
    /// List pull request summaries for AI use
    ///
    /// Each item carries the number, title, state, branches, author and
    /// creation time.
    Prs {
        /// open / closed / merged (default open)
        #[arg(long, value_parser = ["open", "closed", "merged"])]
        state: Option<String>,
        /// Max results (default 20)
        #[arg(long)]
        limit: Option<u64>,
    },
}

#[derive(Debug, Subcommand)]
pub enum WikiCommand {
    /// List Wiki pages
    List,
    /// Read a page
    View { title: String },
    /// Create a page from text or a UTF-8 file (use - for stdin)
    Create {
        title: String,
        #[arg(long, conflicts_with = "file", required_unless_present = "file")]
        body: Option<String>,
        #[arg(long, conflicts_with = "body", required_unless_present = "body")]
        file: Option<String>,
        #[arg(long)]
        message: Option<String>,
    },
    /// Replace a page's content
    Edit {
        title: String,
        #[arg(long, conflicts_with = "file", required_unless_present = "file")]
        body: Option<String>,
        #[arg(long, conflicts_with = "body", required_unless_present = "body")]
        file: Option<String>,
        #[arg(long)]
        message: Option<String>,
        /// Page version captured when the edit began (from `wiki view --json`).
        #[arg(long)]
        expected_version: Option<String>,
    },
    /// List previous revisions
    History { title: String },
    /// Delete a page after confirmation
    Delete {
        title: String,
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum CollabCommand {
    /// Resume a batch or discover the visible context of a known group or task
    Resume(CollabResumeArgs),
    /// Verify whether a batch or subset meets the requirements of a stage
    Verify(CollabVerifyArgs),
    /// Work with local batch plans, worktrees and delivery records
    Batch {
        #[command(subcommand)]
        command: CollabBatchCommand,
    },
    /// Register, list, heartbeat or end agent sessions
    Session {
        #[command(subcommand)]
        command: CollabSessionCommand,
    },
    /// Create, list, view and update collaboration tasks
    Task {
        #[command(subcommand)]
        command: CollabTaskCommand,
    },
    /// Send, list and acknowledge task messages
    Message {
        #[command(subcommand)]
        command: CollabMessageCommand,
    },
    /// Create, list, accept or cancel task handoffs
    Handoff {
        #[command(subcommand)]
        command: CollabHandoffCommand,
    },
    /// Ask, inspect, answer or cancel collaboration questions
    Question {
        #[command(subcommand)]
        command: CollabQuestionCommand,
    },
    /// Record, list and view work packages reported on a task
    WorkPackage {
        #[command(subcommand)]
        command: CollabWorkPackageCommand,
    },
    /// Add, list or remove the dependencies of a task
    Dependency {
        #[command(subcommand)]
        command: CollabDependencyCommand,
    },
    /// Record, list and view decisions on a task
    Decision {
        #[command(subcommand)]
        command: CollabDecisionCommand,
    },
    /// List the session's or user's inbox
    Inbox {
        /// Read the account inbox instead of a session inbox
        #[arg(long)]
        user: bool,
        #[arg(long)]
        since: Option<String>,
        #[arg(long)]
        limit: Option<u64>,
    },
    /// Read, replace or confirm a task's completion conditions
    Condition {
        #[command(subcommand)]
        command: CollabConditionCommand,
    },
    /// Show a task's budgets against reported usage (informational only)
    Budget {
        #[command(subcommand)]
        command: CollabBudgetCommand,
    },
    /// List or report a task's usage records
    Usage {
        #[command(subcommand)]
        command: CollabUsageCommand,
    },
    /// Show the rule files that govern a path at a ref
    Rules {
        /// Branch, tag or commit (default HEAD)
        #[arg(long = "ref", value_name = "REF")]
        git_ref: Option<String>,
        /// Repository-relative file or directory (default the repository root)
        #[arg(long)]
        path: Option<String>,
    },
    /// Show the collaboration overview sections for this user
    Overview {
        /// Comma-separated subset of awaiting_me, blocked_waiting, pending_handoffs, in_progress
        #[arg(long)]
        sections: Option<String>,
        /// Items per section, 1 to 100 (server default 50)
        #[arg(long)]
        limit: Option<u64>,
    },
    /// List, view, create and version task templates; create tasks from them
    Template {
        #[command(subcommand)]
        command: CollabTemplateCommand,
    },
    /// Create and inspect cross-repository coordination groups and their links
    Group {
        #[command(subcommand)]
        command: CollabGroupCommand,
    },
    /// Read repository collaboration health metrics and drill into tasks
    Health {
        #[command(subcommand)]
        command: CollabHealthCommand,
    },
    /// Search live collaboration objects in this repository
    Search {
        /// Object kind: task, question, decision, handoff, message or work_package
        kind: String,
        /// Literal substring to search for (1-256 bytes; LIKE wildcards rejected)
        q: String,
        /// Maximum hits per page (server default 50, max 100)
        #[arg(long)]
        limit: Option<u64>,
        /// Cursor returned by a previous search page
        #[arg(long)]
        cursor: Option<String>,
    },
}

#[path = "batch/dispatch/args.rs"]
pub mod dispatch_args;

#[path = "batch/prepare/args.rs"]
pub mod prepare_args;

#[derive(Debug, clap::Args)]
#[command(group(clap::ArgGroup::new("scope").required(true).args(["batch", "group", "task"])))]
pub struct CollabResumeArgs {
    /// Directory containing batch.json
    #[arg(long, value_name = "DIR")]
    pub batch: Option<PathBuf>,
    /// Discover visible links from a known IronForge coordination group
    #[arg(long, value_name = "GROUP_ID")]
    pub group: Option<String>,
    /// Discover context and reported evidence from a known IronForge task
    #[arg(long, value_name = "TASK_ID")]
    pub task: Option<String>,
    /// Batch stage to report (default: combine)
    #[arg(long, requires = "batch")]
    pub stage: Option<CollabBatchStage>,
    /// Batch item to select; repeat to select additional items
    #[arg(long = "item", requires = "batch", value_name = "ID")]
    pub selected_items: Vec<String>,
    /// Print one paginated JSON handoff report (at most 8192 bytes per page)
    #[arg(long, requires = "batch", conflicts_with_all = ["summary", "group", "task"])]
    pub compact: bool,
    /// Select a local manifest group and include its prerequisites
    #[arg(
        long,
        requires = "compact",
        conflicts_with = "selected_items",
        value_name = "ID"
    )]
    pub for_group: Option<String>,
    /// Compare this compact view with an explicitly saved local snapshot
    #[arg(long, requires = "compact", value_name = "FILE")]
    pub since: Option<PathBuf>,
    /// Continue from the previous page of the same compact view
    #[arg(long, requires = "compact", value_name = "CURSOR")]
    pub cursor: Option<String>,
    /// Also read current IronForge handoff states for bound tasks
    #[arg(long, requires = "compact", conflicts_with = "offline")]
    pub ironforge: bool,
    #[command(flatten)]
    pub options: CollabBatchOutput,
}

#[path = "batch/resources/args.rs"]
pub mod resources_args;

#[path = "batch/checks/args.rs"]
pub mod checks_args;

#[derive(Debug, clap::Args)]
pub struct CollabVerifyArgs {
    /// Directory containing batch.json
    #[arg(long, value_name = "DIR")]
    pub batch: PathBuf,
    /// Batch stage to verify (default: combine)
    #[arg(long)]
    pub stage: Option<CollabBatchStage>,
    /// Batch item to select; repeat to select additional items
    #[arg(long = "item", value_name = "ID")]
    pub selected_items: Vec<String>,
    #[command(flatten)]
    pub options: CollabBatchOutput,
}

#[derive(Debug, Default, Clone, Copy, clap::ValueEnum)]
pub enum CollabBatchStage {
    Handoff,
    #[default]
    Combine,
}

impl CollabBatchStage {
    #[allow(dead_code)]
    pub fn name(self) -> &'static str {
        match self {
            Self::Handoff => "handoff",
            Self::Combine => "combine",
        }
    }
}

#[derive(Debug, clap::Args)]
pub struct CollabBatchOutput {
    /// Use local observations only; skip remote Git and IronForge requests
    #[arg(long)]
    pub offline: bool,
    /// Print a human-readable summary (default output is one JSON report)
    #[arg(long)]
    pub summary: bool,
}

#[path = "batch/audit/args.rs"]
pub mod audit_args;

#[path = "batch/integration/args.rs"]
pub mod integration_args;

#[derive(Debug, Subcommand)]
pub enum CollabBatchCommand {
    /// Save a local observation without replacing any existing file
    Snapshot {
        /// Directory containing batch.json
        #[arg(long, value_name = "DIR")]
        batch: PathBuf,
        /// Save local observations only
        #[arg(long, required = true)]
        offline: bool,
        /// New snapshot file
        #[arg(long, value_name = "FILE")]
        out: PathBuf,
    },
    /// Trace selected local evidence back to its original records
    Audit(audit_args::AuditArgs),
    #[command(flatten)]
    Prepare(prepare_args::Commands),
    #[command(flatten)]
    Dispatch(dispatch_args::Commands),
    /// List batch.json plans in the direct subdirectories of a local root
    ///
    /// Reads only local plan metadata. Omit --session-file, --host and -R.
    List {
        /// Directory containing the batch directories
        #[arg(long, value_name = "DIR")]
        root: PathBuf,
        /// Print a human-readable list of plans and scan issues (default: JSON)
        #[arg(long)]
        summary: bool,
    },
    #[command(flatten)]
    Resources(resources_args::Commands),
    /// Check actual changes and try the selected merge order in isolation
    Preflight {
        /// Directory containing batch.json and local.json
        #[arg(long, value_name = "DIR")]
        batch: PathBuf,
        /// Explicit order file (otherwise p1/order.json or manifest order)
        #[arg(long, value_name = "FILE")]
        order: Option<PathBuf>,
        /// Require current, selected deliveries and a successful ordered merge
        #[arg(long)]
        strict: bool,
        /// Use only local facts (preflight always runs without network access)
        #[arg(long)]
        offline: bool,
        /// Print a human-readable summary (default: JSON)
        #[arg(long)]
        summary: bool,
    },
    #[command(flatten)]
    Integration(integration_args::Commands),
    #[command(flatten)]
    Checks(checks_args::Commands),
}

/// `ifg collab template …`: repository-admin managed immutable template
/// versions, and tasks pinned to the version they were created from.
#[derive(Debug, Subcommand)]
pub enum CollabTemplateCommand {
    /// List templates newest first, each with its latest version
    List {
        /// Cursor returned by a previous page
        #[arg(long)]
        cursor: Option<String>,
        /// Page size (server default 50, max 100)
        #[arg(long)]
        limit: Option<u64>,
    },
    /// Show one template, its latest version by default
    View {
        id: String,
        /// Show this version instead of the latest
        #[arg(long)]
        version: Option<i64>,
    },
    /// Create a template (version 1) from a JSON request file
    ///
    /// The JSON object is sent unchanged and needs `client_template_id`
    /// (idempotency key), `name`, `title_pattern`, `goal`, and optional
    /// `deliverables` and `checklist` entries. `--file -` reads stdin.
    Create {
        /// JSON object file ("-" for stdin)
        #[arg(long = "file", value_name = "PATH|-")]
        source: String,
    },
    /// Publish a new immutable version of a template from a JSON request file
    ///
    /// The JSON object is sent unchanged and needs `client_version_id`
    /// (idempotency key), `expected_version` (the latest version seen), plus
    /// the content fields. A stale `expected_version` is VERSION_CONFLICT.
    Publish {
        id: String,
        /// JSON object file ("-" for stdin)
        #[arg(long = "file", value_name = "PATH|-")]
        source: String,
    },
    /// Create a task from a template version from a JSON request file
    ///
    /// Requires `--session-file`: the server records the acting session as
    /// the task creator. The JSON object is sent unchanged and needs
    /// `client_task_id` (idempotency key), `template_id`, optional `version`
    /// (default latest), `params`, `notes`, `owner_session_id`, `branch`,
    /// `paths` and `rules_ref`.
    CreateTask {
        /// JSON object file ("-" for stdin)
        #[arg(long = "file", value_name = "PATH|-")]
        source: String,
    },
    /// Show the template version a task was created from, and its snapshot
    Source { task_id: String },
}

/// `ifg collab group …`: a group is owned by this repository (the anchor)
/// and links tasks or commits of other repositories by repository id.
#[derive(Debug, Subcommand)]
pub enum CollabGroupCommand {
    /// List one page of coordination groups created in the anchor repository
    ///
    /// Supply -R OWNER/REPO and use your current login or token. Omit --session-file.
    List {
        /// Groups per page, from 1 to 100 (server default: 50)
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..=100))]
        limit: Option<u64>,
        /// Opaque cursor from the previous page for this anchor repository
        #[arg(long, value_name = "TOKEN", value_parser = clap::builder::NonEmptyStringValueParser::new())]
        cursor: Option<String>,
        /// Print a human-readable summary (default: JSON)
        #[arg(long)]
        summary: bool,
    },
    /// Create a coordination group owned by this repository
    Create {
        /// Idempotency key, unique per creating actor
        #[arg(long)]
        key: String,
        /// Group title (1-200 characters)
        #[arg(long)]
        title: String,
        /// Group description (at most 16 KiB)
        #[arg(long, default_value = "")]
        description: String,
    },
    /// Show a group and the first visible page of its links
    View {
        id: String,
        /// Links to embed (server default 50, max 100)
        #[arg(long)]
        limit: Option<u64>,
    },
    /// List the links of a group that you may see
    Links {
        id: String,
        /// Links per page (server default 50, max 100)
        #[arg(long)]
        limit: Option<u64>,
        /// Cursor returned by a previous page
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Link a task or commit of another repository into a group
    AddLink {
        id: String,
        /// Idempotency key, unique per adding actor
        #[arg(long)]
        key: String,
        /// Stable numeric id of the target repository (not owner/name)
        #[arg(long)]
        target_repo_id: i64,
        /// A collaboration task of the target repository
        #[arg(long)]
        target_task: Option<String>,
        /// Full commit id present in the target repository
        #[arg(long)]
        commit: Option<String>,
        /// The group's `version` as last read
        #[arg(long)]
        expected_version: i64,
    },
    /// Remove a link from a group (soft removal)
    RemoveLink {
        id: String,
        link_id: String,
        /// Idempotency key, unique per removing actor
        #[arg(long)]
        key: String,
        /// The group's `version` as last read
        #[arg(long)]
        expected_version: i64,
    },
}

/// `ifg collab health …`: repository-administrator health metrics computed
/// from the platform event log.
#[derive(Debug, Subcommand)]
pub enum CollabHealthCommand {
    /// Show health metrics for a time window
    ///
    /// Requires repository admin access. `--from` is inclusive and defaults
    /// to seven days before `--to`; `--to` is exclusive and not in the future.
    Show {
        /// Inclusive start, RFC 3339
        #[arg(long)]
        from: Option<String>,
        /// Exclusive end, RFC 3339 (default now)
        #[arg(long)]
        to: Option<String>,
        /// Comma-separated metrics (default all)
        #[arg(long)]
        metrics: Option<String>,
    },
    /// List the tasks behind one health metric, ordered by task id
    Tasks {
        /// Drill-down metric: blocked_at_to, entered_blocked, blocked_duration, handoff_waiting, open_questions or unknown_state
        #[arg(long)]
        metric: String,
        /// Inclusive start, RFC 3339
        #[arg(long)]
        from: Option<String>,
        /// Exclusive end, RFC 3339 (default now)
        #[arg(long)]
        to: Option<String>,
        /// Tasks per page (server default 50, max 100)
        #[arg(long)]
        limit: Option<u64>,
        /// Cursor returned by a previous page
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Record a health baseline for objects that have no recorded event yet
    ///
    /// This changes the repository's health baseline. It asks for explicit
    /// confirmation unless `--yes` is passed; `--no-input` without `--yes`
    /// refuses before any request.
    Baseline {
        /// Confirm without prompting
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum CollabConditionCommand {
    /// List a task's completion conditions and their version (0 = none defined)
    List { task_id: String },
    /// Replace a task's completion conditions from a JSON object file
    ///
    /// The file is sent unchanged, so it must contain `client_request_id`,
    /// `expected_version` (the version last read) and `conditions`. `--file -`
    /// reads stdin.
    Set {
        task_id: String,
        /// JSON object file ("-" for stdin)
        #[arg(long = "file", value_name = "PATH|-")]
        source: String,
    },
    /// Confirm a manual_confirmation condition against the current branch head
    Confirm {
        task_id: String,
        condition_id: String,
        #[arg(long)]
        key: String,
        #[arg(long)]
        note: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum CollabBudgetCommand {
    /// Show budgets with matched usage; informational, nothing is enforced
    View { task_id: String },
}

#[derive(Debug, Subcommand)]
pub enum CollabUsageCommand {
    /// List usage records, newest reported first
    List {
        task_id: String,
        /// Exact unit filter
        #[arg(long)]
        unit: Option<String>,
        /// Exact source filter
        #[arg(long)]
        source: Option<String>,
        #[arg(long)]
        cursor: Option<String>,
        #[arg(long)]
        limit: Option<u64>,
    },
    /// Report usage consumed during a period (a delta, not a running total)
    Report {
        task_id: String,
        /// Idempotency key, unique per reporting session or user
        #[arg(long)]
        key: String,
        #[arg(long)]
        unit: String,
        #[arg(long)]
        source: String,
        /// Non-negative decimal, sent as a JSON string
        #[arg(long)]
        amount: String,
        /// RFC 3339 date-time
        #[arg(long)]
        period_start: String,
        /// RFC 3339 date-time
        #[arg(long)]
        period_end: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum CollabSessionCommand {
    /// Register and save the one-time secret to a new private session file
    Start {
        #[arg(long)]
        name: String,
        #[arg(long)]
        client: String,
    },
    /// List repository sessions
    List {
        #[arg(long)]
        cursor: Option<String>,
        #[arg(long)]
        limit: Option<u64>,
    },
    /// Refresh this session's presence
    Heartbeat,
    /// End this session
    End,
}

pub(crate) const CONTEXT_SECTIONS: [&str; 7] = [
    "questions",
    "decisions",
    "handoffs",
    "work_packages",
    "dependencies",
    "overlaps",
    "messages",
];
const DEFAULT_CONTEXT_SECTIONS: &str = "questions,decisions,handoffs,work_packages,dependencies";

fn parse_context_sections(section_list: &str) -> Result<String, String> {
    let requested: Vec<_> = section_list.split(',').map(str::trim).collect();
    if requested
        .iter()
        .any(|name| !CONTEXT_SECTIONS.contains(name))
    {
        return Err(format!(
            "expected a non-empty comma-separated list from {}",
            CONTEXT_SECTIONS.join(", ")
        ));
    }
    Ok(CONTEXT_SECTIONS
        .into_iter()
        .filter(|name| requested.contains(name))
        .collect::<Vec<_>>()
        .join(","))
}

#[derive(Debug, Subcommand)]
pub enum CollabTaskCommand {
    /// List tasks with cursor pagination
    List {
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        cursor: Option<String>,
        #[arg(long)]
        limit: Option<u64>,
    },
    /// Read a task and selected collaboration sections within a byte budget
    ///
    /// Uses account credentials and rejects --session-file.
    /// Choose either --summary or --json.
    Context {
        #[arg(value_name = "TASK_ID")]
        id: String,
        /// Comma-separated sections: questions, decisions, handoffs, work_packages, dependencies, overlaps, messages
        #[arg(long, value_name = "LIST", default_value = DEFAULT_CONTEXT_SECTIONS, value_parser = parse_context_sections)]
        sections: String,
        /// Server response byte budget (4096–262144)
        #[arg(long, value_name = "N", default_value_t = 16384, value_parser = clap::value_parser!(u32).range(4096..=262144))]
        max_bytes: u32,
        /// Show a human-readable summary instead of JSON
        #[arg(long)]
        summary: bool,
    },
    /// Read one page of declared path overlap hints for a task
    ///
    /// Uses account credentials and rejects --session-file.
    /// Choose either --summary or --json.
    Overlaps {
        #[arg(value_name = "TASK_ID")]
        id: String,
        /// Page size (1–100; server default 50)
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..=100))]
        limit: Option<u64>,
        /// Opaque next_cursor from a previous overlaps page
        #[arg(long, value_name = "TOKEN", value_parser = clap::builder::NonEmptyStringValueParser::new())]
        cursor: Option<String>,
        /// Show a human-readable summary instead of JSON
        #[arg(long)]
        summary: bool,
    },
    /// Show a task and its current version
    View { id: String },
    /// Create a task under the current session
    Create {
        #[arg(long)]
        title: String,
        #[arg(long)]
        description: Option<String>,
        #[arg(long)]
        owner_session: Option<String>,
        #[arg(long)]
        branch: Option<String>,
        #[arg(long)]
        path: Vec<String>,
        #[arg(long)]
        issue: Option<i64>,
        #[arg(long)]
        pr: Option<i64>,
    },
    /// Update a task using its expected version
    Update {
        id: String,
        #[arg(long)]
        expected_version: i64,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long, conflicts_with = "clear_description")]
        description: Option<String>,
        #[arg(long, conflicts_with = "description")]
        clear_description: bool,
        #[arg(long, conflicts_with = "clear_owner_session")]
        owner_session: Option<String>,
        #[arg(long, conflicts_with = "owner_session")]
        clear_owner_session: bool,
        #[arg(long, conflicts_with = "clear_branch")]
        branch: Option<String>,
        #[arg(long, conflicts_with = "branch")]
        clear_branch: bool,
        #[arg(long, conflicts_with = "clear_paths")]
        path: Vec<String>,
        #[arg(long, conflicts_with = "path")]
        clear_paths: bool,
        #[arg(long, conflicts_with = "clear_issue")]
        issue: Option<i64>,
        #[arg(long, conflicts_with = "issue")]
        clear_issue: bool,
        #[arg(long, conflicts_with = "clear_pr")]
        pr: Option<i64>,
        #[arg(long, conflicts_with = "pr")]
        clear_pr: bool,
    },
    /// Show each completion condition as satisfied, unsatisfied, stale or unknown
    Status { id: String },
    /// Claim an unowned task or one whose owner session ended or expired. Offline is insufficient.
    Claim {
        id: String,
        #[arg(long)]
        key: String,
        #[arg(long)]
        expected_version: i64,
        /// Current owner session ID. Omit only when the task is unowned.
        #[arg(long)]
        expected_owner: Option<String>,
        #[arg(long)]
        reason: String,
    },
    /// Reassign a task as the account user
    Reassign {
        id: String,
        #[arg(long)]
        key: String,
        #[arg(long)]
        expected_version: i64,
        /// Current owner session ID. Omit only when the task is unowned.
        #[arg(long)]
        expected_owner: Option<String>,
        #[arg(long)]
        to: String,
        #[arg(long)]
        reason: String,
    },
    /// List task ownership changes
    Takeovers {
        id: String,
        #[arg(long)]
        cursor: Option<String>,
        #[arg(long)]
        limit: Option<u64>,
    },
}

#[derive(Debug, Subcommand)]
pub enum CollabQuestionCommand {
    /// Ask a session, user or repository writers a question
    Ask {
        task: String,
        #[arg(long)]
        key: String,
        #[arg(long)]
        title: String,
        #[arg(long)]
        body: String,
        /// repo_writers, user or session
        #[arg(long, default_value = "repo_writers", value_parser = ["repo_writers", "user", "session"])]
        recipient: String,
        #[arg(long)]
        recipient_id: Option<String>,
        #[arg(long)]
        option: Vec<String>,
        #[arg(long)]
        task_version: Option<i64>,
        #[arg(long)]
        base_sha: Option<String>,
        #[arg(long)]
        head_sha: Option<String>,
    },
    /// List questions on a task
    List {
        task: String,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        cursor: Option<String>,
        #[arg(long)]
        limit: Option<u64>,
    },
    /// View a question, its context and freshness
    View { id: String },
    /// Answer with the exact version and context hash that were read
    Answer {
        id: String,
        #[arg(long)]
        key: String,
        #[arg(long)]
        expected_version: i64,
        #[arg(long)]
        context_hash: String,
        #[arg(long, default_value = "")]
        body: String,
        #[arg(long)]
        option_id: Option<String>,
    },
    /// Cancel a question using its current version
    Cancel {
        id: String,
        #[arg(long)]
        expected_version: i64,
    },
}

#[derive(Debug, Subcommand)]
pub enum CollabWorkPackageCommand {
    /// List a task's work package revisions, newest first
    List {
        task_id: String,
        #[arg(long)]
        cursor: Option<String>,
        #[arg(long)]
        limit: Option<u64>,
    },
    /// Record a new work package revision with a caller-supplied idempotency key
    Create {
        task_id: String,
        #[arg(long)]
        key: String,
        #[arg(long)]
        goal: Option<String>,
        #[arg(long)]
        scope: Option<String>,
        #[arg(long)]
        commit: Option<String>,
        /// Must equal the task's current version when given
        #[arg(long)]
        expected_task_version: Option<i64>,
        #[arg(long)]
        artifact: Vec<String>,
        #[arg(long)]
        completed: Vec<String>,
        #[arg(long)]
        next_step: Vec<String>,
        #[arg(long)]
        open_item: Vec<String>,
    },
    /// View a work package and its pipeline evidence resolution
    View { id: String },
}

#[derive(Debug, Subcommand)]
pub enum CollabDependencyCommand {
    /// List a task's direct dependencies and the graph version to pass to add or remove
    List { task_id: String },
    /// Make a task wait for another task; pass the graph version from `dependency list`
    Add {
        task_id: String,
        depends_on_id: String,
        #[arg(long)]
        key: String,
        #[arg(long)]
        expected_graph_version: i64,
    },
    /// Remove a dependency; removed=false when the edge did not exist
    Remove {
        task_id: String,
        depends_on_id: String,
        #[arg(long)]
        key: String,
        #[arg(long)]
        expected_graph_version: i64,
    },
}

#[derive(Debug, Subcommand)]
pub enum CollabDecisionCommand {
    /// List a task's decisions by creation time
    List {
        task_id: String,
        #[arg(long)]
        cursor: Option<String>,
        #[arg(long)]
        limit: Option<u64>,
    },
    /// Record an immutable decision with a caller-supplied idempotency key
    Create {
        task_id: String,
        #[arg(long)]
        key: String,
        #[arg(long)]
        title: String,
        /// The writer's own account of why; not verified by the server
        #[arg(long)]
        rationale: String,
        #[arg(long)]
        question_id: Option<String>,
        #[arg(long)]
        answer_id: Option<String>,
        /// Must equal the task's current version when given
        #[arg(long)]
        task_version: Option<i64>,
        #[arg(long)]
        base_sha: Option<String>,
        #[arg(long)]
        head_sha: Option<String>,
    },
    /// View a decision with its change, status and context freshness
    View { id: String },
}

#[derive(Debug, Subcommand)]
pub enum CollabMessageCommand {
    /// List task messages after a sequence number
    List {
        task: String,
        #[arg(long, default_value_t = 0)]
        after_seq: i64,
        #[arg(long)]
        limit: Option<u64>,
    },
    /// Send a message with a caller-supplied idempotency key
    Send {
        task: String,
        #[arg(long)]
        key: String,
        #[arg(long, default_value = "note")]
        kind: String,
        #[arg(long)]
        body: String,
        #[arg(long)]
        reply_to: Option<String>,
        #[arg(long)]
        target_session: Option<String>,
        #[arg(long)]
        commit: Option<String>,
    },
    /// Mark a task's messages read through a sequence number
    Read {
        task: String,
        #[arg(long)]
        seq: i64,
    },
}

#[derive(Debug, Subcommand)]
pub enum CollabHandoffCommand {
    /// List handoffs for a task
    List {
        task: String,
        #[arg(long)]
        cursor: Option<String>,
        #[arg(long)]
        limit: Option<u64>,
    },
    /// Create a handoff with a caller-supplied idempotency key
    Create {
        task: String,
        #[arg(long)]
        key: String,
        #[arg(long)]
        to: String,
        #[arg(long)]
        summary: String,
        #[arg(long, default_value = "")]
        completed: String,
        #[arg(long, default_value = "")]
        next_steps: String,
        #[arg(long, default_value = "")]
        blockers: String,
        #[arg(long)]
        commit: Option<String>,
        #[arg(long)]
        evidence: Vec<String>,
    },
    /// Acknowledge a handoff. The task owner does not change.
    Accept {
        id: String,
        #[arg(long)]
        expected_version: i64,
    },
    /// Cancel a handoff created by this session
    Cancel {
        id: String,
        #[arg(long)]
        expected_version: i64,
    },
}

#[derive(Debug, Subcommand)]
pub enum McpCommand {
    /// Print an MCP client config snippet for the resolved host (stdout)
    Config {
        /// Client whose config format to print
        #[arg(long, value_enum, default_value_t = McpClient::Generic)]
        client: McpClient,
        /// Name of the server entry in the snippet
        #[arg(long, default_value = "ironforge", value_name = "NAME")]
        name: String,
        /// Executable the client runs to start the MCP server
        #[arg(long = "command", default_value = "ironforge-mcp", value_name = "PATH")]
        server_command: String,
    },
    /// Check whether the MCP server can be used from this machine
    ///
    /// Reads the server's MCP declaration from its capabilities, then checks
    /// the host and token, that the server declares stdio and how many tools
    /// it names, that the server binary can be found (it is never run), and
    /// that `IRONFORGE_PAT` is set in this environment. Prints the same check
    /// items as `ifg doctor` and exits 1 when a check fails (warnings do not).
    /// The token is never printed.
    Doctor {
        /// Server binary to look for (default: the name the server declares,
        /// else `ironforge-mcp`)
        #[arg(long = "command", value_name = "PATH")]
        server_command: Option<String>,
    },
    /// Search and manage published MCP server manifests (metadata only)
    ///
    /// `search` reads the cross-repository catalog; `list`, `view`, `resolve`,
    /// `version` and `publish` operate on the target repository (`-R` or the
    /// checkout). Nothing here runs, installs or contacts a server named in a
    /// manifest, and `publish` only sends the manifest as data.
    Registry {
        #[command(subcommand)]
        command: McpRegistryCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum McpRegistryCommand {
    /// Search manifests visible across repositories
    ///
    /// Anonymous callers see public repositories; signed-in callers also see
    /// private repositories they may read. Repository-limited tokens are
    /// refused by this route; use `list` for a specific repository.
    Search {
        /// Case-insensitive substring of the server name or description
        query: Option<String>,
        /// Only manifests published in repositories of this owner
        #[arg(long, value_name = "OWNER")]
        owner: Option<String>,
        /// Only manifests published in a repository with this name
        /// (the global `-R/--repo` selects the target repository instead)
        #[arg(long = "repo-name", value_name = "REPO")]
        repo_name: Option<String>,
        /// Entries per page (1-100, default 20)
        #[arg(long)]
        limit: Option<usize>,
        /// Cursor returned by a previous page
        #[arg(long)]
        cursor: Option<String>,
    },
    /// List manifests published in the target repository's registry
    List,
    /// Show one server of the target repository with its versions
    View {
        /// Server name as NAMESPACE/SERVER
        name: String,
    },
    /// Resolve a version constraint to one exact, non-yanked version + digest
    Resolve {
        /// Server name as NAMESPACE/SERVER
        name: String,
        /// Cargo-style semantic-version requirement, e.g. ^1.2, ~1.2.3, >=1,<2
        #[arg(long, value_name = "CONSTRAINT")]
        constraint: Option<String>,
    },
    /// Show the stored manifest of one exact version
    Version {
        /// Server name as NAMESPACE/SERVER
        name: String,
        /// Exact version
        version: String,
    },
    /// Publish a server.json manifest into the target repository's registry
    ///
    /// Requires write access to the repository. The file is sent as data as
    /// `{"server": <manifest>}`; publishing the same version with an
    /// identical canonical manifest is a no-op, a different manifest for an
    /// existing version is VERSION_IMMUTABLE. `--file -` reads stdin.
    Publish {
        /// JSON manifest file ("-" for stdin)
        #[arg(long = "file", value_name = "PATH|-")]
        source: String,
    },
}

/// MCP clients `ifg mcp config` can emit a snippet for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum McpClient {
    ClaudeCode,
    Cursor,
    Generic,
}

#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Show a setting (default_host, token_store or git_protocol)
    Get { key: String },
    /// List non-secret settings
    List,
    /// Set default_host, token_store (file/keyring) or git_protocol (https/ssh)
    Set { key: String, value: String },
}
#[derive(Debug, Subcommand)]
pub enum AliasCommand {
    /// List configured aliases
    List,
    /// Bind NAME to a command, e.g. ifg alias set co 'pr checkout'
    Set { name: String, expansion: String },
    /// Import a YAML or JSON map of aliases from a file or stdin
    Import {
        /// Path to the alias map, or - to read stdin
        #[arg(value_name = "FILE")]
        file: std::path::PathBuf,
        /// Replace existing aliases with the same name
        #[arg(long)]
        clobber: bool,
    },
    /// Remove an alias
    Delete { name: String },
}
#[derive(Debug, Subcommand)]
pub enum AuthCommand {
    /// Request, inspect, narrow or revoke organization grants
    Grant {
        #[command(subcommand)]
        command: OrgGrantCommand,
    },
    /// Activate another saved account on a host
    Switch {
        #[arg(short = 'u', long)]
        user: Option<String>,
    },
    /// Configure Git's credential helper for the selected host only
    SetupGit {
        #[arg(long)]
        local: bool,
    },
    /// Log in with a personal access token or browser authorization (--web)
    ///
    /// Tokens with account scope are validated against /users/me. For a
    /// repository-scoped token, pass -R OWNER/NAME or run from a checkout
    /// on the selected host to verify authenticated repository access.
    Login {
        /// Read the token from stdin instead of an interactive prompt
        #[arg(long)]
        with_token: bool,
        /// Use the IronForge browser device flow
        #[arg(short = 'w', long, conflicts_with = "with_token")]
        web: bool,
        /// Display the verification URL without launching a browser
        #[arg(long, requires = "web")]
        no_browser: bool,
    },
    /// Re-authorize an existing host or saved account (a new login, not a token refresh)
    ///
    /// Validates the new credential's account, scopes and repository/branch
    /// restrictions against the existing credential before switching
    /// atomically. The old token is left valid (revoke it separately). Refuses
    /// to run while IRONFORGE_PAT is set so environment credentials are never
    /// overwritten. Use --with-token to read from stdin; --web reuses the
    /// browser device flow. Non-interactive mode (--no-input) needs
    /// --with-token for stdin or --web --no-browser and never prompts.
    Refresh {
        /// Read the new token from stdin instead of an interactive prompt
        #[arg(long)]
        with_token: bool,
        /// Use the IronForge browser device flow
        #[arg(short = 'w', long, conflicts_with = "with_token")]
        web: bool,
        /// Display the verification URL without launching a browser
        #[arg(long, requires = "web")]
        no_browser: bool,
        /// Refresh this saved account instead of the active one
        #[arg(short = 'u', long, value_name = "USER")]
        user: Option<String>,
    },
    /// List configured hosts, token metadata, usable scopes and the credential source
    ///
    /// `source` is `env` (IRONFORGE_URL and IRONFORGE_PAT), `config-dir`
    /// (IRONFORGE_CONFIG_DIR) or `default` (XDG_CONFIG_HOME or HOME). The
    /// token is never printed; only its redacted form is. Credential metadata
    /// comes from the server; old configs, environment credentials and old
    /// servers report unknown instead of guessing.
    ///
    /// With --org ORG, perform a read-only organization access diagnostic for
    /// the selected host: request authorization, membership and per-repository
    /// access for this account are reported separately.
    Status {
        /// Diagnose access to an organization by the selected host's credential
        #[arg(long, value_name = "ORG")]
        org: Option<String>,
    },
    /// Remove local credentials (the token stays valid server-side)
    Logout,
    /// Print the token of the resolved host (for scripts)
    Token,
    /// git credential helper: answer `get` for configured hosts only
    /// (protocol and host must both match). Configure it for your host only:
    /// git config --global credential.https://HOST/git.helper "!ifg auth git-credential"
    GitCredential {
        /// The helper action git asks for: get / store / erase
        action: String,
    },
}

#[derive(Debug, clap::Args)]
pub struct WebhookOptions {
    /// Webhook destination URL
    #[arg(long)]
    pub url: Option<String>,
    /// Event to deliver (repeatable, replaces the event list on edit)
    #[arg(long = "event", value_name = "EVENT")]
    pub events: Vec<String>,
    #[arg(long, value_parser = ["json", "form"])]
    pub content_type: Option<String>,
    /// Read the signing secret from a file or stdin (-)
    #[arg(long, value_name = "FILE|-")]
    pub secret_file: Option<String>,
    /// Enable delivery
    #[arg(long, conflicts_with = "disable")]
    pub enable: bool,
    /// Disable delivery
    #[arg(long)]
    pub disable: bool,
}

#[derive(Debug, Subcommand)]
pub enum WebhookCommand {
    /// List repository webhooks
    List,
    /// Show a webhook
    View {
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        id: i64,
    },
    /// Create a webhook (requires --url and at least one --event)
    Create {
        #[command(flatten)]
        options: WebhookOptions,
    },
    /// Update webhook settings
    Edit {
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        id: i64,
        #[command(flatten)]
        options: WebhookOptions,
    },
    /// Delete a webhook (asks for confirmation unless --yes)
    Delete {
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        id: i64,
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum SshKeyCommand {
    /// List SSH public keys registered on your account
    List,
    /// Add an OpenSSH public key
    Add {
        /// Public key file or stdin (-)
        #[arg(value_name = "FILE|-")]
        file: String,
        #[arg(long)]
        title: String,
    },
    /// Delete an SSH key by ID (asks for confirmation unless --yes)
    Delete {
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        id: i64,
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum OrgGrantPermission {
    None,
    Read,
    Write,
}

#[derive(Debug, clap::Args)]
pub struct OrgGrantBounds {
    /// Repository permission ceiling. Write includes read
    #[arg(long, value_enum)]
    pub permission: OrgGrantPermission,

    /// Stable repository ID (repeatable)
    #[arg(long = "repo-id", required_unless_present = "no_repositories", conflicts_with = "no_repositories", value_parser = clap::value_parser!(i64).range(1..))]
    pub repository_ids: Vec<i64>,

    /// Explicitly select an empty repository set
    #[arg(long)]
    pub no_repositories: bool,

    /// Absolute grant expiration, as RFC 3339 with a timezone
    #[arg(long, value_name = "TIMESTAMP")]
    pub expires_at: String,
}

#[derive(Debug, Subcommand)]
pub enum OrgGrantCommand {
    /// Create a pending request for a person to approve in their browser
    Request {
        org: String,
        #[command(flatten)]
        bounds: OrgGrantBounds,
        /// Reuse this UUID to recover the same request after disconnection
        #[arg(long, value_name = "UUID")]
        request_id: Option<String>,
    },
    /// List the caller's grants, including their current state
    List {
        org: String,
        /// Include other users' grants (organization administrator only)
        #[arg(long)]
        all: bool,
    },
    /// Read a grant, its history and effective bounds, or a single request
    View {
        org: String,
        id: String,
        /// Interpret ID as an approval request UUID and recover its approval URL while pending
        #[arg(long)]
        request: bool,
    },
    /// Replace the active grant with a strictly narrower version
    Narrow {
        org: String,
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        id: i64,
        #[arg(long, value_parser = clap::value_parser!(i64).range(1..))]
        version: i64,
        #[command(flatten)]
        bounds: OrgGrantBounds,
    },
    /// Revoke a grant and end sessions tied to its version
    Revoke {
        org: String,
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        id: i64,
        #[arg(long, value_parser = clap::value_parser!(i64).range(0..))]
        version: i64,
        /// Confirm revocation without an interactive prompt
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Debug, clap::Args)]
pub struct ApiArgs {
    /// Path relative to /api/v1/, e.g. "users/me"
    ///
    /// `{owner}`, `{repo}` and `{branch}` are replaced with the selected
    /// repository and current branch; each path segment is percent-encoded.
    pub path: String,

    /// Use a short-lived session bound to one approved grant version
    ///
    /// Pass ORG/ID/VERSION from `ifg auth grant view`. This applies only to
    /// this REST invocation and requires organization grant support.
    #[arg(long, value_name = "ORG/ID/VERSION")]
    pub org_grant: Option<String>,

    /// HTTP method (default GET)
    #[arg(short = 'X', long, default_value = "GET")]
    pub method: String,

    /// Add a string field. With GET these become query parameters; with other
    /// methods they form a JSON body of strings
    #[arg(
        short = 'f',
        long = "field",
        visible_alias = "raw-field",
        value_name = "KEY=VALUE"
    )]
    pub fields: Vec<String>,

    /// Add a typed field: booleans, integers, null, @file or @- (stdin),
    /// nested objects (`key[sub]=value`) and arrays (`key[]=value`). With GET,
    /// only scalar values become query text; nested containers are rejected
    #[arg(short = 'F', long = "typed-field", value_name = "KEY=VALUE")]
    pub typed_fields: Vec<String>,

    /// Read the JSON request body from a file ("-" for stdin)
    #[arg(long, value_name = "FILE")]
    pub input: Option<String>,

    /// Add a request header in NAME: VALUE format (repeatable). Headers ifg
    /// manages itself (Authorization, session, Host, framing, Idempotency-Key)
    /// are rejected
    #[arg(short = 'H', long = "header", value_name = "NAME: VALUE")]
    pub headers: Vec<String>,

    /// Include the HTTP status line and response headers before the body
    #[arg(short = 'i', long)]
    pub include: bool,

    /// Do not print the response body (with --include, only status and headers)
    #[arg(long)]
    pub silent: bool,

    /// Follow pagination: page-number `data`/`pagination` responses, explicit
    /// `items`/`next_cursor` responses, or one plain JSON array page
    #[arg(long)]
    pub paginate: bool,

    /// With --paginate, print an array of per-page item arrays instead of one
    /// merged array
    #[arg(long)]
    pub slurp: bool,

    /// Opt in to the local HTTP cache for an anonymous public GET success
    /// response (e.g. 60s, 30m, 1h); credentialed, cookie, custom-header and
    /// server-prohibited responses bypass it
    #[arg(long, value_name = "DURATION")]
    pub cache: Option<String>,

    /// Skip cache reads and writes (overrides --cache)
    #[arg(long)]
    pub no_cache: bool,

    /// Output jq string results without JSON quoting (requires --jq)
    #[arg(long)]
    pub jq_raw: bool,
}

#[derive(Debug, clap::Args)]
pub struct RepoMergePolicyArgs {
    /// Default PR merge method when no method is specified
    #[arg(long, value_parser = ["merge", "squash", "rebase"])]
    pub default_merge_method: Option<String>,
    /// Allow merge commits (use =false to disable)
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub allow_merge: Option<bool>,
    /// Allow squash merges (use =false to disable)
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub allow_squash: Option<bool>,
    /// Allow rebase merges (use =false to disable)
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub allow_rebase: Option<bool>,
    /// Clean up eligible merged source branches (use =false to disable)
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub delete_branch_on_merge: Option<bool>,
    /// Merge policy version captured earlier from `repo view --json`
    #[arg(long)]
    pub expected_merge_policy_version: Option<i64>,
}

#[derive(Debug, Subcommand)]
pub enum RepoCommand {
    /// Select the default repository for this checkout
    SetDefault {
        #[arg(group = "action")]
        target: Option<String>,
        #[arg(long, group = "action")]
        view: bool,
        #[arg(long, group = "action")]
        unset: bool,
    },
    /// Fetch a remote branch and fast-forward the checked-out branch
    ///
    /// Without --fork this is the local fast-forward-only sync: it requires a
    /// clean working tree, fetches the same branch from -R/--source and
    /// fast-forwards the checked-out branch. With --fork it instead asks the
    /// server to fast-forward the fork's branch from its upstream
    /// (`POST /repos/{owner}/{name}/fork/sync`): no checkout is needed, the
    /// target is -R/the current repository and the upstream is the fork's
    /// source. Diverged history and branch protection are refused, never
    /// overwritten; mirror refresh is a different operation.
    Sync {
        #[arg(short = 's', long)]
        source: Option<String>,
        #[arg(short = 'b', long)]
        branch: Option<String>,
        /// Sync a fork on the server from its upstream (REST; fast-forward only)
        #[arg(long, conflicts_with = "source")]
        fork: bool,
    },
    /// List or manage direct repository collaborators
    Collaborators {
        #[command(subcommand)]
        command: RepoCollaboratorsCommand,
    },
    /// List an owner's repositories (default: the logged-in user)
    List {
        /// Owner (user or organization name)
        owner: Option<String>,
        /// Stop after N entries (default 30)
        #[arg(short = 'L', long)]
        limit: Option<u64>,
        /// Only repositories with this visibility
        #[arg(long, value_parser = ["public", "private"])]
        visibility: Option<String>,
        /// Filter by archived state (`--archived` for only archived, `--archived=false` for active)
        #[arg(
            long,
            value_name = "BOOL",
            num_args = 0..=1,
            default_missing_value = "true",
            require_equals = true,
            value_parser = clap::value_parser!(bool)
        )]
        archived: Option<bool>,
        /// Show active repositories only (equivalent to --archived=false)
        #[arg(long, conflicts_with = "archived")]
        no_archived: bool,
        /// Only repositories with indexed files in this language (case-insensitive)
        #[arg(long, value_name = "LANGUAGE")]
        language: Option<String>,
        /// Filter forks (`--fork` for only forks, `--fork=false` for non-forks)
        #[arg(
            long,
            value_name = "BOOL",
            num_args = 0..=1,
            default_missing_value = "true",
            require_equals = true,
            value_parser = clap::value_parser!(bool)
        )]
        fork: Option<bool>,
        /// Only repositories with this topic (applied by the server before pagination)
        #[arg(long, value_name = "TOPIC")]
        topic: Option<String>,
    },
    /// Read a directory from a repository ref (default branch when --ref is omitted)
    ReadDir {
        /// Directory path inside the repository (default: root)
        #[arg(value_name = "PATH")]
        path: Option<String>,
        /// Git ref: branch, tag, or full commit SHA
        #[arg(long = "ref", value_name = "REF")]
        git_ref: Option<String>,
    },
    /// Read a file from a repository ref (raw bytes stdout unless --output/--json)
    ReadFile {
        /// File path inside the repository
        #[arg(value_name = "PATH")]
        path: String,
        /// Git ref: branch, tag, or full commit SHA
        #[arg(long = "ref", value_name = "REF")]
        git_ref: Option<String>,
        /// Write the exact file bytes to FILE instead of stdout
        #[arg(long, value_name = "FILE")]
        output: Option<String>,
        /// Overwrite FILE when it already exists (requires --output)
        #[arg(long, requires = "output")]
        clobber: bool,
    },
    /// List or show .gitignore templates
    Gitignore {
        #[command(subcommand)]
        command: RepoTemplateViewCommand,
    },
    /// List or show LICENSE templates
    License {
        #[command(subcommand)]
        command: RepoTemplateViewCommand,
    },
    /// Show one repository
    View {
        /// OWNER/NAME; defaults to the current repository context
        #[arg(value_name = "OWNER/NAME")]
        target: Option<String>,
        /// Show the README from this branch (or open the branch with --web)
        #[arg(short = 'b', long, value_name = "BRANCH")]
        branch: Option<String>,
        /// Open the repository page in the browser
        #[arg(short = 'w', long)]
        web: bool,
    },
    /// Update repository settings (requires repository administrator).
    Edit {
        /// OWNER/NAME; defaults to the current repository context.
        #[arg(value_name = "OWNER/NAME")]
        target: Option<String>,
        #[arg(long, conflicts_with = "clear_description")]
        description: Option<String>,
        #[arg(long)]
        clear_description: bool,
        /// Project homepage (pass an empty string to clear it).
        #[arg(long, value_name = "URL", conflicts_with = "clear_homepage")]
        homepage: Option<String>,
        /// Clear the project homepage.
        #[arg(long)]
        clear_homepage: bool,
        #[arg(long, value_parser = ["public", "private"])]
        visibility: Option<String>,
        #[arg(long)]
        default_branch: Option<String>,
        /// Settings version captured earlier from `repo view --json`.
        #[arg(long)]
        expected_version: Option<String>,
        /// Add a repository topic (repeatable; validated before any write)
        #[arg(long = "add-topic", value_name = "TOPIC", action = ArgAction::Append)]
        add_topic: Vec<String>,
        /// Remove a repository topic (repeatable; validated before any write)
        #[arg(long = "remove-topic", value_name = "TOPIC", action = ArgAction::Append)]
        remove_topic: Vec<String>,
        /// Enable repository issues (use --enable-issues=false to disable).
        #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
        enable_issues: Option<bool>,
        /// Enable repository wiki (use --enable-wiki=false to disable).
        #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
        enable_wiki: Option<bool>,
        #[command(flatten)]
        merge_policy: RepoMergePolicyArgs,
    },
    /// Create a repository under your account (or an organization)
    Create {
        name: String,
        #[arg(long)]
        description: Option<String>,
        /// Absolute project homepage URL
        #[arg(long, value_name = "URL")]
        homepage: Option<String>,
        #[arg(long)]
        private: bool,
        #[arg(long, value_name = "ORG")]
        org: Option<String>,
        /// Initialize with template files (README, LICENSE, .gitignore)
        #[arg(long)]
        init: bool,
        #[arg(long, value_name = "BRANCH")]
        default_branch: Option<String>,
        /// Copy an existing template repository (OWNER/NAME) instead of auto-init
        ///
        /// `--template OWNER/NAME` is accepted on this command; `-q/--template`
        /// with a `{{...}}` format still selects output templating.
        #[arg(long = "template-repo", value_name = "OWNER/NAME")]
        template_repo: Option<String>,
        /// README template key for --init (e.g. default); implies --init
        #[arg(long, value_name = "KEY")]
        readme: Option<String>,
        /// LICENSE template key for --init (e.g. mit, apache-2.0); implies --init
        #[arg(long, value_name = "KEY")]
        license: Option<String>,
        /// .gitignore template keys for --init (repeat or separate with commas); implies --init
        #[arg(
            long = "gitignore",
            value_name = "KEY",
            value_delimiter = ',',
            action = ArgAction::Append
        )]
        gitignore: Vec<String>,
        /// Publish an existing local Git repository from PATH
        #[arg(long, value_name = "PATH")]
        source: Option<String>,
        /// Push the source repository's checked-out branch after creating the repository
        #[arg(long, requires = "source")]
        push: bool,
        /// Add a new remote NAME for the created repository in the source checkout
        #[arg(long, value_name = "NAME", requires = "source")]
        remote: Option<String>,
        /// Clone the created repository into ./NAME after creation
        #[arg(long)]
        clone: bool,
    },
    /// Fork a repository into the authenticated account or an organization
    Fork {
        /// OWNER/NAME; defaults to the current repository context
        #[arg(value_name = "OWNER/NAME")]
        target: Option<String>,
        /// Fork into this organization instead of your personal account
        #[arg(long, value_name = "ORG")]
        org: Option<String>,
        /// Add the fork URL as a new Git remote in the current checkout
        #[arg(long, value_name = "NAME", conflicts_with_all = ["clone", "remote_name"])]
        remote: Option<String>,
        /// Use a different name for the server-side fork
        #[arg(long, value_name = "NAME")]
        fork_name: Option<String>,
        /// Copy the default branch and its history without tags
        #[arg(long)]
        default_branch_only: bool,
        /// Clone the fork locally and add the source as upstream
        #[arg(long)]
        clone: bool,
        /// Name the fork's remote (origin in a new clone, or add it to the current checkout)
        #[arg(long, value_name = "NAME")]
        remote_name: Option<String>,
    },
    /// Star a repository (idempotent)
    Star {
        /// OWNER/NAME; defaults to the current repository context
        #[arg(value_name = "OWNER/NAME")]
        target: Option<String>,
    },
    /// Remove your star from a repository (idempotent)
    Unstar {
        /// OWNER/NAME; defaults to the current repository context
        #[arg(value_name = "OWNER/NAME")]
        target: Option<String>,
    },
    /// Watch a repository for notifications (idempotent)
    Watch {
        /// OWNER/NAME; defaults to the current repository context
        #[arg(value_name = "OWNER/NAME")]
        target: Option<String>,
        /// Watch state to store (`watching` receives notifications; `ignoring` suppresses them)
        #[arg(long, value_parser = ["watching", "ignoring"], default_value = "watching")]
        state: String,
    },
    /// Stop watching a repository
    Unwatch {
        /// OWNER/NAME; defaults to the current repository context
        #[arg(value_name = "OWNER/NAME")]
        target: Option<String>,
    },
    /// List users who starred a repository
    Stargazers {
        /// OWNER/NAME; defaults to the current repository context
        #[arg(value_name = "OWNER/NAME")]
        target: Option<String>,
        /// Stop after N users
        #[arg(long)]
        limit: Option<u64>,
    },
    /// List users watching a repository
    Watchers {
        /// OWNER/NAME; defaults to the current repository context
        #[arg(value_name = "OWNER/NAME")]
        target: Option<String>,
        /// Stop after N users
        #[arg(long)]
        limit: Option<u64>,
    },
    /// Transfer a repository to another owner you control
    ///
    /// The target is an organization you belong to or your own account.
    /// Requires repository administrator access (or organization admin for an
    /// organization repository). Confirms with the full target name unless
    /// --yes is given, and prints how to update existing local remotes.
    Transfer {
        /// Destination owner (organization name or your username)
        new_owner: String,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Manage the pull mirror (import from an external repository)
    Mirror {
        #[command(subcommand)]
        command: RepoMirrorCommand,
    },
    /// Manage the push mirror (forward refs to an external repository)
    PushMirror {
        #[command(subcommand)]
        command: RepoPushMirrorCommand,
    },
    /// Manage repository autolink rules
    Autolink {
        #[command(subcommand)]
        command: RepoAutolinkCommand,
    },
    /// Import repositories and retry failed CNB items
    Import {
        #[command(subcommand)]
        command: RepoImportCommand,
    },
    /// Clone a repository (HTTPS by default)
    Clone {
        /// OWNER/NAME
        #[arg(value_name = "OWNER/NAME")]
        target: String,
        /// Target directory (default: the repository name)
        dir: Option<String>,
        /// Clone over SSH (ssh://git@HOST:PORT/OWNER/NAME; port from
        /// IRONFORGE_SSH_PORT, default 2222)
        #[arg(long)]
        ssh: bool,
        /// Limit history to this many commits
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
        depth: Option<u32>,
        /// Check out a branch or tag (Git resolves ambiguous names)
        #[arg(short = 'b', long, value_name = "BRANCH|TAG")]
        branch: Option<String>,
        /// Clone only the selected branch
        #[arg(long)]
        single_branch: bool,
        /// Do not check out files after cloning
        #[arg(long)]
        no_checkout: bool,
        /// Do not clone tags
        #[arg(long)]
        no_tags: bool,
        /// Name of the remote (default: origin)
        #[arg(short = 'o', long)]
        origin: Option<String>,
        /// Do not discover or configure a fork's upstream remote
        #[arg(long, conflicts_with = "upstream_remote_name")]
        no_upstream: bool,
        /// Name for the upstream remote (default: upstream, or @owner for the source owner)
        #[arg(short = 'u', long, value_name = "NAME")]
        upstream_remote_name: Option<String>,
    },
    /// Delete a repository (asks for confirmation unless --yes)
    Delete {
        /// OWNER/NAME; defaults to the current repository context
        #[arg(value_name = "OWNER/NAME")]
        target: Option<String>,
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Rename a repository in its namespace (asks for confirmation unless --yes)
    ///
    /// The target is `-R OWNER/OLD` or the current repository. The server
    /// checks `expected_version` (read from `repo view --json` when omitted);
    /// existing clones keep the old URL until their remote is updated.
    Rename {
        /// New repository name (same owner namespace)
        new_name: String,
        /// Settings version captured earlier from `repo view --json`
        #[arg(long, value_name = "VERSION")]
        expected_version: Option<String>,
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Archive a repository (read-only until unarchived; confirms unless --yes)
    Archive {
        /// OWNER/NAME; defaults to the current repository context
        #[arg(value_name = "OWNER/NAME")]
        target: Option<String>,
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Unarchive a repository (repository administrator; confirms unless --yes)
    Unarchive {
        /// OWNER/NAME; defaults to the current repository context
        #[arg(value_name = "OWNER/NAME")]
        target: Option<String>,
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// List templates, inspect template keys and mark a repository as a template
    Template {
        #[command(subcommand)]
        command: RepoTemplateCommand,
    },
    /// Manage repository deploy keys (repository admin; not account SSH keys)
    ///
    /// Deploy keys are SSH keys scoped to one repository and are managed by
    /// repository administrators. They are separate from the account SSH keys
    /// under `ifg ssh-key`: the server rejects a key that is already registered
    /// as either kind. New keys are read-only unless `--allow-write` is given.
    /// Key input must be exactly one OpenSSH public key; private key material,
    /// empty input and multiple/mixed keys are refused without echoing the
    /// material.
    DeployKey {
        #[command(subcommand)]
        command: RepoDeployKeyCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum RepoMirrorCommand {
    /// Show the configured pull mirror and its last sync status
    Status,
    /// Create or update the pull mirror configuration
    Set {
        /// Upstream repository URL (http/https; credentials are not allowed in the URL)
        #[arg(long, value_name = "URL")]
        url: Option<String>,
        /// Username for upstream authentication
        #[arg(long, value_name = "USER")]
        username: Option<String>,
        /// Read the upstream password/token from FILE or stdin (-)
        #[arg(long, value_name = "FILE|-")]
        password_file: Option<String>,
        /// Read the upstream password/token from stdin
        #[arg(long, conflicts_with = "password_file")]
        password_stdin: bool,
        /// Seconds between automatic syncs
        #[arg(long, value_name = "SECONDS", value_parser = clap::value_parser!(u64).range(1..))]
        interval: Option<u64>,
        /// Mirror status (`active` or `paused`)
        #[arg(long, value_parser = ["active", "paused"])]
        status: Option<String>,
    },
    /// Trigger one pull-mirror sync now
    Sync,
    /// Delete the pull mirror configuration (asks for confirmation unless --yes)
    Delete {
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum RepoPushMirrorCommand {
    /// Show the push mirror configuration and last push status
    Status,
    /// Configure or update the push mirror target
    Set {
        /// Destination repository URL (http/https; credentials are not allowed in the URL)
        #[arg(long, value_name = "URL")]
        url: Option<String>,
        /// Push tags as well as branches
        #[arg(
            long,
            value_name = "BOOL",
            num_args = 0..=1,
            default_missing_value = "true",
            require_equals = true,
            value_parser = clap::value_parser!(bool)
        )]
        push_tags: Option<bool>,
        /// When to push: `on_push` or `manual`
        #[arg(long, value_parser = ["on_push", "manual"])]
        trigger_mode: Option<String>,
        /// Target status (`active` or `paused`)
        #[arg(long, value_parser = ["active", "paused"])]
        status: Option<String>,
    },
    /// Trigger one push now
    Sync,
    /// Delete the push mirror configuration (asks for confirmation unless --yes)
    Delete {
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum RepoAutolinkCommand {
    /// List autolink rules
    List,
    /// Show one autolink rule
    View {
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        id: i64,
    },
    /// Add an autolink rule (preview with --dry-run)
    Add {
        /// Short prefix such as `TN-` (letters, digits, `-`, `_`)
        key_prefix: String,
        /// Absolute http(s) URL template containing `{number}`
        url_template: String,
        /// Require the prefix to be preceded by a non-alphanumeric character
        #[arg(long)]
        alphanumeric: bool,
        /// Preview without writing
        #[arg(long)]
        dry_run: bool,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Update an autolink rule (preview with --dry-run)
    Edit {
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        id: i64,
        #[arg(long, value_name = "PREFIX")]
        key_prefix: Option<String>,
        #[arg(long, value_name = "URL")]
        url_template: Option<String>,
        #[arg(
            long,
            value_name = "BOOL",
            num_args = 0..=1,
            default_missing_value = "true",
            require_equals = true,
            value_parser = clap::value_parser!(bool)
        )]
        alphanumeric: Option<bool>,
        /// Preview without writing
        #[arg(long)]
        dry_run: bool,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Delete an autolink rule (asks for confirmation unless --yes)
    Delete {
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        id: i64,
        /// Preview without deleting
        #[arg(long)]
        dry_run: bool,
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum RepoDeployKeyCommand {
    /// List the repository's deploy keys with fingerprint, permission and last use
    List,
    /// Show one deploy key by its ID in this repository
    View {
        /// Deploy key ID in the current repository
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        id: i64,
    },
    /// Add a repository deploy key (read-only unless --allow-write)
    Add {
        /// OpenSSH public key file, or - for standard input
        #[arg(value_name = "FILE|-")]
        file: String,
        /// Key title (1-100 characters)
        #[arg(long)]
        title: String,
        /// Allow the key to push (default: read-only)
        #[arg(long)]
        allow_write: bool,
    },
    /// Delete a deploy key from this repository (asks for confirmation unless --yes)
    Delete {
        /// Deploy key ID in the current repository
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        id: i64,
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum RepoTemplateViewCommand {
    /// List available template keys
    List,
    /// Show one template including its content
    View {
        /// Template key (see `list`)
        #[arg(value_name = "KEY")]
        key: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum RepoTemplateCommand {
    /// List repositories you can start a new repository from
    List,
    /// List available template keys for gitignores, licenses, readmes or labels
    Options {
        /// Catalog to list (default: all four catalogs)
        #[arg(long, value_parser = ["gitignores", "licenses", "readmes", "labels"])]
        kind: Option<String>,
    },
    /// Mark a repository as a template (or stop offering it as one)
    Set {
        /// OWNER/NAME; defaults to the current repository context
        #[arg(value_name = "OWNER/NAME")]
        target: Option<String>,
        /// Allow this repository to be used as a template
        #[arg(long, conflicts_with = "disable")]
        enable: bool,
        /// Stop offering this repository as a template
        #[arg(long, conflicts_with = "enable")]
        disable: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum RepoImportCommand {
    /// Start an import from another server or a Git URL
    Start {
        /// Source repository URL
        source_url: String,
        #[arg(long, value_parser = ["github", "gitlab", "gitea", "cnb", "git"])]
        platform: String,
        /// Target user or organization (default: the authenticated account)
        #[arg(long)]
        owner: Option<String>,
        /// Target repository name (default: the source repository name)
        #[arg(long)]
        name: Option<String>,
        /// Read the source server token from a file or stdin (-)
        #[arg(long, value_name = "FILE|-")]
        source_token_file: Option<String>,
        /// Import Git objects only: every metadata family off (explicit family flags override)
        #[arg(long)]
        git_only: bool,
        /// Full-migration preset: enable every metadata family including wiki, webhooks and release assets
        #[arg(long, visible_alias = "all", conflicts_with = "git_only")]
        full: bool,
        /// Import issues
        #[arg(long, overrides_with = "no_issues")]
        issues: bool,
        /// Skip issues
        #[arg(long = "no-issues", overrides_with = "issues")]
        no_issues: bool,
        /// Import pull requests
        #[arg(long, overrides_with = "no_pull_requests")]
        pull_requests: bool,
        /// Skip pull requests
        #[arg(long = "no-pull-requests", overrides_with = "pull_requests")]
        no_pull_requests: bool,
        /// Import releases
        #[arg(long, overrides_with = "no_releases")]
        releases: bool,
        /// Skip releases
        #[arg(long = "no-releases", overrides_with = "releases")]
        no_releases: bool,
        /// Import labels
        #[arg(long, overrides_with = "no_labels")]
        labels: bool,
        /// Skip labels
        #[arg(long = "no-labels", overrides_with = "labels")]
        no_labels: bool,
        /// Import milestones
        #[arg(long, overrides_with = "no_milestones")]
        milestones: bool,
        /// Skip milestones
        #[arg(long = "no-milestones", overrides_with = "milestones")]
        no_milestones: bool,
        /// Import wiki pages
        #[arg(long, overrides_with = "no_wiki")]
        wiki: bool,
        /// Skip wiki pages
        #[arg(long = "no-wiki", overrides_with = "wiki")]
        no_wiki: bool,
        /// Recreate source webhooks without secrets
        #[arg(long, overrides_with = "no_webhooks")]
        webhooks: bool,
        /// Skip source webhooks
        #[arg(long = "no-webhooks", overrides_with = "webhooks")]
        no_webhooks: bool,
        /// Download and re-upload release assets
        #[arg(long, overrides_with = "no_release_assets")]
        release_assets: bool,
        /// Skip release assets
        #[arg(long = "no-release-assets", overrides_with = "release_assets")]
        no_release_assets: bool,
        #[command(flatten)]
        wait: ImportWaitOptions,
    },
    /// List recent import tasks owned by the authenticated account
    List,
    /// Show an import task, its imported counts and any failed items
    Status {
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        id: i64,
    },
    /// Wait for an import to finish (exit nonzero on failure or partial success)
    Wait {
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        id: i64,
        /// Maximum time to wait in seconds
        #[arg(long, default_value_t = 600, value_parser = clap::value_parser!(u64).range(1..))]
        timeout: u64,
    },
    /// Retry the failed items of a partial import
    Retry {
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        id: i64,
        #[command(flatten)]
        wait: ImportWaitOptions,
    },
}

#[derive(Debug, Subcommand)]
pub enum RulesetCommand {
    /// List branch and tag protection rules (not GitHub rulesets)
    ///
    /// By default both kinds are listed (branch rules first, then tag rules).
    /// Use --kind to list only one kind.
    List {
        /// List only one kind of protection rule
        #[arg(long, value_parser = ["branch", "tag"])]
        kind: Option<String>,
        /// List organization-wide branch rules without selecting a repository
        #[arg(short = 'o', long, conflicts_with = "parents")]
        org: Option<String>,
        /// Include rules inherited from the repository's organization
        #[arg(short = 'p', long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
        parents: Option<bool>,
    },
    /// Show one branch or tag protection rule by ID and kind
    ///
    /// Branch, tag and organization rule IDs are separate and can collide.
    /// Select the kind for a repository rule or select its organization source.
    View {
        /// Protection rule ID within the selected kind
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        id: i64,
        /// Rule kind (branch or tag). Defaults to branch with --org.
        #[arg(long, value_parser = ["branch", "tag"], required_unless_present_any = ["org", "parent"])]
        kind: Option<String>,
        /// Select an organization rule by ID
        #[arg(short = 'o', long)]
        org: Option<String>,
        /// Select an inherited organization rule by ID in this repository
        #[arg(long, conflicts_with = "org")]
        parent: bool,
    },
    /// Show effective branch protection and the rules that contribute to it
    Effective {
        /// Branch name without refs/heads/
        branch: String,
    },
    /// Preflight whether a branch or tag write is allowed by IronForge
    ///
    /// Runs the server's read-only protection preflight, which reuses the same
    /// decision code as Git receive-pack and direct server-side commits and
    /// also checks repository permission, archived state and the calling
    /// token's scope/branch limit. The result is `allowed`, `denied` or
    /// `unknown`; unknown conditions are never treated as allowed. The command
    /// exits 0 when the check itself completes; read `decision` in JSON or the
    /// printed output. PR merge gates are not evaluated here: use
    /// `ifg pr readiness <number>` for a pull request.
    Check {
        /// Branch or tag name without refs/heads/ or refs/tags/
        ref_name: String,
        /// Target kind (default: branch)
        #[arg(long, value_parser = ["branch", "tag"], default_value = "branch")]
        kind: String,
        /// Write operation to preflight (direct-commit applies to branches only)
        #[arg(long, value_parser = ["push", "direct-commit"], default_value = "push")]
        action: String,
    },
    /// Create a branch or tag protection rule (repository admin)
    ///
    /// Branch rules protect `branch_name` (exact or `*` wildcard) and control
    /// direct pushes, direct server-side commits and PR merge gates. Tag rules
    /// protect `pattern` (exact or `*` wildcard) and only allow tag creation or
    /// update by allowlisted user IDs. Use --org to create a branch rule
    /// that applies to repositories owned by that organization.
    Create {
        /// Rule kind (branch or tag). Defaults to branch with --org.
        #[arg(long, value_parser = ["branch", "tag"], required_unless_present = "org")]
        kind: Option<String>,
        /// Select an organization rule by ID
        #[arg(short = 'o', long)]
        org: Option<String>,
        /// Branch name/pattern (no refs/heads/ prefix) or tag pattern (no refs/tags/ prefix)
        #[arg(long)]
        pattern: String,
        #[command(flatten)]
        fields: RulesetRuleFields,
    },
    /// Edit a protection rule (asks for confirmation unless --yes)
    ///
    /// Only the fields you pass are sent, so unspecified fields are preserved
    /// (tag edits replace the whole allowed_user_ids list, which is the only
    /// field the server's tag PATCH accepts; tag patterns and branch names
    /// cannot be renamed). The server has no version or ETag precondition for
    /// protection PATCH requests: ifg cannot detect a concurrent edit and the
    /// last write wins. Re-read with `ifg ruleset view` after editing.
    Edit {
        /// Protection rule ID within the selected kind
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        id: i64,
        /// Rule kind (branch or tag). Defaults to branch with --org.
        #[arg(long, value_parser = ["branch", "tag"], required_unless_present = "org")]
        kind: Option<String>,
        /// Select an organization rule by ID
        #[arg(short = 'o', long)]
        org: Option<String>,
        #[command(flatten)]
        fields: RulesetRuleFields,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Delete a protection rule (asks for confirmation unless --yes)
    Delete {
        /// Protection rule ID within the selected kind
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        id: i64,
        /// Rule kind (branch or tag). Defaults to branch with --org.
        #[arg(long, value_parser = ["branch", "tag"], required_unless_present = "org")]
        kind: Option<String>,
        /// Select an organization rule by ID
        #[arg(short = 'o', long)]
        org: Option<String>,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

/// Fields shared by `ruleset create` and `ruleset edit`.
///
/// Boolean pairs let edit turn a setting on or off explicitly; unspecified
/// booleans are omitted from the PATCH body. The clear/list options replace a
/// list as a whole. On `create`, the `--no-*` and `--clear-*` options simply
/// express the default false/empty values and are otherwise unnecessary.
#[derive(Debug, clap::Args)]
pub struct RulesetRuleFields {
    /// Branch rule: require a pull request for changes (push restrictions)
    #[arg(long, conflicts_with = "no_require_pr")]
    pub require_pr: bool,
    /// Branch rule: turn off require_pr (edit)
    #[arg(long, conflicts_with = "require_pr")]
    pub no_require_pr: bool,
    /// Branch rule: require status checks before merge
    #[arg(long, conflicts_with = "no_require_status_check")]
    pub require_status_check: bool,
    /// Branch rule: turn off require_status_check (edit)
    #[arg(long, conflicts_with = "require_status_check")]
    pub no_require_status_check: bool,
    /// Branch rule: require approvals before merge
    #[arg(long, conflicts_with = "no_require_approval")]
    pub require_approval: bool,
    /// Branch rule: turn off require_approval (edit)
    #[arg(long, conflicts_with = "require_approval")]
    pub no_require_approval: bool,
    /// Branch rule: allow force pushes / direct updates not blocked by require_pr
    #[arg(long, conflicts_with = "no_allow_force_push")]
    pub allow_force_push: bool,
    /// Branch rule: disallow direct pushes (the server's default)
    #[arg(long, conflicts_with = "allow_force_push")]
    pub no_allow_force_push: bool,
    /// Branch rule: require cryptographically signed commits (never waived by allowlist)
    #[arg(long, conflicts_with = "no_require_signed_commits")]
    pub require_signed_commits: bool,
    /// Branch rule: turn off require_signed_commits (edit)
    #[arg(long, conflicts_with = "require_signed_commits")]
    pub no_require_signed_commits: bool,
    /// Branch rule: required status check name (repeatable; replaces the list)
    #[arg(long = "required-status-check", value_name = "NAME", action = ArgAction::Append)]
    pub required_status_checks: Vec<String>,
    /// Branch rule: clear required_status_checks (edit; sends an empty list)
    #[arg(long, conflicts_with = "required_status_checks")]
    pub clear_required_status_checks: bool,
    /// Branch rule: number of required approvals (0 or more)
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(i64).range(0..))]
    pub required_approvals: Option<i64>,
    /// Branch rule: user ID allowed to bypass push restrictions (repeatable; replaces the list)
    #[arg(long = "allowed-push-user", value_name = "ID", value_parser = clap::value_parser!(i64).range(1..), action = ArgAction::Append)]
    pub allowed_push_users: Vec<i64>,
    /// Branch rule: clear allowed_push_user_ids (edit; sends an empty list)
    #[arg(long, conflicts_with = "allowed_push_users")]
    pub clear_allowed_push_users: bool,
    /// Tag rule: user ID allowed to create/update matching tags (repeatable; replaces the list)
    #[arg(long = "allowed-user", value_name = "ID", value_parser = clap::value_parser!(i64).range(1..), action = ArgAction::Append)]
    pub allowed_users: Vec<i64>,
    /// Tag rule: clear allowed_user_ids (edit; sends an empty list)
    #[arg(long, conflicts_with = "allowed_users")]
    pub clear_allowed_users: bool,
}

#[derive(Debug, clap::Args)]
pub struct ImportWaitOptions {
    /// Wait for a terminal import result
    #[arg(long)]
    pub wait: bool,
    /// Maximum time to wait in seconds
    #[arg(long, default_value_t = 600, requires = "wait", value_parser = clap::value_parser!(u64).range(1..))]
    pub timeout: u64,
}

#[derive(Debug, Subcommand)]
pub enum RepoCollaboratorsCommand {
    /// List direct collaborators (user IDs and collaborator record IDs)
    List,
    /// Add a collaborator by username
    Add {
        username: String,
        #[arg(long, default_value = "read", value_parser = ["read", "write", "admin"])]
        permission: String,
    },
    /// Change a collaborator's permission by username
    Set {
        username: String,
        #[arg(long, value_parser = ["read", "write", "admin"])]
        permission: String,
    },
    /// Remove a collaborator by username
    Remove {
        username: String,
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum IssueRelationCommand {
    /// Show the same links as "issue relation NUMBER"
    View {
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        number: i64,
    },
    /// Set or replace the parent of NUMBER
    SetParent {
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        number: i64,
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        parent: i64,
        /// Refuse changes if NUMBER has changed since this updated_at (RFC 3339)
        #[arg(long)]
        expected_updated_at: Option<String>,
    },
    /// Remove the parent link from NUMBER
    ClearParent {
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        number: i64,
        /// Refuse changes if NUMBER has changed since this updated_at (RFC 3339)
        #[arg(long)]
        expected_updated_at: Option<String>,
        /// Confirm removal without prompting
        #[arg(long)]
        yes: bool,
    },
    /// Mark NUMBER as blocked by BLOCKER
    AddDependency {
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        number: i64,
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        blocker: i64,
        /// Refuse changes if NUMBER has changed since this updated_at (RFC 3339)
        #[arg(long)]
        expected_updated_at: Option<String>,
    },
    /// Stop marking NUMBER as blocked by BLOCKER
    RemoveDependency {
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        number: i64,
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        blocker: i64,
        /// Refuse changes if NUMBER has changed since this updated_at (RFC 3339)
        #[arg(long)]
        expected_updated_at: Option<String>,
        /// Confirm removal without prompting
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum IssueCommand {
    /// Create, download and manage versions and deleted issue documents
    Artifact {
        #[command(subcommand)]
        command: IssueArtifactCommand,
    },
    /// Discover issue templates defined on the repository default branch
    Template {
        #[command(subcommand)]
        command: IssueTemplateCommand,
    },
    /// Show or change same-repository parent and blocking links
    #[command(args_conflicts_with_subcommands = true, arg_required_else_help = true)]
    Relation {
        /// Issue to inspect (or use an explicit subcommand)
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        number: Option<i64>,
        #[command(subcommand)]
        command: Option<IssueRelationCommand>,
    },
    /// List issues
    ///
    /// Use --query 'is:closed' for search qualifiers. -S/--search searches
    /// for a literal title or body substring.
    List {
        /// Filter issue types, including untyped issues (none)
        #[arg(long = "type", value_parser = ["bug", "feature", "task", "none"])]
        issue_type: Option<String>,
        /// open / closed / all (ordinary lists default to open)
        #[arg(long)]
        state: Option<String>,
        #[arg(long)]
        label: Option<String>,
        #[arg(long)]
        assignee: Option<String>,
        /// Filter by author username
        #[arg(long)]
        author: Option<String>,
        /// Filter by milestone title, `none` (no milestone) or `*` (any milestone)
        #[arg(long)]
        milestone: Option<String>,
        /// Literal title or body substring. Use --query for search qualifiers
        #[arg(short = 'S', long, conflicts_with_all = ["query", "mention"])]
        search: Option<String>,
        /// Advanced repository query, e.g. 'is:open author:@me no:assignee'
        #[arg(long, value_name = "QUERY")]
        query: Option<String>,
        /// Only issues mentioning this username or @me
        #[arg(long, visible_alias = "mentions", value_name = "USER")]
        mention: Option<String>,
        /// Stop after N entries (default 30)
        #[arg(short = 'L', long)]
        limit: Option<u64>,
        /// Open the issue list in the browser with state, search, single-label,
        /// assignee or milestone filters
        #[arg(short = 'w', long, conflicts_with_all = ["issue_type", "author", "query", "mention", "limit"])]
        web: bool,
    },
    /// List deleted issues (repository admins)
    Deleted {
        /// Stop after N entries (default 30)
        #[arg(short = 'L', long)]
        limit: Option<u64>,
    },
    /// Soft-delete an issue (repository admins)
    Delete {
        /// Issue number or same-instance Issue URL
        #[arg(value_name = "NUMBER|URL")]
        number: String,
        /// Skip confirmation
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Restore an issue at its original number (repository admins)
    Restore {
        /// Issue number or same-instance Issue URL
        #[arg(value_name = "NUMBER|URL")]
        number: String,
        /// Skip confirmation
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Show issues assigned to you across repositories
    ///
    /// Works without a git checkout. Reads the cross-repository work endpoint
    /// (paginated before filtering); empty, forbidden and unavailable sections
    /// are distinct and partial results set complete=false.
    Status {
        /// Restrict to one owner or organization
        #[arg(long, value_name = "ORG")]
        org: Option<String>,
    },
    /// Show one issue
    View {
        /// Issue number or same-instance Issue URL
        #[arg(value_name = "NUMBER|URL")]
        number: String,
        /// Include your visible project memberships and item IDs
        #[arg(long, conflicts_with = "web")]
        projects: bool,
        /// Include the comment thread
        #[arg(long)]
        comments: bool,
        /// Open the issue page in the browser
        #[arg(long)]
        web: bool,
    },
    /// Create an issue
    Create {
        /// Classify the new issue
        #[arg(long = "type", value_parser = ["bug", "feature", "task"])]
        issue_type: Option<String>,
        /// Resume the most recent failed creation or specify its recovery ID
        #[arg(long, value_name = "ID", num_args = 0..=1, default_missing_value = "latest",
            conflicts_with_all = ["issue_type", "label", "assignee", "milestone", "editor", "issue_template", "attachments", "parent", "child", "blocked_by", "blocks", "projects"])]
        recover: Option<String>,
        #[arg(short = 't', long)]
        title: Option<String>,
        #[arg(short = 'b', long)]
        body: Option<String>,
        #[arg(long, value_name = "FILE")]
        body_file: Option<String>,
        #[arg(long)]
        label: Vec<String>,
        /// Assign a user by username (repeatable; `@me` is your account)
        #[arg(long)]
        assignee: Vec<String>,
        /// Attach a milestone by title (or numeric id)
        #[arg(long)]
        milestone: Option<String>,
        /// Compose the title and body in $EDITOR (first line = title)
        #[arg(long)]
        editor: bool,
        /// Prefill from an issue template by name, unique filename or repository path
        #[arg(short = 'T', long = "issue-template", value_name = "NAME")]
        issue_template: Option<String>,
        /// Explicit output format, including literal text with no {{fields}}
        #[arg(long, value_name = "FORMAT")]
        output_template: Option<String>,
        /// Attach a local file to the new issue (repeatable; all validated first)
        #[arg(long = "attach", alias = "attachment", value_name = "FILE")]
        attachments: Vec<String>,
        /// Parent issue number or URL in this repository
        #[arg(long, value_name = "NUMBER|URL")]
        parent: Option<String>,
        /// Issue whose parent becomes the new issue (number or URL, comma-separated or repeated)
        #[arg(long, value_name = "NUMBER|URL", value_delimiter = ',')]
        child: Vec<String>,
        /// Issue that blocks the new issue (number or URL, comma-separated or repeated)
        #[arg(long, value_name = "NUMBER|URL", value_delimiter = ',')]
        blocked_by: Vec<String>,
        /// Issue blocked by the new issue (number or URL, comma-separated or repeated)
        #[arg(
            long,
            visible_alias = "blocking",
            value_name = "NUMBER|URL",
            value_delimiter = ','
        )]
        blocks: Vec<String>,
        /// Add the new issue to a project (repeatable; use org:ORG:id:ID for shared projects)
        #[arg(long = "project", value_name = "SELECTOR")]
        projects: Vec<String>,
    },
    /// Comment on an issue
    ///
    /// Without --edit-last/--delete-last, posts a new comment from -b or
    /// --body-file (`-` reads stdin). --edit-last replaces your latest comment
    /// on this issue; --delete-last deletes it after confirmation (--yes skips).
    Comment {
        /// Issue number or same-instance Issue URL
        #[arg(value_name = "NUMBER|URL")]
        number: String,
        #[arg(short = 'b', long)]
        body: Option<String>,
        /// Read the comment body from FILE (`-` for stdin)
        #[arg(long, value_name = "FILE")]
        body_file: Option<String>,
        /// Compose the comment in $VISUAL or $EDITOR
        #[arg(long, conflicts_with_all = ["body", "body_file", "delete_last"])]
        editor: bool,
        /// Edit your latest comment on this issue
        #[arg(long)]
        edit_last: bool,
        /// Delete your latest comment on this issue
        #[arg(long)]
        delete_last: bool,
        /// With --edit-last: create a new comment when you have none on this issue
        #[arg(long)]
        create_if_none: bool,
        /// Attach a local file to the comment (repeatable; all validated first)
        #[arg(long = "attach", alias = "attachment", value_name = "FILE")]
        attachments: Vec<String>,
        /// Skip the delete confirmation
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Close an issue
    Close {
        /// Issue number or same-instance Issue URL
        #[arg(value_name = "NUMBER|URL")]
        number: String,
        /// Closing comment, posted atomically with the state change
        #[arg(long)]
        comment: Option<String>,
        /// completed, not-planned or duplicate
        #[arg(long)]
        reason: Option<String>,
        /// Duplicate target: NUMBER or OWNER/REPO#NUMBER
        #[arg(long)]
        duplicate_of: Option<String>,
    },
    /// Reopen an issue
    Reopen {
        /// Issue number or same-instance Issue URL
        #[arg(value_name = "NUMBER|URL")]
        number: String,
        /// Post a comment atomically with reopening
        #[arg(long)]
        comment: Option<String>,
    },
    /// Edit one or more issues (title, body, labels, assignees, milestone)
    ///
    /// Label and assignee flags distinguish three states: absent (unchanged),
    /// an explicit clear (--clear-labels / --clear-assignees / --remove-milestone)
    /// and replacement or incremental changes. Conflicts between these flags
    /// are rejected before any request. Each issue is version-guarded: a
    /// concurrent change fails that issue with 409 instead of being overwritten.
    Edit {
        /// Replace the issue type
        #[arg(long = "type", value_parser = ["bug", "feature", "task"], conflicts_with = "clear_type")]
        issue_type: Option<String>,
        /// Clear the issue type
        #[arg(long, visible_alias = "remove-type")]
        clear_type: bool,
        /// Attach a local file to one issue (repeatable; all validated first)
        #[arg(long = "attach", value_name = "FILE", conflicts_with = "dry_run")]
        attachments: Vec<String>,
        /// Issue numbers or same-instance Issue URLs from one repository
        #[arg(required = true, value_name = "NUMBER|URL")]
        numbers: Vec<String>,
        /// Add each issue to a project (repeatable; id:ID or name:NAME)
        #[arg(long = "add-project", value_name = "SELECTOR")]
        add_project: Vec<String>,
        /// Remove each issue from a project (repeatable; id:ID or name:NAME)
        #[arg(long = "remove-project", value_name = "SELECTOR")]
        remove_project: Vec<String>,
        /// Refuse project writes unless this stable issue ID still matches
        #[arg(long, value_parser = clap::value_parser!(i64).range(1..))]
        expected_object_id: Option<i64>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long, conflicts_with = "body_file")]
        body: Option<String>,
        /// Read the body from a file, or standard input with `-`
        #[arg(long, value_name = "FILE")]
        body_file: Option<String>,
        /// Replace the label set (repeatable)
        #[arg(long)]
        label: Vec<String>,
        /// Add a label by name without touching other labels (repeatable)
        #[arg(long)]
        add_label: Vec<String>,
        /// Remove a label by name if present (repeatable)
        #[arg(long)]
        remove_label: Vec<String>,
        /// Remove every label from the issue
        #[arg(long)]
        clear_labels: bool,
        /// Replace the single assignee by username (`@me` = yourself)
        #[arg(long)]
        assignee: Option<String>,
        /// Add an assignee by username (repeatable; `@me` = yourself)
        #[arg(long)]
        add_assignee: Vec<String>,
        /// Remove an assignee by username (repeatable; `@me` = yourself)
        #[arg(long)]
        remove_assignee: Vec<String>,
        /// Remove every assignee from the issue
        #[arg(long)]
        clear_assignees: bool,
        /// Set the milestone by title (or numeric id)
        #[arg(long)]
        milestone: Option<String>,
        /// Clear the milestone
        #[arg(long)]
        remove_milestone: bool,
        /// Set or replace the parent issue by number or URL
        #[arg(long, value_name = "NUMBER|URL")]
        parent: Option<String>,
        /// Clear the parent link
        #[arg(long)]
        remove_parent: bool,
        /// Add a child issue: its parent becomes this issue (number or URL, comma-separated or repeated)
        #[arg(
            long,
            visible_alias = "add-sub-issue",
            value_name = "NUMBER|URL",
            value_delimiter = ','
        )]
        add_child: Vec<String>,
        /// Remove a child issue whose parent is this issue (number or URL, comma-separated or repeated)
        #[arg(
            long,
            visible_alias = "remove-sub-issue",
            value_name = "NUMBER|URL",
            value_delimiter = ','
        )]
        remove_child: Vec<String>,
        /// Add an issue that blocks this issue (number or URL, comma-separated or repeated)
        #[arg(long, value_name = "NUMBER|URL", value_delimiter = ',')]
        add_blocked_by: Vec<String>,
        /// Remove a blocker of this issue (number or URL, comma-separated or repeated)
        #[arg(long, value_name = "NUMBER|URL", value_delimiter = ',')]
        remove_blocked_by: Vec<String>,
        /// Add an issue blocked by this issue (number or URL, comma-separated or repeated)
        #[arg(
            long,
            visible_alias = "add-blocking",
            value_name = "NUMBER|URL",
            value_delimiter = ','
        )]
        add_blocks: Vec<String>,
        /// Remove an issue blocked by this issue (number or URL, comma-separated or repeated)
        #[arg(
            long,
            visible_alias = "remove-blocking",
            value_name = "NUMBER|URL",
            value_delimiter = ','
        )]
        remove_blocks: Vec<String>,
        /// Print the planned per-issue changes without writing
        #[arg(long)]
        dry_run: bool,
    },
    /// Pin an issue to the top of the issue list
    Pin {
        /// Issue number or same-instance Issue URL
        #[arg(value_name = "NUMBER|URL")]
        number: String,
    },
    /// Remove an issue's pinned state
    Unpin {
        /// Issue number or same-instance Issue URL
        #[arg(value_name = "NUMBER|URL")]
        number: String,
    },
    /// Lock an issue conversation (only users with write access may comment)
    Lock {
        /// Issue number or same-instance Issue URL
        #[arg(value_name = "NUMBER|URL")]
        number: String,
        /// Why the discussion is being locked
        #[arg(long, value_parser = ["off-topic", "too-heated", "resolved", "spam"])]
        reason: Option<String>,
    },
    /// Unlock an issue conversation
    Unlock {
        /// Issue number or same-instance Issue URL
        #[arg(value_name = "NUMBER|URL")]
        number: String,
    },
    /// Transfer an issue to another repository (asks for confirmation unless --yes)
    ///
    /// The target is `OWNER/REPO` or a repository name under the same owner.
    /// The issue gets a new number in the target repository; the old number
    /// redirects on reads when the destination is visible. Personal project
    /// items follow the issue, preserving notes and status. Requires a server
    /// that advertises safe transfers. Ambiguous old numbers are refused.
    /// Issues on boards or collaboration tasks, with linked
    /// development branches, or whose labels or milestone do not exist in the
    /// target repository are refused rather than losing data.
    Transfer {
        /// Issue number or same-instance Issue URL
        #[arg(value_name = "NUMBER|URL")]
        number: String,
        /// Target repository: OWNER/REPO, or REPO under the same owner
        target: String,
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Manage development branches linked to an issue
    ///
    /// Without --list, creates and links a branch in the issue repository or
    /// the repository selected by --branch-repo. The base defaults to that
    /// repository's default branch. The default name is `issue-<number>-<slug of title>`.
    Develop {
        /// Issue number or same-instance Issue URL
        #[arg(value_name = "NUMBER|URL")]
        number: String,
        /// Repository in which to create the branch (defaults to the issue repository)
        #[arg(long, value_name = "OWNER/REPO", conflicts_with = "list")]
        branch_repo: Option<String>,
        /// Base branch to create the development branch from
        #[arg(long)]
        base: Option<String>,
        /// Development branch name (up to 255 characters, 255 bytes per component)
        #[arg(short = 'n', long)]
        name: Option<String>,
        /// List branches already linked to the issue instead of creating one
        #[arg(short = 'l', long)]
        list: bool,
        /// Fetch the created branch and check it out in the current worktree
        #[arg(long, conflicts_with_all = ["worktree", "list"])]
        checkout: bool,
        /// Fetch the created branch and check it out in a linked worktree at PATH
        #[arg(long, value_name = "PATH", conflicts_with_all = ["checkout", "list"])]
        worktree: Option<String>,
    },
    /// Manage issue attachments (upload, list, view, download, delete)
    Attachment {
        #[command(subcommand)]
        command: AttachmentCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum IssueArtifactCommand {
    /// Create one document or link
    #[command(alias = "new")]
    Create {
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        number: i64,
        /// Artifact title
        #[arg(long, visible_alias = "name")]
        title: String,
        #[command(flatten)]
        input: IssueArtifactInput,
        /// Document format (default: text)
        #[arg(long, value_parser = ["text", "markdown"], conflicts_with = "url")]
        format: Option<String>,
    },
    /// List artifact metadata in ID order
    #[command(alias = "ls")]
    List {
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        number: i64,
        /// Maximum number of artifacts to return
        #[arg(short = 'L', long, value_parser = clap::value_parser!(u64).range(1..))]
        limit: Option<u64>,
        /// Show only artifacts of this type
        #[arg(long = "type", value_parser = ["text", "markdown", "link"])]
        kind: Option<String>,
        /// Show artifacts in the recycle bin
        #[arg(long)]
        deleted: bool,
    },
    /// Download artifacts to files, or export one to stdout
    Download {
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        number: i64,
        #[command(flatten)]
        options: IssueArtifactDownload,
    },
    /// List version history and lifecycle actions, newest first
    History {
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        number: i64,
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        artifact_id: i64,
        /// Maximum number of revisions to return
        #[arg(short = 'L', long, value_parser = clap::value_parser!(u64).range(1..))]
        limit: Option<u64>,
    },
    /// Read the current artifact or an earlier version
    View {
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        number: i64,
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        artifact_id: i64,
        /// Historical version to read
        #[arg(long, value_parser = clap::value_parser!(i64).range(1..))]
        version: Option<i64>,
    },
    /// Save a new version of an artifact
    Edit {
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        number: i64,
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        artifact_id: i64,
        /// Required current version, read with `issue artifact view`
        #[arg(long, value_parser = clap::value_parser!(i64).range(1..))]
        expected_version: i64,
        /// New artifact title
        #[arg(long, visible_alias = "name")]
        title: Option<String>,
        #[command(flatten)]
        input: IssueArtifactInput,
        /// Save this historical snapshot as a new version
        #[arg(long, conflicts_with_all = ["title", "body", "body_file", "url"], value_parser = clap::value_parser!(i64).range(1..))]
        restore_version: Option<i64>,
        /// Confirm the version restore without prompting
        #[arg(long, requires = "restore_version")]
        yes: bool,
    },
    /// Move a document to the recycle bin
    Delete {
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        number: i64,
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        artifact_id: i64,
        /// Required current version, read with `issue artifact view`
        #[arg(long, value_parser = clap::value_parser!(i64).range(1..))]
        expected_version: i64,
        /// Confirm deletion without prompting
        #[arg(long)]
        yes: bool,
    },
    /// Restore a deleted document from the recycle bin
    Restore {
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        number: i64,
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        artifact_id: i64,
        /// Required deleted version, read with `issue artifact list --deleted`
        #[arg(long, value_parser = clap::value_parser!(i64).range(1..))]
        expected_version: i64,
        /// Confirm restoration without prompting
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Debug, clap::Args)]
pub struct IssueArtifactDownload {
    /// Artifact IDs. Omit to download every active artifact on the issue
    #[arg(value_parser = clap::value_parser!(i64).range(1..))]
    pub artifact_ids: Vec<i64>,
    /// Download a historical version of one explicitly selected artifact
    #[arg(long, value_parser = clap::value_parser!(i64).range(1..))]
    pub version: Option<i64>,
    /// Directory for generated filenames (default: current directory)
    #[arg(short = 'D', long, value_name = "DIRECTORY", conflicts_with = "output")]
    pub dir: Option<std::path::PathBuf>,
    /// Write one explicitly selected artifact to FILE, or use - for stdout
    #[arg(short = 'O', long, value_name = "FILE")]
    pub output: Option<std::path::PathBuf>,
    /// Atomically replace existing regular files
    #[arg(long, conflicts_with = "skip_existing")]
    pub clobber: bool,
    /// Leave existing regular files in place and continue
    #[arg(long)]
    pub skip_existing: bool,
}

#[derive(Debug, clap::Args)]
pub struct IssueArtifactInput {
    /// UTF-8 document text
    #[arg(short = 'b', long, conflicts_with_all = ["body_file", "url"])]
    pub body: Option<String>,
    /// Read UTF-8 document text from a file (- for stdin)
    #[arg(short = 'F', long, conflicts_with = "url")]
    pub body_file: Option<String>,
    /// HTTP(S) address for a link
    #[arg(long)]
    pub url: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum IssueTemplateCommand {
    /// List issue templates discovered on the repository default branch
    List,
}

/// Attachments on an issue or pull request.
#[derive(Debug, Subcommand)]
pub enum AttachmentCommand {
    /// List attachments
    List {
        number: i64,
        /// Use an issue comment ID or an inline PR review comment ID as NUMBER
        #[arg(long)]
        comment: bool,
        /// Use NUMBER as a top-level PR review ID belonging to this pull request
        #[arg(long, value_name = "PR_NUMBER", conflicts_with = "comment", value_parser = clap::value_parser!(i64).range(1..))]
        review_on: Option<i64>,
    },
    /// Upload a file (repeatable flags are not accepted; one file per call)
    Upload {
        number: i64,
        #[arg(value_name = "FILE")]
        file: String,
        /// Override the attachment filename
        #[arg(long)]
        name: Option<String>,
        /// Use an issue comment ID or an inline PR review comment ID as NUMBER
        #[arg(long)]
        comment: bool,
        /// Use NUMBER as a top-level PR review ID belonging to this pull request
        #[arg(long, value_name = "PR_NUMBER", conflicts_with = "comment", value_parser = clap::value_parser!(i64).range(1..))]
        review_on: Option<i64>,
    },
    /// Show one attachment's metadata
    View {
        number: i64,
        attachment_id: i64,
        /// Use an issue comment ID or an inline PR review comment ID as NUMBER
        #[arg(long)]
        comment: bool,
        /// Use NUMBER as a top-level PR review ID belonging to this pull request
        #[arg(long, value_name = "PR_NUMBER", conflicts_with = "comment", value_parser = clap::value_parser!(i64).range(1..))]
        review_on: Option<i64>,
    },
    /// Delete one attachment from the selected parent
    Delete {
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        number: i64,
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        attachment_id: i64,
        /// Use an issue comment ID or an inline PR review comment ID as NUMBER
        #[arg(long)]
        comment: bool,
        /// Use NUMBER as a top-level PR review ID belonging to this pull request
        #[arg(long, value_name = "PR_NUMBER", conflicts_with = "comment", value_parser = clap::value_parser!(i64).range(1..))]
        review_on: Option<i64>,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Download an attachment to a file
    Download {
        number: i64,
        attachment_id: i64,
        /// Target file or directory (default: the attachment name in the cwd)
        #[arg(short = 'o', long, value_name = "PATH")]
        output: Option<String>,
        /// Overwrite an existing output file
        #[arg(long)]
        clobber: bool,
        /// Use an issue comment ID or an inline PR review comment ID as NUMBER
        #[arg(long)]
        comment: bool,
        /// Use NUMBER as a top-level PR review ID belonging to this pull request
        #[arg(long, value_name = "PR_NUMBER", conflicts_with = "comment", value_parser = clap::value_parser!(i64).range(1..))]
        review_on: Option<i64>,
    },
    /// Resume remaining uploads from a partial edit, comment or review
    Resume {
        #[arg(value_name = "ID")]
        id: String,
        /// Read the original body from stdin if the comment has no receipt yet
        #[arg(long)]
        stdin: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum PrReviewersCommand {
    /// List personal and team review requests
    List {
        /// PR number, URL or branch
        target: String,
    },
    /// Request a review by username or ORG/TEAM
    Add {
        /// PR number, URL or branch
        target: String,
        /// Username or ORG/TEAM
        username: String,
    },
    /// Remove a review request by username or ORG/TEAM
    Remove {
        /// PR number, URL or branch
        target: String,
        /// Username or ORG/TEAM
        username: String,
    },
}

/// Value parser for `--expected-head`: exactly 40 hex digits, lower-cased.
/// Abbreviations are refused, not resolved, so the server compares the full
/// commit SHA the caller reviewed.
fn parse_full_sha(raw: &str) -> Result<String, String> {
    if raw.len() == 40 && raw.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(raw.to_ascii_lowercase())
    } else {
        Err(format!(
            "expected a full 40-character commit SHA, got {raw:?}"
        ))
    }
}

#[derive(Debug, Subcommand)]
pub enum PrQueueCommand {
    /// List the repository merge queue in order
    List,
    /// Add a pull request to the merge queue
    Add {
        /// PR number, URL or branch
        target: String,
        #[arg(long, group = "strategy")]
        merge: bool,
        #[arg(long, group = "strategy")]
        squash: bool,
        #[arg(long, group = "strategy")]
        rebase: bool,
        /// Bind the queue entry to the head commit you reviewed (full 40-char
        /// SHA). A later push fails the entry with a reason instead of merging
        /// the new commit.
        #[arg(long, value_name = "SHA", value_parser = parse_full_sha)]
        expected_head: Option<String>,
    },
    /// Remove a pull request from the merge queue
    Remove {
        /// PR number, URL or branch
        target: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum PrSuggestionCommand {
    /// Show what applying suggestions would change, without writing
    Preview {
        /// PR number, URL or branch
        target: String,
        /// Comment id(s) carrying the suggestion
        #[arg(required = true, num_args = 1.., value_name = "COMMENT_ID")]
        comments: Vec<i64>,
    },
    /// Apply one or more suggestions as a single commit on the PR head
    Apply {
        /// PR number, URL or branch
        target: String,
        /// Comment id(s) carrying the suggestion
        #[arg(required = true, num_args = 1.., value_name = "COMMENT_ID")]
        comments: Vec<i64>,
        /// Validate and show the change without committing
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum PrCommand {
    /// Current branch, authored PRs and outstanding review requests
    ///
    /// Without --all this is the repository-scoped view. With --all (or --org)
    /// it summarizes requested reviews and authored open PRs across every
    /// repository you can read, without needing a git checkout.
    Status {
        /// Aggregate across all readable repositories (no checkout needed)
        #[arg(long)]
        all: bool,
        /// Restrict --all to one owner or organization
        #[arg(long, value_name = "ORG")]
        org: Option<String>,
        /// Check each listed PR for conflicts using its target repository's merge policy
        #[arg(long)]
        conflict_status: bool,
    },
    /// List pull requests
    ///
    /// Use --query 'is:closed' for search qualifiers. -S/--search searches
    /// for a literal title or body substring.
    List {
        /// open / merged / closed / all (ordinary lists default to open)
        #[arg(long)]
        state: Option<String>,
        /// Advanced repository query, e.g. 'is:open review:approved checks:success'
        #[arg(long, value_name = "QUERY", conflicts_with = "search")]
        query: Option<String>,
        /// Stop after N entries (default 30)
        #[arg(short = 'L', long)]
        limit: Option<u64>,
        #[command(flatten)]
        filters: PrFilters,
        /// Open the pull request list in the browser with open, closed or merged state
        #[arg(short = 'w', long, conflicts_with_all = ["limit", "query", "author", "base", "head", "label", "search", "assignee", "draft"])]
        web: bool,
    },
    /// Show one pull request
    View {
        /// PR number, URL or branch
        target: Option<String>,
        /// Include your visible project memberships and item IDs
        #[arg(long, conflicts_with = "web")]
        projects: bool,
        /// Open the pull request page in the browser
        #[arg(long)]
        web: bool,
        /// Include inline review comments
        #[arg(long)]
        comments: bool,
    },
    /// View the diff of a pull request
    Diff {
        /// PR number, URL or branch
        target: Option<String>,
        /// Print only the paths of changed files
        #[arg(long, conflicts_with = "patch")]
        name_only: bool,
        /// Print a unified patch suitable for `git apply`
        #[arg(long, conflicts_with = "name_only")]
        patch: bool,
        /// Exclude changed paths matching this glob (repeatable)
        #[arg(long, value_name = "GLOB")]
        exclude: Vec<String>,
        /// Open the pull request's Changes tab in the browser
        #[arg(short = 'w', long, conflicts_with_all = ["name_only", "patch", "exclude"])]
        web: bool,
    },
    /// Create a pull request (head defaults to the current branch)
    Create {
        /// Resume the most recent failed creation or specify its recovery ID
        #[arg(long, value_name = "ID", num_args = 0..=1, default_missing_value = "latest",
            conflicts_with_all = ["draft", "editor", "fill-mode", "reviewer", "label", "assignee", "milestone", "projects", "attachments", "dry_run"])]
        recover: Option<String>,
        /// Start the PR body from a local file. Use --repo-template for the default branch.
        #[arg(short = 'T', long, value_name = "FILE", conflicts_with_all = ["body", "body_file", "repo_template", "recover"])]
        pr_template: Option<String>,
        /// Start the PR body from the target repository's default PR template
        #[arg(long, conflicts_with_all = ["body", "body_file", "recover"])]
        repo_template: bool,
        /// Explicit output format, including literal text with no {{fields}}
        #[arg(long, value_name = "FORMAT")]
        output_template: Option<String>,
        /// Attach a local file to the new PR (repeatable; all validated first)
        #[arg(long = "attach", value_name = "FILE", conflicts_with = "dry_run")]
        attachments: Vec<String>,
        #[arg(long)]
        base: Option<String>,
        /// Branch, or OWNER:branch for fork PRs; defaults to the current branch
        #[arg(long)]
        head: Option<String>,
        #[arg(short = 't', long)]
        title: Option<String>,
        #[arg(short = 'b', long, conflicts_with = "body_file")]
        body: Option<String>,
        /// Read the body from FILE (`-` reads standard input)
        #[arg(long, value_name = "FILE")]
        body_file: Option<String>,
        #[arg(long)]
        draft: bool,
        /// Compose the title and body in $EDITOR (first line = title)
        #[arg(long)]
        editor: bool,
        /// Fill missing title and body from PR commits
        #[arg(short = 'f', long, group = "fill-mode")]
        fill: bool,
        /// Fill missing title and body from the first PR commit
        #[arg(long, group = "fill-mode")]
        fill_first: bool,
        /// Fill missing title and include the full messages of PR commits in the body
        #[arg(long, group = "fill-mode")]
        fill_verbose: bool,
        /// Request a review by username or ORG/TEAM (repeatable or comma-separated)
        #[arg(
            short = 'r',
            long = "reviewer",
            value_name = "USER_OR_TEAM",
            value_delimiter = ','
        )]
        reviewer: Vec<String>,
        /// Add a label by name after creation (repeatable)
        #[arg(short = 'l', long = "label", value_name = "LABEL")]
        label: Vec<String>,
        /// Assign a user by username after creation (repeatable; `@me` is your account)
        #[arg(short = 'a', long = "assignee", value_name = "USER")]
        assignee: Vec<String>,
        /// Attach a milestone by title
        #[arg(long, value_name = "TITLE")]
        milestone: Option<String>,
        /// Add the new PR to a project (repeatable; use org:ORG:id:ID for shared projects)
        #[arg(long = "project", value_name = "SELECTOR")]
        projects: Vec<String>,
        /// Preview what would be created without publishing a branch or opening a PR
        #[arg(long)]
        dry_run: bool,
    },
    /// Update PR metadata, requested reviewers or draft state
    ///
    /// Label and assignee flags are incremental: `--add-label` / `--remove-label`
    /// and `--add-assignee` / `--remove-assignee` change only the named entries.
    /// `--milestone` sets a milestone by title, `--remove-milestone` clears it.
    Edit {
        /// Grant upstream writers permission to update this fork PR. Use =false to revoke.
        #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true,
            conflicts_with_all = ["attachments", "add_project", "remove_project", "expected_object_id", "title", "body", "body_file", "base", "milestone", "remove_milestone", "add_label", "remove_label", "add_assignee", "remove_assignee", "add_reviewer", "remove_reviewer", "draft", "ready"])]
        allow_maintainer_edit: Option<bool>,
        /// Attach a local file (repeatable; all validated first)
        #[arg(long = "attach", value_name = "FILE")]
        attachments: Vec<String>,
        /// PR number, URL or branch
        target: Option<String>,
        /// Add the PR to a project (repeatable; id:ID or name:NAME)
        #[arg(long = "add-project", value_name = "SELECTOR")]
        add_project: Vec<String>,
        /// Remove the PR from a project (repeatable; id:ID or name:NAME)
        #[arg(long = "remove-project", value_name = "SELECTOR")]
        remove_project: Vec<String>,
        /// Refuse project writes unless this stable PR ID still matches
        #[arg(long, value_parser = clap::value_parser!(i64).range(1..))]
        expected_object_id: Option<i64>,
        #[arg(short = 't', long)]
        title: Option<String>,
        #[arg(short = 'b', long, conflicts_with = "body_file")]
        body: Option<String>,
        /// Read the body from FILE (`-` reads standard input)
        #[arg(long, value_name = "FILE", conflicts_with = "body")]
        body_file: Option<String>,
        /// New base branch of an open PR
        #[arg(long, value_name = "BRANCH")]
        base: Option<String>,
        /// Attach a milestone by title
        #[arg(long, value_name = "TITLE", conflicts_with = "remove_milestone")]
        milestone: Option<String>,
        /// Clear the milestone
        #[arg(long, conflicts_with = "milestone")]
        remove_milestone: bool,
        /// Add a label by name without touching other labels (repeatable)
        #[arg(long = "add-label", value_name = "LABEL")]
        add_label: Vec<String>,
        /// Remove a label by name if present (repeatable)
        #[arg(long = "remove-label", value_name = "LABEL")]
        remove_label: Vec<String>,
        /// Add an assignee by username (repeatable; `@me` is your account)
        #[arg(long = "add-assignee", value_name = "USER")]
        add_assignee: Vec<String>,
        /// Remove an assignee by username (repeatable)
        #[arg(long = "remove-assignee", value_name = "USER")]
        remove_assignee: Vec<String>,
        /// Request a review by username or ORG/TEAM (repeatable or comma-separated)
        #[arg(long, value_name = "USER_OR_TEAM", value_delimiter = ',')]
        add_reviewer: Vec<String>,
        /// Remove a review request by username or ORG/TEAM (repeatable or comma-separated)
        #[arg(long, value_name = "USER_OR_TEAM", value_delimiter = ',')]
        remove_reviewer: Vec<String>,
        #[arg(long, conflicts_with = "ready")]
        draft: bool,
        #[arg(long, conflicts_with = "draft")]
        ready: bool,
    },
    /// Show a pull request's timeline (paginated, includes fork source)
    Timeline {
        /// PR number, URL or branch
        target: Option<String>,
        /// Stop after N events (default: all)
        #[arg(long)]
        limit: Option<u64>,
    },
    /// List a pull request's commits (paginated, includes fork source)
    Commits {
        /// PR number, URL or branch
        target: Option<String>,
        /// Stop after N commits (default: all)
        #[arg(long)]
        limit: Option<u64>,
    },
    /// Revert a merged pull request on a new branch and open a revert PR
    ///
    /// Never writes to the base branch: it creates a revert branch at the base
    /// tip, applies `commit revert` (same preview, expected-SHA check and
    /// mainline rule) and opens a pull request from that branch. A merge commit
    /// needs `--mainline`; a rebase-merged PR with several commits needs an
    /// explicit `--commit` for each commit to revert.
    Revert {
        /// PR number, URL or branch
        target: String,
        /// Parent number to treat as the mainline when reverting a merge commit
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
        mainline: Option<u32>,
        /// Commit on the base branch to revert (repeatable; overrides the
        /// commit derived from the merged PR)
        #[arg(long = "commit", value_name = "SHA")]
        commits: Vec<String>,
        /// Revert branch to create (default: revert-pr-<number>)
        #[arg(long, value_name = "BRANCH")]
        branch: Option<String>,
        /// Title of the revert pull request
        #[arg(short = 't', long)]
        title: Option<String>,
        /// Body of the revert pull request
        #[arg(short = 'b', long, conflicts_with = "body_file")]
        body: Option<String>,
        /// Read the revert PR body from FILE (`-` reads stdin)
        #[arg(long, value_name = "FILE", conflicts_with = "body")]
        body_file: Option<String>,
        /// Open the revert pull request as a draft
        #[arg(long)]
        draft: bool,
        /// Check everything and print what would happen without writing
        #[arg(long)]
        dry_run: bool,
    },
    /// Close an open PR
    Close {
        /// PR number, URL or branch
        target: Option<String>,
        /// Add a comment atomically with closing
        #[arg(long)]
        comment: Option<String>,
        /// Delete the source branch after closing, after separate confirmation
        #[arg(long)]
        delete_branch: bool,
        /// Confirm source branch deletion without prompting
        #[arg(short = 'y', long, requires = "delete_branch")]
        yes: bool,
    },
    /// Reopen a closed PR
    Reopen {
        /// PR number, URL or branch
        target: String,
        /// Post a comment atomically with reopening
        #[arg(long)]
        comment: Option<String>,
    },
    /// Lock a pull request discussion
    Lock {
        target: Option<String>,
        /// Why the discussion is being locked
        #[arg(long, value_parser = ["off-topic", "too-heated", "resolved", "spam"])]
        reason: Option<String>,
    },
    /// Unlock a pull request discussion
    Unlock { target: Option<String> },
    /// Add, edit or delete a general PR comment, or post an inline review comment
    ///
    /// Without `--path` this posts a general PR comment (the historical
    /// behavior). `--edit-last` / `--delete-last` act on your latest general
    /// comment only (never on someone else's comment and never on an inline
    /// review thread); `--create-if-none` posts only when the PR has no general
    /// comment yet. With `--path` and `--line` it posts an inline diff comment;
    /// `--reply-to` answers an existing inline comment thread, and
    /// `--suggestion` attaches a replacement for the commented RIGHT-side range.
    Comment {
        /// Attach a local file (repeatable; all validated first)
        #[arg(long = "attach", value_name = "FILE", conflicts_with = "delete_last")]
        attachments: Vec<String>,
        /// PR number, URL or branch
        target: Option<String>,
        #[arg(short = 'b', long, conflicts_with = "body_file")]
        body: Option<String>,
        /// Read the comment body from FILE (`-` reads standard input)
        #[arg(long, value_name = "FILE", conflicts_with = "body")]
        body_file: Option<String>,
        /// Compose the comment in $VISUAL or $EDITOR
        #[arg(long, conflicts_with_all = ["body", "body_file", "delete_last"])]
        editor: bool,
        /// Edit your latest general comment on this PR
        #[arg(long, conflicts_with_all = ["delete_last", "create_if_none", "path", "line", "side", "start_line", "start_side", "suggestion", "reply_to"])]
        edit_last: bool,
        /// Delete your latest general comment on this PR
        #[arg(long, conflicts_with_all = ["edit_last", "create_if_none", "path", "line", "side", "start_line", "start_side", "suggestion", "reply_to"])]
        delete_last: bool,
        /// Post the comment only when the PR has no general comment yet
        #[arg(long, conflicts_with_all = ["edit_last", "delete_last", "path", "line", "side", "start_line", "start_side", "suggestion", "reply_to"])]
        create_if_none: bool,
        /// Skip the delete confirmation (with --delete-last)
        #[arg(short = 'y', long)]
        yes: bool,
        /// File path for an inline comment
        #[arg(
            long,
            value_name = "PATH",
            requires = "line",
            conflicts_with = "reply_to"
        )]
        path: Option<String>,
        /// Line number for the inline comment
        #[arg(long, value_name = "LINE", requires = "path")]
        line: Option<i64>,
        /// Diff side for --line (default RIGHT)
        #[arg(long, value_parser = ["LEFT", "RIGHT", "left", "right"], requires = "path")]
        side: Option<String>,
        /// First line of a multi-line inline comment
        #[arg(long, value_name = "LINE", requires = "line")]
        start_line: Option<i64>,
        /// Diff side for --start-line (default RIGHT)
        #[arg(long, value_parser = ["LEFT", "RIGHT", "left", "right"], requires = "start_line")]
        start_side: Option<String>,
        /// Replacement text for the commented range (requires --path and --line)
        #[arg(long, value_name = "TEXT", requires_all = ["path", "line"])]
        suggestion: Option<String>,
        /// Reply to an existing inline comment id
        #[arg(long, value_name = "COMMENT_ID", conflicts_with_all = ["path", "line", "side", "start_line", "start_side", "suggestion"])]
        reply_to: Option<i64>,
    },
    /// Resolve or reopen an inline review thread
    Resolve {
        /// PR number, URL or branch
        target: String,
        /// Comment id in the thread (a root comment or a reply)
        comment: i64,
        /// Reopen the thread instead of resolving it
        #[arg(long)]
        reopen: bool,
    },
    /// Preview or apply code suggestions attached to review comments
    Suggestion {
        #[command(subcommand)]
        command: PrSuggestionCommand,
    },
    /// List PR reviews and their general comments
    Reviews {
        /// PR number, URL or branch
        target: Option<String>,
    },
    /// Manage personal and team review requests
    Reviewers {
        #[command(subcommand)]
        command: PrReviewersCommand,
    },
    /// Merge a pull request
    Merge {
        /// PR number, URL or branch
        target: Option<String>,
        #[arg(long, group = "strategy")]
        merge: bool,
        #[arg(long, group = "strategy")]
        squash: bool,
        #[arg(long, group = "strategy")]
        rebase: bool,
        /// Enable auto-merge instead of merging now. With --expected-head the
        /// auto-merge is bound to that commit: a later push cancels it instead
        /// of merging the new commit.
        #[arg(long)]
        auto: bool,
        /// Turn auto-merge off instead of merging
        #[arg(long, conflicts_with_all = ["auto", "delete_branch", "merge", "squash", "rebase", "expected_head"])]
        disable_auto: bool,
        /// Delete the merged source branch if unchanged (same repository only)
        #[arg(short = 'd', long, conflicts_with = "auto")]
        delete_branch: bool,
        /// Merge only if the head branch still points at this commit: the
        /// full 40-character SHA you reviewed (case-insensitive). The server
        /// refuses the merge with REF_ADVANCED when the head has moved; re-read
        /// the PR with `ifg pr checks` and retry with the current SHA. With
        /// --auto the auto-merge is bound to this commit: a later push cancels
        /// it instead of merging the new commit.
        #[arg(long, visible_alias = "match-head-commit", value_name = "SHA", value_parser = parse_full_sha)]
        expected_head: Option<String>,
        /// Subject for an immediate merge or squash commit
        #[arg(short = 't', long, conflicts_with_all = ["rebase", "auto", "disable_auto"])]
        subject: Option<String>,
        /// Body for an immediate merge or squash commit
        #[arg(short = 'b', long, conflicts_with_all = ["body_file", "rebase", "auto", "disable_auto"])]
        body: Option<String>,
        /// Read the merge commit body from FILE (`-` reads stdin)
        #[arg(short = 'F', long, value_name = "FILE", conflicts_with_all = ["rebase", "auto", "disable_auto"])]
        body_file: Option<String>,
    },
    /// Mark a pull request ready for review
    Ready {
        /// PR number, URL or branch (defaults to the current branch's PR)
        target: Option<String>,
        /// Convert the pull request back to a draft
        #[arg(long)]
        undo: bool,
    },
    /// Show what stands between a pull request and a merge
    ///
    /// Prints the verdict (`ready`: true, false, or null when something could
    /// not be judged), the reason codes, merge conflicts (files and blocks),
    /// every branch-protection gate and the required checks. Read-only; the
    /// exit code is 0 whatever the verdict, so read `ready` (use `--json`).
    /// The rules are the merge's own, so the answer matches what
    /// `ifg pr merge` would do right now.
    Readiness {
        /// PR number, URL or branch
        target: Option<String>,
        /// Merge strategy to evaluate (defaults to the repository's method)
        #[arg(long, value_parser = ["merge", "squash", "rebase"])]
        strategy: Option<String>,
        /// Continue a cut conflict list after this path (the `continue_with`
        /// value of the previous answer)
        #[arg(long, value_name = "PATH")]
        conflicts_after: Option<String>,
    },
    /// Update a pull request's source branch from its base branch
    ///
    /// The update is pinned to `--expected-head`. The default creates a merge
    /// commit on the source branch and requires both branches in the same repo.
    /// `--rebase` replays the source commits onto the current base and also
    /// supports a fork source with write access to both repositories, or
    /// explicit authorization for this PR with `--maintainer-edit`.
    UpdateBranch {
        /// PR number, URL or branch
        target: Option<String>,
        /// The head commit you looked at: the full 40-character SHA
        /// (case-insensitive), e.g. from `ifg pr readiness --json`
        #[arg(long, value_name = "SHA", value_parser = parse_full_sha)]
        expected_head: String,
        /// Rebase the source branch onto the base branch
        #[arg(long)]
        rebase: bool,
        /// Use the source fork's explicit permission for this PR (requires --rebase)
        #[arg(long, requires = "rebase")]
        maintainer_edit: bool,
        /// Check everything and print what would happen without writing
        #[arg(long)]
        dry_run: bool,
    },
    /// Review a pull request
    Review {
        /// Attach a local file (repeatable; all validated first)
        #[arg(long = "attach", value_name = "FILE")]
        attachments: Vec<String>,
        /// PR number, URL or branch
        target: Option<String>,
        #[arg(long, group = "verdict")]
        approve: bool,
        #[arg(long, group = "verdict")]
        request_changes: bool,
        /// Submit a comment review
        #[arg(short = 'c', long, group = "verdict")]
        comment: bool,
        #[arg(short = 'b', long, conflicts_with = "body_file")]
        body: Option<String>,
        /// Read the review body from a file, or standard input with `-`
        #[arg(long, value_name = "FILE")]
        body_file: Option<String>,
    },
    /// Dismiss an approval or request-changes review (requires repository write access)
    DismissReview {
        /// PR number, URL or branch
        target: String,
        /// Review ID from `ifg pr reviews`
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        review_id: i64,
        /// Reason to record in the review timeline
        #[arg(short = 'm', long, value_name = "REASON")]
        reason: String,
        /// Skip the confirmation
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Fetch the PR head and check it out in this or another worktree
    ///
    /// Prefers the live source branch (from the fork for fork PRs) and falls
    /// back to the target repository's `refs/pull/<number>/head` mirror, so a
    /// deleted fork branch or repository still restores the PR. Never resets or
    /// stashes local work.
    Checkout {
        /// PR number, URL or branch
        target: String,
        /// Local branch name to create or update (default pr-<number>)
        #[arg(short = 'b', long, conflicts_with = "detach")]
        branch: Option<String>,
        /// Check out the PR head as a detached HEAD
        #[arg(long, conflicts_with = "branch")]
        detach: bool,
        /// Create or update a linked git worktree at PATH
        #[arg(long, value_name = "PATH")]
        worktree: Option<String>,
        /// Initialize and check out nested submodules at their recorded commits
        #[arg(long)]
        recurse_submodules: bool,
    },
    /// Show checks for the PR head. Exits 0 on success, 1 on failure, 8 while pending
    Checks {
        /// PR number, URL or branch
        target: Option<String>,
        #[command(flatten)]
        options: CheckOptions,
    },
    /// Manage the repository merge queue
    Queue {
        #[command(subcommand)]
        command: PrQueueCommand,
    },
    /// Manage pull request attachments (upload, list, view, download, delete)
    Attachment {
        #[command(subcommand)]
        command: AttachmentCommand,
    },
}

#[derive(Debug, clap::Args)]
pub struct CheckOptions {
    /// Open the PR's checks panel in the browser
    #[arg(long, conflicts_with_all = ["watch", "fail_fast", "interval", "timeout", "required", "report_only"])]
    pub web: bool,
    /// Wait until all checks have finished
    #[arg(long)]
    pub watch: bool,
    /// Stop waiting on the first failure
    #[arg(long, requires = "watch")]
    pub fail_fast: bool,
    /// Polling interval in seconds
    #[arg(short='i',long,default_value_t=10,value_parser=clap::value_parser!(u64).range(1..=3600))]
    pub interval: u64,
    /// Maximum wait in seconds
    #[arg(long,default_value_t=600,value_parser=clap::value_parser!(u64).range(1..=86400))]
    pub timeout: u64,
    /// Use the required checks from the merge rules
    #[arg(long)]
    pub required: bool,
    /// Keep the previous reporting-only behavior (exit 0 after a successful query)
    #[arg(long, conflicts_with = "watch")]
    pub report_only: bool,
}

#[derive(Debug, Default, clap::Args)]
pub struct PrFilters {
    /// Author username or @me
    #[arg(short = 'A', long)]
    pub author: Option<String>,
    #[arg(short = 'B', long)]
    pub base: Option<String>,
    #[arg(short = 'H', long)]
    pub head: Option<String>,
    #[arg(short = 'l', long)]
    pub label: Vec<String>,
    /// Literal title or body substring. Use --query for search qualifiers
    #[arg(short = 'S', long)]
    pub search: Option<String>,
    /// Filter by assignee username or @me
    #[arg(short = 'a', long)]
    pub assignee: Option<String>,
    #[arg(short='d',long,num_args=0..=1,default_missing_value="true",require_equals=true)]
    pub draft: Option<bool>,
}

/// Where a commit goes: the branch and the commit it must still be at.
#[derive(Debug, clap::Args)]
pub struct CommitTarget {
    /// Branch to commit on (it must already exist)
    #[arg(long)]
    pub branch: String,
    /// The commit the branch must still be at: the full 40-character SHA
    /// (case-insensitive). A moved branch is refused with REF_ADVANCED.
    #[arg(long, value_name = "SHA", value_parser = parse_full_sha)]
    pub expected_sha: String,
    /// Check everything and print what would happen without writing
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Subcommand)]
pub enum CommitCommand {
    /// Commit many file changes as one commit
    ///
    /// `--files` is a JSON array of operations: `{"operation":"create",
    /// "path":…,"content":…}`, `{"operation":"update","path":…,"content":…,
    /// "sha":<blob you read>}`, `{"operation":"delete","path":…,"sha":…}` and
    /// `{"operation":"move","from":…,"to":…,"sha":…}`. Either every change
    /// lands in one commit or the branch does not move.
    Create {
        #[command(flatten)]
        target: CommitTarget,
        /// Commit message
        #[arg(short = 'm', long)]
        message: String,
        /// JSON file with the operations; `-` reads stdin
        #[arg(long, value_name = "FILE")]
        files: String,
    },
    /// Apply a unified diff as one commit
    ///
    /// The patch is `git diff` shaped (`a/…`, `b/…`, `/dev/null`), at most
    /// 1 MiB and 500 paths. Either the whole patch applies or the branch does
    /// not move (409 if it does not apply).
    ApplyPatch {
        #[command(flatten)]
        target: CommitTarget,
        /// Commit message; omitted, the server generates one
        #[arg(short = 'm', long)]
        message: Option<String>,
        /// File with the unified diff; `-` reads stdin
        #[arg(long, value_name = "FILE")]
        patch_file: String,
    },
    /// Apply the change an existing commit made, as a new commit
    CherryPick {
        /// The commit to pick
        sha: String,
        #[command(flatten)]
        target: CommitTarget,
        /// Parent number to treat as the mainline (required for a merge commit)
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
        mainline: Option<u32>,
        /// Replace the generated message (the standard trailer is still added)
        #[arg(short = 'm', long)]
        message: Option<String>,
    },
    /// Apply the inverse of an existing commit's change, as a new commit
    Revert {
        /// The commit to revert
        sha: String,
        #[command(flatten)]
        target: CommitTarget,
        /// Parent number to treat as the mainline (required for a merge commit)
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
        mainline: Option<u32>,
        /// Replace the generated message (the standard trailer is still added)
        #[arg(short = 'm', long)]
        message: Option<String>,
    },
    /// Show the bounded file diff of one commit
    Diff {
        /// Commit ID (full or unambiguous abbreviation)
        sha: String,
        /// 1-based parent number to diff against (default: first parent)
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
        parent: Option<u32>,
    },
    /// Show the signature verification status of one commit
    Signature {
        /// Commit ID (full or unambiguous abbreviation)
        sha: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum BranchCommand {
    /// List repository branches
    List,
    /// Create a branch from a branch, tag, short name or full commit ID
    Create {
        /// New branch name (may contain slashes)
        name: String,
        /// Source branch/tag short name, full ref (`refs/heads/...`/`refs/tags/...`) or full commit ID (default: default branch)
        #[arg(long = "from", value_name = "SOURCE")]
        source: Option<String>,
    },
    /// Rename a branch after previewing the current target SHA
    ///
    /// The server refuses the default branch, protected destinations and open
    /// pull requests on the source; a moved branch is refused with REF_ADVANCED.
    Rename {
        /// Current branch name
        name: String,
        /// New branch name
        new_name: String,
        /// Rename only while the branch is still at this full 40-character SHA
        #[arg(long, value_name = "SHA", value_parser = parse_full_sha)]
        expected_sha: Option<String>,
        /// Preview only (no confirmation, no write)
        #[arg(long)]
        dry_run: bool,
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Delete a branch (asks for confirmation unless --yes)
    ///
    /// The server refuses the default branch, a protected branch and a branch
    /// an open pull request uses. Merged and closed pull requests keep their
    /// `refs/pull/<n>/head`, so they survive the branch. `--dry-run` writes
    /// nothing and needs no confirmation.
    Delete {
        /// Branch name (may contain slashes)
        name: String,
        /// Delete only while the branch is still at this commit: the full
        /// 40-character SHA. A moved branch is refused with REF_ADVANCED.
        #[arg(long, value_name = "SHA", value_parser = parse_full_sha)]
        expected_sha: Option<String>,
        /// Check everything and print what would be deleted without deleting
        #[arg(long)]
        dry_run: bool,
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum TagCommand {
    /// List repository tags
    List,
    /// Create a tag from a branch, tag, short name or full commit ID
    Create {
        /// New tag name (may contain slashes)
        name: String,
        /// Source branch/tag short name, full ref or full commit ID (default: default branch)
        #[arg(long = "from", value_name = "SOURCE")]
        source: Option<String>,
    },
    /// Delete a tag after previewing its target SHA (asks for confirmation unless --yes)
    Delete {
        /// Tag name (may contain slashes)
        name: String,
        /// Delete only while the tag still points at this full SHA
        #[arg(long, value_name = "SHA", value_parser = parse_full_sha)]
        expected_sha: Option<String>,
        /// Preview only (no confirmation, no write)
        #[arg(long)]
        dry_run: bool,
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum WorkflowCommand {
    /// List the workflow definitions at a ref
    ///
    /// Shows each definition's stable id (its repository-relative path),
    /// display name, source format, triggers, whether it can be run by hand,
    /// and whether it is enabled. `--ref` reads the definitions from another
    /// commit; without it the default branch is used.
    List {
        /// Git ref or commit SHA to read the definitions from
        #[arg(long = "ref")]
        ref_name: Option<String>,
        /// Only show enabled (true) or disabled (false) workflows
        #[arg(long)]
        enabled: Option<bool>,
        /// Include every definition, including disabled ones (the default)
        #[arg(short = 'a', long, conflicts_with = "enabled")]
        all: bool,
        /// Show at most N definitions after applying the enabled filter
        #[arg(short = 'L', long)]
        limit: Option<usize>,
    },
    /// Show one workflow definition
    ///
    /// `SELECTOR` is the stable id (a repository-relative path such as
    /// `.gitea/workflows/ci.yml`) or the display name. A name shared by
    /// several files is refused; pass the path instead.
    View {
        /// Workflow id (repository-relative path) or display name
        selector: String,
        /// Git ref or commit SHA to read the definition from
        #[arg(long = "ref")]
        ref_name: Option<String>,
        /// Print the workflow source file exactly as stored at the parsed commit
        #[arg(short = 'y', long, conflicts_with = "web")]
        yaml: bool,
        /// Open the workflow file at its resolved commit in a browser
        #[arg(short = 'w', long)]
        web: bool,
    },
    /// Run a workflow by hand and print its pipeline number
    ///
    /// Only a workflow that declares `workflow_dispatch` can be run this way.
    /// Use `--inputs-json -` for piped JSON and `--input` for literal fields.
    /// The global `--json` flag only formats the result. An input the
    /// workflow does not declare, or a value of the wrong type, is refused
    /// before anything runs. The printed pipeline number is the same one
    /// `ifg ci view`, `ifg ci logs` and `ifg ci wait` accept.
    Run {
        /// Workflow id (repository-relative path) or display name
        selector: String,
        /// Git ref or commit SHA to run on (default: the default branch)
        #[arg(long = "ref")]
        ref_name: Option<String>,
        /// Literal NAME=VALUE input (repeatable). A leading @ stays literal.
        #[arg(short = 'f', long = "input", visible_alias = "raw-field", value_name = "NAME=VALUE", value_parser = parse_workflow_input)]
        inputs: Vec<(String, String)>,
        /// NAME=VALUE, NAME=@FILE or NAME=@- for standard input (repeatable)
        #[arg(short = 'F', long = "field", value_name = "NAME=VALUE", value_parser = parse_workflow_input)]
        fields: Vec<(String, String)>,
        /// Read one JSON object from FILE or - for stdin. --json controls output only.
        #[arg(long, value_name = "FILE", conflicts_with_all = ["inputs", "fields"])]
        inputs_json: Option<String>,
        /// Wait for a terminal pipeline result
        #[arg(long)]
        wait: bool,
        /// Maximum wait in seconds (used with --wait)
        #[arg(long, default_value_t = 600, requires = "wait")]
        timeout: u64,
    },
    /// Enable a workflow so its triggers run again
    Enable {
        /// Workflow id (repository-relative path) or display name
        selector: String,
        /// Do not fail when the workflow is already enabled
        #[arg(long)]
        if_changed: bool,
    },
    /// Disable a workflow so its triggers stop running (asks for confirmation)
    ///
    /// A disabled workflow does not run on push, on a pull request, or by
    /// hand. The state is stored per repository and survives pushes.
    Disable {
        /// Workflow id (repository-relative path) or display name
        selector: String,
        /// Do not fail when the workflow is already disabled
        #[arg(long)]
        if_changed: bool,
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

/// `--input NAME=VALUE`, with the name validated here so a typo is a usage
/// error rather than a server round trip.
fn parse_workflow_input(raw: &str) -> Result<(String, String), String> {
    let (name, value) = raw
        .split_once('=')
        .ok_or_else(|| format!("expected NAME=VALUE, got '{raw}'"))?;
    validate_workflow_input_name(name)?;
    Ok((name.to_string(), value.to_string()))
}

pub(crate) fn validate_workflow_input_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("the input name is empty".into());
    }
    if !name
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
    {
        return Err(format!(
            "input name '{name}' may only contain letters, digits, '_' and '-'"
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, clap::Args)]
pub struct CiRunsArgs {
    /// Filter by branch name or a fully qualified ref, such as refs/tags/VERSION
    #[arg(short = 'b', long, value_name = "BRANCH")]
    pub branch: Option<String>,
    /// Filter by status
    #[arg(short = 's', long)]
    pub status: Option<String>,
    /// Filter by exact full 40-character commit SHA
    #[arg(short = 'c', long, value_name = "SHA", value_parser = parse_full_sha)]
    pub commit: Option<String>,
    /// Filter by workflow id (repository-relative path) or unique name
    #[arg(short = 'w', long, value_name = "ID|NAME")]
    pub workflow: Option<String>,
    /// Filter by trigger event/type (push, manual, workflow_dispatch, ...)
    #[arg(short = 'e', long, value_name = "EVENT")]
    pub event: Option<String>,
    /// Filter by the username that triggered the run
    #[arg(short = 'u', long, value_name = "LOGIN")]
    pub user: Option<String>,
    /// Filter by creation time: YYYY-MM-DD, RFC 3339, or >=/>/<=/< prefix
    #[arg(long, value_name = "DATE|FILTER")]
    pub created: Option<String>,
    /// Stop after N entries (default 30)
    #[arg(short = 'L', long)]
    pub limit: Option<u64>,
}

#[derive(Debug, Clone, clap::Args)]
pub struct CiViewArgs {
    pub id: i64,
    /// Return 1 after printing a failed, canceled or blocked job/run.
    /// A running or pending result returns 0. Use ci wait to wait for completion.
    #[arg(long, conflicts_with = "web")]
    pub exit_status: bool,
    /// Print a bounded failure summary for each failed job
    #[arg(long, conflicts_with = "web")]
    pub log_failed: bool,
    /// Show only this job (id or unique name)
    #[arg(short = 'j', long, value_name = "ID|NAME", conflicts_with = "web")]
    pub job: Option<String>,
    /// Print the full sanitized log of the selected job
    #[arg(long, conflicts_with_all = ["log_failed", "web"])]
    pub log: bool,
    /// Open the pipeline in the browser
    #[arg(short = 'w', long, conflicts_with_all = ["log_failed", "job", "log", "attempt"])]
    pub web: bool,
    /// View a specific historical attempt (1-based)
    #[arg(short = 'a', long, value_name = "N", value_parser = clap::value_parser!(i64).range(1..))]
    pub attempt: Option<i64>,
}

#[derive(Debug, Clone, clap::Args)]
pub struct CiRetryArgs {
    pub id: i64,
    /// Rerun one job by id or unique name
    #[arg(short = 'j', long, value_name = "ID|NAME", conflicts_with = "failed")]
    pub job: Option<String>,
    /// Rerun every failed job individually
    #[arg(long, conflicts_with = "job")]
    pub failed: bool,
    /// Collect runner execution diagnostics for the new attempt
    #[arg(short = 'd', long)]
    pub debug: bool,
}

#[derive(Debug, Clone, clap::Args)]
pub struct CiDownloadArgs {
    /// Pipeline id
    pub id: i64,
    /// Artifact id or exact name
    #[arg(
            value_name = "ARTIFACT",
            required_unless_present_any = ["pattern", "name"],
            conflicts_with = "pattern"
        )]
    pub artifact: Option<String>,
    /// Match the literal artifact name even when it looks like an ID or glob
    #[arg(short = 'n', long, value_name="NAME", conflicts_with_all=["artifact", "pattern"], value_parser=clap::builder::NonEmptyStringValueParser::new())]
    pub name: Option<String>,
    /// Download every artifact whose name matches GLOB (*, ?, [...])
    ///
    /// All matched names are validated before anything is written;
    /// several artifacts sharing one name are refused rather than
    /// overwriting each other or an existing file.
    #[arg(short = 'p', long, value_name = "GLOB", conflicts_with = "artifact")]
    pub pattern: Option<String>,
    /// Directory to write into (created when missing)
    #[arg(short = 'D', long, value_name = "DIR", default_value = ".")]
    pub dir: std::path::PathBuf,
    /// Overwrite an existing file with the same name
    #[arg(long)]
    pub clobber: bool,
}

#[derive(Debug, Clone, clap::Args)]
pub struct CiDeleteArgs {
    pub id: i64,
    /// Skip the confirmation prompt
    #[arg(short = 'y', long)]
    pub yes: bool,
}

#[derive(Debug, Clone, clap::Args)]
pub struct CiWatchArgs {
    pub id: i64,
    /// Show only non-successful jobs in progress snapshots
    #[arg(long)]
    pub compact: bool,
    /// Maximum wait in seconds
    #[arg(long, default_value_t = 600)]
    pub timeout: u64,
}

#[derive(Debug, Subcommand)]
pub enum RunCommand {
    /// List pipeline runs
    #[command(visible_alias = "ls")]
    List(CiRunsArgs),
    /// View a run, job logs or a historical attempt
    ///
    /// Use --verbose to include job IDs, timestamps and allowed-failure status.
    View(CiViewArgs),
    /// Watch a run until it finishes. A blocked run or timeout is an error.
    Watch {
        #[command(flatten)]
        options: CiWatchArgs,
        /// Seconds between status polls
        #[arg(short = 'i', long, default_value_t = 3, value_parser = clap::value_parser!(u64).range(1..))]
        interval: u64,
        /// Exit nonzero if the completed pipeline failed or was canceled
        #[arg(long)]
        exit_status: bool,
    },
    /// Retry a run or selected jobs
    Rerun(CiRetryArgs),
    /// Cancel a running pipeline
    Cancel { id: i64 },
    /// Delete a finished run and its artifacts
    Delete(CiDeleteArgs),
    /// Download artifacts from a pipeline
    ///
    /// Supply a pipeline ID and an artifact ID, exact name or pattern. Files
    /// are written as stored by IronForge. Archives are kept intact.
    Download(CiDownloadArgs),
}

#[derive(Debug, Subcommand)]
pub enum CiCommand {
    /// Trigger a pipeline on a branch, tag ref or commit
    Run {
        /// Git ref to resolve on the server; defaults to server's main branch
        #[arg(long = "ref")]
        ref_name: Option<String>,
        /// Wait for a terminal pipeline result
        #[arg(long)]
        wait: bool,
        /// Maximum wait in seconds (used with --wait)
        #[arg(long, default_value_t = 600, requires = "wait")]
        timeout: u64,
    },
    /// Wait for a pipeline and return nonzero on failure, block or timeout
    Wait {
        id: i64,
        /// Maximum wait in seconds
        #[arg(long, default_value_t = 600)]
        timeout: u64,
    },
    /// List pipeline runs
    ///
    /// Filters are applied by the server before pagination. `--branch`
    /// matches a short branch name or `refs/heads/…` and never a same-named
    /// tag; `--event` filters the trigger type; `--commit` matches the exact
    /// full SHA only; `--workflow` takes the stable workflow id (or a unique
    /// display name) and fails on an ambiguous name.
    Runs(CiRunsArgs),
    /// Show a pipeline with its stages and jobs
    ///
    /// `--job` narrows human output to one job; `--log` prints that job's full
    /// sanitized log with the same selection rules as `ci logs`; `--attempt N`
    /// shows a recorded historical attempt (whole-run retry or single-job
    /// rerun) without mixing logs or artifacts from other attempts. `--web`
    /// opens the run in the browser.
    View(CiViewArgs),
    /// Print a job log; --follow polls until the job finishes
    Logs {
        id: i64,
        /// Job id or unique name (default: the pipeline's only job)
        #[arg(long, value_name = "ID|NAME", conflicts_with = "failed")]
        job: Option<String>,
        /// Keep polling every 2s and print increments (§7.1-A)
        #[arg(long, conflicts_with = "failed")]
        follow: bool,
        /// Print the full log of every failed job, separated by job header
        #[arg(long, conflicts_with_all = ["job", "follow"])]
        failed: bool,
    },
    /// Watch a pipeline until it finishes, showing progress
    ///
    /// Final output, exit codes and blocking/timeout handling match `ci wait`:
    /// success is 0; failure, cancellation, manual gates and timeout are
    /// nonzero. Progress goes to stderr, one plain snapshot per state change
    /// (no control characters when not a TTY), so `--json` stdout stays the
    /// final pipeline object.
    Watch(CiWatchArgs),
    /// Cancel a running pipeline
    Cancel { id: i64 },
    /// Retry a pipeline or selected jobs, optionally with runner diagnostics
    ///
    /// Without selection flags the whole pipeline is retried. `--job` reruns
    /// one job by id or unique name; `--failed` reruns each failed job
    /// individually through the per-job rerun endpoint and reports per-job
    /// failures (dependencies, partial failures, concurrent state changes)
    /// instead of falling back to a whole-pipeline retry.
    Retry(CiRetryArgs),
    /// Start a manual job (not an environment approval)
    ///
    /// Calls the job play endpoint only; an environment-gated job waiting for
    /// approval is refused with a pointer to `ifg ci approve`.
    Play {
        id: i64,
        /// Job id or unique name
        job: String,
    },
    /// Approve an environment-gated job
    Approve {
        id: i64,
        /// Job id or unique name
        job: String,
    },
    /// Delete a finished pipeline and its artifacts (asks for confirmation)
    ///
    /// Refuses a pipeline that is still active; cancel it first. Removes the
    /// pipeline's stages, jobs, approvals and every artifact it produced, and
    /// writes an audit entry. This deletes the whole run; `ci artifact delete`
    /// removes one artifact and keeps the pipeline.
    Delete(CiDeleteArgs),
    /// Configure deployment environment approval gates
    #[command(alias = "env", alias = "environments")]
    Environment {
        #[command(subcommand)]
        command: CiEnvironmentCommand,
    },
    /// Read, edit and preview the repository CI retention policy
    #[command(alias = "retentions")]
    Retention {
        #[command(subcommand)]
        command: CiRetentionCommand,
    },
    /// List artifacts produced by a pipeline
    Artifacts { id: i64 },
    /// Download one pipeline artifact (by id or name) into a directory
    ///
    /// The artifact is looked up in the pipeline's artifact list first, so an
    /// id from another repository or pipeline is refused. The body streams to
    /// an exclusive temporary file and is renamed only after the byte count
    /// matches the artifact metadata; a failed transfer leaves no `.part` file.
    Download(CiDownloadArgs),
    /// View build provenance or delete a pipeline artifact
    Artifact {
        #[command(subcommand)]
        command: CiArtifactCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum CiArtifactCommand {
    /// Look up the recorded build source of a CI artifact
    Provenance {
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        artifact_id: i64,
    },
    /// Delete one pipeline artifact (by id or name); asks for --yes
    Delete {
        /// Pipeline id
        id: i64,
        /// Artifact id or exact name
        artifact: String,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum CiEnvironmentCommand {
    /// List deployment environments and their approval rules
    #[command(alias = "ls")]
    List,
    /// Create a deployment environment
    Create {
        /// Environment name
        name: String,
        /// Require approvals before jobs targeting this environment run
        #[arg(long)]
        protected: bool,
        /// Number of approvals required (1-10)
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(i32).range(1..=10))]
        required_approvals: i32,
        /// Restrict approvers to this user id; repeat for several
        #[arg(long = "approver", value_name = "USER_ID", value_parser = clap::value_parser!(i64).range(1..))]
        approvers: Vec<i64>,
    },
    /// Change an environment's approval configuration
    #[command(alias = "edit")]
    Update {
        /// Environment id or exact name
        selector: String,
        /// Rename the environment
        #[arg(long)]
        name: Option<String>,
        /// Whether the environment requires approval (omit value for true)
        #[arg(long, num_args = 0..=1, default_missing_value = "true", value_parser = clap::value_parser!(bool))]
        protected: Option<bool>,
        /// Number of approvals required (1-10)
        #[arg(long, value_parser = clap::value_parser!(i32).range(1..=10))]
        required_approvals: Option<i32>,
        /// Replace the approver list with these user ids; repeat for several
        #[arg(long = "approver", value_name = "USER_ID", value_parser = clap::value_parser!(i64).range(1..))]
        approvers: Vec<i64>,
        /// Clear the approver list (any repository admin may approve)
        #[arg(long, conflicts_with = "approvers")]
        clear_approvers: bool,
    },
    /// Delete a deployment environment (asks for confirmation unless --yes)
    Delete {
        /// Environment id or exact name
        selector: String,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum CiRetentionCommand {
    /// Show the repository's artifact and cache retention policy
    #[command(alias = "get")]
    Show,
    /// Edit the retention windows (days, 1-3650)
    #[command(alias = "edit")]
    Set {
        /// Days to keep artifacts
        #[arg(long = "artifact-days", alias = "artifact-retention-days", value_parser = clap::value_parser!(i32).range(1..=3650))]
        artifact_days: Option<i32>,
        /// Days to keep caches
        #[arg(long = "cache-days", alias = "cache-retention-days", value_parser = clap::value_parser!(i32).range(1..=3650))]
        cache_days: Option<i32>,
    },
    /// Preview expired artifacts and caches without deleting them
    Preview,
    /// Delete expired artifacts and caches (asks for confirmation unless --yes)
    Cleanup {
        /// Skip the confirmation prompt
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

#[derive(Debug, clap::Args)]
pub struct CiRepositoryScopeArgs {
    /// Repository access for an organization entry (required with --org)
    #[arg(long, value_parser = ["all", "private", "selected"], value_name = "SCOPE")]
    pub visibility: Option<String>,
    /// Stable repository ID (repeatable, required with --visibility selected)
    #[arg(long, value_name = "ID", value_parser = clap::value_parser!(i64).range(1..))]
    pub repository_id: Vec<i64>,
}

#[derive(Debug, Subcommand)]
pub enum SecretCommand {
    /// List CI secret names and timestamps (values are never returned)
    List,
    /// Create or replace a CI secret
    ///
    /// The value is read from --file (use - for stdin), from redirected stdin,
    /// or from a hidden prompt on a terminal.
    Set {
        /// Secret name: [A-Z_][A-Z0-9_]*, at most 100 characters
        ///
        /// Omit the name to import a dotenv file (use --file or --stdin).
        name: Option<String>,
        /// Read the value from FILE; '-' reads stdin (with no NAME: dotenv import)
        #[arg(
            short = 'f',
            long,
            alias = "env-file",
            value_name = "FILE|-",
            conflicts_with = "stdin"
        )]
        file: Option<String>,
        /// Read the value from stdin (with no NAME: dotenv import)
        #[arg(long, conflicts_with = "file")]
        stdin: bool,
        #[command(flatten)]
        scope: CiRepositoryScopeArgs,
    },
    /// Import several secrets into the same scope from a dotenv file
    ///
    /// The entire file is parsed and validated before any write; values never
    /// appear in stdout, stderr, errors, URLs or logs.
    Import {
        /// Dotenv file to import; '-' reads stdin
        #[arg(
            short = 'f',
            long,
            alias = "env-file",
            value_name = "FILE|-",
            conflicts_with = "path"
        )]
        file: Option<String>,
        /// Dotenv file to import (positional form)
        #[arg(value_name = "FILE", conflicts_with = "file")]
        path: Option<String>,
        #[command(flatten)]
        scope: CiRepositoryScopeArgs,
    },
    /// Delete a CI secret (asks for confirmation unless --yes)
    Delete {
        name: String,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum VariableCommand {
    /// Show which configuration scopes would supply values (names and scopes only)
    Effective {
        /// Include configuration for this deployment environment
        #[arg(long, value_name = "ENV")]
        environment: Option<String>,
    },
    /// List CI variables in every scope or one environment scope
    List {
        /// Only show variables in this deployment environment scope
        #[arg(long, value_name = "ENV")]
        environment: Option<String>,
    },
    /// Show one CI variable
    Get {
        name: String,
        /// Environment scope (default: repository-wide)
        #[arg(long, value_name = "ENV")]
        environment: Option<String>,
    },
    /// Set a variable or import a dotenv file after validating the complete batch
    Set {
        /// Variable name: [A-Z_][A-Z0-9_]*, at most 100 characters
        #[arg(required_unless_present = "env_file", requires = "value")]
        name: Option<String>,
        /// Value to store
        #[arg(required_unless_present = "env_file", requires = "name")]
        value: Option<String>,
        /// Import NAME=VALUE entries from a file or - for stdin
        #[arg(long,value_name="FILE",conflicts_with_all=["name","value"])]
        env_file: Option<String>,
        /// Deployment environment scope (default: repository-wide)
        #[arg(long, value_name = "ENV")]
        environment: Option<String>,
        #[command(flatten)]
        scope: CiRepositoryScopeArgs,
    },
    /// Delete a CI variable (asks for confirmation unless --yes)
    Delete {
        name: String,
        /// Environment scope (default: repository-wide)
        #[arg(long, value_name = "ENV")]
        environment: Option<String>,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum ListOrder {
    Asc,
    Desc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
#[value(rename_all = "snake_case")]
pub enum CacheSort {
    CreatedAt,
    LastAccessedAt,
    #[value(alias = "size")]
    SizeInBytes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum LabelSort {
    Created,
    Name,
}

#[derive(Debug, Subcommand)]
pub enum CacheCommand {
    /// List CI cache entries for the repository (repository admin)
    ///
    /// `--created` filters by creation time (YYYY-MM-DD, RFC 3339, or a value
    /// prefixed with >=, >, <= or <). --ref includes exclusive and shared
    /// entries. Unknown history is skipped with a count on stderr. All
    /// filters apply before --limit. The runner stores only the SHA-256 of
    /// the expanded cache key, so prefix matching is unavailable.
    List {
        /// Match the exact expanded cache key (hashed locally, 1-512 UTF-8 bytes)
        #[arg(
            long,
            short = 'k',
            visible_alias = "name",
            value_name = "KEY",
            conflicts_with = "key_hash"
        )]
        key: Option<String>,
        /// Match the full SHA-256 digest of the expanded cache key (64 hex digits)
        #[arg(long, value_name = "SHA256")]
        key_hash: Option<String>,
        /// Filter by branch name or fully qualified branch/tag ref
        #[arg(long = "branch", visible_alias = "ref", value_name = "BRANCH")]
        branch: Option<String>,
        /// Filter by creation time: YYYY-MM-DD, RFC 3339, or >=/>/<=/< prefix
        #[arg(long, value_name = "DATE|FILTER")]
        created: Option<String>,
        /// Filter last access with the same syntax as --created
        #[arg(long, value_name = "DATE|FILTER")]
        last_accessed: Option<String>,
        /// Minimum size in bytes, inclusive
        #[arg(long, value_name = "BYTES")]
        min_size: Option<u64>,
        /// Maximum size in bytes, inclusive
        #[arg(long, value_name = "BYTES")]
        max_size: Option<u64>,
        /// Sort filtered entries before applying --limit (ties use ascending ID)
        #[arg(long, short = 'S', value_enum)]
        sort: Option<CacheSort>,
        /// Sort direction (default desc, by last access when only --order is given)
        #[arg(long, short = 'O', value_enum)]
        order: Option<ListOrder>,
        /// Stop after N entries
        #[arg(short = 'L', long)]
        limit: Option<u64>,
    },
    /// Delete one CI cache entry by id (repository admin; asks for --yes)
    Delete {
        #[arg(value_parser = clap::value_parser!(i64).range(1..), required_unless_present_any = ["all", "reference"], conflicts_with_all = ["all", "reference"])]
        id: Option<i64>,
        /// Delete all entries in a fixed server inventory
        #[arg(long, conflicts_with = "id")]
        all: bool,
        /// Delete only caches exclusive to this branch or fully qualified ref
        #[arg(long = "ref", conflicts_with = "id")]
        reference: Option<String>,
        /// Succeed when the inventory is empty
        #[arg(long, conflicts_with = "id")]
        succeed_on_no_caches: bool,
        /// Preview the fixed inventory without deleting
        #[arg(long, conflicts_with = "id")]
        dry_run: bool,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ReleaseCommand {
    /// List releases. DEFAULT shows the explicit pin or automatic stable selection
    List {
        /// Stop after N entries (default 30)
        #[arg(short = 'L', long)]
        limit: Option<u64>,
        /// Omit draft releases
        #[arg(long)]
        exclude_drafts: bool,
        /// Omit pre-releases
        #[arg(long)]
        exclude_pre_releases: bool,
        /// Sort order by creation time: asc or desc (default desc)
        #[arg(short = 'O', long, value_parser = ["asc", "desc"])]
        order: Option<String>,
    },
    /// Show one release (by tag, default: latest published stable release) with its assets
    View {
        /// Release tag. Defaults to the pinned stable release or the newest stable release
        tag: Option<String>,
        /// Open this release tag in the browser
        #[arg(long)]
        web: bool,
    },
    /// Create a release and optionally upload files
    Create {
        tag: String,
        /// Release title (default: the tag)
        #[arg(short = 't', long)]
        title: Option<String>,
        /// Release notes text
        #[arg(short = 'n', long)]
        notes: Option<String>,
        /// Read release notes from a file
        #[arg(long, value_name = "FILE")]
        notes_file: Option<String>,
        /// Target branch, tag, or commit SHA. Defaults to the tag commit with
        /// --verify-tag or --notes-from-tag, otherwise the repository default branch.
        #[arg(long, value_name = "REF_OR_SHA")]
        target: Option<String>,
        #[arg(long)]
        draft: bool,
        #[arg(long)]
        prerelease: bool,
        /// Make this the repository's explicit default stable release
        #[arg(long, conflicts_with_all = ["draft", "prerelease"])]
        latest: bool,
        /// Generate release notes from commits since the previous published release
        #[arg(long)]
        generate_notes: bool,
        /// Tag to start generated notes from (requires --generate-notes)
        #[arg(long, value_name = "TAG")]
        notes_start_tag: Option<String>,
        /// Use the tag annotation (or tagged commit message) as release notes
        #[arg(long)]
        notes_from_tag: bool,
        /// Fail before creating when no new commits exist since the previous release
        #[arg(long)]
        fail_on_no_commits: bool,
        /// Fail before creating anything unless the tag already exists
        #[arg(long)]
        verify_tag: bool,
        /// Files to upload as assets after creation
        files: Vec<String>,
    },
    /// Upload files as assets of a release
    Upload {
        tag: String,
        files: Vec<String>,
        /// Atomically replace a same-name asset using its current ID (requires server support)
        #[arg(long)]
        clobber: bool,
    },
    /// Edit a release's target, title, notes or flags
    Edit {
        tag: String,
        /// Set the draft release target to a branch or reachable full commit ID
        #[arg(long, value_name = "BRANCH_OR_SHA")]
        target: Option<String>,
        #[arg(short = 't', long)]
        title: Option<String>,
        #[arg(short = 'n', long)]
        notes: Option<String>,
        #[arg(long, value_name = "FILE")]
        notes_file: Option<String>,
        /// --draft / --draft=false
        #[arg(long, num_args = 0..=1, default_missing_value = "true")]
        draft: Option<bool>,
        /// --prerelease / --prerelease=false
        #[arg(long, num_args = 0..=1, default_missing_value = "true")]
        prerelease: Option<bool>,
        /// --latest / --latest=false: pin as explicit default stable release,
        /// or clear the marker and restore automatic newest-stable selection
        #[arg(long, num_args = 0..=1, default_missing_value = "true")]
        latest: Option<bool>,
    },
    /// Delete a release (asks for confirmation unless --yes)
    Delete {
        tag: String,
        /// Conditionally delete the matching Git tag after deleting the release
        /// Required for structured output from this command
        #[arg(long)]
        cleanup_tag: bool,
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Delete one asset of a release by filename (asks for confirmation unless --yes)
    ///
    /// Select exactly one asset of TAG by filename or --asset-id.
    /// Other assets of the same release are left untouched.
    DeleteAsset {
        tag: String,
        #[arg(required_unless_present = "asset_id", conflicts_with = "asset_id")]
        filename: Option<String>,
        /// Select a specific asset of this release, even if names collide
        #[arg(long,value_parser=clap::value_parser!(i64).range(1..))]
        asset_id: Option<i64>,
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Download release assets (SHA-256 checked when available) or the source archive
    Download {
        /// Release tag. Defaults to the pinned stable release or the newest stable release
        tag: Option<String>,
        /// Download only this asset of the selected release
        #[arg(long,conflicts_with_all=["pattern","archive"],value_parser=clap::value_parser!(i64).range(1..))]
        asset_id: Option<i64>,
        /// Asset filename filter; `*` wildcards allowed; may be repeated
        #[arg(short = 'p', long, value_name = "PATTERN")]
        pattern: Vec<String>,
        /// Directory to download files into (default: current directory)
        #[arg(short = 'D', long, value_name = "DIR")]
        dir: Option<String>,
        /// Write one download to FILE (`-` streams bytes to stdout after checks)
        #[arg(short = 'O', long, value_name = "FILE")]
        output: Option<String>,
        /// Skip assets whose target file already exists
        #[arg(long)]
        skip_existing: bool,
        /// Download the source archive for the release target commit (zip or tar.gz)
        #[arg(short = 'A', long, value_name = "FORMAT", value_parser = ["zip", "tar.gz", "tgz"])]
        archive: Option<String>,
        /// Overwrite existing files
        #[arg(long)]
        clobber: bool,
        /// Seconds to wait for a stalled response or body read (default: 30)
        #[arg(long, value_name = "SECONDS")]
        timeout: Option<u64>,
    },
    /// Verify a release manifest, tag source, and optional publisher and build proofs
    Verify {
        /// Ask the server to read and hash every asset without counting downloads
        #[arg(long)]
        remote: bool,
        /// Check stored detached publisher signatures (reports unsigned/untrusted/invalid/stale)
        #[arg(long)]
        attestation: bool,
        /// Require a valid signature from a key named in --trust-file (exit non-zero otherwise)
        #[arg(long)]
        require_attestation: bool,
        /// Local trust config (TOML version 1) listing trusted publisher public keys
        #[arg(long, value_name = "FILE")]
        trust_file: Option<String>,
        /// Require independently verified build provenance for all assets
        #[arg(long)]
        require_provenance: bool,
        /// Local TOML file with trusted IronForge build signers
        #[arg(long, value_name = "FILE")]
        provenance_trust_file: Option<String>,
        /// Release tag. Defaults to the pinned stable release or the newest stable release
        tag: Option<String>,
    },
    /// Verify local asset file(s) against a release manifest
    ///
    /// The first positional argument is treated as a tag only when it is not an
    /// existing path and more than one argument is given; pass --tag to make it
    /// explicit. Checks file integrity by default. To require a trusted publisher
    /// signature, pass --require-attestation and --trust-file FILE. To require
    /// build provenance, pass --require-provenance and --provenance-trust-file FILE.
    VerifyAsset {
        /// Compare one local file with this release asset ID, ignoring its local basename
        #[arg(long,value_parser=clap::value_parser!(i64).range(1..))]
        asset_id: Option<i64>,
        /// Release tag. Defaults to the pinned stable release or the newest stable release
        #[arg(long, value_name = "TAG")]
        tag: Option<String>,
        /// Check stored detached publisher signatures (reports unsigned/untrusted/invalid/stale)
        #[arg(long)]
        attestation: bool,
        /// Require a valid signature from a key named in --trust-file (exit non-zero otherwise)
        #[arg(long)]
        require_attestation: bool,
        /// Local trust config (TOML version 1) listing trusted publisher public keys
        #[arg(long, value_name = "FILE")]
        trust_file: Option<String>,
        /// Require independently verified build provenance for each local file
        #[arg(long)]
        require_provenance: bool,
        /// Local TOML file with trusted IronForge build signers
        #[arg(long, value_name = "FILE")]
        provenance_trust_file: Option<String>,
        /// Optional TAG followed by local asset files
        #[arg(value_name = "TAG_OR_FILE", num_args = 1.., required = true)]
        args: Vec<String>,
    },
    /// Export the canonical v1 release manifest and exact bytes to sign
    ///
    /// Prints an envelope with the manifest, manifest_sha256 and
    /// signing_input_base64. --output writes the manifest JSON; --tbs-output
    /// writes the exact bytes a publisher signs.
    Manifest {
        /// Release tag. Defaults to the pinned stable release or the newest stable release
        tag: Option<String>,
        /// Write the canonical manifest JSON to FILE
        #[arg(short = 'O', long, value_name = "FILE")]
        output: Option<String>,
        /// Write the exact signing bytes to FILE
        #[arg(long, value_name = "FILE")]
        tbs_output: Option<String>,
    },
    /// Submit a detached Ed25519 signature over an exported manifest
    Attest {
        /// Release tag the signed manifest names
        tag: String,
        /// Manifest JSON file exported by `ifg release manifest`
        #[arg(long, value_name = "FILE")]
        manifest: String,
        /// Ed25519 public key as base64 text
        #[arg(
            long,
            value_name = "BASE64",
            conflicts_with = "public_key_file",
            required_unless_present = "public_key_file"
        )]
        public_key: Option<String>,
        /// File holding the raw 32-byte, base64 or hex Ed25519 public key
        #[arg(long, value_name = "FILE", conflicts_with = "public_key")]
        public_key_file: Option<String>,
        /// File holding the raw 64-byte, base64 or hex detached signature
        #[arg(long, value_name = "FILE")]
        signature_file: String,
    },
    /// List stored publisher signatures for a release
    Attestations {
        /// Release tag. Defaults to the pinned stable release or the newest stable release
        tag: Option<String>,
    },
    /// Show the build provenance of a release asset
    Provenance {
        /// Release tag. Defaults to the pinned or newest stable release
        tag: Option<String>,
        #[arg(long, value_parser = clap::value_parser!(i64).range(1..))]
        asset_id: i64,
    },
    /// Bind a successful CI artifact to a release asset containing the same bytes
    BindProvenance {
        /// Release tag
        tag: String,
        #[arg(long, value_parser = clap::value_parser!(i64).range(1..))]
        asset_id: i64,
        #[arg(long, value_parser = clap::value_parser!(i64).range(1..))]
        artifact_id: i64,
    },
}

#[derive(Debug, Subcommand)]
pub enum LabelCommand {
    /// List labels, filtering across all pages before truncating
    List {
        /// Case-insensitive substring in the name or description
        #[arg(long, short = 'S', value_name = "TEXT")]
        search: Option<String>,
        /// Sort matching labels (ties use ascending ID)
        #[arg(long, value_enum)]
        sort: Option<LabelSort>,
        /// Sort direction (default asc, by creation time when only --order is given)
        #[arg(long, value_enum)]
        order: Option<ListOrder>,
        /// Maximum number of matching labels
        #[arg(long,short='L',value_parser=clap::value_parser!(u64).range(1..))]
        limit: Option<u64>,
    },
    /// Create a label
    Create {
        name: String,
        /// Hex color without the leading '#'
        #[arg(short = 'c', long)]
        color: Option<String>,
        #[arg(short = 'd', long)]
        description: Option<String>,
    },
    /// Edit a label identified by its current name
    Edit {
        name: String,
        #[arg(long)]
        new_name: Option<String>,
        #[arg(short = 'c', long)]
        color: Option<String>,
        #[arg(short = 'd', long)]
        description: Option<String>,
    },
    /// Delete a label (asks for confirmation unless --yes)
    Delete {
        name: String,
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Clone labels from another repository into this one (`-R` target)
    ///
    /// The source is OWNER/REPO or REPO under the same owner. Labels with the
    /// target name are skipped unless --overwrite updates their colour and
    /// description to match the source. --dry-run previews without writing.
    Clone {
        /// Source repository: OWNER/REPO or REPO under the same owner
        source: String,
        /// Update existing target labels to match the source instead of skipping
        #[arg(long)]
        overwrite: bool,
        /// Print the plan without writing anything
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum MilestoneCommand {
    /// List milestones
    List,
    /// Create a milestone
    Create {
        title: String,
        #[arg(short = 'd', long)]
        description: Option<String>,
        /// Due date, YYYY-MM-DD
        #[arg(long)]
        due: Option<String>,
    },
    /// Edit a milestone identified by its current title
    Edit {
        title: String,
        #[arg(long)]
        new_title: Option<String>,
        #[arg(short = 'd', long)]
        description: Option<String>,
        /// open / closed
        #[arg(long)]
        state: Option<String>,
        #[arg(long)]
        due: Option<String>,
    },
    /// Delete a milestone (asks for confirmation unless --yes)
    Delete {
        title: String,
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

#[derive(Debug, Clone, Copy, clap::ValueEnum, PartialEq, Eq)]
pub enum BoardSelector {
    Id,
    Name,
}

#[derive(Debug, Subcommand)]
pub enum BoardCommand {
    /// List boards in the repository
    List,
    /// Show a board with its columns, cards and linked issues
    View {
        /// Board id or exact board name
        board: String,
    },
    /// Create a board (the server also creates To Do, In Progress and Done)
    Create {
        /// Board name
        name: String,
        /// Optional description
        #[arg(long)]
        description: Option<String>,
    },
    /// Change a repository board's name or description
    ///
    /// Select the repository with -R. Use --board-by id or --board-by name to
    /// spell out how the board selector is interpreted. Use `ifg projects edit`
    /// for personal or organization projects.
    Edit {
        /// Board id or exact board name
        board: String,
        /// New board name
        #[arg(long)]
        name: Option<String>,
        /// New description
        #[arg(long)]
        description: Option<String>,
    },
    /// Delete a repository board and its columns and cards (asks for confirmation)
    Delete {
        /// Board id or exact board name
        board: String,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Work with the columns of a board
    Column {
        #[command(subcommand)]
        command: BoardColumnCommand,
    },
    /// Work with the cards of a board
    Card {
        #[command(subcommand)]
        command: BoardCardCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum BoardColumnCommand {
    /// List a board's columns (derived from the board view)
    List {
        /// Board id or exact board name
        board: String,
    },
    /// Add a column at the end of a board
    Create {
        /// Board id or exact board name
        board: String,
        /// Column name
        name: String,
        /// Color such as #6366f1
        #[arg(long)]
        color: Option<String>,
    },
    /// Change a column's name or color
    Edit {
        /// Board id or exact board name
        board: String,
        /// Column id or exact column name
        column: String,
        /// New column name
        #[arg(long)]
        name: Option<String>,
        /// New color such as #6366f1
        #[arg(long)]
        color: Option<String>,
    },
    /// Delete a column and the cards in it (asks for confirmation)
    Delete {
        /// Board id or exact board name
        board: String,
        /// Column id or exact column name
        column: String,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum BoardCardCommand {
    /// List cards of a board, optionally filtered to one column
    List {
        /// Board id or exact board name
        board: String,
        /// Only cards in this column (id or exact column name)
        #[arg(long)]
        column: Option<String>,
    },
    /// Add a note card, an issue card, or both to a column
    Add {
        /// Board id or exact board name
        board: String,
        /// Column id or exact column name
        column: String,
        /// Free-text note (omit for an issue-only card)
        #[arg(long)]
        note: Option<String>,
        /// Issue number in this repository to link
        #[arg(long, value_name = "NUMBER", value_parser = clap::value_parser!(i64).range(1..))]
        issue: Option<i64>,
    },
    /// Change a card's note or linked issue
    ///
    /// Omitted options leave the field unchanged. `--issue` relinks the card
    /// to that issue number of this repository; `--clear-issue` unlinks it
    /// (sends JSON null). `--issue` and `--clear-issue` are mutually exclusive.
    Edit {
        /// Board id or exact board name
        board: String,
        /// Card id or exact note text
        card: String,
        /// New note text
        #[arg(long)]
        note: Option<String>,
        /// Link this repository's issue number (replaces any current link)
        #[arg(long, value_name = "NUMBER", value_parser = clap::value_parser!(i64).range(1..), conflicts_with = "clear_issue")]
        issue: Option<i64>,
        /// Remove the linked issue, leaving a note card
        #[arg(long)]
        clear_issue: bool,
    },
    /// Move a card to a column at a 0-based position
    Move {
        /// Board id or exact board name
        board: String,
        /// Card id or exact note text
        card: String,
        /// Target column (id or exact column name)
        #[arg(long)]
        column: String,
        /// 0-based index in the target column; defaults to appending
        #[arg(long, value_parser = clap::value_parser!(i32).range(0..))]
        position: Option<i32>,
    },
    /// Rewrite a column's order with every card currently in it
    ///
    /// Provide every card of the column exactly once, in the desired order
    /// (card ids or exact note text). The whole new order is sent as one
    /// reorder request; omitted, duplicate or unknown cards are refused.
    Reorder {
        /// Board id or exact board name
        board: String,
        /// Column id or exact column name
        column: String,
        /// Every card in the column, in the desired order
        #[arg(required = true)]
        cards: Vec<String>,
    },
    /// Delete a card (asks for confirmation)
    Delete {
        /// Board id or exact board name
        board: String,
        /// Card id or exact note text
        card: String,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ProjectsCommand {
    /// List your projects with visible item counts and status totals
    ///
    /// Without --all one page is requested (--page, --limit). `--json` prints
    /// the paginated envelope (`data` + `pagination`); `--jsonl`, `--template`,
    /// `--fields` and `--jq` operate on the project items in `data`. `--all`
    /// walks every page; its JSON output is an array of projects.
    List {
        /// Show templates only
        #[arg(long)]
        templates: bool,
        /// Search visible project names and descriptions
        #[arg(long, value_name = "QUERY")]
        search: Option<String>,
        /// open, closed or all (default)
        #[arg(long, value_name = "STATE", value_parser = ["open", "closed", "all"])]
        state: Option<String>,
        /// 1-based page number (default 1)
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..), conflicts_with = "all")]
        page: Option<u64>,
        /// Items per page (default 30, at most 100); with --all, the total cap
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..=100))]
        limit: Option<u64>,
        /// Fetch every page
        #[arg(long)]
        all: bool,
    },
    /// Show one project with its visible totals
    View {
        /// Project ID or exact name; use id:ID or name:NAME to disambiguate
        project: String,
    },
    /// Create a project in the selected namespace
    Create {
        /// Project name
        name: String,
        /// Optional description
        #[arg(long)]
        description: Option<String>,
    },
    /// Change a cross-repository project's name, description, README or visibility
    ///
    /// Use `--org ORG` for organization projects. Use `ifg board edit` for repository boards.
    /// Omitted fields stay unchanged. The clear flags send JSON null.
    /// The version defaults to the one just read; pass --expected-version to
    /// fail instead of acting on a project changed since you read it.
    Edit {
        /// Project ID or exact name; use id:ID or name:NAME to disambiguate
        project: String,
        /// New project name
        #[arg(long)]
        name: Option<String>,
        /// New description
        #[arg(long, conflicts_with = "clear_description")]
        description: Option<String>,
        /// Clear the description (sends JSON null)
        #[arg(long)]
        clear_description: bool,
        /// Markdown README text
        #[arg(long, conflicts_with = "clear_readme")]
        readme: Option<String>,
        /// Remove the project README
        #[arg(long)]
        clear_readme: bool,
        /// private (role-based) or organization (members get read-only access)
        #[arg(long, value_parser = ["private", "organization"])]
        visibility: Option<String>,
        /// Version last read; omit to read the current one first
        #[arg(long, value_name = "VERSION")]
        expected_version: Option<i64>,
    },
    /// Close a project; item add/edit/remove is refused until reopened
    Close {
        /// Project ID or exact name; use id:ID or name:NAME to disambiguate
        project: String,
        /// Version last read; omit to read the current one first
        #[arg(long, value_name = "VERSION")]
        expected_version: Option<i64>,
    },
    /// Reopen a closed project so item writes are accepted again
    Reopen {
        /// Project ID or exact name; use id:ID or name:NAME to disambiguate
        project: String,
        /// Version last read; omit to read the current one first
        #[arg(long, value_name = "VERSION")]
        expected_version: Option<i64>,
    },
    /// List a project's visible repository and team associations
    Links {
        /// Project ID or exact name
        project: String,
    },
    /// Associate a repository or organization team with a project
    Link {
        /// Project ID or exact name
        project: String,
        #[command(flatten)]
        target: ProjectLinkTarget,
    },
    /// Remove a repository or organization team association from a project
    Unlink {
        /// Project ID or exact name
        project: String,
        #[command(flatten)]
        target: ProjectLinkTarget,
    },
    /// Mark a project as a template
    Template {
        /// Project ID or exact name
        project: String,
        /// Clear the template marker
        #[arg(long)]
        unset: bool,
        /// Version last read; omit to read the current one first
        #[arg(long, value_name = "VERSION")]
        expected_version: Option<i64>,
    },
    /// Move a project to the recycle bin
    Delete {
        /// Project ID or exact name
        project: String,
        /// Version last read; omit to read the current one first
        #[arg(long, value_name = "VERSION")]
        expected_version: Option<i64>,
        /// Confirm moving the project to the recycle bin
        #[arg(long)]
        yes: bool,
    },
    /// List recoverable projects in the selected namespace
    Deleted {
        /// 1-based page number (default 1)
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..), conflicts_with = "all")]
        page: Option<u64>,
        /// Items per page (default 30, at most 100); with --all, the total cap
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..=100))]
        limit: Option<u64>,
        /// Fetch every page
        #[arg(long)]
        all: bool,
    },
    /// Restore a recoverable project by ID
    Restore {
        /// Project ID from projects deleted
        project: String,
        /// Version last read; omit to read the current one first
        #[arg(long, value_name = "VERSION")]
        expected_version: Option<i64>,
    },
    /// View and change organization project roles (requires --org)
    Role {
        #[command(subcommand)]
        command: ProjectRoleCommand,
    },
    /// Define text, single-select, date and number fields
    Field {
        #[command(subcommand)]
        command: ProjectFieldCommand,
    },
    /// Plan work in named date ranges
    Iteration {
        #[command(subcommand)]
        command: ProjectIterationCommand,
    },
    /// Manage project drafts and convert them to issues
    Draft {
        #[command(subcommand)]
        command: ProjectDraftCommand,
    },
    /// Create a project with the source project's field and iteration definitions
    Copy {
        /// Source project ID or exact name
        source: String,
        /// Organization that owns the source project
        #[arg(long)]
        from_org: Option<String>,
        /// Name of the new project
        #[arg(long)]
        name: String,
        /// Include unconverted drafts and their planning values
        #[arg(long)]
        drafts: bool,
        /// Description of the new project
        #[arg(long)]
        description: Option<String>,
    },
    /// Work with the items of a project
    Item {
        #[command(subcommand)]
        command: ProjectsItemCommand,
    },
}

#[derive(Debug, clap::Args)]
pub struct ProjectLinkTarget {
    /// Repository in OWNER/REPO form
    #[arg(
        long,
        value_name = "OWNER/REPO",
        required_unless_present = "team",
        conflicts_with = "team"
    )]
    pub repo: Option<String>,
    /// Team in ORG/TEAM form within the project's organization
    #[arg(long, value_name = "ORG/TEAM", required_unless_present = "repo")]
    pub team: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum ProjectRoleCommand {
    /// List assigned roles and inherited organization managers
    List {
        /// Project ID or exact name
        project: String,
    },
    /// Grant or change a project role for a current organization member
    Set {
        /// Project ID or exact name
        project: String,
        /// Current organization member's username
        member: String,
        /// Project role to grant
        #[arg(value_parser = ["viewer", "editor", "manager"])]
        role: String,
        /// Version last read; omit to read the current one first
        #[arg(long)]
        expected_version: Option<i64>,
    },
    /// Remove a direct project grant
    Remove {
        /// Project ID or exact name
        project: String,
        /// Current organization member's username
        member: String,
        /// Version last read; omit to read the current one first
        #[arg(long)]
        expected_version: Option<i64>,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ProjectFieldCommand {
    /// List field definitions
    List { project: String },
    /// Define a new field with a permanent key
    Create {
        project: String,
        key: String,
        /// Field type. Number values use up to 18 integer and 9 fractional digits
        #[arg(long = "type", value_parser = ["text", "single_select", "date", "number"])]
        kind: String,
        /// Display name (defaults to the key)
        #[arg(long)]
        name: Option<String>,
        /// Single-select option (repeatable)
        #[arg(long = "option")]
        options: Vec<String>,
        /// Previously read project version
        #[arg(long)]
        expected_version: Option<i64>,
    },
    /// Change a field label or replace its single-select options
    Edit {
        project: String,
        key: String,
        #[arg(long)]
        name: Option<String>,
        /// New single-select option (repeatable)
        #[arg(long = "option")]
        options: Vec<String>,
        #[arg(long)]
        expected_version: Option<i64>,
    },
    /// Remove a field and clear its values
    Remove {
        project: String,
        key: String,
        #[arg(long)]
        expected_version: Option<i64>,
        #[arg(long, short)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ProjectIterationCommand {
    /// List iteration definitions
    List { project: String },
    /// Create an iteration with inclusive calendar dates
    Create {
        project: String,
        name: String,
        /// Start date (YYYY-MM-DD)
        #[arg(long)]
        start: String,
        /// End date (YYYY-MM-DD)
        #[arg(long)]
        end: String,
        #[arg(long)]
        expected_version: Option<i64>,
    },
    /// Edit an iteration's name or date range
    Edit {
        project: String,
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        iteration: i64,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        start: Option<String>,
        #[arg(long)]
        end: Option<String>,
        #[arg(long)]
        expected_version: Option<i64>,
    },
    /// Remove an iteration and clear its assignments
    Remove {
        project: String,
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        iteration: i64,
        #[arg(long)]
        expected_version: Option<i64>,
        #[arg(long, short)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ProjectDraftCommand {
    /// List visible drafts
    List {
        project: String,
        /// Include previously converted drafts
        #[arg(long)]
        include_converted: bool,
    },
    /// View a draft by ID
    View {
        project: String,
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        draft: i64,
    },
    /// Add a draft without a source repository
    Create {
        project: String,
        title: String,
        #[arg(long)]
        body: Option<String>,
    },
    /// Edit a draft
    Edit {
        project: String,
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        draft: i64,
        #[arg(long)]
        title: Option<String>,
        #[arg(long, conflicts_with = "clear_body")]
        body: Option<String>,
        #[arg(long)]
        clear_body: bool,
        /// Project status: todo, in_progress or done
        #[arg(long)]
        status: Option<String>,
        /// Assign KEY=VALUE (repeatable), for example estimate=-2.5 for a number field
        #[arg(long = "field", value_name = "KEY=VALUE")]
        fields: Vec<String>,
        /// Clear a custom field (repeatable)
        #[arg(long = "clear-field", value_name = "KEY")]
        clear_fields: Vec<String>,
        /// Assign to an iteration by ID
        #[arg(long, value_parser = clap::value_parser!(i64).range(1..), conflicts_with = "clear_iteration")]
        iteration: Option<i64>,
        /// Remove the iteration assignment
        #[arg(long)]
        clear_iteration: bool,
        #[arg(long)]
        expected_version: Option<i64>,
    },
    /// Archive a draft
    Archive {
        project: String,
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        draft: i64,
        #[arg(long)]
        expected_version: Option<i64>,
    },
    /// Restore a draft from the archive
    Restore {
        project: String,
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        draft: i64,
        #[arg(long)]
        expected_version: Option<i64>,
    },
    /// Create and link the draft's issue in OWNER/REPO
    Convert {
        project: String,
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        draft: i64,
        #[arg(value_name = "OWNER/REPO")]
        repo: String,
        #[arg(long)]
        expected_version: Option<i64>,
        #[arg(long, short)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ProjectsItemCommand {
    /// Set or clear custom fields and iteration assignment on an item
    Plan {
        project: String,
        #[arg(value_parser = clap::value_parser!(i64).range(1..))]
        item: i64,
        /// Assign KEY=VALUE (repeatable), for example estimate=-2.5 for a number field
        #[arg(long = "field", value_name = "KEY=VALUE")]
        fields: Vec<String>,
        /// Clear a custom field (repeatable)
        #[arg(long = "clear-field", value_name = "KEY")]
        clear_fields: Vec<String>,
        /// Assign to an iteration by ID
        #[arg(long, value_parser = clap::value_parser!(i64).range(1..), conflicts_with = "clear_iteration")]
        iteration: Option<i64>,
        /// Remove the iteration assignment
        #[arg(long)]
        clear_iteration: bool,
        #[arg(long)]
        expected_version: Option<i64>,
    },
    /// Archive a project item without closing the project or source object
    Archive {
        /// Project ID or exact name
        project: String,
        /// Item ID
        item: String,
        /// Version last read
        #[arg(long)]
        expected_version: Option<i64>,
    },
    /// Restore an archived project item
    Restore {
        /// Project ID or exact name
        project: String,
        /// Item ID
        item: String,
        /// Version last read
        #[arg(long)]
        expected_version: Option<i64>,
    },
    /// Show one visible project item
    View {
        /// Project ID or name (id:ID and name:NAME are explicit)
        project: String,
        /// Item ID
        item: String,
    },
    /// List visible items of a project
    ///
    /// Only items whose source repository and object are currently visible to
    /// you (and to your token's repository allow-list) appear; pagination
    /// totals and status counts are computed after that filtering. `--json`
    /// prints the envelope with `data`, `pagination`, `item_count` and
    /// `status_counts`; `--jsonl` / `--template` / `--fields` / `--jq` work on
    /// `data`. `--all` walks every page and prints an array.
    /// With `--query`, counts reflect the matching visible items. Negation
    /// (`-condition`) binds first, then AND (including whitespace), then OR.
    /// Quote values with spaces. Use `field:KEY:>=2`, `field:KEY:-2..5`, or
    /// `field:KEY:empty` for number fields. The range includes both endpoints.
    List {
        /// Search visible titles, notes and custom field values
        #[arg(long, value_name = "QUERY")]
        search: Option<String>,
        /// Combine filters, e.g. 'status:done OR is:issue -label:"needs review"'
        #[arg(long, value_name = "QUERY", allow_hyphen_values = true)]
        query: Option<String>,
        /// Add a planning column by exact field name (repeatable)
        #[arg(long = "field", value_name = "NAME")]
        field_names: Vec<String>,
        /// Add a planning column by stable field key (repeatable)
        #[arg(long = "field-id", value_name = "KEY")]
        field_ids: Vec<String>,
        /// Project ID or exact name; use id:ID or name:NAME to disambiguate
        project: String,
        /// Filter by status: todo, in_progress or done
        #[arg(long, value_name = "STATUS")]
        status: Option<String>,
        /// Filter by object type: issue or pr
        #[arg(long = "type", value_name = "KIND")]
        kind: Option<String>,
        /// Filter by the current OWNER/REPO of the source repository
        #[arg(long = "source-repo", value_name = "OWNER/REPO")]
        source_repo: Option<String>,
        /// Filter by assignee username or @me
        #[arg(long)]
        assignee: Option<String>,
        /// Filter by exact label name
        #[arg(long)]
        label: Option<String>,
        /// Filter by source object state
        #[arg(long, value_parser = ["open", "closed", "merged"])]
        object_state: Option<String>,
        /// Filter by project item archive flag
        #[arg(long, value_name = "BOOL")]
        archived: Option<bool>,
        /// 1-based page number (default 1)
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..), conflicts_with = "all")]
        page: Option<u64>,
        /// Items per page (default 30, at most 100); with --all, the total cap
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..=100))]
        limit: Option<u64>,
        /// Fetch every page
        #[arg(long)]
        all: bool,
    },
    /// Add an issue or pull request of OWNER/REPO to a project
    ///
    /// The repository must be on the same instance and currently readable;
    /// status defaults to todo. Adding the same object twice is refused with
    /// ITEM_ALREADY_EXISTS.
    Add {
        /// Project ID or exact name; use id:ID or name:NAME to disambiguate
        project: String,
        /// Source repository as OWNER/REPO (same instance)
        repo: String,
        /// issue or pr
        #[arg(long = "type", value_name = "KIND")]
        kind: String,
        /// Issue or pull-request number in that repository
        #[arg(long, value_name = "NUMBER", value_parser = clap::value_parser!(i64).range(1..))]
        number: i64,
        /// Initial status: todo (default), in_progress or done
        #[arg(long, value_name = "STATUS")]
        status: Option<String>,
        /// Optional note
        #[arg(long)]
        note: Option<String>,
    },
    /// Change an item's status or note
    ///
    /// Omitted fields stay unchanged. `--status` sets the built-in status;
    /// `--note` replaces the note and `--clear-note` sends JSON null. At least
    /// one change is required. The version defaults to the one just read.
    Edit {
        /// Project ID or exact name; use id:ID or name:NAME to disambiguate
        project: String,
        /// Item id
        item: String,
        /// New status: todo, in_progress or done
        #[arg(long, value_name = "STATUS")]
        status: Option<String>,
        /// New note text
        #[arg(long, conflicts_with = "clear_note")]
        note: Option<String>,
        /// Clear the note (sends JSON null)
        #[arg(long)]
        clear_note: bool,
        /// Item version last read; omit to read the current one first
        #[arg(long, value_name = "VERSION")]
        expected_version: Option<i64>,
    },
    /// Remove an item from a project (asks for confirmation unless --yes)
    Remove {
        /// Project ID or exact name; use id:ID or name:NAME to disambiguate
        project: String,
        /// Item id
        item: String,
        /// Item version last read; omit to read the current one first
        #[arg(long, value_name = "VERSION")]
        expected_version: Option<i64>,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum EventsCommand {
    /// Manage local, polling-based cross-repository subscriptions
    Subscription {
        #[command(subcommand)]
        command: EventSubscriptionCommand,
    },
    /// List the events after a cursor (one read, no waiting)
    List {
        /// Return events after this cursor; omit for the current cursor only
        #[arg(long, value_name = "CURSOR", allow_hyphen_values = true)]
        since: Option<i64>,
        /// Event name to include; repeat for several
        #[arg(long = "kind", value_name = "KIND")]
        kinds: Vec<String>,
        /// Most events to return (server default 100, at most 200)
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(0..=200))]
        limit: Option<u64>,
    },
    /// Follow the event log, printing each new event once (--jsonl for NDJSON)
    ///
    /// Without --since the starting cursor is read first and nothing is
    /// printed. Polls with the latest cursor, retries transient failures from
    /// the same cursor, drops duplicate event ids and stops cleanly on Ctrl-C
    /// or a closed stdout. --max-events stops after N events; --interval sets
    /// the idle poll delay in seconds (default 2).
    Watch {
        /// Start after this cursor; omit to read the current cursor first
        #[arg(long, value_name = "CURSOR", allow_hyphen_values = true)]
        since: Option<i64>,
        /// Event name to include; repeat for several
        #[arg(long = "kind", value_name = "KIND")]
        kinds: Vec<String>,
        /// Idle delay between polls in seconds (default 2, minimum 0.01)
        #[arg(long, value_name = "SECONDS", default_value_t = 2.0)]
        interval: f64,
        /// Most events per poll request (default 100, at most 200)
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(0..=200))]
        limit: Option<u64>,
        /// Stop after printing this many events
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
        max_events: Option<u64>,
    },
    /// Wait for a PR, pipeline run or release to reach a terminal state
    ///
    /// Takes the starting cursor first, then checks the resource's current
    /// state, so an event between the two is still observed. Events only wake
    /// the wait; the final decision always comes from re-reading the resource.
    /// Exit codes: 0 target reached successfully (PR merged, run success,
    /// release published); 1 target ended unsuccessfully or timed out;
    /// 2 usage; 4 authentication/permission revoked; 8 resource not found;
    /// 130 interrupted by Ctrl-C. `--json` emits one structured result object.
    #[command(group(clap::ArgGroup::new("wait_target").required(true).multiple(false).args(["pr", "run", "release"])))]
    Wait {
        /// Pull request number to wait for
        #[arg(long, value_name = "NUMBER", value_parser = clap::value_parser!(i64).range(1..))]
        pr: Option<i64>,
        /// Pipeline run id to wait for (alias: --pipeline)
        #[arg(long, alias = "pipeline", value_name = "ID", value_parser = clap::value_parser!(i64).range(1..))]
        run: Option<i64>,
        /// Release tag to wait for
        #[arg(long, value_name = "TAG")]
        release: Option<String>,
        /// Event name to subscribe to; repeat for several (default: the
        /// resource's terminal event types)
        #[arg(long = "type", alias = "kind", value_name = "EVENT")]
        types: Vec<String>,
        /// Maximum wait in seconds
        #[arg(long, default_value_t = 300, value_parser = clap::value_parser!(u64).range(1..))]
        timeout: u64,
    },
}

#[derive(Debug, Subcommand)]
pub enum EventSubscriptionCommand {
    /// Save a subscription starting at the current cursor of each repository
    Create {
        name: String,
        /// Repository OWNER/NAME on the selected host; repeat for multiple repositories
        #[arg(long = "repository", required = true)]
        repositories: Vec<String>,
        /// Event name to include; repeat to select multiple kinds
        #[arg(long = "kind")]
        kinds: Vec<String>,
        /// Only events for this PR number in each selected repository
        #[arg(long, conflicts_with = "run", value_parser = clap::value_parser!(i64).range(1..))]
        pr: Option<i64>,
        /// Only events for this pipeline id
        #[arg(long, conflicts_with = "pr", value_parser = clap::value_parser!(i64).range(1..))]
        run: Option<i64>,
    },
    /// List locally saved subscriptions
    List,
    /// Show a saved subscription and its cursors
    View { name: String },
    /// Delete a saved subscription
    Delete { name: String },
    /// Poll and resume a saved subscription
    Run {
        name: String,
        /// Delay between polling rounds in seconds
        #[arg(long, default_value_t = 2)]
        interval: u64,
        /// Stop after emitting this many events
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        max_events: Option<u64>,
    },
}

#[derive(Debug, Subcommand)]
pub enum AgentCommand {
    /// List your agents
    List,
    /// Create an agent
    Create {
        /// Short name (the account becomes `<you>-agent-<name>`)
        name: String,
        /// What the agent is for (at most 500 characters)
        #[arg(long)]
        description: Option<String>,
    },
    /// Show one agent
    View {
        /// The agent's full username
        username: String,
    },
    /// Change an agent's description or switch it on or off
    ///
    /// A deactivated agent's tokens are refused and the sessions already
    /// started from them stop working; `--activate` reverses it. An empty
    /// `--description ""` clears the description.
    #[command(group(clap::ArgGroup::new("change").required(true).multiple(true).args(["description", "activate", "deactivate"])))]
    Edit {
        username: String,
        #[arg(long)]
        description: Option<String>,
        /// Reactivate the agent
        #[arg(long, conflicts_with = "deactivate")]
        activate: bool,
        /// Deactivate the agent
        #[arg(long)]
        deactivate: bool,
    },
    /// Manage an agent's tokens
    Token {
        #[command(subcommand)]
        command: AgentTokenCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum AgentTokenCommand {
    /// List an agent's tokens (metadata only, never the secrets)
    List { username: String },
    /// Issue a token and save the secret to a new private file
    ///
    /// The server shows the secret once. It is written to `--token-file`
    /// (created with mode 600; an existing file is never overwritten) and is
    /// never printed. A token carries repository scopes only and defaults to
    /// `repo:write`; `--allow-repo` and `--allow-ref` limit it further.
    Create {
        username: String,
        /// Token name
        #[arg(long)]
        name: String,
        /// Scopes, space or comma separated (default repo:write)
        #[arg(long)]
        scopes: Option<String>,
        /// Limit the token to this repository (OWNER/NAME); repeatable
        #[arg(long = "allow-repo", value_name = "OWNER/NAME")]
        allow_repo: Vec<String>,
        /// Limit the branches it may write, e.g. `agent/*`; repeatable; needs --allow-repo
        #[arg(long = "allow-ref", value_name = "PATTERN", requires = "allow_repo")]
        allow_ref: Vec<String>,
        /// RFC 3339 expiry time
        #[arg(long, value_name = "TIME")]
        expires_at: Option<String>,
        /// File that receives the secret
        #[arg(long, value_name = "FILE")]
        token_file: String,
    },
    /// Revoke a token
    Revoke {
        username: String,
        /// Token id from `agent token list`
        id: i64,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum DraftCommand {
    /// List the repository's draft namespaces
    List,
    /// Reserve a branch directory for a limited time
    ///
    /// PREFIX is a concrete directory that starts with `agent/`, names an
    /// agent segment you own (your own id or username, or one of your
    /// agents) and ends with `/`, such as `agent/42/`.
    Create {
        prefix: String,
        /// Lifetime, 1 minute to 30 days (`90m`, `7d`)
        #[arg(long, value_parser = parse_ttl)]
        ttl: i64,
        /// How long the branches survive after expiry (server default 1 day)
        #[arg(long, value_parser = parse_grace)]
        grace: Option<i64>,
    },
    /// Push the deadline back
    ///
    /// The server never shortens a namespace and caps the deadline at four
    /// times its original lifetime after creation. An expired namespace that
    /// is not yet cleaned up is reopened.
    Extend {
        /// Namespace id from `draft list`
        id: i64,
        /// Time to add (`2h`, `1d`)
        #[arg(long, value_parser = parse_ttl)]
        by: i64,
    },
    /// Close a namespace now; its branches are deleted after the grace period
    Close {
        id: i64,
        /// Skip the confirmation prompt
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

/// Parse `90`, `90s`, `30m`, `12h` or `7d` into seconds.
fn parse_duration(raw: &str) -> Result<i64, String> {
    let raw = raw.trim();
    let (digits, unit) = match raw.char_indices().last() {
        Some((index, c)) if c.is_ascii_alphabetic() => (&raw[..index], c),
        _ => (raw, 's'),
    };
    let amount: i64 = digits
        .parse()
        .map_err(|_| format!("'{raw}' is not a duration; use 90s, 30m, 12h or 7d"))?;
    let factor = match unit {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        'd' => 86_400,
        other => return Err(format!("unknown duration unit '{other}'; use s, m, h or d")),
    };
    amount
        .checked_mul(factor)
        .filter(|seconds| *seconds >= 0)
        .ok_or_else(|| format!("'{raw}' is out of range"))
}

/// A lifetime the server accepts: 60 seconds to 30 days.
fn parse_ttl(raw: &str) -> Result<i64, String> {
    let seconds = parse_duration(raw)?;
    if !(60..=30 * 86_400).contains(&seconds) {
        return Err("must be between 1 minute and 30 days".into());
    }
    Ok(seconds)
}

fn parse_grace(raw: &str) -> Result<i64, String> {
    parse_duration(raw)
}

#[derive(Debug, Subcommand)]
pub enum NotificationsCommand {
    /// List notifications (default when no subcommand is given)
    List {
        /// Only unread notifications
        #[arg(long)]
        unread: bool,
        /// Stop after N entries (default 30)
        #[arg(long)]
        limit: Option<u64>,
    },
    /// Mark one notification (or all of them) as read
    Read {
        /// Notification id; omit with --all
        id: Option<i64>,
        #[arg(long)]
        all: bool,
    },
    /// Delete one notification
    Delete { id: i64 },
    /// Print the unread count
    Count,
    /// Read or change which notifications you receive
    ///
    /// A missing setting means "on". Settings are per event type and channel
    /// (`in_app` or `email`), globally or for one repository: pass `-R
    /// OWNER/NAME` to scope a change to that repository (the repository is
    /// never inferred from the git remote here, so a global change cannot
    /// become a repository one by accident).
    Prefs {
        #[command(subcommand)]
        command: PrefsCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum PrefsCommand {
    /// Show the effective settings: defaults plus your explicit overrides
    List,
    /// Turn one event type on or off for one channel
    #[command(group(clap::ArgGroup::new("state").required(true).args(["on", "off"])))]
    Set {
        /// Event type, as listed by `notifications prefs list`
        #[arg(long)]
        event: String,
        /// Delivery channel
        #[arg(long, value_parser = ["in_app", "email"])]
        channel: String,
        /// Turn it on (stores an explicit "on", e.g. to undo a global mute for one repository)
        #[arg(long)]
        on: bool,
        /// Turn it off
        #[arg(long)]
        off: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum OrgCommand {
    /// List the organizations you belong to
    List,
    /// Show one organization
    View { name: String },
    /// Create an organization
    Create {
        name: String,
        /// Display name
        #[arg(long)]
        display: Option<String>,
        #[arg(short = 'd', long)]
        description: Option<String>,
        /// Create it as a private organization
        #[arg(long)]
        private: bool,
    },
    /// List an organization's members
    Members { name: String },
    /// Add a member by username
    AddMember {
        name: String,
        username: String,
        /// owner / admin / member (default: member)
        #[arg(long)]
        role: Option<String>,
    },
    /// Remove a member by username
    RemoveMember { name: String, username: String },
    /// Manage organization teams and repository access
    Team {
        #[command(subcommand)]
        command: TeamCommand,
    },
}

#[derive(Debug, clap::Args)]
pub struct TeamTarget {
    /// Organization name
    pub org: String,
    /// Numeric team ID from `ifg org team list`
    #[arg(value_parser = clap::value_parser!(i64).range(1..))]
    pub id: i64,
}

#[derive(Debug, Subcommand)]
pub enum TeamCommand {
    /// List teams in an organization
    List { org: String },
    /// Show a team
    View {
        #[command(flatten)]
        team: TeamTarget,
    },
    /// Create a team
    Create {
        org: String,
        name: String,
        #[arg(long)]
        description: Option<String>,
        #[arg(long, value_parser = ["read", "write", "admin"])]
        permission: Option<String>,
    },
    /// Delete a team (asks for confirmation unless --yes)
    Delete {
        #[command(flatten)]
        team: TeamTarget,
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// List members of a team
    Members {
        #[command(flatten)]
        team: TeamTarget,
    },
    /// Add a team member by username
    AddMember {
        #[command(flatten)]
        team: TeamTarget,
        username: String,
        #[arg(long, value_parser = ["member", "maintainer"])]
        role: Option<String>,
    },
    /// Remove a team member (asks for confirmation unless --yes)
    RemoveMember {
        #[command(flatten)]
        team: TeamTarget,
        username: String,
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Show the repositories a team can access
    Repos {
        #[command(flatten)]
        team: TeamTarget,
    },
    /// Replace a team's repository access (asks for confirmation unless --yes)
    SetRepos {
        #[command(flatten)]
        team: TeamTarget,
        /// Repository ID to include (repeatable)
        #[arg(long = "repo-id", required_unless_present = "all_repos", conflicts_with = "all_repos", value_parser = clap::value_parser!(i64).range(1..))]
        repo_ids: Vec<i64>,
        /// Give the team access to all repositories in the organization
        #[arg(long)]
        all_repos: bool,
        #[arg(short = 'y', long)]
        yes: bool,
    },
}
