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
    let view = f.json(&["run", "view", &id, "--job", "inspect"], None, 0);
    assert_eq!(view["pipeline"]["id"], first["pipeline"]["id"]);
    let logs = f.run(&["run", "view", &id, "--job", "inspect", "--log"], None, 0);
    assert!(String::from_utf8_lossy(&logs.stdout).contains("trace-from-inspect"));
    let single = f.json(&["run", "rerun", &id, "--job", "inspect"], None, 0);
    assert!(single.is_object());
    assert_eq!(watch(true)["pipeline"]["attempt"], 2);
    let old = f.json(&["run", "view", &id, "--attempt", "1"], None, 0);
    assert_eq!(old["pipeline"]["attempt"], 1);
    let batch = f.json(&["run", "rerun", &id, "--failed"], None, 0);
    assert_eq!(batch["complete"], true);
    assert_eq!(watch(true)["pipeline"]["attempt"], 3);
    let runs = f.json(&["ci", "runs", "--commit", &commit], None, 0);
    assert_eq!(runs.as_array().unwrap().len(), 1);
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
