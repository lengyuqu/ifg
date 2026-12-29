use std::collections::BTreeMap;

use serde_json::{json, Value};

use super::super::{Batch, Check, Item};
use super::{digest, policy, usage};
use crate::error::AppError;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Selection {
    Docs,
    Cargo(&'static str, &'static str),
}

const CLI: &str = "ifg";
const CLIENT: &str = "ifg-client";

const TESTS: &[(&str, &str)] = &[
    (CLI, "cli"),
    (CLI, "schema"),
    (CLI, "output_errors"),
    (CLI, "collab_batch_cli"),
    (CLI, "collab_batch_workflow"),
    (CLI, "collab_checks"),
    (CLI, "collab_prepare"),
    (CLI, "collab_preflight"),
    (CLI, "collab_context"),
    (CLI, "collab_discovery"),
    (CLI, "search_subcommands"),
    (CLI, "structured_commands"),
    (CLI, "no_input"),
    (CLI, "p2_collab_registry_cli"),
    (CLI, "p1_issue_collab"),
    (CLI, "pr_checks"),
    (CLI, "pr_readiness"),
    (CLI, "p1_ci_events"),
    (CLI, "p2_ci_scopes"),
    (CLI, "p1_pr_review_flow"),
    (CLIENT, "contract"),
    (CLIENT, "collab"),
    (CLIENT, "p2_collab_registry"),
    ("rg-http", "collab_groups_tests"),
    ("rg-http", "collab_contract_tests"),
    ("rg-mcp", "collab_mcp"),
];

impl Selection {
    pub(super) fn for_check(check: &Check) -> Result<Self, AppError> {
        match (check.kind.as_str(), check.expected["selection"].as_str()) {
            ("docs", Some("docs")) => Ok(Self::Docs),
            ("test", Some(text)) => {
                let name = if text == "group-list" {
                    (CLI, "collab_discovery")
                } else {
                    text.split_once(':').ok_or_else(|| {
                        usage("CHECK_SELECTION_UNSUPPORTED: use a fixed selection")
                    })?
                };
                TESTS
                    .iter()
                    .find(|target| **target == name)
                    .map(|(package, target)| Self::Cargo(package, target))
                    .ok_or_else(|| usage("CHECK_SELECTION_UNSUPPORTED: use a fixed selection"))
            }
            _ => Err(usage("CHECK_SELECTION_UNSUPPORTED: use a fixed selection")),
        }
    }

    pub(super) fn label(self) -> String {
        match self {
            Self::Docs => "docs".into(),
            Self::Cargo(package, target) => format!("{package}:{target}"),
        }
    }

    pub(super) fn definition(self) -> String {
        let version = match self {
            Self::Docs => "docs-1/git-diff-check/markdown-local-links",
            Self::Cargo(_, _) => {
                "cargo-1/test-offline-locked/fixed-package-and-target/libtest-pretty"
            }
        };
        digest(format!("ifg.collab.check-definition/1/{version}/{}", self.label()).as_bytes())
    }
}

pub(super) fn is_docs(path: &str) -> bool {
    path.rsplit_once('.')
        .is_some_and(|(_, extension)| matches!(extension, "md" | "markdown"))
}

pub(super) fn applies(selection: Selection, batch: &Batch, item: &Item, paths: &[String]) -> bool {
    if selection != Selection::Docs {
        return true;
    }
    let relevant = item_paths(batch, item, paths);
    !relevant.is_empty() && relevant.iter().all(|path| is_docs(path))
}

fn in_scope(item: &Item, path: &str) -> bool {
    item.paths.iter().any(|scope| {
        let scope = scope.trim_end_matches('/');
        path == scope
            || path
                .strip_prefix(scope)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

fn peers<'a>(batch: &'a Batch, item: &'a Item) -> impl Iterator<Item = &'a Item> {
    batch.items.iter().filter(move |peer| {
        peer.repo == item.repo
            && peer.branch == item.branch
            && peer.disposition.as_deref().unwrap_or("active") == "active"
    })
}

pub(super) fn item_paths<'a>(batch: &Batch, item: &Item, paths: &'a [String]) -> Vec<&'a str> {
    paths
        .iter()
        .filter(|path| in_scope(item, path) || !peers(batch, item).any(|peer| in_scope(peer, path)))
        .map(String::as_str)
        .collect()
}

fn classify(path: &str) -> (&'static str, &'static [&'static str]) {
    if is_docs(path) {
        return ("markdown", &["docs"]);
    }
    if path.starts_with("crates/ifg-client/") || path.starts_with("docs/openapi/") {
        return (
            "client_contract",
            &["ifg-client:contract", "relevant-isolated-e2e"],
        );
    }
    if let Some(target) = path
        .strip_prefix("crates/ifg/tests/")
        .and_then(|path| path.strip_suffix(".rs"))
    {
        if let Some((_, name)) = TESTS
            .iter()
            .find(|(package, name)| *package == CLI && *name == target)
        {
            return ("test_target", std::slice::from_ref(name));
        }
    }
    if path.starts_with("crates/ifg/src/batch/")
        || path == "crates/ifg/src/cmd/collab.rs"
        || path.starts_with("crates/ifg/src/cmd/collab_")
    {
        return (
            "collaboration",
            &[
                "ifg:collab_batch_cli",
                "ifg:collab_batch_workflow",
                "ifg:collab_checks",
            ],
        );
    }
    if path.starts_with("crates/ifg/src/cmd/search") {
        return ("search_command", &["ifg:search_subcommands"]);
    }
    if path.starts_with("crates/ifg/src/cmd/context") {
        return ("context_command", &["ifg:collab_context"]);
    }
    if matches!(
        path,
        "crates/ifg/src/cli.rs"
            | "crates/ifg/src/main.rs"
            | "crates/ifg/src/cmd/mod.rs"
            | "crates/ifg/src/cmd/schema.rs"
            | "crates/ifg/src/error.rs"
            | "crates/ifg/src/output.rs"
    ) || path.starts_with("man/")
    {
        return (
            "shared_entry",
            &[
                "ifg:cli",
                "ifg:schema",
                "ifg:output_errors",
                "generated-man",
            ],
        );
    }
    if path.starts_with("crates/rg-") {
        return (
            "server_scope",
            &["server-focused-tests", "relevant-isolated-e2e"],
        );
    }
    ("unmapped", &[])
}

pub(super) fn report(batch: &Batch, item: &Item, paths: &[String]) -> Value {
    let mut suggestions: BTreeMap<String, BTreeMap<&str, Vec<&str>>> = BTreeMap::new();
    let mut unknown = Vec::new();
    let mut shared = Vec::new();
    for path in paths {
        let owners = peers(batch, item)
            .filter(|peer| in_scope(peer, path))
            .map(|peer| peer.id.as_str())
            .collect::<Vec<_>>();
        if owners.len() != 1 && peers(batch, item).count() > 1 {
            let affected = if owners.is_empty() {
                peers(batch, item).map(|peer| peer.id.as_str()).collect()
            } else {
                owners
            };
            shared.push(json!({"path": path, "affected_items": affected}));
        }
        let (rule, targets) = classify(path);
        if targets.is_empty() {
            unknown.push(path);
        }
        for target in targets {
            let selection = if rule == "test_target" {
                format!("ifg:{target}")
            } else {
                (*target).to_owned()
            };
            suggestions
                .entry(selection)
                .or_default()
                .entry(rule)
                .or_default()
                .push(path);
        }
    }
    let declared: Vec<_> = item
        .required_checks
        .iter()
        .map(|id| {
            let check = policy(batch, id).expect("validated check");
            let runnable = Selection::for_check(check)
                .is_ok_and(|selection| applies(selection, batch, item, paths));
            json!({"check_id": id, "selection": check.expected["selection"], "runnable": runnable})
        })
        .collect();
    json!({
        "suggestions": suggestions.into_iter().map(|(selection, rules)| {
            json!({"selection": selection, "rules": rules})
        }).collect::<Vec<_>>(),
        "declared_checks": declared,
        "shared_paths": shared,
        "uncovered_paths": unknown,
        "reasons": if unknown.is_empty() {vec![]} else {vec!["IMPACT_REVIEW_REQUIRED"]},
    })
}
