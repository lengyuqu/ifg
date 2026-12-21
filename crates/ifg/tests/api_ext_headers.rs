mod api_ext_support;

use api_ext_support::{stderr_text, stdout_text, with_token};
use serde_json::json;
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn headers_include_silent_and_placeholders_are_sent_and_rendered() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let repo = home.path().join("checkout");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&["checkout", "-q", "-b", "feature/x"]);
    git(&[
        "remote",
        "add",
        "origin",
        &format!("{}/git/alice/demo.git", server.uri()),
    ]);

    let endpoint = "/api/v1/repos/alice/demo/contents/%E4%B8%AD%E6%96%87%20%E6%96%87%E4%BB%B6";
    Mock::given(method("GET"))
        .and(path(endpoint))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-test-header", "present")
                .set_body_bytes(b"raw-body".to_vec()),
        )
        .expect(1)
        .mount(&server)
        .await;

    let output = with_token(&server, &home, "ifp_test")
        .current_dir(&repo)
        .args([
            "api",
            "repos/{owner}/{repo}/contents/中文 文件?ref={branch}",
            "-H",
            "X-One: alpha",
            "-H",
            "X-One: beta",
            "-H",
            "Accept: application/vnd.ifg+json",
        ])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(output.stdout, b"raw-body");

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.url.path(), endpoint);
    let href = request.url.as_str();
    assert!(href.ends_with("?ref=feature%2Fx"), "{href}");
    let ones: Vec<_> = request
        .headers
        .get_all("x-one")
        .iter()
        .map(|v| v.to_str().unwrap().to_string())
        .collect();
    assert_eq!(ones, ["alpha", "beta"]);
    assert_eq!(
        request.headers.get("accept").unwrap().to_str().unwrap(),
        "application/vnd.ifg+json"
    );
    assert_eq!(
        request
            .headers
            .get("authorization")
            .unwrap()
            .to_str()
            .unwrap(),
        "Bearer ifp_test"
    );

    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/x"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("x-test-header", "present")
                .set_body_bytes(b"raw-body".to_vec()),
        )
        .expect(2)
        .mount(&server)
        .await;

    // `-i` prints the status line + response headers before the raw body.
    let included = with_token(&server, &home, "ifp_test")
        .current_dir(&repo)
        .args(["api", "repos/{owner}/{repo}/x", "-i"])
        .assert()
        .success()
        .get_output()
        .clone();
    let text = String::from_utf8_lossy(&included.stdout);
    assert!(text.starts_with("HTTP/1.1 200 OK\r\n"), "{text}");
    assert!(text.contains("x-test-header: present\r\n"), "{text}");
    assert!(text.ends_with("\r\n\r\nraw-body"), "{text}");

    // `-i --silent` prints headers but no body.
    let headers_only = with_token(&server, &home, "ifp_test")
        .current_dir(&repo)
        .args(["api", "repos/{owner}/{repo}/x", "-i", "--silent"])
        .assert()
        .success()
        .get_output()
        .clone();
    let text = String::from_utf8_lossy(&headers_only.stdout);
    assert!(text.starts_with("HTTP/1.1 200 OK\r\n"), "{text}");
    assert!(text.ends_with("\r\n\r\n"), "{text}");
    assert!(!text.contains("raw-body"), "{text}");
}

#[tokio::test]
async fn silent_suppresses_body_and_old_scripts_still_work() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/search/issues"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"legacy".to_vec()))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/issues"))
        .respond_with(ResponseTemplate::new(201).set_body_bytes(b"created".to_vec()))
        .expect(1)
        .mount(&server)
        .await;

    let legacy = with_token(&server, &home, "ifp_test")
        .args(["api", "search/issues", "-f", "q=repo:alice/demo is:open"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(legacy.stdout, b"legacy");

    let silent = with_token(&server, &home, "ifp_test")
        .args([
            "api",
            "repos/alice/demo/issues",
            "-X",
            "POST",
            "-f",
            "title=hello",
            "--silent",
        ])
        .assert()
        .success()
        .get_output()
        .clone();
    assert!(silent.stdout.is_empty());

    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[0].url.query(),
        Some("q=repo%3Aalice%2Fdemo+is%3Aopen")
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&requests[1].body).unwrap(),
        json!({"title": "hello"})
    );
}

#[tokio::test]
async fn forbidden_headers_invalid_headers_and_bad_paths_send_nothing() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();

    for header in [
        "Authorization: Bearer leak",
        "Proxy-Authorization: Basic x",
        "Host: evil.invalid",
        "Idempotency-Key: fixed",
        "X-Ironforge-Session: sid",
        "X-Ironforge-Session-Secret: secret",
        "X-HTTP-Method-Override: DELETE",
        "Content-Length: 12",
        "Transfer-Encoding: chunked",
        "Connection: keep-alive",
        "not a header",
        "X-Test: bad\nvalue",
    ] {
        let out = with_token(&server, &home, "ifp_test")
            .args(["api", "users/me", "-H", header])
            .assert()
            .code(2)
            .get_output()
            .clone();
        assert!(out.stdout.is_empty());
        let err = stderr_text(&out);
        assert!(!err.contains("leak"), "secret leaked in error: {err}");
        assert!(!err.contains("secret"), "secret leaked in error: {err}");
    }

    for bad_path in [
        "../health",
        "repos/../../users",
        "%2e%2e/health",
        "repos/%252e%252e/health",
        "repos\\..\\users",
        "users/me#fragment",
        "http://evil.invalid/api/v1/health",
        "//evil.invalid/api/v1/health",
    ] {
        let out = with_token(&server, &home, "ifp_test")
            .args(["api", bad_path])
            .assert()
            .code(2)
            .get_output()
            .clone();
        assert!(out.stdout.is_empty(), "{bad_path}");
    }

    // Invalid output flag combinations fail before requesting.
    for args in [
        vec!["api", "users/me", "-i", "--json"],
        vec!["api", "users/me", "-i", "--jq", "."],
        vec!["api", "users/me", "-i", "--paginate"],
        vec!["api", "users/me", "--silent", "--jq", "."],
        vec!["api", "users/me", "--silent", "-q", "{{.id}}"],
        vec!["api", "users/me", "--paginate", "--slurp", "--jq", "."],
        vec!["api", "users/me", "--paginate", "--slurp", "-q", "{{.id}}"],
        vec!["api", "users/me", "--slurp"],
        vec!["api", "users/me", "--paginate", "-X", "POST", "-f", "a=1"],
        vec!["api", "users/me", "--cache", "0s"],
        vec!["api", "users/me", "--cache", "soon"],
        vec!["api", "users/me", "--cache", "1h", "--paginate"],
        vec!["api", "users/me", "--cache", "1h", "--include"],
        vec!["api", "users/me", "--input", "-"],
    ] {
        let out = with_token(&server, &home, "ifp_test")
            .args(&args)
            .assert()
            .code(2)
            .get_output()
            .clone();
        assert!(out.stdout.is_empty(), "{args:?}");
    }

    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn redirects_stay_same_origin_and_never_forward_credentials() {
    let server = MockServer::start().await;
    let other = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/redirect"))
        .respond_with(
            ResponseTemplate::new(302).insert_header("location", format!("{}/steal", other.uri())),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("stolen"))
        .expect(0)
        .mount(&other)
        .await;

    let out = with_token(&server, &home, "ifp_super_secret_token")
        .args(["api", "redirect"])
        .assert()
        .failure()
        .get_output()
        .clone();
    assert!(!stderr_text(&out).contains("ifp_super_secret_token"));
    assert!(!stdout_text(&out).contains("ifp_super_secret_token"));
    assert!(other.received_requests().await.unwrap().is_empty());
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0]
            .headers
            .get("authorization")
            .unwrap()
            .to_str()
            .unwrap(),
        "Bearer ifp_super_secret_token"
    );

    Mock::given(method("GET"))
        .and(path("/api/v1/redirect-same"))
        .respond_with(ResponseTemplate::new(302).insert_header("location", "/api/v1/final"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/final"))
        .respond_with(ResponseTemplate::new(200).set_body_string("final"))
        .expect(1)
        .mount(&server)
        .await;
    let out = with_token(&server, &home, "ifp_super_secret_token")
        .args(["api", "redirect-same"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(out.stdout, b"final");
}

#[tokio::test]
async fn verbose_logs_and_errors_do_not_leak_sensitive_headers_or_body() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("POST"))
        .and(path("/api/v1/users/me"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .expect(1)
        .mount(&server)
        .await;

    let out = with_token(&server, &home, "ifp_secret_token_value")
        .args([
            "api",
            "users/me",
            "-X",
            "POST",
            "-H",
            "X-Custom-Auth: header_secret_value",
            "-H",
            "Accept: application/json",
            "-F",
            "secret_field=body_secret_value",
            "-vv",
        ])
        .assert()
        .success()
        .get_output()
        .clone();
    assert_eq!(out.stdout, b"ok");
    let err = format!("{}\n{}", stderr_text(&out), stdout_text(&out));
    for marker in [
        "ifp_secret_token_value",
        "header_secret_value",
        "body_secret_value",
    ] {
        assert!(!err.contains(marker), "leaked {marker}: {err}");
    }

    // Malformed header errors must not echo the value.
    let out = with_token(&server, &home, "ifp_test")
        .args(["api", "users/me", "-H", "X-Broken: error_secret\nnext"])
        .assert()
        .code(2)
        .get_output()
        .clone();
    assert!(!stderr_text(&out).contains("error_secret"));
}
