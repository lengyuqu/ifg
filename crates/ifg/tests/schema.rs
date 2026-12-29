//! `ifg schema` runs as a plain local command: no config, no token, no
//! network, and it creates nothing on disk.

use assert_cmd::Command;
use serde_json::Value;
use tempfile::TempDir;

/// An `ifg` with an empty config home, no token and an unreachable server.
/// Running from an empty directory keeps git remote inference out of it.
fn bare_ifg(home: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("ifg").unwrap();
    cmd.current_dir(home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env("HOME", home.path())
        .env("IRONFORGE_URL", "http://127.0.0.1:9")
        .env_remove("IRONFORGE_PAT")
        .env_remove("IRONFORGE_TOKEN")
        .env_remove("IRONFORGE_HOST");
    cmd
}

fn stdout_json(output: &std::process::Output) -> Value {
    serde_json::from_slice(&output.stdout).expect("stdout is one JSON document")
}

#[test]
fn schema_needs_no_config_token_or_network() {
    let home = TempDir::new().unwrap();
    let assert = bare_ifg(&home).arg("schema").assert().success();
    let output = assert.get_output().clone();
    assert!(output.stderr.is_empty(), "stderr: {:?}", output.stderr);

    let doc = stdout_json(&output);
    assert_eq!(doc["schema_version"], 1);
    assert_eq!(doc["ifg_version"], env!("CARGO_PKG_VERSION"));
    assert!(doc["commands"].as_array().unwrap().len() > 10);

    // Nothing was written under the config home.
    let entries: Vec<_> = std::fs::read_dir(home.path()).unwrap().collect();
    assert!(entries.is_empty(), "schema created files: {entries:?}");
}

#[test]
fn schema_with_a_path_prints_only_that_subtree() {
    let home = TempDir::new().unwrap();
    let output = bare_ifg(&home)
        .args(["schema", "pr", "merge"])
        .assert()
        .success()
        .get_output()
        .clone();
    let doc = stdout_json(&output);
    let commands = doc["commands"].as_array().unwrap();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0]["path"], serde_json::json!(["pr", "merge"]));
    assert_eq!(commands[0]["effect"], "write");
    assert_eq!(commands[0]["json_supported"], true);
}

#[test]
fn schema_unknown_path_is_a_usage_error() {
    let home = TempDir::new().unwrap();
    let result = bare_ifg(&home)
        .args(["schema", "pr", "nosuch"])
        .assert()
        .code(2);
    let stderr = String::from_utf8_lossy(&result.get_output().stderr).into_owned();
    assert!(stderr.contains("no command `pr nosuch`"), "{stderr}");
}

#[test]
fn ci_resource_commands_report_effects_and_structured_output() {
    let home = TempDir::new().unwrap();
    for (path, effect, json_ok) in [
        (vec!["ci", "artifacts"], "read", true),
        (vec!["ci", "download"], "write", true),
        (vec!["ci", "artifact", "delete"], "destructive", true),
        (vec!["secret", "list"], "read", true),
        (vec!["secret", "set"], "write", true),
        (vec!["secret", "delete"], "destructive", true),
        (vec!["variable", "get"], "read", true),
        (vec!["variable", "set"], "write", true),
        (vec!["variable", "delete"], "destructive", true),
        (vec!["cache", "list"], "read", true),
        (vec!["cache", "delete"], "destructive", true),
    ] {
        let mut cmd = bare_ifg(&home);
        cmd.arg("schema").args(&path);
        let output = cmd.assert().success().get_output().clone();
        let doc = stdout_json(&output);
        let node = &doc["commands"][0];
        assert_eq!(node["effect"], effect, "{path:?}");
        assert_eq!(node["json_supported"], json_ok, "{path:?}");
        assert_eq!(node["accepts_idempotency_key"], false, "{path:?}");
    }
}

#[test]
fn run_schema_reports_arguments_effects_and_output() {
    let home = TempDir::new().unwrap();
    let output = bare_ifg(&home)
        .args(["schema", "run"])
        .assert()
        .success()
        .get_output()
        .clone();
    let doc = stdout_json(&output);
    let leaves = doc["commands"][0]["subcommands"].as_array().unwrap();
    assert_eq!(leaves.len(), 7);
    for (name, effect, requires_id) in [
        ("list", "read", false),
        ("view", "read", true),
        ("watch", "read", true),
        ("rerun", "write", true),
        ("cancel", "write", true),
        ("delete", "destructive", true),
        ("download", "write", true),
    ] {
        let leaf = leaves.iter().find(|leaf| leaf["path"][1] == name).unwrap();
        assert_eq!(leaf["effect"], effect);
        assert_eq!(leaf["json_supported"], true);
        assert_eq!(leaf["accepts_idempotency_key"], false);
        let args = leaf["args"].as_array().unwrap();
        assert_eq!(
            args.iter()
                .any(|arg| arg["name"] == "id" && arg["required"] == true),
            requires_id
        );
        assert!(!args.iter().any(|arg| arg["long"] == "--verbose"));
    }
    assert_eq!(
        doc["global_args"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|arg| arg["long"] == "--verbose")
            .count(),
        1
    );
}

#[test]
fn schema_keeps_version_values_in_the_full_tree_and_subtrees() {
    let home = TempDir::new().unwrap();
    let full = stdout_json(
        bare_ifg(&home)
            .arg("schema")
            .assert()
            .success()
            .get_output(),
    );
    let globals = full["global_args"].as_array().unwrap();
    assert!(globals
        .iter()
        .all(|a| !matches!(a["name"].as_str(), Some("version" | "help"))));
    for (path, positional, required) in [
        ("auth grant narrow", false, true),
        ("auth grant revoke", false, true),
        ("mcp registry version", true, true),
        ("issue artifact view", false, false),
        ("collab template view", false, false),
        ("skill preview", false, false),
        ("skill install", false, false),
        ("skill update", false, false),
        ("skill publish", false, false),
    ] {
        let parts: Vec<_> = path.split_whitespace().collect();
        let mut commands = &full["commands"];
        let mut node = &Value::Null;
        for segment in &parts {
            node = commands
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["path"].as_array().unwrap().last().unwrap() == *segment)
                .unwrap_or_else(|| panic!("missing command {path}"));
            commands = &node["subcommands"];
        }
        let subtree = stdout_json(
            bare_ifg(&home)
                .arg("schema")
                .args(&parts)
                .assert()
                .success()
                .get_output(),
        );
        assert_eq!(node, &subtree["commands"][0], "{path}");
        let versions: Vec<_> = node["args"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|a| a["name"] == "version")
            .collect();
        assert_eq!(versions.len(), 1, "{path}");
        let arg = versions[0];
        assert_eq!(arg["required"], required, "{path}");
        assert_eq!(arg["positional"], positional, "{path}");
        assert_eq!(arg["takes_value"], true, "{path}");
        assert_eq!(
            arg["long"],
            if positional {
                Value::Null
            } else {
                Value::from("--version")
            },
            "{path}"
        );
    }
}

#[test]
fn project_number_type_and_query_are_discoverable() {
    let home = TempDir::new().unwrap();
    let create = bare_ifg(&home)
        .args(["schema", "projects", "field", "create"])
        .output()
        .unwrap();
    assert!(create.status.success());
    let create: Value = serde_json::from_slice(&create.stdout).unwrap();
    assert!(create.to_string().contains("\"number\""));

    let query = bare_ifg(&home)
        .args(["projects", "item", "list", "--help"])
        .output()
        .unwrap();
    assert!(query.status.success());
    let help = String::from_utf8(query.stdout).unwrap();
    assert!(help.contains("then OR"));
    assert!(help.contains("field:KEY:empty"));
}

#[test]
fn collab_batch_reports_only_allow_single_document_output() {
    let home = TempDir::new().unwrap();
    for command in ["resume", "verify"] {
        let out = bare_ifg(&home)
            .args(["schema", "collab", command])
            .assert()
            .success();
        let schema = stdout_json(out.get_output());
        let leaf = &schema["commands"][0];
        assert_eq!(leaf["effect"], "read");
        assert_eq!(leaf["json_supported"], true);
        for flag in [
            "fields_supported",
            "jq_supported",
            "jsonl_supported",
            "accepts_idempotency_key",
        ] {
            assert_eq!(leaf[flag], false);
        }
        let args = leaf["args"].as_array().unwrap();
        let arg = |long| args.iter().find(|arg| arg["long"] == long).unwrap();
        assert_eq!(arg("--batch")["required"], command == "verify");
        assert_eq!(arg("--item")["multiple"], true);
        assert_eq!(
            arg("--stage")["possible_values"],
            serde_json::json!(["handoff", "combine"])
        );
        assert_eq!(arg("--summary")["takes_value"], false);
        assert_eq!(arg("--offline")["takes_value"], false);
    }
}
