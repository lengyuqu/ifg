mod api_ext_support;

use api_ext_support::{query_pairs, stderr_text, with_token};
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn typed_fields_convert_scalars_files_stdin_and_nested_containers() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let file = home.path().join("field.txt");
    std::fs::write(&file, "from file\nline2").unwrap();

    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/demo/issues"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"ok": true})))
        .expect(1)
        .mount(&server)
        .await;

    let out = with_token(&server, &home, "ifp_test")
        .args([
            "api",
            "repos/alice/demo/issues",
            "-X",
            "POST",
            "-f",
            "raw_count=42",
            "-f",
            "raw_flag=false",
            "-F",
            "count=42",
            "-F",
            "flag=false",
            "-F",
            "enabled=true",
            "-F",
            "nothing=null",
            "-F",
            "float=1.5",
            "-F",
            &format!("file=@{}", file.display()),
            "-F",
            "stdin=@-",
            "-F",
            "user[age]=30",
            "-F",
            "labels[]=a",
            "-F",
            "labels[]=b",
            "-F",
            "empty[]",
            "-F",
            "properties[][property_name]=environment",
            "-F",
            "properties[][default_value]=production",
            "-F",
            "properties[][allowed_values][]=staging",
            "-F",
            "properties[][allowed_values][]=production",
            "-F",
            "items[][name]=one",
            "-F",
            "items[][name]=two",
        ])
        .write_stdin("from stdin")
        .assert()
        .success();

    assert_eq!(out.get_output().stdout, b"{\"ok\":true}");
    let requests = server.received_requests().await.unwrap();
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(
        body,
        json!({
            "raw_count": "42",
            "raw_flag": "false",
            "count": 42,
            "flag": false,
            "enabled": true,
            "nothing": null,
            "float": "1.5",
            "file": "from file\nline2",
            "stdin": "from stdin",
            "user": {"age": 30},
            "labels": ["a", "b"],
            "empty": [],
            "properties": [{
                "property_name": "environment",
                "default_value": "production",
                "allowed_values": ["staging", "production"]
            }],
            "items": [{"name": "one"}, {"name": "two"}]
        })
    );
    assert_eq!(
        requests[0].headers.get("content-type").unwrap(),
        "application/json"
    );
}

#[tokio::test]
async fn get_typed_fields_are_query_text_and_containers_are_rejected() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("GET"))
        .and(path("/api/v1/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results": []})))
        .expect(1)
        .mount(&server)
        .await;

    with_token(&server, &home, "ifp_test")
        .args([
            "api",
            "search",
            "-f",
            "q=中文 空格",
            "-F",
            "page=2",
            "-F",
            "open=true",
            "-F",
            "closed=false",
            "-F",
            "cursor=null",
            "-F",
            "text=literal",
        ])
        .assert()
        .success();
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let pairs = query_pairs(&requests[0].url);
    assert_eq!(
        pairs,
        vec![
            ("q".into(), "中文 空格".into()),
            ("page".into(), "2".into()),
            ("open".into(), "true".into()),
            ("closed".into(), "false".into()),
            ("cursor".into(), "null".into()),
            ("text".into(), "literal".into()),
        ]
    );

    for field in ["user[age]=30", "labels[]=a", "empty[]"] {
        let out = with_token(&server, &home, "ifp_test")
            .args(["api", "search", "-F", field])
            .assert()
            .code(2)
            .get_output()
            .clone();
        assert!(out.stdout.is_empty(), "{field}");
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn duplicate_and_type_conflicts_are_rejected_before_any_request() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    for fields in [
        vec!["-F", "a=1", "-F", "a=2"],
        vec!["-f", "a=1", "-F", "a=2"],
        vec!["-f", "a=1", "-f", "a=2"],
        vec!["-F", "a=1", "-F", "a[b]=2"],
        vec!["-F", "a=1", "-F", "a[]=2"],
        vec!["-F", "a[]=1", "-F", "a[b]=2"],
        vec!["-F", "a[b]=1", "-F", "a[b]=2"],
        vec!["-F", "a", "-X", "POST"],
        vec!["-F", "a[=1"],
        vec!["-F", "=1"],
        vec!["-F", "a[]=1", "-F", "a[]"],
    ] {
        let mut args = vec!["api", "items", "-X", "POST"];
        args.extend(fields.iter().copied());
        let out = with_token(&server, &home, "ifp_test")
            .args(&args)
            .assert()
            .code(2)
            .get_output()
            .clone();
        assert!(out.stdout.is_empty(), "{fields:?}");
        let err = stderr_text(&out);
        assert!(!err.contains("secret"), "{err}");
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn stdin_combinations_and_input_rules_are_rejected_before_request() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    let input = home.path().join("body.json");
    std::fs::write(&input, "{\"name\":\"demo\"}").unwrap();

    for args in [
        vec!["api", "items", "-X", "POST", "-F", "a=@-", "-F", "b=@-"],
        vec!["api", "items", "-X", "POST", "--input", "-", "-F", "a=@-"],
        vec![
            "api",
            "items",
            "-X",
            "POST",
            "--input",
            input.to_str().unwrap(),
            "-f",
            "a=1",
        ],
        vec![
            "api",
            "items",
            "-X",
            "POST",
            "--input",
            input.to_str().unwrap(),
            "-F",
            "a=1",
        ],
        vec!["api", "items", "--input", input.to_str().unwrap()],
    ] {
        let out = with_token(&server, &home, "ifp_test")
            .args(&args)
            .write_stdin("stdin")
            .assert()
            .code(2)
            .get_output()
            .clone();
        assert!(out.stdout.is_empty(), "{args:?}");
    }
    assert!(server.received_requests().await.unwrap().is_empty());

    // `--input` still works alone and keeps a caller-supplied content type.
    Mock::given(method("POST"))
        .and(path("/api/v1/items"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": 7})))
        .expect(1)
        .mount(&server)
        .await;
    with_token(&server, &home, "ifp_test")
        .args([
            "api",
            "items",
            "-X",
            "POST",
            "--input",
            input.to_str().unwrap(),
            "-H",
            "Content-Type: application/merge-patch+json",
        ])
        .assert()
        .success();
    let requests = server.received_requests().await.unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&requests[0].body).unwrap(),
        json!({"name": "demo"})
    );
    assert_eq!(
        requests[0].headers.get("content-type").unwrap(),
        "application/merge-patch+json"
    );
}

#[tokio::test]
async fn field_values_and_body_never_leak_into_errors_or_logs() {
    let server = MockServer::start().await;
    let home = TempDir::new().unwrap();
    Mock::given(method("POST"))
        .and(path("/api/v1/items"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"ok": true})))
        .expect(1)
        .mount(&server)
        .await;
    let out = with_token(&server, &home, "ifp_test")
        .args([
            "api",
            "items",
            "-X",
            "POST",
            "-F",
            "secret_field=body_secret_123",
            "-vv",
        ])
        .assert()
        .success()
        .get_output()
        .clone();
    let all = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        stderr_text(&out)
    );
    assert!(!all.contains("body_secret_123"), "{all}");

    let out = with_token(&server, &home, "ifp_test")
        .args([
            "api",
            "items",
            "-X",
            "POST",
            "-F",
            "dup=secret_value_456",
            "-F",
            "dup=other",
        ])
        .assert()
        .code(2)
        .get_output()
        .clone();
    assert!(!stderr_text(&out).contains("secret_value_456"));
}
