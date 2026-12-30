use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{git, output_json, p12_dispatch, read, status, Fixture};

fn prepared(f: &Fixture, url: &str, binding: Option<&str>, mixed: bool) {
    status(&f.init("dual-repo", &[]), 0);
    let repos = [(&f.srv, "anchor"), (&f.cli, "target")];
    let repos = if mixed { &repos[..1] } else { &repos[..] };
    for (root, repo) in repos {
        git(
            root,
            &[
                "remote",
                "set-url",
                "origin",
                &format!("{url}/git/owner/{repo}.git"),
            ],
        );
    }
    let host = url.trim_start_matches("http://");
    f.update_spec(|spec| {
        for (index, (_, name)) in repos.iter().enumerate() {
            let repo = &mut spec["manifest"]["repos"][index];
            repo["kind"] = json!("ironforge");
            repo["identity"] = json!(format!("{host}/owner/{name}"));
            repo["repo_id"] = json!(index + 1);
        }
        spec["manifest"]["anchor"] = json!("srv");
        if let Some(binding) = binding {
            spec["manifest"]["platform_binding"] = json!(binding);
        }
    });
    status(&f.apply(&f.preview()), 0);
}

fn mapping(f: &Fixture, dispatch: &mut p12_dispatch::Fixture, binding: &str) {
    dispatch.batch = f.batch.clone();
    let template = read(&dispatch.mapping)["items"][0].clone();
    let manifest = read(&f.batch.join("batch.json"));
    let mut map = read(&dispatch.mapping);
    map["binding"] = json!(binding);
    map["items"] = json!(manifest["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            let mut row = template.clone();
            row["item"] = item["id"].clone();
            row
        })
        .collect::<Vec<_>>());
    fs::write(&dispatch.mapping, serde_json::to_vec(&map).unwrap()).unwrap();
}

fn verify(f: &Fixture, stage: &str) -> Value {
    output_json(&f.run(&[
        "collab",
        "verify",
        "--batch",
        f.batch.to_str().unwrap(),
        "--stage",
        stage,
        "--offline",
    ]))
}

fn has_reason(report: &Value, code: &str) -> bool {
    report["items"].as_array().unwrap().iter().any(|item| {
        item["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason["code"] == code)
    })
}

fn approve(f: &Fixture) {
    let local = read(&f.batch.join("local.json"));
    let manifest = read(&f.batch.join("batch.json"));
    let command = |verb, extra: &[&str]| {
        let mut args = vec![
            "collab",
            "batch",
            verb,
            "--batch",
            f.batch.to_str().unwrap(),
        ];
        args.extend_from_slice(extra);
        let out = f.run(&args);
        status(&out, 0);
        output_json(&out)
    };
    for ids in [["A1", ""], ["B1", "B2"], ["C1", "C2"]] {
        let root = Path::new(local["worktrees"][ids[0]].as_str().unwrap());
        if manifest["revision"] == 1 {
            fs::create_dir_all(root.join("docs")).unwrap();
            for id in ids.into_iter().filter(|id| !id.is_empty()) {
                let item = manifest["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|item| item["id"] == id)
                    .unwrap();
                fs::write(
                    root.join(item["paths"][0].as_str().unwrap()),
                    format!("# {id}\n"),
                )
                .unwrap();
            }
            git(root, &["add", "docs"]);
            git(root, &["commit", "-m", "Document the group"]);
        }
        let run = command(
            "check",
            &[
                "--item",
                ids[0],
                "--run",
                "docs",
                "--trust-worktree",
                root.to_str().unwrap(),
            ],
        );
        let run_id = run["run_id"].as_str().unwrap();
        for id in ids.into_iter().filter(|id| !id.is_empty()) {
            let submission = command("submit", &["--item", id, "--run-id", run_id]);
            let attempt = submission["attempt_id"].as_str().unwrap();
            let review = command("review", &["--item", id, "--attempt", attempt]);
            command(
                "review",
                &[
                    "--item",
                    id,
                    "--attempt",
                    attempt,
                    "--accept",
                    review["review_digest"].as_str().unwrap(),
                    "--reviewer",
                    "Coordinator",
                    "--reason",
                    "Check documented paths",
                ],
            );
        }
    }
}

fn online(f: &Fixture, url: &str) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_ifg"))
        .env("IRONFORGE_CONFIG_DIR", f.root.join("empty-config"))
        .env("IRONFORGE_URL", url)
        .env("IRONFORGE_PAT", "test-account-private-token")
        .args(["--no-input", "collab", "verify", "--batch"])
        .arg(&f.batch)
        .output()
        .unwrap();
    output_json(&output)
}

#[tokio::test]
async fn declared_required_binding_blocks_only_ironforge_items_before_dispatch() {
    let (server, state) = p12_dispatch::start().await;
    let f = Fixture::new();
    prepared(&f, &server.uri(), Some("required"), true);
    approve(&f);
    assert!(has_reason(
        &verify(&f, "combine"),
        "PLATFORM_BINDING_PENDING"
    ));
    assert_eq!(verify(&f, "combine")["counts"]["ready"], 4);
    assert_eq!(verify(&f, "handoff")["counts"]["ready"], 5);
    assert_eq!(state.write_count(), 0);
}

#[tokio::test]
async fn optional_dispatch_and_legacy_manual_delivery_can_combine() {
    let (server, state) = p12_dispatch::start().await;
    let f = Fixture::new();
    prepared(&f, &server.uri(), None, false);
    approve(&f);
    assert_eq!(verify(&f, "combine")["verdict"], "ready");
    let mut dispatch = p12_dispatch::Fixture::new(&server.uri(), 1);
    mapping(&f, &mut dispatch, "optional");
    let preview = dispatch.preview();
    let approval = preview["plan_digest"].as_str().unwrap();
    let applied = dispatch.run(&dispatch.original, &["--apply", approval], 0);
    assert_eq!(applied["publication_pending"], false);
    assert_eq!(verify(&f, "combine")["verdict"], "ready");
    assert_eq!(state.write_count(), 11);
}

#[tokio::test]
async fn legacy_required_dispatch_blocks_combine_after_apply() {
    let (server, state) = p12_dispatch::start().await;
    let f = Fixture::new();
    prepared(&f, &server.uri(), None, false);
    approve(&f);
    let mut dispatch = p12_dispatch::Fixture::new(&server.uri(), 1);
    mapping(&f, &mut dispatch, "required");
    let preview = dispatch.preview();
    let approval = preview["plan_digest"].as_str().unwrap();
    assert_eq!(verify(&f, "combine")["verdict"], "ready");
    assert!(!has_reason(
        &verify(&f, "combine"),
        "PLATFORM_BINDING_PENDING"
    ));
    let applied = dispatch.run(&dispatch.original, &["--apply", approval], 0);
    assert_eq!(applied["publication_pending"], true);
    assert_eq!(state.write_count(), 11);
    assert!(has_reason(
        &verify(&f, "combine"),
        "PLATFORM_BINDING_PENDING"
    ));
    assert!(!has_reason(
        &verify(&f, "handoff"),
        "PLATFORM_BINDING_PENDING"
    ));
    let journal = f.batch.join("p1/dispatch/journal.json");
    let valid_journal = fs::read(&journal).unwrap();
    let mut bad_journal = read(&journal);
    bad_journal["record_digest"] = json!(approval);
    fs::write(&journal, serde_json::to_vec(&bad_journal).unwrap()).unwrap();
    assert!(has_reason(
        &verify(&f, "combine"),
        "DISPATCH_RECORD_INVALID"
    ));
    fs::write(&journal, valid_journal).unwrap();
    let integration = output_json(&f.run(&[
        "collab",
        "batch",
        "integration",
        "--batch",
        f.batch.to_str().unwrap(),
        "--offline",
    ]));
    assert_eq!(integration["stages"][0]["id"], "delivery");
    assert_eq!(integration["stages"][0]["verdict"], "blocked");
    let resume = output_json(&f.run(&[
        "collab",
        "resume",
        "--batch",
        f.batch.to_str().unwrap(),
        "--stage",
        "combine",
        "--offline",
    ]));
    assert!(has_reason(&resume, "PLATFORM_BINDING_PENDING"));
    let strict = f.run(&[
        "collab",
        "batch",
        "preflight",
        "--batch",
        f.batch.to_str().unwrap(),
        "--strict",
        "--offline",
    ]);
    status(&strict, 1);
    assert!(output_json(&strict)["repositories"][0]["issues"]
        .as_array()
        .unwrap()
        .iter()
        .any(|issue| issue["code"] == "PLATFORM_BINDING_PENDING"));

    dispatch.run(&dispatch.original, &["--publish", approval], 0);
    let prior = online(&f, &server.uri());
    assert_eq!(prior["counts"]["ready"], 0);
    assert!(has_reason(&prior, "EVIDENCE_OUTDATED"));
    // Repeat the checks on the same commits under the published manifest.
    approve(&f);
    assert_eq!(online(&f, &server.uri())["verdict"], "ready");
    state.remove_link();
    assert_eq!(online(&f, &server.uri())["verdict"], "unknown");
}

#[tokio::test]
async fn dispatch_publication_synchronizes_prepare_and_repairs_owned_files() {
    let (server, state) = p12_dispatch::start().await;
    let f = Fixture::new();
    prepared(&f, &server.uri(), None, false);
    let mut dispatch = p12_dispatch::Fixture::new(&server.uri(), 1);
    mapping(&f, &mut dispatch, "required");
    let before = read(&f.batch.join("local.json"));
    let preview = dispatch.preview();
    let approval = preview["plan_digest"].as_str().unwrap();
    dispatch.run(&dispatch.original, &["--apply", approval], 0);
    let old_manifest = fs::read(f.batch.join("batch.json")).unwrap();
    let old_plan = fs::read(f.batch.join("p1/plan.json")).unwrap();
    let old_brief = fs::read(f.batch.join("p1/briefs/B.md")).unwrap();
    let original_prepare_approval = f.preview()["plan_digest"].as_str().unwrap().to_owned();
    let tree = Path::new(before["worktrees"]["A1"].as_str().unwrap());
    let dirt = tree.join("user-wip");
    fs::write(&dirt, "keep local work").unwrap();

    let wrong = format!("sha256:{}", "a".repeat(64));
    let rejected = dispatch.output(&dispatch.original, &["--publish", &wrong]);
    status(&rejected, 1);
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("PLAN_CHANGED"));

    let brief = f.batch.join("p1/briefs/B.md");
    fs::write(&brief, "coordinator notes").unwrap();
    let refused = dispatch.output(&dispatch.original, &["--publish", approval]);
    status(&refused, 1);
    assert!(String::from_utf8_lossy(&refused.stderr).contains("managed output changed"));
    assert_eq!(fs::read(&brief).unwrap(), b"coordinator notes");
    assert_eq!(fs::read(f.batch.join("batch.json")).unwrap(), old_manifest);
    fs::write(&brief, &old_brief).unwrap();
    fs::remove_file(f.batch.join("p1/plan.json")).unwrap();

    let published = dispatch.run(&dispatch.original, &["--publish", approval], 0);
    assert_eq!(published["publication"]["revision"], 2);
    let batch = read(&f.batch.join("batch.json"));
    assert_eq!(read(&f.batch.join("p1/plan.json"))["revision"], 2);
    assert_eq!(read(&f.batch.join("local.json")), before);
    assert_eq!(fs::read_to_string(&dirt).unwrap(), "keep local work");
    let mut latest = f.preview();
    assert_eq!(latest["revision"], 2);
    let rollback = f.prepare(&["--apply", &original_prepare_approval]);
    status(&rollback, 1);
    assert!(String::from_utf8_lossy(&rollback.stderr).contains("PLAN_CHANGED"));

    let imported = f.root.join("published-spec.json");
    let output = f.run(&[
        "collab",
        "batch",
        "init",
        "--import",
        f.batch.join("batch.json").to_str().unwrap(),
        "--out",
        imported.to_str().unwrap(),
        "--record-root",
        f.root.to_str().unwrap(),
        "--worktree-root",
        f.trees.to_str().unwrap(),
        "--repo-root",
        &format!("srv={}", f.srv.display()),
        "--repo-root",
        &format!("cli={}", f.cli.display()),
    ]);
    status(&output, 0);
    let newer = f.run(&[
        "collab",
        "batch",
        "prepare",
        "--spec",
        imported.to_str().unwrap(),
        "--batch",
        f.batch.to_str().unwrap(),
    ]);
    status(&newer, 0);
    assert_eq!(output_json(&newer)["plan_digest"], latest["plan_digest"]);

    // Simulate the interruption after recording publication intent but
    // before installing the new manifest.
    fs::write(f.batch.join("batch.json"), old_manifest).unwrap();
    assert!(has_reason(
        &verify(&f, "combine"),
        "PLATFORM_BINDING_PENDING"
    ));
    let retry = dispatch.run(&dispatch.original, &["--publish", approval], 0);
    assert_eq!(retry["publication"]["revision"], 2);

    // Simulate an interrupted transition, after writing the new manifest
    // and only part of its derived files.
    fs::write(f.batch.join("p1/plan.json"), old_plan).unwrap();
    fs::write(f.batch.join("p1/briefs/B.md"), old_brief).unwrap();
    fs::remove_file(f.batch.join("p1/briefs/C.md")).unwrap();
    // Older clients updated only the manifest and recorded its digest.
    let journal = f.batch.join("p1/dispatch/journal.json");
    let mut legacy = read(&journal);
    let data = &mut legacy["data"];
    data.as_object_mut().unwrap().remove("prepared_plan_digest");
    let publication = data["publication"].as_object_mut().unwrap();
    publication.remove("bindings");
    publication.remove("previous_prepare_digest");
    legacy["record_digest"] = json!(format!(
        "sha256:{:x}",
        Sha256::digest(serde_json::to_vec(data).unwrap())
    ));
    fs::write(&journal, serde_json::to_vec(&legacy).unwrap()).unwrap();
    assert!(has_reason(
        &verify(&f, "combine"),
        "PLATFORM_PUBLICATION_INCOMPLETE"
    ));
    latest = f.preview();
    assert_eq!(latest["revision"], 2);
    status(&f.apply(&latest), 0);

    for item in batch["items"].as_array().unwrap() {
        let brief = fs::read_to_string(
            f.batch
                .join(format!("p1/briefs/{}.md", item["group"].as_str().unwrap())),
        )
        .unwrap();
        assert!(brief.contains("revision 2"));
        assert!(brief.contains(batch["group_id"].as_str().unwrap()));
        assert!(brief.contains(item["task_id"].as_str().unwrap()));
    }
    let upgraded = dispatch.run(&dispatch.original, &["--publish", approval], 0);
    assert_eq!(upgraded["publication"]["revision"], 2);
    let repeated = dispatch.run(&dispatch.original, &["--publish", approval], 0);
    assert_eq!(repeated["writes_performed"], false);
    assert_eq!(state.write_count(), 11);
}
