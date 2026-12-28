//! Run the new command paths against a pipeline created by a real Git push.
#[path = "support/runner_fixture.rs"]
mod runner_fixture;
use runner_fixture::Fixture;

#[tokio::test]
#[ignore = "requires a disposable build-identified IronForge and a runner"]
async fn run_list_view_watch_and_rerun_do_not_implicitly_dispatch() {
    let f = Fixture::new().await;
    let commit = f.push(
        ".ironforge-ci.yml",
        "inspect:\n  script:\n    - echo trace-from-inspect\n    - exit 7\n",
    );
    let id = f.find_run(&commit).await;
    let watch = |status| {
        let mut args = vec!["run", "watch", &id, "--interval", "1", "--timeout", "90"];
        if status {
            args.push("--exit-status");
        }
        f.json(&args, None, i32::from(status))
    };
    let first = watch(false);
    assert_eq!(first["pipeline"]["status"], "failed");
    assert_eq!(watch(true)["pipeline"]["id"], first["pipeline"]["id"]);
    f.run(&["ci", "watch", &id, "--timeout", "30"], None, 1);
    let one = f.json(&["run", "list", "--commit", &commit, "-L", "1"], None, 0);
    assert_eq!(one[0]["id"], first["pipeline"]["id"]);
    let view = f.json(&["run", "view", &id, "-j", "inspect"], None, 0);
    assert_eq!(view["pipeline"]["id"], first["pipeline"]["id"]);
    let job_id = view["stages"][0]["jobs"][0]["id"].as_i64().unwrap();
    let logs = f.run(
        &["run", "view", &id, "-j", &job_id.to_string(), "--log"],
        None,
        0,
    );
    assert!(String::from_utf8_lossy(&logs.stdout).contains("trace-from-inspect"));
    let single = f.json(&["run", "rerun", &id, "-j", &job_id.to_string()], None, 0);
    assert!(single.is_object());
    let rerun = watch(true);
    assert_eq!(rerun["pipeline"]["attempt"], 2);
    assert_eq!(rerun["pipeline"]["attempt_source"]["job_id"], job_id);
    let old = f.json(&["run", "view", &id, "-a", "1"], None, 0);
    assert_eq!(old["pipeline"]["attempt"], 1);
    assert_eq!(old["pipeline"]["id"], first["pipeline"]["id"]);
    assert_eq!(old["stages"][0]["jobs"][0]["id"], job_id);
    let batch = f.json(&["run", "rerun", &id, "--failed"], None, 0);
    assert_eq!(batch["complete"], true);
    assert_eq!(watch(true)["pipeline"]["attempt"], 3);
    let runs = f.json(&["ci", "runs", "--commit", &commit], None, 0);
    assert_eq!(runs.as_array().unwrap().len(), 1);
    let whole = f.json(&["run", "rerun", &id], None, 0);
    let new_id = whole["id"].as_i64().unwrap().to_string();
    assert_ne!(id, new_id);
    let latest = f.json(
        &["run", "watch", &new_id, "-i", "1", "--timeout", "90"],
        None,
        0,
    );
    assert_eq!(latest["pipeline"]["attempt"], 4);
    let original = f.json(&["run", "view", &new_id, "-a", "1"], None, 0);
    assert_eq!(original["pipeline"]["id"], first["pipeline"]["id"]);
    let runs = f.json(&["run", "list", "-c", &commit], None, 0);
    assert_eq!(runs.as_array().unwrap().len(), 2);
    f.cleanup().await;
}

#[tokio::test]
#[ignore = "requires a disposable build-identified IronForge and a runner"]
async fn cancel_and_confirm_delete_preserve_run_identity() {
    let f = Fixture::new().await;
    let commit = f.push(".ironforge-ci.yml", "slow:\n  script: [\"sleep 90\"]\n");
    let id = f.find_run(&commit).await;
    f.run(&["run", "delete", &id], None, 2);
    f.run(&["run", "cancel", &id], None, 0);
    let stopped = f.json(
        &[
            "run",
            "watch",
            &id,
            "--interval",
            "1",
            "--timeout",
            "60",
            "--exit-status",
        ],
        None,
        1,
    );
    assert_eq!(stopped["pipeline"]["status"], "canceled");
    let removed = f.json(&["run", "delete", &id, "--yes"], None, 0);
    assert_eq!(removed["deleted"], true);
    assert_eq!(removed["id"].as_i64().unwrap().to_string(), id);
    assert_eq!(
        f.json(&["ci", "runs", "--commit", &commit], None, 0)
            .as_array()
            .unwrap()
            .len(),
        0
    );
    f.cleanup().await;
}
