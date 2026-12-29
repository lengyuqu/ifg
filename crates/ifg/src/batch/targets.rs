//! Fixed Cargo integration targets shared by batch preparation and execution.

pub(crate) const CLI: &str = "ifg";
const CLIENT: &str = "ifg-client";

pub(crate) const TESTS: &[(&str, &str)] = &[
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
