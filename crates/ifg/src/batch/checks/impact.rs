use std::collections::BTreeMap;

use serde_json::{json, Value};

use super::super::{Batch, Check, Item};
use super::{digest, policy, usage};
use crate::batch::targets::{CLI, TESTS};
use crate::error::AppError;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(in crate::batch) enum Selection {
    Docs,
    Cargo(&'static str, &'static str),
}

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
            Self::Cargo("ifg", "collab_batch_workflow") => {
                "cargo-2/test-offline-locked/fixed-package-and-target/libtest-pretty/git-file-only"
            }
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
    if matches!(
        path,
        "crates/ifg/tests/batch_p21/audit.rs" | "crates/ifg/tests/batch_p22/bundle.rs"
    ) {
        return ("test_target", &["ifg:collab_batch_cli"]);
    }
    if matches!(
        path,
        "crates/ifg/tests/batch_p12/dispatch.rs" | "crates/ifg/tests/batch_p0/binding.rs"
    ) {
        return ("test_target", &["ifg:collab_prepare"]);
    }
    if is_docs(path) {
        return ("markdown", &["docs"]);
    }
    if matches!(
        path,
        "crates/ifg/tests/batch_p12/resources.rs"
            | "crates/ifg/tests/batch_p0/evidence.rs"
            | "crates/ifg/tests/batch_p21/advice.rs"
            | "crates/ifg/tests/batch_p22/budget.rs"
    ) {
        return ("test_target", &["ifg:collab_checks"]);
    }
    if path.starts_with("crates/ifg-client/")
        || path.starts_with("fixtures/openapi/")
        || path.starts_with("docs/openapi/")
        || path == "scripts/sync-openapi.sh"
    {
        return (
            "client_contract",
            &["ifg-client:contract", "relevant-isolated-e2e"],
        );
    }
    if matches!(
        path,
        "crates/ifg/tests/batch_p12/integration.rs"
            | "crates/ifg/tests/batch_p0/scope.rs"
            | "crates/ifg/tests/batch_p21/compact.rs"
            | "crates/ifg/tests/batch_p22/snapshot.rs"
    ) {
        return ("test_target", &["ifg:collab_preflight"]);
    }
    if let Some(relative) = path.strip_prefix("crates/ifg/src/batch/") {
        match relative.split('/').next() {
            Some("audit" | "audit.rs") => return ("batch_audit", &["ifg:collab_batch_cli"]),
            Some("prepare") => return ("batch_prepare", &["ifg:collab_prepare"]),
            Some("dispatch") => return ("batch_dispatch", &["ifg:collab_prepare"]),
            Some("checks") => return ("batch_checks", &["ifg:collab_checks"]),
            Some("resources" | "runs") => return ("batch_resources", &["ifg:collab_checks"]),
            Some("preflight") => return ("batch_preflight", &["ifg:collab_preflight"]),
            Some("integration" | "scope.rs" | "compact" | "compact.rs") => {
                return ("batch_integration", &["ifg:collab_preflight"])
            }
            Some("snapshot" | "snapshot.rs" | "handoff" | "handoff.rs") => {
                return ("batch_snapshot", &["ifg:collab_preflight"])
            }
            Some("changes.rs") => {
                return (
                    "git_changes",
                    &["ifg:collab_checks", "ifg:collab_preflight"],
                )
            }
            Some("paging.rs") => {
                return (
                    "compact_paging",
                    &["ifg:collab_batch_cli", "ifg:collab_preflight"],
                )
            }
            Some("run_record.rs") => {
                return (
                    "integration_run",
                    &["ifg:collab_checks", "ifg:collab_preflight"],
                )
            }
            Some("targets.rs") => {
                return (
                    "fixed_targets",
                    &["ifg:collab_prepare", "ifg:collab_checks"],
                )
            }
            Some("observe") => {
                return (
                    "batch_observation",
                    &[
                        "ifg:collab_batch_cli",
                        "ifg:collab_batch_workflow",
                        "ifg:collab_discovery",
                        "ifg:collab_prepare",
                        "ifg:collab_checks",
                        "ifg:collab_preflight",
                    ],
                )
            }
            _ => {}
        }
    }
    if path == "crates/ifg/src/cmd/collab/task_context.rs" {
        return ("task_context", &["ifg:collab_context"]);
    }
    if path == "crates/ifg/src/cmd/collab_discovery.rs" {
        return ("discovery", &["ifg:collab_discovery"]);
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

pub(in crate::batch) fn report(batch: &Batch, item: &Item, paths: &[String]) -> Value {
    let mut suggestions: BTreeMap<String, BTreeMap<&str, Vec<&str>>> = BTreeMap::new();
    let mut unknown = Vec::new();
    let mut shared = Vec::new();
    // Use the same item scope as execution and review. Undeclared paths
    // still belong to every active item sharing this branch.
    for path in item_paths(batch, item, paths) {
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
        // An integration test can select itself only if the runner supports it.
        if let Some((package, target)) = path
            .strip_prefix("crates/")
            .and_then(|p| p.strip_suffix(".rs"))
            .and_then(|p| p.split_once("/tests/"))
            .filter(|pair| TESTS.contains(pair))
        {
            suggestions
                .entry(format!("{package}:{target}"))
                .or_default()
                .entry("test_target")
                .or_default()
                .push(path);
            continue;
        }
        let (rule, targets) = classify(path);
        if targets.is_empty() {
            unknown.push(path);
        }
        for target in targets {
            suggestions
                .entry((*target).to_owned())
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

#[cfg(test)]
mod tests {
    use super::classify;

    #[test]
    fn nested_batch_tests_select_the_suite_that_includes_them() {
        for (target, source) in [
            (
                "ifg:collab_batch_cli",
                include_str!("../../../tests/collab_batch_cli.rs"),
            ),
            (
                "ifg:collab_prepare",
                include_str!("../../../tests/collab_prepare.rs"),
            ),
            (
                "ifg:collab_checks",
                include_str!("../../../tests/collab_checks.rs"),
            ),
            (
                "ifg:collab_preflight",
                include_str!("../../../tests/collab_preflight.rs"),
            ),
        ] {
            for file in source
                .lines()
                .filter_map(|line| line.trim().strip_prefix("#[path = \"")?.strip_suffix("\"]"))
                .filter(|file| file.starts_with("batch_"))
            {
                let path = format!("crates/ifg/tests/{file}");
                let (_, suggestions) = classify(&path);
                assert_eq!(suggestions, [target], "{path}");
            }
        }
    }
}
