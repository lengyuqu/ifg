//! `ifg schema`: the command tree as one JSON document, for AI agents.
//!
//! Names, about text, arguments and help come from the clap definition at run
//! time, so they cannot drift from `--help`. Two facts live elsewhere:
//! `--json` support is read from `cmd::STRUCTURED_OUTPUT`, the table that
//! `validate_output` enforces, and the side effect of a leaf command is read
//! from `WRITE` and `DESTRUCTIVE` below (any leaf not listed is `read`).
//! Nothing here reads config, tokens or the network.

use clap::{Arg, ArgAction, Command as ClapCommand, CommandFactory};
use serde_json::{json, Value};

use crate::cli::Cli;
use crate::cmd::{accepts_idempotency_key, structured_output_supported};
use crate::error::{AppError, EXIT_AUTH, EXIT_GENERAL, EXIT_NOT_FOUND, EXIT_USAGE};

/// Shape version of the document (`schema_version`). Fields may be added
/// within a version; removing or retyping one requires a new version.
pub const SCHEMA_VERSION: u32 = 1;

/// Leaf commands that change server or local state, by clap path. Every leaf
/// not listed here or in `DESTRUCTIVE` is `read`. `api` is listed because its
/// `--method` can write, and `pr checkout` / `repo clone` / `release download`
/// because they write local files or branches.
const WRITE: &[&str] = &[
    "events subscription create",
    "events subscription run",
    "api",
    "context index",
    "auth login",
    "auth refresh",
    "auth grant request",
    "auth grant narrow",
    "auth switch",
    "auth setup-git",
    "config set",
    "alias import",
    "alias set",
    "alias delete",
    "extension install",
    "extension upgrade",
    "extension create",
    // `exec` runs a third-party program the user installed, so it is not a
    // read: what it does to local or remote state is up to that program.
    "extension exec",
    "skill install",
    "skill update",
    "skill publish",
    "repo set-default",
    "repo sync",
    "auth logout",
    "auth git-credential",
    "repo create",
    "repo edit",
    "repo clone",
    "repo read-file",
    "repo fork",
    "repo rename",
    "repo archive",
    "repo unarchive",
    "repo template set",
    "repo import start",
    "repo import retry",
    "repo deploy-key add",
    "repo star",
    "repo unstar",
    "repo watch",
    "repo unwatch",
    "repo transfer",
    "repo mirror set",
    "repo mirror sync",
    "repo push-mirror set",
    "repo push-mirror sync",
    "repo autolink add",
    "repo autolink edit",
    "branch create",
    "branch rename",
    "tag create",
    "ruleset create",
    "ruleset edit",
    "ssh-key add",
    "webhook create",
    "webhook edit",
    "repo collaborators add",
    "repo collaborators set",
    "repo collaborators remove",
    "issue create",
    "issue comment",
    "issue close",
    "issue reopen",
    "issue edit",
    "issue restore",
    "issue pin",
    "issue unpin",
    "issue lock",
    "issue unlock",
    "issue transfer",
    "issue develop",
    "issue relation set-parent",
    "issue relation add-dependency",
    "issue artifact create",
    "issue artifact edit",
    "issue artifact download",
    "issue artifact restore",
    "issue attachment upload",
    "issue attachment resume",
    "issue attachment download",
    "pr create",
    "pr edit",
    "pr close",
    "pr reopen",
    "pr lock",
    "pr unlock",
    "pr comment",
    "pr review",
    "pr ready",
    "pr dismiss-review",
    "pr merge",
    "pr update-branch",
    "pr checkout",
    "pr reviewers add",
    "pr reviewers remove",
    "pr resolve",
    "pr queue add",
    "pr queue remove",
    "pr revert",
    "pr suggestion apply",
    "pr attachment upload",
    "pr attachment resume",
    "pr attachment download",
    "commit create",
    "commit apply-patch",
    "commit cherry-pick",
    "commit revert",
    "ci run",
    "run cancel",
    "run rerun",
    "run download",
    "ci cancel",
    "ci environment create",
    "ci environment update",
    "ci retention set",
    "ci retry",
    "ci play",
    "ci approve",
    "ci download",
    "secret set",
    "secret import",
    "variable set",
    "workflow run",
    "workflow enable",
    "workflow disable",
    "release create",
    "release edit",
    "release upload",
    "release download",
    "release attest",
    "release bind-provenance",
    "label create",
    "label edit",
    "label clone",
    "milestone create",
    "milestone edit",
    "board create",
    "board edit",
    "board column create",
    "board column edit",
    "board card add",
    "board card edit",
    "board card move",
    "board card reorder",
    "project create",
    "project edit",
    "project column create",
    "project column edit",
    "project card add",
    "project card edit",
    "project card move",
    "project card reorder",
    "projects create",
    "projects edit",
    "projects close",
    "projects reopen",
    "projects role set",
    "projects field create",
    "projects field edit",
    "projects iteration create",
    "projects iteration edit",
    "projects item plan",
    "projects draft create",
    "projects draft edit",
    "projects draft archive",
    "projects draft restore",
    "projects draft convert",
    "projects copy",
    "projects item add",
    "projects item edit",
    "projects item archive",
    "projects item restore",
    "wiki create",
    "wiki edit",
    "org create",
    "org add-member",
    "org remove-member",
    "org team create",
    "org team add-member",
    "notifications read",
    "notifications prefs set",
    "agent create",
    "agent edit",
    "agent token create",
    "draft create",
    "draft extend",
    "collab session start",
    "collab session heartbeat",
    "collab session end",
    "collab batch dispatch",
    "collab batch init",
    "collab batch prepare",
    "collab task create",
    "collab task update",
    "collab task claim",
    "collab task reassign",
    "collab question ask",
    "collab question answer",
    "collab question cancel",
    "collab message send",
    "collab message read",
    "collab handoff create",
    "collab handoff accept",
    "collab handoff cancel",
    "collab work-package create",
    "collab dependency add",
    "collab dependency remove",
    "collab decision create",
    "collab condition set",
    "collab condition confirm",
    "collab usage report",
    "collab template create",
    "collab template publish",
    "collab template create-task",
    "collab batch resources collect",
    "collab batch resources register",
    "collab batch runs collect",
    "collab batch runs import",
    "collab batch check",
    "collab batch submit",
    "collab batch review",
    "collab batch integration",
    "collab group create",
    "collab group add-link",
    "collab group remove-link",
    "collab health baseline",
    "mcp registry publish",
];

/// Leaf commands that delete data.
const DESTRUCTIVE: &[&str] = &[
    "issue artifact delete",
    "auth grant revoke",
    "events subscription delete",
    "issue relation clear-parent",
    "issue relation remove-dependency",
    "repo delete",
    "repo deploy-key delete",
    "ruleset delete",
    "extension remove",
    "skill remove",
    "branch delete",
    "tag delete",
    "repo mirror delete",
    "repo push-mirror delete",
    "repo autolink delete",
    "ssh-key delete",
    "webhook delete",
    "org team delete",
    "org team remove-member",
    "org team set-repos",
    "release delete",
    "release delete-asset",
    "issue attachment delete",
    "issue delete",
    "pr attachment delete",
    "label delete",
    "milestone delete",
    "wiki delete",
    "notifications delete",
    "agent token revoke",
    "draft close",
    "run delete",
    "ci delete",
    "ci artifact delete",
    "ci environment delete",
    "ci retention cleanup",
    "secret delete",
    "variable delete",
    "cache delete",
    "board delete",
    "board column delete",
    "board card delete",
    "project delete",
    "project column delete",
    "project card delete",
    "projects item remove",
    "projects role remove",
    "projects field remove",
    "projects iteration remove",
];

/// Print the document for `command_path` (empty: every command) to stdout.
pub(crate) fn run(command_path: &[String]) -> Result<(), AppError> {
    let mut root = Cli::command();
    // Built, so every argument has its resolved action and num_args.
    root.build();
    let document = document(&root, command_path)?;
    crate::output::print_json(&document);
    Ok(())
}

fn document(root: &ClapCommand, command_path: &[String]) -> Result<Value, AppError> {
    let globals = global_ids(root);
    let commands: Vec<Value> = if command_path.is_empty() {
        visible_subcommands(root)
            .map(|cmd| node(cmd, vec![cmd.get_name()], &globals))
            .collect()
    } else {
        let (cmd, path) = find(root, command_path)?;
        vec![node(cmd, path, &globals)]
    };
    let global_args: Vec<Value> = root
        .get_arguments()
        .filter(|arg| arg.is_global_set() && !is_builtin(arg))
        .map(arg_json)
        .collect();
    Ok(json!({
        "schema_version": SCHEMA_VERSION,
        "ifg_version": env!("CARGO_PKG_VERSION"),
        "commands": commands,
        "global_args": global_args,
        "exit_codes": exit_codes(),
    }))
}

/// One command and, recursively, its subcommands. `json_supported`, `effect`
/// and `accepts_idempotency_key` are only meaningful for leaves, so groups
/// carry `null`.
fn node<'a>(cmd: &'a ClapCommand, path: Vec<&'a str>, globals: &[&str]) -> Value {
    let children: Vec<&'a ClapCommand> = visible_subcommands(cmd).collect();
    let leaf = children.is_empty();
    let structured = structured_output_supported(&path);
    let watch = path.as_slice() == ["events", "watch"]
        || path.as_slice() == ["events", "subscription", "run"];
    let collaboration_read = matches!(
        path.as_slice(),
        ["collab", "task", "context" | "overlaps"]
            | ["collab", "group", "list"]
            | ["collab", "batch", _, ..]
    );
    let single_report =
        collaboration_read || matches!(path.as_slice(), ["collab", "resume" | "verify"]);
    let json_supported = leaf.then_some(structured && !watch);
    let fields_supported = leaf.then_some(structured && !single_report);
    let jq_supported = leaf.then_some(structured && !watch && !single_report);
    let jsonl_supported = leaf.then_some(structured && !single_report);
    let effect = leaf.then(|| effect_of(&path));
    let accepts_key = leaf.then(|| accepts_idempotency_key(&path));
    let subcommands: Vec<Value> = children
        .into_iter()
        .map(|child| {
            let mut child_path = path.clone();
            child_path.push(child.get_name());
            node(child, child_path, globals)
        })
        .collect();
    // Root globals are listed once in `global_args`; clap repeats them on
    // every subcommand after `build`, so they are dropped here.
    let args: Vec<Value> = cmd
        .get_arguments()
        .filter(|arg| {
            !is_builtin(arg)
                && !(arg.is_global_set() && globals.contains(&arg.get_id().as_str()))
                && !(collaboration_read && arg.get_id() == "session_file")
        })
        .map(arg_json)
        .collect();
    json!({
        "path": path,
        "about": cmd.get_about().map(ToString::to_string),
        "args": args,
        "subcommands": subcommands,
        "json_supported": json_supported,
        "fields_supported": fields_supported,
        "jq_supported": jq_supported,
        "jsonl_supported": jsonl_supported,
        "effect": effect,
        "accepts_idempotency_key": accepts_key,
    })
}

fn arg_json(arg: &Arg) -> Value {
    let action = arg.get_action();
    let takes_value = action.takes_values();
    let multiple = matches!(action, ArgAction::Append)
        || arg
            .get_num_args()
            .is_some_and(|range| range.max_values() > 1);
    let possible_values: Vec<String> = if takes_value {
        arg.get_possible_values()
            .into_iter()
            .filter(|value| !value.is_hide_set())
            .map(|value| value.get_name().to_string())
            .collect()
    } else {
        Vec::new()
    };
    let mut value = json!({
        "name": arg.get_id().as_str(),
        "long": arg.get_long().map(|long| format!("--{long}")),
        "short": arg.get_short().map(|short| format!("-{short}")),
        "positional": arg.is_positional(),
        "required": arg.is_required_set(),
        "takes_value": takes_value,
        "multiple": multiple,
        "possible_values": (!possible_values.is_empty()).then_some(possible_values),
        "help": arg.get_help().map(ToString::to_string),
    });
    let aliases: Vec<String> = arg
        .get_visible_aliases()
        .into_iter()
        .flatten()
        .map(|alias| format!("--{alias}"))
        .chain(
            arg.get_visible_short_aliases()
                .into_iter()
                .flatten()
                .map(|alias| format!("-{alias}")),
        )
        .collect();
    if !aliases.is_empty() {
        value["aliases"] = json!(aliases);
    }
    value
}

fn exit_codes() -> Value {
    let meanings = [
        (0, "success"),
        (
            EXIT_GENERAL,
            "general failure: server or network error, I/O, or bad local config",
        ),
        (
            EXIT_USAGE,
            "usage error: bad arguments or flags, nothing ran",
        ),
        (
            EXIT_AUTH,
            "authentication needed or refused (no token, 401 or 403)",
        ),
        (
            EXIT_NOT_FOUND,
            "the requested object does not exist or PR checks are pending",
        ),
    ];
    Value::Object(
        meanings
            .into_iter()
            .map(|(code, meaning)| (code.to_string(), Value::from(meaning)))
            .collect(),
    )
}

pub(super) fn effect_of(path: &[&str]) -> &'static str {
    let name = path.join(" ");
    if DESTRUCTIVE.contains(&name.as_str()) {
        "destructive"
    } else if WRITE.contains(&name.as_str()) {
        "write"
    } else {
        "read"
    }
}

/// Subcommands that the schema lists. clap's implicit `help` is not a command.
fn visible_subcommands(cmd: &ClapCommand) -> impl Iterator<Item = &ClapCommand> {
    cmd.get_subcommands().filter(|sub| sub.get_name() != "help")
}

/// Names of the root's global arguments, as clap propagates them.
fn global_ids(root: &ClapCommand) -> Vec<&str> {
    root.get_arguments()
        .filter(|arg| arg.is_global_set() && !is_builtin(arg))
        .map(|arg| arg.get_id().as_str())
        .collect()
}

/// clap's own `-h/--help` and `-V/--version` are not part of the schema.
fn is_builtin(arg: &Arg) -> bool {
    // A value-taking option or positional can also be named "version".
    matches!(
        arg.get_action(),
        ArgAction::Help | ArgAction::HelpShort | ArgAction::HelpLong | ArgAction::Version
    )
}

/// Resolve a user-given path against the clap tree, returning the command
/// and its canonical path. Any unknown segment is a usage error.
fn find<'a>(
    root: &'a ClapCommand,
    command_path: &[String],
) -> Result<(&'a ClapCommand, Vec<&'a str>), AppError> {
    let mut current = root;
    let mut path = Vec::with_capacity(command_path.len());
    for name in command_path {
        let next = visible_subcommands(current).find(|cmd| cmd.get_name() == name.as_str());
        let Some(next) = next else {
            return Err(AppError::Usage(format!(
                "no command `{}`; run `ifg schema` to list every command",
                command_path.join(" ")
            )));
        };
        current = next;
        path.push(next.get_name());
    }
    Ok((current, path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::{IDEMPOTENT_WRITES, STRUCTURED_OUTPUT};
    use std::collections::BTreeSet;

    fn tree() -> ClapCommand {
        crate::on_cli_stack(|| {
            let mut root = Cli::command();
            root.build();
            root
        })
    }

    /// Leaf paths read straight from the clap tree, independent of the
    /// document builder.
    fn clap_leaves(cmd: &ClapCommand, path: &str, out: &mut BTreeSet<String>) {
        let children: Vec<&ClapCommand> = visible_subcommands(cmd).collect();
        if children.is_empty() {
            if !path.is_empty() {
                out.insert(path.to_string());
            }
            return;
        }
        for child in children {
            let next = if path.is_empty() {
                child.get_name().to_string()
            } else {
                format!("{path} {}", child.get_name())
            };
            clap_leaves(child, &next, out);
        }
    }

    /// Leaf paths in the document, checking each leaf's fields on the way.
    fn document_leaves(node: &Value, out: &mut BTreeSet<String>) {
        let children = node["subcommands"].as_array().expect("subcommands");
        if children.is_empty() {
            let path: Vec<&str> = node["path"]
                .as_array()
                .expect("path")
                .iter()
                .map(|segment| segment.as_str().expect("segment"))
                .collect();
            assert!(node["json_supported"].is_boolean(), "{path:?}");
            assert!(node["fields_supported"].is_boolean(), "{path:?}");
            assert!(node["jq_supported"].is_boolean(), "{path:?}");
            assert!(node["jsonl_supported"].is_boolean(), "{path:?}");
            assert!(node["accepts_idempotency_key"].is_boolean(), "{path:?}");
            assert!(
                matches!(
                    node["effect"].as_str(),
                    Some("read" | "write" | "destructive")
                ),
                "{path:?}"
            );
            out.insert(path.join(" "));
        } else {
            assert!(node["json_supported"].is_null(), "{node}");
            assert!(node["fields_supported"].is_null(), "{node}");
            assert!(node["jq_supported"].is_null(), "{node}");
            assert!(node["jsonl_supported"].is_null(), "{node}");
            assert!(node["effect"].is_null(), "{node}");
            assert!(node["accepts_idempotency_key"].is_null(), "{node}");
        }
        for child in children {
            document_leaves(child, out);
        }
    }

    #[test]
    fn every_leaf_command_is_in_the_schema() {
        let root = tree();
        let mut expected = BTreeSet::new();
        clap_leaves(&root, "", &mut expected);
        let doc = document(&root, &[]).unwrap();
        let mut actual = BTreeSet::new();
        for node in doc["commands"].as_array().unwrap() {
            document_leaves(node, &mut actual);
        }
        assert!(expected.len() > 50, "the clap tree looks truncated");
        assert_eq!(actual, expected);
    }

    #[test]
    fn effect_table_names_only_existing_leaf_commands() {
        let root = tree();
        let mut leaves = BTreeSet::new();
        clap_leaves(&root, "", &mut leaves);
        for name in WRITE.iter().chain(DESTRUCTIVE) {
            assert!(
                leaves.contains(*name),
                "effect table names `{name}`, which is not a leaf command"
            );
        }
        let unique: BTreeSet<&str> = WRITE.iter().chain(DESTRUCTIVE).copied().collect();
        assert_eq!(
            unique.len(),
            WRITE.len() + DESTRUCTIVE.len(),
            "listed twice"
        );
    }

    #[test]
    fn idempotency_table_names_existing_single_write_commands() {
        let root = tree();
        let mut leaves = BTreeSet::new();
        clap_leaves(&root, "", &mut leaves);
        for name in IDEMPOTENT_WRITES {
            assert!(
                leaves.contains(*name),
                "idempotency table names `{name}`, which is not a leaf command"
            );
            assert!(
                WRITE.contains(name) || DESTRUCTIVE.contains(name),
                "idempotency table names `{name}`, which is not a write"
            );
        }
        let unique: BTreeSet<&str> = IDEMPOTENT_WRITES.iter().copied().collect();
        assert_eq!(unique.len(), IDEMPOTENT_WRITES.len(), "listed twice");
        // Multi-request commands and routes the server does not list stay out.
        assert!(!accepts_idempotency_key(&["release", "create"]));
        assert!(!accepts_idempotency_key(&["release", "upload"]));
        assert!(!accepts_idempotency_key(&["repo", "edit"]));
        assert!(!accepts_idempotency_key(&["ci", "run"]));
        assert!(!accepts_idempotency_key(&["issue", "list"]));
        assert!(accepts_idempotency_key(&["pr", "merge"]));
    }

    #[test]
    fn structured_output_table_names_existing_commands() {
        let root = tree();
        let mut leaves = BTreeSet::new();
        clap_leaves(&root, "", &mut leaves);
        for entry in STRUCTURED_OUTPUT {
            let under = format!("{entry} ");
            assert!(
                leaves
                    .iter()
                    .any(|leaf| leaf == entry || leaf.starts_with(&under)),
                "structured-output table names `{entry}`, which matches no command"
            );
        }
    }

    #[test]
    fn json_support_follows_the_shared_table() {
        assert!(structured_output_supported(&["pr", "view"]));
        assert!(structured_output_supported(&["collab", "session", "start"]));
        assert!(structured_output_supported(&["notifications"]));
        assert!(!structured_output_supported(&["pr", "checkout"]));
        assert!(!structured_output_supported(&["version"]));
        assert!(!structured_output_supported(&["pr"]));
    }

    /// The exact `commands` value for `ifg schema pr merge`. A change here is
    /// a change to the 1.x document, so update it deliberately.
    fn snapshot_pr_merge() -> Value {
        let flag = |long: &str, name: &str, help: Option<&str>| {
            json!({
                "name": name,
                "long": long,
                "short": null,
                "positional": false,
                "required": false,
                "takes_value": false,
                "multiple": false,
                "possible_values": null,
                "help": help,
            })
        };
        let value_flag = |long: &str, name: &str, short: &str, help: &str| {
            let mut arg = flag(long, name, Some(help));
            arg["short"] = json!(short);
            arg["takes_value"] = json!(true);
            arg
        };
        // A value-taking flag: `flag` builds boolean switches only.
        let mut expected_head = flag(
            "--expected-head",
            "expected_head",
            Some("Merge only if the head branch still points at this commit: the full 40-character SHA you reviewed (case-insensitive). The server refuses the merge with REF_ADVANCED when the head has moved; re-read the PR with `ifg pr checks` and retry with the current SHA. With --auto the auto-merge is bound to this commit: a later push cancels it instead of merging the new commit"),
        );
        expected_head["takes_value"] = json!(true);
        expected_head["aliases"] = json!(["--match-head-commit"]);
        let mut delete_branch = flag(
            "--delete-branch",
            "delete_branch",
            Some("Delete the merged source branch if unchanged (same repository only)"),
        );
        delete_branch["short"] = json!("-d");
        json!([{
            "path": ["pr", "merge"],
            "about": "Merge a pull request",
            "args": [
                {
                    "name": "target",
                    "long": null,
                    "short": null,
                    "positional": true,
                    "required": false,
                    "takes_value": true,
                    "multiple": false,
                    "possible_values": null,
                    "help": "PR number, URL or branch",
                },
                flag("--merge", "merge", None),
                flag("--squash", "squash", None),
                flag("--rebase", "rebase", None),
                flag("--auto", "auto", Some("Enable auto-merge instead of merging now. With --expected-head the auto-merge is bound to that commit: a later push cancels it instead of merging the new commit")),
                flag("--disable-auto", "disable_auto", Some("Turn auto-merge off instead of merging")),
                delete_branch,
                expected_head,
                value_flag("--subject", "subject", "-t", "Subject for an immediate merge or squash commit"),
                value_flag("--body", "body", "-b", "Body for an immediate merge or squash commit"),
                value_flag("--body-file", "body_file", "-F", "Read the merge commit body from FILE (`-` reads stdin)"),
            ],
            "subcommands": [],
            "json_supported": true,
            "fields_supported": true,
            "jq_supported": true,
            "jsonl_supported": true,
            "effect": "write",
            "accepts_idempotency_key": true,
        }])
    }

    #[test]
    fn pr_merge_subtree_snapshot() {
        let root = tree();
        let doc = document(&root, &["pr".into(), "merge".into()]).unwrap();
        assert_eq!(doc["commands"], snapshot_pr_merge());
    }

    #[test]
    fn unknown_path_is_a_usage_error() {
        let root = tree();
        let error = document(&root, &["pr".into(), "nope".into()]).unwrap_err();
        assert_eq!(error.exit_code(), EXIT_USAGE);
    }
}
