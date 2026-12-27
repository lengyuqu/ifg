//! Exact cache-key lookup against archives written by the embedded or external Runner.

#[path = "support/runner_fixture.rs"]
mod runner_fixture;

use ifg_client::Method;
use runner_fixture::{issue_pat, register, Fixture};
use serde_json::{json, Value};

const KEY: &str = "build-primary";
const HASH: &str = "46483557732af1a3550a8b21226e1f9bb7728b71895434f87d58f4e489a1253d";
const TEMPLATE: &str = "build-${CACHE_FLAVOR}";
const OTHER_KEY: &str = "build-primary-other";

#[tokio::test]
#[ignore = "requires a disposable build-identified IronForge with an executing runner"]
async fn exact_key_lookup_respects_expansion_refs_and_repository_permissions() {
    let fixture = Fixture::new().await;
    fixture.run(&["variable", "set", "CACHE_FLAVOR", "primary"], None, 0);
    let commit = fixture.push(
        ".ironforge-ci.yml",
        r#"
target:
  cache: { key: 'build-${CACHE_FLAVOR}', paths: [target.bin] }
  script: ["printf primary > target.bin"]
neighbor:
  cache: { key: build-primary-other, paths: [neighbor.bin] }
  script: ["head -c 8192 /dev/zero > neighbor.bin"]
"#,
    );
    let pipeline = fixture.find_run(&commit).await;
    fixture.run(&["ci", "wait", &pipeline, "--timeout", "75"], None, 0);

    let list = |filters: &[&str]| {
        let args = [&["cache", "list", "--json"][..], filters].concat();
        let output = fixture.run(&args, None, 0);
        for stream in [&output.stdout, &output.stderr] {
            let text = String::from_utf8_lossy(stream);
            assert!(!text.contains(KEY));
            assert!(!text.contains(TEMPLATE));
        }
        serde_json::from_slice::<Vec<Value>>(&output.stdout).unwrap()
    };

    let all = list(&["--sort", "size_in_bytes", "--order", "desc"]);
    assert_eq!(all.len(), 2);
    assert_ne!(all[0]["key_hash"], HASH);
    assert_eq!(all[1]["key_hash"], HASH);
    assert_eq!(list(&["--key", OTHER_KEY]), all[..1]);
    assert_eq!(
        list(&[
            "--key",
            KEY,
            "--sort",
            "size_in_bytes",
            "--order",
            "desc",
            "--limit",
            "1",
        ]),
        all[1..]
    );
    assert_eq!(list(&["--key-hash", &HASH.to_ascii_uppercase()]), all[1..]);
    for nonmatch in [TEMPLATE, "build-", "build-missing"] {
        assert!(list(&["--key", nonmatch]).is_empty());
    }
    let main = list(&["--ref", "main", "--name", KEY]);
    assert_eq!(main.len(), 1);
    assert_eq!(main[0]["id"], all[1]["id"]);
    assert_eq!(main[0]["ref_scope"], "exclusive");

    fixture
        .client
        .raw(
            Method::POST,
            &format!("repos/{}/refs/branches", fixture.repo),
            Some(&json!({"name": "topic", "source": "refs/heads/main"})),
        )
        .await
        .unwrap();
    fixture.run(
        &[
            "ci",
            "run",
            "--ref",
            "refs/heads/topic",
            "--wait",
            "--timeout",
            "75",
        ],
        None,
        0,
    );
    for reference in ["main", "refs/heads/topic"] {
        let shared = list(&[
            "--key-hash",
            HASH,
            "--ref",
            reference,
            "--min-size",
            "1",
            "--max-size",
            "2048",
            "--limit",
            "1",
        ]);
        assert_eq!(shared.len(), 1);
        assert_eq!(shared[0]["id"], main[0]["id"]);
        assert_eq!(shared[0]["ref_scope"], "shared");
    }
    assert!(list(&["--key", KEY, "--ref", "unobserved"]).is_empty());

    let (_, reader) = register(&fixture.url, "cache-reader").await;
    let reader_id = reader.users().me().await.unwrap().id;
    fixture
        .client
        .raw(
            Method::POST,
            &format!("repos/{}/collaborators", fixture.repo),
            Some(&json!({"user_id": reader_id, "permission": "read"})),
        )
        .await
        .unwrap();
    let reader_pat = issue_pat(&reader).await;
    fixture.run_as(&reader_pat, &["repo", "view", "--json"], None, 0);
    for filters in [
        &["--key", KEY][..],
        &["--key-hash", HASH, "--ref", "main"][..],
    ] {
        let args = [&["cache", "list", "--json"][..], filters].concat();
        let refused = fixture.run_as(&reader_pat, &args, None, 4);
        assert!(refused.stdout.is_empty());
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(stderr.contains("repository admin access required"));
        assert!(!stderr.contains(KEY));
    }

    fixture.cleanup().await;
}
