use super::*;

fn cli(fixture: &Fixture, verb: &str, args: &[&str]) -> assert_cmd::Command {
    let mut command = cargo_bin_cmd!("ifg");
    command
        .current_dir(&fixture.root)
        .env_remove("IRONFORGE_URL")
        .env_remove("IRONFORGE_PAT")
        .env("IRONFORGE_CONFIG_DIR", fixture.root.join("empty-config"))
        .args(["--no-input", "collab"]);
    if verb != "resume" {
        command.arg("batch");
    }
    command.arg(verb).args(["--batch", "."]).args(args);
    command
}

fn save(fixture: &Fixture) -> Vec<u8> {
    let metadata = report(
        cli(
            fixture,
            "snapshot",
            &["--offline", "--out", "baseline.json"],
        )
        .output()
        .unwrap(),
        0,
    );
    assert_eq!(metadata["schema"], "ifg.collab.snapshot/1");
    fs::read(fixture.root.join("baseline.json")).unwrap()
}

fn compact(fixture: &Fixture, verb: &str, args: &[&str]) -> Value {
    let output = cli(fixture, verb, args).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.len() <= 8192);
    assert_eq!(
        output.stdout.iter().filter(|byte| **byte == b'\n').count(),
        1
    );
    report(output, 0)
}

fn resume(fixture: &Fixture, group: &str) -> Value {
    compact(
        fixture,
        "resume",
        &[
            "--offline",
            "--compact",
            "--since",
            "baseline.json",
            "--for-group",
            group,
        ],
    )
}

fn rows(report: &Value) -> &[Value] {
    report["entries"].as_array().unwrap()
}

fn change<'a>(report: &'a Value, id: &str, field: &str) -> &'a Value {
    rows(report)
        .iter()
        .find(|row| row["kind"] == "change" && row["id"] == id && row["field"] == field)
        .unwrap_or_else(|| panic!("missing {id}/{field}: {report}"))
}

fn revise(fixture: &mut Fixture, revision: u64, previous: u64) {
    fixture.batch["revision"] = json!(revision);
    fixture.batch["previous_revision"] = json!(previous);
    fixture.batch["change_note"] = json!("private revision note");
    fixture.save();
}

#[test]
fn local_snapshot_is_explicit_portable_and_tracks_exact_head_owner_role_and_evidence() {
    let mut fixture = Fixture::new();
    let repo = fixture.repo("cli", &[("README.md", "base")]);
    let work = fixture.worktree(&repo, "topic", "main");
    fixture.item("A1", "cli", "topic", &work, &["README.md"]);
    fixture.batch["items"][0]["owner"] = json!("alice");
    fixture.batch["items"][0]["title"] = json!("private description here");
    fixture.save();
    p12_integration::accepted(&mut fixture, "A1", "cli", &repo.base);
    let plan = fs::read(fixture.root.join("batch.json")).unwrap();
    compact(&fixture, "resume", &["--offline", "--compact"]);
    assert!(!fixture.root.join("baseline.json").exists());
    cli(&fixture, "snapshot", &["--out", "baseline.json"])
        .assert()
        .failure();
    cli(&fixture, "snapshot", &["--offline", "--out", "review.json"])
        .assert()
        .failure();
    let original = save(&fixture);
    assert_eq!(fs::read(fixture.root.join("batch.json")).unwrap(), plan);
    let serialized = String::from_utf8_lossy(&original);
    assert!(!serialized.contains("private description here"));
    assert!(!serialized.contains("verified in isolation"));
    assert!(!serialized.contains(fixture.root.to_str().unwrap()));
    cli(
        &fixture,
        "snapshot",
        &["--offline", "--out", "baseline.json"],
    )
    .assert()
    .failure();
    assert_eq!(
        fs::read(fixture.root.join("baseline.json")).unwrap(),
        original
    );
    let mut first = resume(&fixture, "A1");
    let mut second = resume(&fixture, "A1");
    first["observed_at"] = Value::Null;
    second["observed_at"] = Value::Null;
    assert_eq!(first, second);
    assert_eq!(first["comparison"]["mode"], "same_revision");
    assert_eq!(first["comparison"]["total"], 0);
    let integration = compact(
        &fixture,
        "integration",
        &["--offline", "--compact", "--since", "baseline.json"],
    );
    assert_eq!(integration["comparison"]["total"], 0);

    edit(&work, &[("new-file", "change")]);
    let head = commit(&work);
    p12_integration::accepted(&mut fixture, "A1", "cli", &head);
    let changed = resume(&fixture, "A1");
    let local = change(&changed, "A1", "local_oid");
    assert_eq!(local["before"], repo.base);
    assert_eq!(local["after"], head);
    assert_eq!(local["recheck"], true);
    assert_eq!(change(&changed, "A1", "candidate_oid")["after"], head);
    assert_eq!(change(&changed, "A1", "delivery_digest")["recheck"], true);
    assert!(rows(&changed)
        .iter()
        .any(|row| row["kind"] == "path_difference"
            && row["path"] == "new-file"
            && row["status"] == "actual_outside_declaration"));

    fixture.batch["items"][0]["owner"] = json!("bob");
    fixture.batch["repos"][0]["role"] = json!("server");
    fixture.batch["repos"][0]["validation_profile"] = json!("ironforge");
    revise(&mut fixture, 2, 1);
    let revised = resume(&fixture, "A1");
    assert_eq!(revised["comparison"]["mode"], "next_revision");
    assert_eq!(change(&revised, "A1", "owner_label")["after"], "bob");
    assert_eq!(change(&revised, "cli", "role")["after"], "server");
    assert!(rows(&revised)
        .iter()
        .any(|row| row["id"] == "A1" && row["status"] == "retained"));
    assert!(!rows(&revised)
        .iter()
        .any(|row| row["id"] == "A1" && row["status"] == "added"));
    assert!(!revised.to_string().contains("private revision note"));
    revise(&mut fixture, 4, 2);
    let gap = resume(&fixture, "A1");
    assert_eq!(gap["comparison"]["mode"], "revision_discontinuous");
    assert_eq!(gap["comparison"]["total"], 0);
    fixture.batch["batch_id"] = json!("different-batch");
    let mut other = fixture.batch.clone();
    other["revision"] = json!(1);
    other.as_object_mut().unwrap().remove("previous_revision");
    fixture.write("batch.json", &other);
    fixture.local["batch_id"] = json!("different-batch");
    fixture.write("local.json", &fixture.local);
    fs::remove_file(fixture.root.join("review.json")).unwrap();
    let gap = resume(&fixture, "A1");
    assert_eq!(gap["comparison"]["mode"], "different_batch");
    assert_eq!(gap["comparison"]["total"], 0);
}

#[test]
fn missing_and_unreadable_records_are_distinct_from_explicit_manifest_removal() {
    let mut fixture = Fixture::new();
    let repo = fixture.repo("cli", &[("README.md", "base")]);
    let a = fixture.worktree(&repo, "a", "main");
    fixture.item("A1", "cli", "a", &a, &[]);
    fixture.item("A2", "cli", "a", &a, &[]);
    fixture.batch["items"][0]["group"] = json!("A");
    fixture.batch["items"][1]["group"] = json!("A");
    fixture.batch["items"][0]["dependencies"] =
        json!([{"item":"A2","at":"combine","requires":"handoff"}]);
    fixture.save();
    p12_integration::accepted(&mut fixture, "A1", "cli", &repo.base);
    let original = save(&fixture);
    let file = fixture.root.join("deliveries/A1/first.json");
    fs::remove_file(&file).unwrap();
    let missing = resume(&fixture, "A");
    assert!(rows(&missing)
        .iter()
        .any(|row| row["id"] == "A1" && row["status"] == "source_missing"));
    assert!(rows(&missing)
        .iter()
        .any(|row| row["kind"] == "unmapped_dependency"
            && row["item"] == "A1"
            && row["dependency"] == "A2"));
    assert!(!rows(&missing).iter().any(|row| row["status"] == "deleted"));
    fs::write(&file, b"invalid").unwrap();
    let invalid = resume(&fixture, "A");
    assert!(rows(&invalid)
        .iter()
        .any(|row| row["id"] == "A1" && row["status"] == "unreadable"));
    assert!(!rows(&invalid).iter().any(|row| row["status"] == "deleted"));

    fixture.batch["items"].as_array_mut().unwrap().pop();
    fixture.local["worktrees"]
        .as_object_mut()
        .unwrap()
        .remove("A2");
    fixture.save();
    assert_eq!(
        resume(&fixture, "A")["comparison"]["mode"],
        "same_revision_manifest_changed"
    );
    revise(&mut fixture, 2, 1);
    let revised = resume(&fixture, "A");
    assert!(rows(&revised).iter().any(|row| row["id"] == "A2"
        && row["status"] == "deleted"
        && row["source"] == "complete_manifest"));
    assert!(rows(&revised)
        .iter()
        .any(|row| row["item"] == "A1" && row["status"] == "missing_local_item"));

    fixture.batch["items"][0]["group"] = json!("B");
    revise(&mut fixture, 2, 1);
    let removed_group = resume(&fixture, "A");
    assert_eq!(removed_group["scope"]["selected"], 0);
    assert!(rows(&removed_group)
        .iter()
        .any(|row| row["id"] == "A2" && row["status"] == "deleted"));
    assert!(rows(&removed_group)
        .iter()
        .any(|row| row["id"] == "A1" && row["field"] == "group"));
    assert!(!rows(&removed_group).iter().any(|row| row["kind"] == "item"));

    let mut corrupt: Value = serde_json::from_slice(&original).unwrap();
    corrupt["observation"]["revision"] = json!(2);
    fixture.write("corrupt.json", &corrupt);
    cli(
        &fixture,
        "resume",
        &["--offline", "--compact", "--since", "corrupt.json"],
    )
    .assert()
    .failure();
    cli(&fixture, "resume", &["--since", "baseline.json"])
        .assert()
        .failure();
    cli(
        &fixture,
        "integration",
        &[
            "--compact",
            "--since",
            "baseline.json",
            "--record-observation",
            "cli",
        ],
    )
    .assert()
    .failure();
}

#[test]
fn comparison_cursor_binds_baseline_and_rows_beyond_first_page() {
    let mut fixture = Fixture::new();
    let repo = fixture.repo("cli", &[("README.md", "base")]);
    let work = fixture.worktree(&repo, "a", "main");
    for number in 0..35 {
        fixture.item(&format!("A{number:02}"), "cli", "a", &work, &[]);
    }
    fixture.save();
    let original = save(&fixture);
    for item in fixture.batch["items"].as_array_mut().unwrap() {
        item["owner"] = json!("assigned");
    }
    revise(&mut fixture, 2, 1);
    let args = ["--offline", "--compact", "--since", "baseline.json"];
    let mut page = compact(&fixture, "resume", &args);
    let first = page["page"]["next_cursor"].as_str().unwrap().to_owned();
    let mut changed = BTreeMap::new();
    loop {
        for row in rows(&page)
            .iter()
            .filter(|row| row["kind"] == "change" && row["field"] == "owner_label")
        {
            let id = row["id"].as_str().unwrap().to_owned();
            assert!(changed.insert(id, row["after"].clone()).is_none());
        }
        let Some(cursor) = page["page"]["next_cursor"].as_str() else {
            break;
        };
        page = compact(
            &fixture,
            "resume",
            &[&args[..], &["--cursor", cursor]].concat(),
        );
    }
    assert_eq!(changed.len(), 35);
    let path = fixture.root.join("baseline.json");
    fs::remove_file(&path).unwrap();
    save(&fixture);
    cli(
        &fixture,
        "resume",
        &[&args[..], &["--cursor", &first]].concat(),
    )
    .assert()
    .failure();
    fs::write(&path, original).unwrap();
    fixture.batch["items"][34]["owner"] = json!("different-owner");
    fixture.save();
    cli(
        &fixture,
        "resume",
        &[&args[..], &["--cursor", &first]].concat(),
    )
    .assert()
    .failure();
}

#[tokio::test]
async fn group_online_reports_owner_and_history_separately_and_respects_denials() {
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let url = server.uri();
    let host = url.strip_prefix("http://").unwrap();
    let mut fixture = Fixture::new();
    let repo = fixture.repo("cli", &[("README.md", "base")]);
    let work = fixture.worktree(&repo, "a", "main");
    fixture.item("A1", "cli", "a", &work, &[]);
    fixture.batch["items"][0]["task_id"] = json!("task-a");
    fixture.batch["repos"][0]["kind"] = json!("ironforge");
    fixture.batch["repos"][0]["identity"] = json!(format!("{host}/example/client"));
    fixture.batch["repos"][0]["repo_id"] = json!(31);
    fixture.save();
    let saved = save(&fixture);
    let base = "/api/v1/repos/example/client";
    let collab = format!("{base}/collaboration");
    let task = format!("{collab}/tasks/task-a");
    let owner = "c923c462-77f0-4026-9dbb-eed123958737";
    let recipient = "eac95858-a201-4e76-b274-262b3faab9ba";
    let birth = json!({"id":"task-a","version":2,"status":"open","branch":"a",
        "owner_session_id":owner,"description":"restricted description"});
    Mock::given(method("GET"))
        .and(path(base))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"name":"client","id":31})))
        .mount(&server)
        .await;
    for (section, data) in [
        (
            "handoffs",
            json!({"items":[
            {"id":"received-a","task_id":"task-a","status":"accepted","accepted_at":"2026-01-01T00:01:00Z","to_session_id":recipient,
                "summary":"restricted handoff"},
            {"id":"received-b","task_id":"task-a","status":"accepted","accepted_at":"2026-01-02T00:01:00Z","to_session_id":recipient}],
            "next_cursor":"hidden-handoff-cursor"}),
        ),
        (
            "questions",
            json!({"items":[{"id":"question-a","task_id":"task-a","status":"open","body":"restricted question"}],
            "next_cursor":"hidden-question-cursor"}),
        ),
        (
            "decisions",
            json!({"items":[{"id":"decision-a","task_id":"task-a","status":"active","context_freshness":"stale","rationale":"restricted rationale"},
            {"id":"decision-old","task_id":"task-a","status":"superseded"}],"next_cursor":null}),
        ),
        (
            "takeovers",
            json!({"items":[{"id":"takeover-a","task_id":"task-a","outcome":"claimed",
            "new_task_version":2,"to_session_id":owner,"reason":"restricted reason"}],"next_cursor":null}),
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(format!("{task}/{section}")))
            .and(query_param("limit", "10"))
            .respond_with(ResponseTemplate::new(200).set_body_json(data))
            .mount(&server)
            .await;
    }
    let read = |online: bool| {
        let args = ["--compact", "--since", "baseline.json", "--for-group", "A1"];
        let mut command = cli(&fixture, "resume", &args);
        if online {
            command.arg("--ironforge");
        }
        let output = command
            .env("IRONFORGE_URL", &url)
            .env("IRONFORGE_PAT", "fixture-token")
            .output()
            .unwrap();
        assert!(output.stdout.len() <= 8192);
        let text = String::from_utf8_lossy(&output.stdout);
        for secret in [
            "restricted",
            "hidden-handoff-cursor",
            "hidden-question-cursor",
            recipient,
        ] {
            assert!(!text.contains(secret), "leaked {secret}: {text}");
        }
        report(output, 0)
    };
    let task_mock = Mock::given(method("GET"))
        .and(path(&task))
        .respond_with(ResponseTemplate::new(200).set_body_json(birth.clone()))
        .mount_as_scoped(&server)
        .await;
    for (state, code, claim) in [
        ("online", "SESSION_ONLINE", "coordinate_with_owner"),
        ("offline", "SESSION_OFFLINE", "coordinate_with_owner"),
        ("ended", "SESSION_ENDED", "may_request"),
        ("expired", "SESSION_EXPIRED", "may_request"),
    ] {
        let diagnosis = Mock::given(method("GET")).and(path(format!("{collab}/diagnostics")))
            .and(query_param("task_id", "task-a"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "authority":"derived_from_records","subject":{"id":"task-a","type":"task"},"findings":[
                    {"code":"TASK_DECLARED_STATE","confidence":"established","source":{"id":"task-a"},
                    "details":{"version":2,"status":"open"}},
                    {"code":code,"confidence":"established","source":{"record":"agent_session","id":owner},
                    "details":{"role":"owner","state":state}}
                ]
            }))).expect(1).mount_as_scoped(&server).await;
        let observed = read(true);
        let item = rows(&observed)
            .iter()
            .find(|row| row["kind"] == "item")
            .unwrap();
        assert_eq!(item["owner"]["session_id"], owner);
        assert_eq!(item["owner"]["session_state"], state);
        assert_eq!(item["owner"]["claim"], claim);
        assert_eq!(item["platform_handoff"]["id"], "received-b");
        assert_eq!(item["platform_handoff"]["complete"], false);
        assert!(rows(&observed)
            .iter()
            .any(|row| row["section"] == "questions" && row["status"] == "partial"));
        assert!(rows(&observed)
            .iter()
            .any(|row| row["record"]["id"] == "question-a"));
        assert!(rows(&observed)
            .iter()
            .any(|row| row["record"]["id"] == "decision-a"
                && row["record"]["context_freshness"] == "stale"));
        assert!(rows(&observed)
            .iter()
            .any(|row| row["record"]["status"] == "taken_over"));
        assert!(!observed.to_string().contains("decision-old"));
        assert!(!rows(&observed).iter().any(|row| row["status"] == "deleted"));
        drop(diagnosis);
    }
    let old_server = read(true);
    assert!(rows(&old_server)
        .iter()
        .any(|row| row["owner"]["session_state"] == "unverified"
            && row["owner"]["session_id"] == owner));
    drop(task_mock);
    let unassigned = Mock::given(method("GET"))
        .and(path(&task))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":"task-a","version":3,"status":"open","branch":"a","owner_session_id":null,
        })))
        .mount_as_scoped(&server)
        .await;
    let no_owner = read(true);
    assert!(rows(&no_owner).iter().any(
        |row| row["owner"]["status"] == "unassigned" && row["owner"]["claim"] == "may_request"
    ));
    assert!(!rows(&no_owner)
        .iter()
        .any(|row| row["record"]["status"] == "taken_over"));
    drop(unassigned);
    let denied = Mock::given(method("GET"))
        .and(path(&task))
        .respond_with(ResponseTemplate::new(403).set_body_string("restricted"))
        .mount_as_scoped(&server)
        .await;
    let unreadable = read(true);
    assert!(rows(&unreadable)
        .iter()
        .any(|row| row["section"] == "questions" && row["status"] == "unavailable"));
    for old in [
        owner,
        "received-b",
        "question-a",
        "decision-a",
        "takeover-a",
    ] {
        assert!(!unreadable.to_string().contains(old));
    }
    assert!(!rows(&unreadable)
        .iter()
        .any(|row| row["status"] == "deleted"));
    drop(denied);

    let before = server.received_requests().await.unwrap().len();
    let offline = read(false);
    assert!(rows(&offline)
        .iter()
        .any(|row| row["section"] == "questions" && row["status"] == "not_queried"));
    assert_eq!(server.received_requests().await.unwrap().len(), before);
    assert_eq!(saved, fs::read(fixture.root.join("baseline.json")).unwrap());
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|request| request.method.as_str() == "GET"));
}

#[test]
fn integration_since_reports_candidate_and_preserves_original_record() {
    let mut fixture = Fixture::new();
    let repo = fixture.repo("cli", &[("README.md", "base"), ("Cargo.lock", "fixture")]);
    let work = fixture.worktree(&repo, "topic", "main");
    edit(&work, &[("README.md", "change")]);
    let head = commit(&work);
    fixture.item("A1", "cli", "topic", &work, &["README.md"]);
    fixture.save();
    p12_integration::accepted(&mut fixture, "A1", "cli", &head);
    let original = save(&fixture);
    let recorded = report(
        cli(
            &fixture,
            "integration",
            &["--record-candidate", &format!("cli={head}")],
        )
        .output()
        .unwrap(),
        0,
    );
    let manifest = recorded["manifest_digest"]
        .as_str()
        .unwrap()
        .strip_prefix("sha256:")
        .unwrap();
    let path = fixture
        .root
        .join("p1/integration")
        .join(manifest)
        .join("state.json");
    let state = fs::read(&path).unwrap();
    let diff = compact(
        &fixture,
        "integration",
        &["--offline", "--compact", "--since", "baseline.json"],
    );
    assert_eq!(change(&diff, "candidate", "oid")["after"], head);
    assert_eq!(change(&diff, "candidate", "oid")["recheck"], true);
    assert_eq!(fs::read(&path).unwrap(), state);
    assert_eq!(
        fs::read(fixture.root.join("baseline.json")).unwrap(),
        original
    );
}
