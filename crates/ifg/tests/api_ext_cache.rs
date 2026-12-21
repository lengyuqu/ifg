mod api_ext_support;

use api_ext_support::{anonymous, files_under, stderr_text, with_token};
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn public_get(_server: &MockServer, endpoint: &str, body: &str) -> Mock {
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/{endpoint}")))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
}

fn cache_files(home: &TempDir) -> Vec<std::path::PathBuf> {
    files_under(home.path())
        .into_iter()
        .filter(|p| p.extension().is_some_and(|ext| ext == "cache"))
        .collect()
}

#[tokio::test]
async fn anonymous_public_get_hits_expires_and_skips_with_no_cache() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    public_get(&server, "public", "body-v1")
        .mount(&server)
        .await;

    let first = anonymous(&server, &home)
        .args(["api", "public", "--cache", "60s"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(first.stdout, b"body-v1");
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    let files = cache_files(&home);
    assert_eq!(files.len(), 1, "{files:?}");
    let name = files[0].file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        name.len() == 70
            && name.ends_with(".cache")
            && name[..64].chars().all(|c| c.is_ascii_hexdigit()),
        "cache file name must be a hash: {name}"
    );

    let hit = anonymous(&server, &home)
        .args(["api", "public", "--cache", "60s"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(hit.stdout, b"body-v1");
    assert_eq!(server.received_requests().await.unwrap().len(), 1);

    let skipped = anonymous(&server, &home)
        .args(["api", "public", "--cache", "60s", "--no-cache"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(skipped.stdout, b"body-v1");
    assert_eq!(server.received_requests().await.unwrap().len(), 2);

    // The old entry remains valid for a normal call.
    anonymous(&server, &home)
        .args(["api", "public", "--cache", "60s"])
        .assert()
        .success();
    assert_eq!(server.received_requests().await.unwrap().len(), 2);

    // A later response with a short TTL expires and is replaced.
    public_get(&server, "short", "short-v1")
        .mount(&server)
        .await;
    anonymous(&server, &home)
        .args(["api", "short", "--cache", "40ms"])
        .assert()
        .success();
    let count_before = server.received_requests().await.unwrap().len();
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    anonymous(&server, &home)
        .args(["api", "short", "--cache", "60s"])
        .assert()
        .success();
    assert_eq!(
        server.received_requests().await.unwrap().len(),
        count_before + 1
    );
    anonymous(&server, &home)
        .args(["api", "short", "--cache", "60s"])
        .assert()
        .success();
    assert_eq!(
        server.received_requests().await.unwrap().len(),
        count_before + 1
    );

    // Cache works with output filters and can be populated silently.
    public_get(&server, "filtered", r#"{"v":7}"#)
        .mount(&server)
        .await;
    let jq = anonymous(&server, &home)
        .args(["api", "filtered", "--cache", "60s", "--jq", ".v"])
        .assert()
        .success()
        .get_output()
        .clone();
    // jq writes native line endings on Windows.
    assert!(matches!(jq.stdout.as_slice(), b"7\n" | b"7\r\n"));
    let json = anonymous(&server, &home)
        .args(["api", "filtered", "--cache", "60s", "--json"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(
        serde_json::from_slice::<Value>(&json.stdout).unwrap(),
        json!({"v": 7})
    );
    let templated = anonymous(&server, &home)
        .args(["-q", "{{.v}}", "api", "filtered", "--cache", "60s"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(templated.stdout, b"7\n");
    assert_eq!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.url.path() == "/api/v1/filtered")
            .count(),
        1
    );

    public_get(&server, "silent", "silent-body")
        .mount(&server)
        .await;
    let silent = anonymous(&server, &home)
        .args(["api", "silent", "--cache", "60s", "--silent"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert!(silent.stdout.is_empty());
    let after_silent = anonymous(&server, &home)
        .args(["api", "silent", "--cache", "60s"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(after_silent.stdout, b"silent-body");
    assert_eq!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.url.path() == "/api/v1/silent")
            .count(),
        1
    );
}

#[tokio::test]
async fn credentialed_cookie_and_custom_header_requests_bypass_cache() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    public_get(&server, "private", "private-v1")
        .mount(&server)
        .await;

    let token_a = "ifp_account_a_secret_token";
    let token_b = "ifp_account_b_secret_token";
    Mock::given(method("GET"))
        .and(path("/api/v1/whoami"))
        .and(header("authorization", format!("Bearer {token_a}")))
        .respond_with(ResponseTemplate::new(200).set_body_string("alice"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/whoami"))
        .and(header("authorization", format!("Bearer {token_b}")))
        .respond_with(ResponseTemplate::new(200).set_body_string("bob"))
        .mount(&server)
        .await;

    for token in [token_a, token_b, token_a] {
        let out = with_token(&server, &home, token)
            .args(["api", "whoami", "--cache", "60s"])
            .assert()
            .success()
            .get_output()
            .clone();
        let expected = if token == token_a { "alice" } else { "bob" };
        assert_eq!(out.stdout, expected.as_bytes());
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
    assert!(cache_files(&home).is_empty());
    for file in files_under(home.path()) {
        let content = std::fs::read(&file).unwrap_or_default();
        for token in [token_a, token_b] {
            assert!(!content.windows(token.len()).any(|w| w == token.as_bytes()));
            assert!(!file.to_string_lossy().contains(token));
        }
    }

    let cookie_home = TempDir::new().unwrap();
    for _ in 0..2 {
        let out = anonymous(&server, &cookie_home)
            .args([
                "api",
                "private",
                "-H",
                "Cookie: session=secret_cookie_value",
                "--cache",
                "60s",
            ])
            .assert()
            .success()
            .get_output()
            .clone();
        assert_eq!(out.stdout, b"private-v1");
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 5);
    assert!(cache_files(&cookie_home).is_empty());

    let custom_home = TempDir::new().unwrap();
    for _ in 0..2 {
        anonymous(&server, &custom_home)
            .args([
                "api",
                "private",
                "-H",
                "X-Api-Key: secret_custom_key",
                "--cache",
                "60s",
            ])
            .assert()
            .success();
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 7);
    assert!(cache_files(&custom_home).is_empty());
}

#[tokio::test]
async fn representation_headers_and_canonical_queries_partition_entries() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/search"))
        .respond_with(ResponseTemplate::new(200).set_body_string("search"))
        .mount(&server)
        .await;

    let run = |args: &[&str]| {
        let mut cmd = anonymous(&server, &home);
        cmd.args(["api"]);
        cmd.args(args);
        cmd.assert().success();
    };
    run(&["search?b=2&a=1", "--cache", "60s"]);
    run(&["search?a=1&b=2", "--cache", "60s"]);
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    // `%20` and `+` decode to the same space value and canonicalize together.
    run(&["search?q=a%20b&x=1", "--cache", "60s"]);
    run(&["search?x=1&q=a+b", "--cache", "60s"]);
    assert_eq!(server.received_requests().await.unwrap().len(), 2);

    // Representation-affecting headers are part of the key.
    run(&[
        "search?b=2&a=1",
        "-H",
        "Accept: application/json",
        "--cache",
        "60s",
    ]);
    run(&[
        "search?b=2&a=1",
        "-H",
        "Accept: application/json",
        "--cache",
        "60s",
    ]);
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
    run(&[
        "search?b=2&a=1",
        "-H",
        "Accept: text/plain",
        "--cache",
        "60s",
    ]);
    assert_eq!(server.received_requests().await.unwrap().len(), 4);
    assert_eq!(cache_files(&home).len(), 4);
}

#[tokio::test]
async fn server_cache_prohibitions_cookies_and_vary_bypass_or_store() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let cases = [
        ("nostore", vec![("cache-control", "no-store")]),
        ("private", vec![("cache-control", "private, max-age=60")]),
        ("nocache", vec![("cache-control", "no-cache")]),
        ("maxage0", vec![("cache-control", "max-age=0")]),
        ("pragma", vec![("pragma", "no-cache")]),
        ("cookie", vec![("set-cookie", "sid=secret_cookie_value")]),
        ("varystar", vec![("vary", "*")]),
        ("varycustom", vec![("vary", "X-Custom")]),
        ("varyauth", vec![("vary", "Authorization")]),
    ];
    for (endpoint, headers) in &cases {
        let mut template = ResponseTemplate::new(200).set_body_string("uncacheable");
        for (name, value) in headers {
            template = template.insert_header(*name, *value);
        }
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/{endpoint}")))
            .respond_with(template)
            .mount(&server)
            .await;
        for _ in 0..2 {
            let out = anonymous(&server, &home)
                .args(["api", endpoint, "--cache", "60s"])
                .assert()
                .success()
                .get_output()
                .clone();
            assert_eq!(out.stdout, b"uncacheable");
        }
    }
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), cases.len() * 2);
    assert!(cache_files(&home).is_empty());
    for file in files_under(home.path()) {
        let content = std::fs::read(&file).unwrap_or_default();
        assert!(!content.windows(19).any(|w| w == b"secret_cookie_value"));
    }

    // Vary on a representation header we key is safe to cache.
    Mock::given(method("GET"))
        .and(path("/api/v1/varyaccept"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("vary", "Accept, Accept-Language")
                .insert_header("cache-control", "max-age=60")
                .set_body_string("vary-ok"),
        )
        .mount(&server)
        .await;
    for _ in 0..2 {
        anonymous(&server, &home)
            .args([
                "api",
                "varyaccept",
                "-H",
                "Accept: application/json",
                "--cache",
                "60s",
            ])
            .assert()
            .success();
    }
    assert_eq!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.url.path() == "/api/v1/varyaccept")
            .count(),
        1
    );

    // CORS/Origin representation headers declared in Vary are keyed, not a
    // reason to bypass, so the public endpoint is cacheable per origin variant.
    Mock::given(method("GET"))
        .and(path("/api/v1/varyorigin"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header(
                    "vary",
                    "Origin, Access-Control-Request-Method, Access-Control-Request-Headers",
                )
                .set_body_string("origin-ok"),
        )
        .mount(&server)
        .await;
    for origin in [
        None,
        None,
        Some("https://a.example"),
        Some("https://a.example"),
    ] {
        let mut cmd = anonymous(&server, &home);
        cmd.args(["api", "varyorigin", "--cache", "60s"]);
        if let Some(origin) = origin {
            cmd.args(["-H", &format!("Origin: {origin}")]);
        }
        cmd.assert().success();
    }
    assert_eq!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.url.path() == "/api/v1/varyorigin")
            .count(),
        2
    );
}

#[tokio::test]
async fn instance_query_config_dir_corruption_and_size_limits_are_isolated() {
    let server_a = MockServer::start().await;
    let server_b = MockServer::start().await;
    let home = TempDir::new().unwrap();
    public_get(&server_a, "item", "from-a")
        .mount(&server_a)
        .await;
    public_get(&server_b, "item", "from-b")
        .mount(&server_b)
        .await;

    let a = anonymous(&server_a, &home)
        .args(["api", "item?x=1", "--cache", "60s"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(a.stdout, b"from-a");
    let b = anonymous(&server_b, &home)
        .args(["api", "item?x=1", "--cache", "60s"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(b.stdout, b"from-b");
    assert_eq!(server_a.received_requests().await.unwrap().len(), 1);
    assert_eq!(server_b.received_requests().await.unwrap().len(), 1);
    let a_hit = anonymous(&server_a, &home)
        .args(["api", "item?x=1", "--cache", "60s"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(a_hit.stdout, b"from-a");
    assert_eq!(server_a.received_requests().await.unwrap().len(), 1);

    // Separate config directories never share entries.
    let home2 = TempDir::new().unwrap();
    let b2 = anonymous(&server_a, &home2)
        .args(["api", "item?x=1", "--cache", "60s"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(b2.stdout, b"from-a");
    assert_eq!(server_a.received_requests().await.unwrap().len(), 2);
    assert_eq!(cache_files(&home).len(), 2);
    assert_eq!(cache_files(&home2).len(), 1);

    // Corrupt entry is a miss and is replaced.
    let files = cache_files(&home);
    let corrupt = files
        .iter()
        .find(|p| std::fs::read(p).unwrap().starts_with(b"from-a"))
        .or_else(|| {
            files
                .iter()
                .find(|p| std::fs::read(p).unwrap().windows(6).any(|w| w == b"from-a"))
        })
        .expect("cache file for server A");
    std::fs::write(corrupt, b"not a cache entry").unwrap();
    let repaired = anonymous(&server_a, &home)
        .args(["api", "item?x=1", "--cache", "60s"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(repaired.stdout, b"from-a");
    assert_eq!(server_a.received_requests().await.unwrap().len(), 3);
    anonymous(&server_a, &home)
        .args(["api", "item?x=1", "--cache", "60s"])
        .assert()
        .success();
    assert_eq!(server_a.received_requests().await.unwrap().len(), 3);

    // Oversized responses are served but never stored.
    let big_home = TempDir::new().unwrap();
    let big = vec![b'x'; 4 * 1024 * 1024 + 1];
    Mock::given(method("GET"))
        .and(path("/api/v1/big"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(big))
        .mount(&server_b)
        .await;
    for _ in 0..2 {
        anonymous(&server_b, &big_home)
            .args(["api", "big", "--cache", "60s"])
            .assert()
            .success();
    }
    assert_eq!(
        server_b
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.url.path() == "/api/v1/big")
            .count(),
        2
    );
    assert!(cache_files(&big_home).is_empty());
}

#[tokio::test]
async fn cache_metadata_and_logs_never_contain_query_credentials_or_body_fragments() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let marker = "super-secret-query-token-987";
    Mock::given(method("GET"))
        .and(path("/api/v1/public"))
        .respond_with(ResponseTemplate::new(200).set_body_string("public-body"))
        .mount(&server)
        .await;
    let first = anonymous(&server, &home)
        .args([
            "api",
            &format!("public?access_token={marker}"),
            "--cache",
            "60s",
            "-vv",
        ])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(first.stdout, b"public-body");
    assert!(!stderr_text(&first).contains(marker));
    let second = anonymous(&server, &home)
        .args([
            "api",
            &format!("public?access_token={marker}"),
            "--cache",
            "60s",
        ])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(second.stdout, b"public-body");
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
    assert!(cache_files(&home).is_empty());
    anonymous(&server, &home)
        .args([
            "api",
            "public",
            "-f",
            "API-Key=test-value",
            "--cache",
            "60s",
        ])
        .assert()
        .success();
    anonymous(&server, &home)
        .args(["api", "public?access%5Ftoken=test", "--cache", "60s"])
        .assert()
        .success();
    assert!(cache_files(&home).is_empty());

    // Ordinary anonymous queries are cached without the request URL.
    anonymous(&server, &home)
        .args(["api", &format!("public?q={marker}"), "--cache", "60s"])
        .assert()
        .success();

    let files = cache_files(&home);
    assert_eq!(files.len(), 1);
    assert!(!files[0].to_string_lossy().contains(marker));
    let content = std::fs::read(&files[0]).unwrap();
    assert!(!content
        .windows(marker.len())
        .any(|w| w == marker.as_bytes()));
    assert!(content.windows(11).any(|w| w == b"public-body"));
    assert!(!content.windows(4).any(|w| w == b"http"));
    // Only the final entry remains; atomic writes leave no temp files behind.
    let all = files_under(home.path());
    assert_eq!(all.len(), files.len(), "{all:?}");
}

#[tokio::test]
async fn cache_is_private_to_the_owner_on_unix() {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let server = MockServer::start().await;
        let home = TempDir::new().unwrap();
        public_get(&server, "perm", "ok").mount(&server).await;
        anonymous(&server, &home)
            .args(["api", "perm", "--cache", "60s"])
            .assert()
            .success();
        let files = cache_files(&home);
        assert_eq!(files.len(), 1);
        let mode = std::fs::metadata(&files[0]).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let dir = files[0].parent().unwrap();
        let dir_mode = std::fs::metadata(dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
    }
    #[cfg(not(unix))]
    {
        let server = MockServer::start().await;
        let home = TempDir::new().unwrap();
        public_get(&server, "perm", "ok").mount(&server).await;
        anonymous(&server, &home)
            .args(["api", "perm", "--cache", "60s"])
            .assert()
            .success();
        assert_eq!(cache_files(&home).len(), 1);
    }
}
