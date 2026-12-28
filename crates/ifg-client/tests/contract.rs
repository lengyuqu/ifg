//! Contract drift test (design doc §6.1): every path in
//! [`ifg_client::USED_PATHS`] must exist in the configured baseline snapshot
//! (`fixtures/openapi/openapi-*.json`), or be explicitly registered in
//! `fixtures/openapi/uncovered.txt`. A path that becomes covered but stays
//! in `uncovered.txt` also fails, so the lists cannot rot.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use ifg_client::USED_PATHS;
use serde_json::Value;

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/openapi")
        .canonicalize()
        .expect("fixtures/openapi exists")
}

fn baseline_snapshot(dir: &Path) -> PathBuf {
    let manifest = include_str!("../../../Cargo.toml");
    let version = manifest
        .lines()
        .find_map(|line| {
            let (key, value) = line.split_once('=')?;
            (key.trim() == "ironforge_version").then(|| value.trim().trim_matches('"'))
        })
        .expect("workspace metadata must set ironforge_version");
    let snapshot = dir.join(format!("openapi-v{version}.json"));
    assert!(
        snapshot.is_file(),
        "missing baseline snapshot {}; run scripts/sync-openapi.sh <url>",
        snapshot.display()
    );
    snapshot
}

#[test]
fn baseline_selection_ignores_unrelated_newer_names() {
    let dir = tempfile::tempdir().unwrap();
    let actual = baseline_snapshot(&fixtures_dir());
    let baseline = dir.path().join(actual.file_name().unwrap());
    fs::write(&baseline, "{}").unwrap();
    fs::write(dir.path().join("openapi-v999.0.0~experimental.json"), "{}").unwrap();
    assert_eq!(baseline_snapshot(dir.path()), baseline);
}

fn uncovered_entries(dir: &Path) -> HashSet<String> {
    let path = dir.join("uncovered.txt");
    let text = fs::read_to_string(&path).unwrap_or_default();
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_string)
        .collect()
}

#[test]
fn used_paths_still_exist_in_the_openapi_snapshot() {
    let dir = fixtures_dir();
    let snapshot_path = baseline_snapshot(&dir);
    let spec: Value =
        serde_json::from_str(&fs::read_to_string(&snapshot_path).expect("readable snapshot"))
            .expect("valid JSON snapshot");
    let uncovered = uncovered_entries(&dir);

    let mut drift: Vec<String> = Vec::new();
    for (method, path) in USED_PATHS {
        let key = format!("{method} {path}");
        let covered = spec["paths"]
            .get(*path)
            .and_then(|item| item.get(method.to_lowercase()))
            .is_some();
        if covered {
            if uncovered.contains(&key) {
                drift.push(format!(
                    "{key}: covered by the snapshot now; remove it from uncovered.txt"
                ));
            }
        } else if !uncovered.contains(&key) {
            drift.push(format!(
                "{key}: missing from {} and not registered in uncovered.txt",
                snapshot_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("?")
            ));
        }
    }
    assert!(
        drift.is_empty(),
        "API contract drift (server moved without a snapshot update?):\n  {}",
        drift.join("\n  ")
    );
}

// Check the operations as well as their schemas: an intact but unused schema
// must not hide a response or request body that changed to an untyped shape.
fn schema_ref<'a>(spec: &'a Value, pointer: &str) -> &'a Value {
    let schema = spec.pointer(pointer).expect("operation schema exists");
    let reference = schema["$ref"].as_str().expect("typed schema reference");
    spec.pointer(reference.strip_prefix('#').expect("local schema reference"))
        .expect("referenced schema exists")
}

fn check_fields(schema: &Value, fields: &[(&str, &str)], required: &[&str]) -> Vec<String> {
    let mut errors = Vec::new();
    for (name, expected_type) in fields {
        let ty = &schema["properties"][name]["type"];
        let matches = ty.as_str() == Some(expected_type)
            || ty
                .as_array()
                .is_some_and(|types| types.iter().any(|t| t.as_str() == Some(expected_type)));
        if !matches {
            errors.push(format!("{name}: expected type {expected_type}, got {ty}"));
        }
    }
    for name in required {
        if !schema["required"]
            .as_array()
            .is_some_and(|fields| fields.iter().any(|f| f.as_str() == Some(name)))
        {
            errors.push(format!("{name}: no longer required"));
        }
        if schema["properties"][name]["type"]
            .as_array()
            .is_some_and(|types| types.iter().any(|t| t.as_str() == Some("null")))
        {
            errors.push(format!("{name}: unexpectedly nullable"));
        }
    }
    errors
}

#[test]
fn critical_typed_operation_fields_match_client_contract() {
    type OperationContract<'a> = (&'a str, &'a [(&'a str, &'a str)], &'a [&'a str]);
    let spec: Value = serde_json::from_str(
        &fs::read_to_string(baseline_snapshot(&fixtures_dir())).expect("readable snapshot"),
    )
    .expect("valid JSON snapshot");
    let contracts: &[OperationContract<'_>] = &[
        (
            "/paths/~1repos~1{owner}~1{name}~1search~1commits/get/responses/200/content/application~1json/schema",
            &[("ref", "string"), ("commit_sha", "string"), ("commits", "array"), ("total", "integer"), ("truncated", "boolean")],
            &["ref", "commit_sha", "commits", "total", "truncated"],
        ),
        (
            "/paths/~1repos~1{owner}~1{name}~1boards~1{id}~1cards~1{card_id}~1move/post/requestBody/content/application~1json/schema",
            &[("column_id", "integer"), ("position", "integer")],
            &["column_id", "position"],
        ),
        (
            "/paths/~1repos~1{owner}~1{name}~1boards~1{id}~1cards~1reorder/post/requestBody/content/application~1json/schema",
            &[("positions", "array")],
            &["positions"],
        ),
        (
            "/paths/~1repos~1{owner}~1{name}~1workflows/get/responses/200/content/application~1json/schema",
            &[("commit_sha", "string"), ("workflows", "array")],
            &["commit_sha", "workflows"],
        ),
        (
            "/paths/~1repos~1{owner}~1{name}~1workflows~1{workflow_id}~1dispatches/post/requestBody/content/application~1json/schema",
            &[("ref", "string"), ("inputs", "object")],
            &[],
        ),
        (
            "/paths/~1repos~1{owner}~1{name}~1workflows~1{workflow_id}~1dispatches/post/responses/201/content/application~1json/schema",
            &[("id", "integer"), ("workflow_id", "string"), ("commit_sha", "string"), ("ref_name", "string"), ("status", "string")],
            &["id", "workflow_id", "commit_sha", "ref_name", "status"],
        ),
        (
            "/paths/~1repos~1{owner}~1{name}~1issues~1{number}~1transfer/post/requestBody/content/application~1json/schema",
            &[("new_owner", "string"), ("repo_name", "string")],
            &["new_owner", "repo_name"],
        ),
        (
            "/paths/~1repos~1{owner}~1{name}~1actions~1variables~1{variable_name}/put/requestBody/content/application~1json/schema",
            &[("environment", "string"), ("value", "string")],
            &["value"],
        ),
        (
            "/paths/~1repos~1{owner}~1{name}/patch/requestBody/content/application~1json/schema",
            &[("expected_version", "string"), ("description", "string"), ("site", "string"), ("is_private", "boolean"), ("default_branch", "string")],
            &["expected_version"],
        ),
        (
            "/paths/~1repos~1{owner}~1{name}~1wiki~1{title}/patch/requestBody/content/application~1json/schema",
            &[("content", "string"), ("expected_version", "string"), ("message", "string")],
            &["content", "expected_version"],
        ),
        (
            "/paths/~1repos~1{owner}~1{name}~1wiki~1{title}/get/responses/200/content/application~1json/schema",
            &[("id", "integer"), ("title", "string"), ("content", "string"), ("version", "string")],
            &["id", "title", "content", "version"],
        ),
        (
            "/paths/~1repos~1{owner}~1{name}~1pulls~1{number}/patch/requestBody/content/application~1json/schema",
            &[("title", "string"), ("body", "string"), ("state", "string"), ("draft", "boolean"), ("milestone_id", "integer")],
            &[],
        ),
        (
            "/paths/~1repos~1{owner}~1{name}~1pipelines/post/requestBody/content/application~1json/schema",
            &[("ref_name", "string")],
            &[],
        ),
        (
            "/paths/~1repos~1{owner}~1{name}~1pipelines/post/responses/201/content/application~1json/schema",
            &[("id", "integer"), ("status", "string"), ("commit_sha", "string"), ("ref_name", "string")],
            &["id", "status", "commit_sha", "ref_name"],
        ),
        (
            "/paths/~1users~1me/get/responses/200/content/application~1json/schema",
            &[("id", "integer"), ("username", "string")],
            &["id", "username"],
        ),
        (
            "/paths/~1repos~1{owner}~1{name}/get/responses/200/content/application~1json/schema",
            &[("supports_issue_artifacts", "boolean"), ("supports_issue_branch_repo", "boolean")],
            &[],
        ),
        (
            "/paths/~1repos~1{owner}~1{name}~1issues~1{number}~1develop/post/requestBody/content/application~1json/schema",
            &[("branch_repo", "string"), ("base", "string"), ("name", "string")],
            &[],
        ),
        (
            "/paths/~1repos~1{owner}~1{name}~1issues~1{number}~1develop/post/responses/201/content/application~1json/schema",
            &[("branch_repo", "string"), ("sha", "string"), ("name", "string")],
            &["branch_repo", "name", "sha"],
        ),
        (
            "/paths/~1repos~1{owner}~1{name}~1issues~1{number}~1artifacts/post/requestBody/content/application~1json/schema",
            &[("kind", "string"), ("title", "string"), ("body", "string"), ("url", "string")],
            &["kind", "title"],
        ),
        (
            "/paths/~1repos~1{owner}~1{name}~1issues~1{number}~1artifacts~1{artifact_id}/patch/requestBody/content/application~1json/schema",
            &[("expected_version", "integer"), ("title", "string"), ("body", "string"), ("url", "string")],
            &["expected_version"],
        ),
        (
            "/paths/~1projects~1{id}/patch/requestBody/content/application~1json/schema",
            &[("expected_version", "integer"), ("readme", "string"), ("visibility", "string")],
            &["expected_version"],
        ),
        (
            "/paths/~1projects~1{id}/get/responses/200/content/application~1json/schema",
            &[("readme", "string"), ("visibility", "string")],
            &["visibility"],
        ),
        (
            "/paths/~1repos~1{owner}~1{name}~1fork/post/requestBody/content/application~1json/schema",
            &[("org", "string"), ("name", "string"), ("default_branch_only", "boolean")],
            &[],
        ),
        (
            "/paths/~1repos~1{owner}~1{name}~1fork/post/responses/202/content/application~1json/schema",
            &[("name", "string"), ("default_branch_only", "boolean"), ("supports_fork_options", "boolean"), ("supports_repo_homepage", "boolean")],
            &["name"],
        ),
        (
            "/paths/~1repos/post/requestBody/content/application~1json/schema",
            &[
                ("name", "string"),
                ("description", "string"),
                ("is_private", "boolean"),
                ("org", "string"),
                ("auto_init", "boolean"),
                ("template_repo_id", "integer"),
                ("default_branch", "string"),
                ("gitignores", "string"),
                ("license", "string"),
                ("readme", "string"),
                ("issue_labels", "string"),
                ("site", "string"),
            ],
            &["name"],
        ),
        (
            "/paths/~1repos/post/responses/201/content/application~1json/schema",
            &[
                ("id", "integer"),
                ("owner_id", "integer"),
                ("name", "string"),
                ("is_private", "boolean"),
                ("default_branch", "string"),
                ("archived", "boolean"),
                ("is_template", "boolean"),
                ("stars_count", "integer"),
                ("forks_count", "integer"),
            ],
            &[
                "id",
                "owner_id",
                "name",
                "is_private",
                "default_branch",
                "stars_count",
                "forks_count",
            ],
        ),
    ];
    for (pointer, fields, required) in contracts {
        let errors = check_fields(schema_ref(&spec, pointer), fields, required);
        assert!(
            errors.is_empty(),
            "contract drift at {pointer}: {}",
            errors.join(", ")
        );
    }
    let request = schema_ref(
        &spec,
        "/paths/~1repos/post/requestBody/content/application~1json/schema",
    );
    let required = request["required"]
        .as_array()
        .expect("request required fields");
    assert!(
        required.iter().all(|field| field.as_str() == Some("name")),
        "repository creation gained a required field: {required:?}"
    );
}

#[test]
fn field_check_detects_removed_changed_and_optional_fields() {
    let schema = serde_json::json!({"properties": {"id": {"type": "string"}}, "required": []});
    let errors = check_fields(&schema, &[("id", "integer"), ("name", "string")], &["id"]);
    assert_eq!(errors.len(), 3, "{errors:?}");
}

#[test]
fn critical_mutations_document_request_and_conflict_statuses() {
    let spec: Value =
        serde_json::from_str(&fs::read_to_string(baseline_snapshot(&fixtures_dir())).unwrap())
            .unwrap();
    for (path, method) in [
        ("/repos/{owner}/{name}", "patch"),
        ("/repos/{owner}/{name}/wiki", "post"),
        ("/repos/{owner}/{name}/wiki/{title}", "patch"),
        ("/repos/{owner}/{name}/pulls/{number}", "patch"),
        ("/repos/{owner}/{name}/pipelines", "post"),
    ] {
        for status in ["415", "422"] {
            assert!(
                spec["paths"][path][method]["responses"]
                    .get(status)
                    .is_some(),
                "{method} {path} missing {status}"
            );
        }
    }
    assert!(
        spec["paths"]["/repos/{owner}/{name}/wiki/{title}"]["patch"]["responses"]
            .get("409")
            .is_some()
    );
}

#[test]
fn code_filters_and_card_link_updates_remain_explicit() {
    let spec: Value =
        serde_json::from_str(&fs::read_to_string(baseline_snapshot(&fixtures_dir())).unwrap())
            .unwrap();
    let parameters = spec["paths"]["/api/v1/ai/repos/{owner}/{name}/search/code"]["get"]
        ["parameters"]
        .as_array()
        .unwrap();
    for name in ["source", "ref", "path", "filename", "language"] {
        assert!(
            parameters
                .iter()
                .any(|p| p["in"] == "query" && p["name"] == name),
            "missing code search parameter {name}"
        );
    }
    let patch=schema_ref(&spec,"/paths/~1repos~1{owner}~1{name}~1boards~1{id}~1cards~1{card_id}/patch/requestBody/content/application~1json/schema");
    let types = patch["properties"]["issue_id"]["type"].as_array().unwrap();
    assert!(
        types.contains(&serde_json::json!("integer")) && types.contains(&serde_json::json!("null"))
    );
    assert!(!patch["required"]
        .as_array()
        .is_some_and(|fields| fields.contains(&serde_json::json!("issue_id"))));
}

#[test]
fn advanced_list_filters_remain_optional_and_typed() {
    let spec: Value =
        serde_json::from_slice(&fs::read(baseline_snapshot(&fixtures_dir())).unwrap()).unwrap();
    for (path, name, kind) in [
        (
            "/api/v1/ai/repos/{owner}/{name}/search/code",
            "allow_empty",
            "boolean",
        ),
        (
            "/repos/{owner}/{name}/search/commits",
            "allow_empty",
            "boolean",
        ),
        (
            "/repos/{owner}/{name}/issues/{number}/artifacts/{artifact_id}",
            "version",
            "integer",
        ),
        (
            "/repos/{owner}/{name}/issues/{number}/artifacts",
            "type",
            "string",
        ),
        (
            "/repos/{owner}/{name}/issues/{number}/artifacts",
            "deleted",
            "boolean",
        ),
        ("/projects/{id}/items", "query", "string"),
        ("/repos/{owner}", "language", "string"),
        ("/repos/{owner}/{name}", "include_upstream", "boolean"),
        ("/repos/{owner}/{name}/issues", "query", "string"),
        ("/repos/{owner}/{name}/issues", "mention", "string"),
        ("/repos/{owner}/{name}/pulls", "query", "string"),
        ("/search", "visibility", "string"),
        ("/search", "language", "string"),
        ("/repos/{owner}/{name}/search/commits", "hash", "string"),
        ("/repos/{owner}/{name}/search/commits", "tree", "string"),
        (
            "/repos/{owner}/{name}/search/commits",
            "author_name",
            "string",
        ),
        (
            "/repos/{owner}/{name}/search/commits",
            "committer_name",
            "string",
        ),
        (
            "/repos/{owner}/{name}/search/commits",
            "committer_email",
            "string",
        ),
        ("/search", "include_prs", "boolean"),
        ("/search", "team_mentions", "string"),
        ("/search", "reactions", "string"),
        ("/search", "interactions", "string"),
    ] {
        let params = spec["paths"][path]["get"]["parameters"].as_array().unwrap();
        assert!(
            params.iter().any(|p| p["in"] == "query"
                && p["name"] == name
                && p["required"] != true
                && p["schema"]["type"] == kind),
            "GET {path} must accept optional {kind} parameter {name}"
        );
    }
}

#[test]
fn issue_artifact_versions_and_branch_links_have_typed_responses() {
    let spec: Value =
        serde_json::from_slice(&fs::read(baseline_snapshot(&fixtures_dir())).unwrap()).unwrap();
    let issues = "/paths/~1repos~1{owner}~1{name}~1issues~1{number}";
    for (suffix, method, status) in [
        ("~1artifacts", "post", 201),
        ("~1artifacts~1{artifact_id}", "get", 200),
        ("~1artifacts~1{artifact_id}", "patch", 200),
    ] {
        let pointer = format!(
            "{issues}{suffix}/{method}/responses/{status}/content/application~1json/schema"
        );
        let version = schema_ref(&spec, &pointer);
        assert_eq!(
            version, &spec["components"]["schemas"]["ArtifactVersion"],
            "{pointer}"
        );
    }
    let components = spec["components"]["schemas"]["ArtifactVersion"]["allOf"]
        .as_array()
        .unwrap();
    assert!(components
        .iter()
        .any(|part| part["$ref"] == "#/components/schemas/ArtifactMetadata"));
    assert!(components.iter().any(|part| check_fields(
        part,
        &[("url", "string"), ("body", "string")],
        &[]
    )
    .is_empty()));
    let detail = "/repos/{owner}/{name}/issues/{number}/artifacts/{artifact_id}";
    assert!(spec["paths"][detail]["patch"]["responses"]["409"].is_object());
    for (suffix, field, model, required) in [
        (
            "artifacts",
            "data",
            "ArtifactMetadata",
            &["id", "issue_id", "kind", "title", "version", "deleted"][..],
        ),
        (
            "artifacts~1{artifact_id}~1history",
            "data",
            "ArtifactHistoryEntry",
            &["version", "operation", "updated_at"][..],
        ),
        (
            "branches",
            "branches",
            "LinkedBranch",
            &["branch_repo", "name"][..],
        ),
    ] {
        let pointer =
            format!("{issues}~1{suffix}/get/responses/200/content/application~1json/schema");
        let list = schema_ref(&spec, &pointer);
        let items = &list["properties"][field]["items"];
        // Utoipa may inline a generic page item or use a local schema reference.
        let item = if let Some(reference) = items["$ref"].as_str() {
            spec.pointer(reference.strip_prefix('#').expect("local item reference"))
                .expect("typed list item")
        } else {
            items
        };
        assert_eq!(item, &spec["components"]["schemas"][model], "{pointer}");
        let errors = check_fields(item, &[], required);
        assert!(errors.is_empty(), "{model}: {errors:?}");
    }
}

#[test]
fn issue_artifact_lifecycle_writes_require_versions_and_return_revisions() {
    let spec: Value =
        serde_json::from_slice(&fs::read(baseline_snapshot(&fixtures_dir())).unwrap()).unwrap();
    let schemas = &spec["components"]["schemas"];
    let repo = schema_ref(
        &spec,
        "/paths/~1repos~1{owner}~1{name}/get/responses/200/content/application~1json/schema",
    );
    assert!(check_fields(
        repo,
        &[("supports_issue_artifact_lifecycle", "boolean")],
        &[]
    )
    .is_empty());
    let item = "/paths/~1repos~1{owner}~1{name}~1issues~1{number}~1artifacts~1{artifact_id}";
    for (suffix, method) in [
        ("", "delete"),
        ("~1restore", "post"),
        ("~1restore-version", "post"),
    ] {
        let op = format!("{item}{suffix}/{method}");
        let body = schema_ref(
            &spec,
            &format!("{op}/requestBody/content/application~1json/schema"),
        );
        let mut fields = vec![("expected_version", "integer")];
        if suffix == "~1restore-version" {
            fields.push(("source_version", "integer"));
        }
        let required = fields.iter().map(|&(name, _)| name).collect::<Vec<_>>();
        let errors = check_fields(body, &fields, &required);
        assert!(errors.is_empty(), "{op}: {errors:?}");
        let response = schema_ref(
            &spec,
            &format!("{op}/responses/200/content/application~1json/schema"),
        );
        assert_eq!(response, &schemas["ArtifactVersion"], "{op}");
        assert!(
            spec.pointer(&format!("{op}/responses/409")).is_some(),
            "{op}"
        );
    }
    let errors = check_fields(
        &schemas["ArtifactHistoryEntry"],
        &[
            ("operation", "string"),
            ("restored_from_version", "integer"),
        ],
        &["operation"],
    );
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn project_queries_and_repository_features_are_discoverable() {
    let spec: Value =
        serde_json::from_slice(&fs::read(baseline_snapshot(&fixtures_dir())).unwrap()).unwrap();
    let repo = schema_ref(
        &spec,
        "/paths/~1repos~1{owner}~1{name}/get/responses/200/content/application~1json/schema",
    );
    let errors = check_fields(
        repo,
        &[
            ("supports_pr_team_reviewers", "boolean"),
            ("issues_enabled", "boolean"),
            ("wiki_enabled", "boolean"),
            ("feature_settings_version", "integer"),
        ],
        &[],
    );
    assert!(errors.is_empty(), "{errors:?}");
    let projects = schema_ref(&spec, "/paths/~1projects~1capabilities~1organization/get/responses/200/content/application~1json/schema");
    let errors = check_fields(
        projects,
        &[
            ("project_number_fields", "boolean"),
            ("project_item_boolean_query", "boolean"),
        ],
        &["project_number_fields", "project_item_boolean_query"],
    );
    assert!(errors.is_empty(), "{errors:?}");
    let field = schema_ref(
        &spec,
        "/paths/~1projects~1{id}~1fields/post/requestBody/content/application~1json/schema",
    );
    let kind = field["properties"]["kind"]["$ref"]
        .as_str()
        .unwrap()
        .strip_prefix('#')
        .unwrap();
    assert!(spec.pointer(kind).unwrap()["enum"]
        .as_array()
        .unwrap()
        .iter()
        .any(|k| k == "number"));
}

#[test]
fn team_review_and_maintainer_edit_have_distinct_typed_contracts() {
    let spec: Value =
        serde_json::from_slice(&fs::read(baseline_snapshot(&fixtures_dir())).unwrap()).unwrap();
    let pr = "/paths/~1repos~1{owner}~1{name}~1pulls~1{number}";
    let grant = format!("{pr}~1maintainer-edit/patch");
    let team = format!("{pr}~1team-reviewers/post");
    let check = |path: &str, body: &str, fields: &[(&str, &str)], required: &[&str]| {
        let schema = schema_ref(
            &spec,
            &format!("{path}/{body}/content/application~1json/schema"),
        );
        let errors = check_fields(schema, fields, required);
        assert!(errors.is_empty(), "{path} {body}: {errors:?}");
    };
    check(
        &team,
        "requestBody",
        &[("organization", "string"), ("team", "string")],
        &["organization", "team"],
    );
    for response in ["responses/200", "responses/201"] {
        check(
            &team,
            response,
            &[("team_id", "integer"), ("eligible_member_count", "integer")],
            &["team_id", "eligible_member_count"],
        );
    }
    check(
        &grant,
        "requestBody",
        &[("enabled", "boolean"), ("expected_version", "integer")],
        &["enabled", "expected_version"],
    );
    check(
        &grant,
        "responses/200",
        &[
            ("maintainer_can_modify", "boolean"),
            ("maintainer_edit_version", "integer"),
        ],
        &["maintainer_can_modify", "maintainer_edit_version"],
    );
    check(
        &format!("{pr}~1update-branch/post"),
        "requestBody",
        &[
            ("expected_head_sha", "string"),
            ("expected_base_sha", "string"),
            ("maintainer_edit", "boolean"),
        ],
        &["expected_head_sha"],
    );
    check(
        "/paths/~1repos~1{owner}~1{name}/patch",
        "requestBody",
        &[
            ("expected_feature_settings_version", "integer"),
            ("issues_enabled", "boolean"),
            ("wiki_enabled", "boolean"),
        ],
        &[],
    );
}
