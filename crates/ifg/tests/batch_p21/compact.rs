use super::*;

fn command(fixture: &Fixture, mode: &str, args: &[&str]) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("ifg");
    command
        .current_dir(&fixture.root)
        .env_remove("IRONFORGE_PAT")
        .env_remove("IRONFORGE_URL")
        .env("IRONFORGE_CONFIG_DIR", fixture.root.join("fixture-config"))
        .args(["--no-input", "collab"]);
    if mode == "integration" {
        command.arg("batch");
    }
    command.arg(mode).args(["--batch", "."]).args(args);
    command
}

fn compact(output: Output, exit: i32) -> Value {
    assert!(output.stdout.len() <= 8192, "{}", output.stdout.len());
    assert_eq!(output.stdout.last(), Some(&b'\n'));
    assert_eq!(output.stdout.iter().filter(|b| **b == b'\n').count(), 1);
    let value = report(output, exit);
    assert_eq!(value["schema"], "ifg.collab.compact/1");
    value
}

fn entry<'a>(report: &'a Value, kind: &str, id: &str) -> &'a Value {
    report["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == kind && row["id"] == id)
        .unwrap_or_else(|| panic!("missing {kind} {id} in {report}"))
}

#[test]
fn filters_manifest_group_and_keeps_the_dependency_stage_and_batch_counts() {
    for (count, two_repositories) in [(3, false), (5, true), (6, false), (6, true)] {
        let mut fixture = Fixture::new();
        let cli = fixture.repo("cli", &[("README.md", "base")]);
        let server = two_repositories.then(|| fixture.repo("server", &[("README.md", "base")]));
        let worktree_b = fixture.worktree(&cli, "b", "main");
        let batches = [("A", "a"), ("B", "b"), ("C", "c")];
        for index in 0..count {
            let (group, branch) = batches[index % 3];
            let second = group == "A" && two_repositories;
            let (repo_id, repo) = if second {
                ("server", server.as_ref().unwrap())
            } else {
                ("cli", &cli)
            };
            let worktree = if group == "B" {
                &worktree_b
            } else {
                &repo.root
            };
            fixture.item(&format!("I{index}"), repo_id, branch, worktree, &[]);
            fixture.batch["items"][index]["group"] = json!(group);
        }
        fixture.batch["items"][1]["dependencies"] =
            json!([{"item":"I0","at":"combine","requires":"handoff"}]);
        fixture.save();
        for index in (1..count).step_by(3) {
            p12_integration::accepted(&mut fixture, &format!("I{index}"), "cli", &cli.base);
        }
        let call = |stage| {
            compact(
                command(
                    &fixture,
                    "resume",
                    &[
                        "--offline",
                        "--compact",
                        "--for-group",
                        "B",
                        "--stage",
                        stage,
                    ],
                )
                .output()
                .unwrap(),
                0,
            )
        };
        let combine = call("combine");
        let handoff = call("handoff");
        for result in [&combine, &handoff] {
            assert_eq!(result["batch_counts"]["deliveries"], count);
            assert_eq!(result["batch_counts"]["branches"], 3);
            assert_eq!(result["batch_counts"]["groups"], 3);
            assert_eq!(result["batch_counts"]["evaluated"], false);
            assert_eq!(result["scope"]["selected"], if count == 3 { 1 } else { 2 });
            assert_eq!(entry(result, "item", "I1")["scope"], "selected");
            assert_eq!(entry(result, "item", "I1")["owner"]["status"], "unverified");
        }
        let dependency = entry(&combine, "item", "I0");
        assert_eq!(dependency["scope"], "prerequisite");
        assert_eq!(dependency["stage"], "handoff");
        assert_eq!(
            entry(&combine, "item", "I1")["dependencies"][0]["source"],
            "manifest"
        );
        assert_eq!(combine["scope"]["added_dependencies"], 1);
        assert_eq!(handoff["scope"]["added_dependencies"], 0);
        assert_eq!(handoff["verdict"], "ready");
        assert_ne!(combine["verdict"], "ready");
        assert_eq!(
            handoff["counts"]["required"],
            if count == 3 { 1 } else { 2 }
        );
        assert_eq!(
            combine["counts"]["required"],
            handoff["counts"]["required"].as_u64().unwrap() + 1
        );
    }
}

#[test]
fn compact_pages_are_bounded_stable_and_invalidate_on_review_change() {
    let mut fixture = Fixture::new();
    let repo = fixture.repo("cli", &[("README.md", "base")]);
    for index in 0..200 {
        fixture.item(&format!("I{index:03}"), "cli", "topic", &repo.root, &[]);
        fixture.batch["items"][index]["title"] = json!("测试证据".repeat(15));
    }
    fixture.local["worktrees"] = json!({});
    fixture.save();
    let call = |fixture: &Fixture, cursor: Option<&str>| {
        let mut args = vec!["--offline", "--compact"];
        if let Some(cursor) = cursor {
            args.extend(["--cursor", cursor]);
        }
        command(fixture, "resume", &args).output().unwrap()
    };
    let first = compact(call(&fixture, None), 0);
    let again = compact(call(&fixture, None), 0);
    assert_eq!(first["page"], again["page"]);
    assert_eq!(first["entries"], again["entries"]);
    assert_eq!(first["counts"]["required"], 200);
    assert_eq!(first["first_incomplete"]["id"], "I000");
    let first_cursor = first["page"]["next_cursor"].as_str().unwrap().to_owned();
    let mut ids = Vec::new();
    let mut page = first;
    loop {
        ids.extend(
            page["entries"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|row| row["kind"] == "item")
                .map(|row| row["id"].as_str().unwrap().to_owned()),
        );
        assert_eq!(page["page"]["remaining"], 200 - ids.len());
        let Some(cursor) = page["page"]["next_cursor"].as_str() else {
            break;
        };
        page = compact(call(&fixture, Some(cursor)), 0);
    }
    assert_eq!(
        ids,
        (0..200)
            .map(|index| format!("I{index:03}"))
            .collect::<Vec<_>>()
    );

    p12_integration::accepted(&mut fixture, "I199", "cli", &repo.base);
    let stale = call(&fixture, Some(&first_cursor));
    assert_eq!(stale.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&stale.stderr).contains("COMPACT_CURSOR_INVALID"));
    assert!(stale.stdout.is_empty());
}

#[test]
fn refuses_ambiguous_output_scope_and_write_flags_before_reading() {
    let fixture = Fixture::new();
    for (mode, args) in [
        ("resume", vec!["--compact", "--summary"]),
        ("resume", vec!["--compact", "--fields", "scope"]),
        ("resume", vec!["--compact", "--template", "{{.scope}}"]),
        ("resume", vec!["--cursor", "v1.1.bad"]),
        ("resume", vec!["--for-group", "A"]),
        (
            "resume",
            vec!["--compact", "--for-group", "A", "--item", "I0"],
        ),
        ("resume", vec!["--compact", "--offline", "--ironforge"]),
        ("integration", vec!["--compact", "--record-pr", "cli=7"]),
        (
            "integration",
            vec!["--compact", "--record-observation", "cli"],
        ),
        ("integration", vec!["--compact", "--summary"]),
        ("integration", vec!["--cursor", "v1.1.bad"]),
    ] {
        let output = command(&fixture, mode, &args).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{mode} {args:?}");
        assert!(output.stdout.is_empty());
    }
    for scope in ["--group", "--task"] {
        let discovery = cargo_bin_cmd!("ifg")
            .current_dir(&fixture.root)
            .env_remove("IRONFORGE_PAT")
            .env_remove("IRONFORGE_URL")
            .env("IRONFORGE_CONFIG_DIR", fixture.root.join("fixture-config"))
            .args(["collab", "resume", scope, "G", "--compact"])
            .output()
            .unwrap();
        assert_eq!(discovery.status.code(), Some(2), "{scope}");
        assert!(discovery.stdout.is_empty());
        let stderr = std::str::from_utf8(&discovery.stderr).unwrap();
        let error: Value = serde_json::from_str(stderr.lines().last().unwrap()).unwrap();
        assert_eq!(error["error"]["kind"], "usage");
    }
    assert!(!fixture.root.join("p1").exists());
}

#[cfg(unix)]
#[test]
fn integration_recovers_the_bound_pr_without_writing_state() {
    use std::os::unix::fs::PermissionsExt;

    let mut fixture = Fixture::new();
    let repo = fixture.repo("cli", &[("README.md", "base"), ("Cargo.lock", "fixture")]);
    let topic = fixture.worktree(&repo, "topic", "main");
    edit(&topic, &[("README.md", "changed")]);
    let candidate = commit(&topic);
    fixture.item("A1", "cli", "topic", &topic, &["README.md"]);
    fixture.batch["repos"][0]["identity"] = json!("github.com/example/client");
    fixture.save();
    p12_integration::accepted(&mut fixture, "A1", "cli", &candidate);
    git(
        &repo.root,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/example/client",
        ],
    );
    let fake_gh = fixture.root.join("gh");
    fs::write(
        &fake_gh,
        r#"#!/bin/sh
[ "$1 $2 $3 $4 $5 $6" = 'api --hostname github.com --method GET --' ] || exit 42
printf '%s\n' "$7" >> github-calls
case "$7" in
  repos/example/client/pulls/7)
    if [ -f changed-review.json ]; then mv changed-review.json review.json; fi
    cat pull.json ;;
  repos/example/client/git/ref/heads/main) cat target.json ;;
  *) exit 43 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(fake_gh, fs::Permissions::from_mode(0o700)).unwrap();
    let mut paths = vec![fixture.root.clone()];
    paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    let path = std::env::join_paths(paths).unwrap();
    let call = |args: &[&str]| {
        command(&fixture, "integration", args)
            .env("PATH", &path)
            .output()
            .unwrap()
    };
    let current = |head: &str, state: &str, merged: bool, target: &str| {
        fixture.write(
            "pull.json",
            &json!({
                "number":7,"state":state,"merged":merged,"draft":false,
                "base":{"ref":"main","repo":{"full_name":"example/client"}},
                "head":{"sha":head},"merge_commit_sha":merged.then_some(&candidate),
            }),
        );
        fixture.write(
            "target.json",
            &json!({
                "ref":"refs/heads/main","object":{"type":"commit","sha":target}
            }),
        );
    };
    report(
        call(&["--record-candidate", &format!("cli={candidate}")]),
        0,
    );
    p12_integration::record_run(&fixture, &repo, "cli", &candidate, "docs", "docs");
    report(call(&["--record-run", "docs"]), 0);
    let unbound = compact(call(&["--offline", "--compact", "--strict"]), 1);
    assert_eq!(unbound["first_incomplete"]["reasons"][0], "PR_NOT_BOUND");
    assert!(unbound["first_incomplete"]["action"]
        .as_str()
        .unwrap()
        .starts_with("look up"));
    assert_eq!(unbound["candidate"]["oid"], candidate);
    current(&candidate, "open", false, &repo.base);
    report(call(&["--github", "--record-pr", "cli=7"]), 0);
    let open = compact(call(&["--github", "--compact"]), 0);
    assert_eq!(open["first_incomplete"]["reasons"][0], "PR_OPEN");
    assert_eq!(entry(&open, "stage", "ci")["reasons"][0], "CI_NOT_QUERIED");
    assert_eq!(entry(&open, "stage", "ci")["required"], false);
    assert_eq!(open["resources"]["cli"]["status"], "missing");
    assert_eq!(
        entry(&open, "stage", "client_docs")["evidence_refs"]["run_id"],
        "docs"
    );

    current(&candidate, "closed", false, &repo.base);
    let closed = compact(call(&["--github", "--compact"]), 0);
    assert_eq!(
        closed["first_incomplete"]["reasons"][0],
        "PR_CLOSED_UNMERGED"
    );
    assert!(closed["first_incomplete"]["action"]
        .as_str()
        .unwrap()
        .contains("closed bound PR"));
    current(&repo.base, "open", false, &repo.base);
    let changed = compact(call(&["--github", "--compact"]), 0);
    assert_eq!(changed["first_incomplete"]["reasons"][0], "PR_HEAD_CHANGED");
    assert!(changed["first_incomplete"]["action"]
        .as_str()
        .unwrap()
        .contains("recorded candidate"));

    current(&candidate, "closed", true, &candidate);
    report(call(&["--github", "--record-observation", "cli"]), 0);
    let state = fixture
        .root
        .join("p1/integration")
        .join(
            open["manifest_digest"]
                .as_str()
                .unwrap()
                .trim_start_matches("sha256:"),
        )
        .join("state.json");
    let bytes = fs::read(&state).unwrap();
    let calls = fs::read(fixture.root.join("github-calls")).unwrap();
    let offline = compact(call(&["--offline", "--compact"]), 0);
    let pull = entry(&offline, "stage", "pull_request");
    assert_eq!(pull["verdict"], "unknown");
    assert_eq!(pull["source"], "historical");
    assert_eq!(pull["evidence_refs"]["number"], 7);
    assert_eq!(pull["evidence_refs"]["observation"]["state"], "merged");
    assert_eq!(pull["evidence_refs"]["observation"]["merge_oid"], candidate);
    assert!(pull["evidence_refs"]["observation"]["observed_at"].is_string());
    assert!(pull["action"]
        .as_str()
        .unwrap()
        .starts_with("refresh the bound PR"));
    assert_eq!(fs::read(fixture.root.join("github-calls")).unwrap(), calls);

    let behind = compact(call(&["--github", "--compact"]), 0);
    assert_eq!(
        behind["first_incomplete"]["reasons"][0],
        "LOCAL_TARGET_BEHIND"
    );
    assert_eq!(entry(&behind, "stage", "merge")["verdict"], "ready");
    git(&repo.root, &["merge", "--ff-only", &candidate]);
    let synced = compact(call(&["--github", "--compact"]), 0);
    assert_eq!(
        synced["first_incomplete"]["reasons"][0],
        "CURRENT_TARGET_SMOKE_UNPROVEN"
    );
    fs::remove_file(fixture.root.join("pull.json")).unwrap();
    let denied = compact(call(&["--github", "--compact"]), 0);
    let pull = entry(&denied, "stage", "pull_request");
    assert_eq!(pull["source"], "remote_unavailable");
    assert_eq!(pull["evidence_refs"]["number"], 7);
    assert!(pull["evidence_refs"]["observation"].is_null());
    assert!(pull["action"]
        .as_str()
        .unwrap()
        .starts_with("refresh the bound PR"));
    assert_eq!(fs::read(state).unwrap(), bytes);
    current(&candidate, "closed", true, &candidate);
    let mut review = fixture.review.clone();
    review["acknowledgements"] = json!([]);
    fixture.write("changed-review.json", &review);
    let revised = compact(call(&["--github", "--compact"]), 0);
    assert_eq!(revised["first_incomplete"]["id"], "delivery");
    assert_eq!(revised["delivery_counts"]["ready"], 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn separates_remote_owner_handoff_condition_and_local_evidence() {
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let mut fixture = Fixture::new();
    let repo = fixture.repo("cli", &[("README.md", "base")]);
    let topic = fixture.worktree(&repo, "topic", "main");
    edit(&topic, &[("README.md", "change")]);
    let candidate = commit(&topic);
    fixture.item("A1", "cli", "topic", &topic, &["README.md"]);
    let server = MockServer::start().await;
    let origin = server.uri();
    let identity = origin.strip_prefix("http://").unwrap();
    fixture.batch["repos"][0]["identity"] = json!(format!("{identity}/example/client"));
    fixture.batch["repos"][0]["kind"] = json!("ironforge");
    fixture.batch["repos"][0]["repo_id"] = json!(31);
    fixture.batch["items"][0]["task_id"] = json!("task-a");
    fixture.batch["items"][0]["owner"] = json!("manifest-owner");
    fixture.batch["checks"][0]["expected"]["selection"] = json!("updated_test");
    fixture.save();
    p12_integration::accepted(&mut fixture, "A1", "cli", &candidate);
    let owner = "c923c462-77f0-4026-9dbb-eed123958737";
    let base = "/api/v1/repos/example/client";
    let task = format!("{base}/collaboration/tasks/task-a");
    for (route, body) in [
        (base.into(), json!({"name":"client","id":31})),
        (
            task.clone(),
            json!({"id":"task-a","version":2,"status":"done","branch":"topic",
            "owner_session_id":owner,"description":"restricted task text"}),
        ),
        (
            format!("{task}/completion-status"),
            json!({"task_id":"task-a","task_version":2,
            "declared_status":"done","observed_branch_head":candidate,"conditions":[],
            "overall":"unsatisfied","declared_done_without_evidence":true,
            "defined":{"condition_set_version":1,"overall":"unsatisfied",
                "conditions":[{"id":"q","type":"questions_resolved","status":"unsatisfied"}]}}),
        ),
        (
            format!("{task}/dependencies"),
            json!({"task_id":"task-a","graph_version":1,
            "status_source":"declared","blocked_by":[],
            "dependencies":[{"task_id":"task-a","depends_on_task_id":"remote-prerequisite","status":"done"}]}),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(route))
            .and(header("authorization", "Bearer fixture-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
    }
    let call = |args: &[&str]| {
        command(&fixture, "resume", args)
            .env("IRONFORGE_URL", &origin)
            .env("IRONFORGE_PAT", "fixture-token")
            .output()
            .unwrap()
    };
    let route = format!("{task}/handoffs");
    let accepted = Mock::given(method("GET")).and(path(&route)).and(query_param("limit", "10"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items":[{"id":"handoff-a","task_id":"task-a","status":"accepted",
                "to_session_id":"eac95858-a201-4e76-b274-262b3faab9ba","summary":"restricted handoff text"}],
            "next_cursor":null,
        }))).expect(2).mount_as_scoped(&server).await;
    let output = call(&["--compact", "--ironforge"]);
    assert!(!String::from_utf8_lossy(&output.stdout).contains("restricted"));
    let result = compact(output, 0);
    let observed = entry(&result, "item", "A1");
    assert_eq!(observed["platform"]["status"], "done");
    assert_eq!(observed["owner"]["session_id"], owner);
    assert_eq!(observed["owner_label"], "manifest-owner");
    assert_eq!(observed["platform_handoff"]["status"], "accepted_observed");
    assert_eq!(observed["checks"][0]["verdict"], "stale");
    assert_eq!(observed["platform_conditions"][0]["verdict"], "blocked");
    assert_eq!(
        observed["dependencies"][0]["task_id"],
        "remote-prerequisite"
    );
    assert!(observed["dependencies"][0]["resolved_item"].is_null());
    drop(accepted);
    let denied = Mock::given(method("GET"))
        .and(path(&route))
        .and(query_param("limit", "10"))
        .respond_with(ResponseTemplate::new(403).set_body_string("restricted response"))
        .expect(2)
        .mount_as_scoped(&server)
        .await;
    let second = compact(call(&["--compact", "--ironforge"]), 0);
    let after = entry(&second, "item", "A1");
    assert_eq!(after["verdict"], observed["verdict"]);
    assert_eq!(after["platform_handoff"]["reason"], "HANDOFF_ACCESS_DENIED");
    assert!(after["platform_handoff"]["id"].is_null());
    drop(denied);
    let offline = compact(call(&["--compact", "--offline"]), 0);
    let item = entry(&offline, "item", "A1");
    assert_eq!(item["owner"]["status"], "unverified");
    assert_eq!(item["platform_handoff"]["status"], "not_queried");

    fs::remove_file(fixture.root.join("review.json")).unwrap();
    let no_selection = compact(call(&["--compact"]), 0);
    let item = entry(&no_selection, "item", "A1");
    assert_eq!(item["platform"]["completion"]["overall"], "unsatisfied");
    assert_eq!(
        item["platform"]["completion"]["defined_overall"],
        "unsatisfied"
    );
    assert_eq!(
        item["platform"]["completion"]["declared_done_without_evidence"],
        true
    );
    assert_eq!(item["platform_conditions"][0]["verdict"], "unknown");
}
