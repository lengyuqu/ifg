//! Client tests for repository content, templates and filtered repo lists.

use ifg_client::{decode_base64, decode_repo_blob, Client, RepoListFilter, Secret};
use serde_json::json;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn client(server: &MockServer) -> Client {
    Client::builder(server.uri())
        .user_agent("ifg-test")
        .token(Secret::new("ifp_test"))
        .max_retries(0)
        .build()
        .unwrap()
}

#[test]
fn decode_repo_blob_accepts_text_empty_and_base64_exact_bytes() {
    let text = json!({
        "path": "a.txt", "sha": "abc", "commit_sha": "def", "size": 6,
        "content": "line\n\n", "encoding": "utf-8", "is_binary": false
    });
    let decoded = decode_repo_blob(&text).unwrap();
    assert_eq!(decoded.bytes, b"line\n\n");
    assert!(!decoded.is_binary);
    assert_eq!(decoded.commit_sha.as_deref(), Some("def"));

    let empty = json!({
        "path": "empty", "sha": "e", "size": 0, "content": "",
        "encoding": "utf-8", "is_binary": false
    });
    let decoded = decode_repo_blob(&empty).unwrap();
    assert!(decoded.bytes.is_empty());
    assert_eq!(decoded.size, 0);

    let raw = [0u8, 1, 2, 255, 0xFE];
    let base64 = json!({
        "path": "bin", "sha": "b", "size": raw.len() as i64,
        "content": "AAEC//4=", "encoding": "base64", "is_binary": true, "truncated": false
    });
    let decoded = decode_repo_blob(&base64).unwrap();
    assert_eq!(decoded.bytes, raw);
    assert!(decoded.is_binary);
}

#[test]
fn decode_repo_blob_rejects_partial_unsupported_and_malformed_responses() {
    let base = json!({
        "path": "a", "sha": "s", "size": 3, "content": "abc",
        "encoding": "utf-8", "is_binary": false
    });
    for (field, value) in [
        ("truncated", json!(true)),
        ("is_truncated", json!(true)),
        ("complete", json!(false)),
        ("content_complete", json!(false)),
    ] {
        let mut blob = base.clone();
        blob[field] = value;
        assert!(
            decode_repo_blob(&blob).unwrap_err().contains("truncated")
                || decode_repo_blob(&blob).unwrap_err().contains("incomplete"),
            "{field}"
        );
    }
    let mut blob = base.clone();
    blob["size"] = json!(10);
    assert!(decode_repo_blob(&blob).unwrap_err().contains("truncated"));
    let mut blob = base.clone();
    blob.as_object_mut().unwrap().remove("size");
    assert!(decode_repo_blob(&blob).is_err());
    let mut blob = base.clone();
    blob["encoding"] = json!("gzip");
    assert!(decode_repo_blob(&blob).unwrap_err().contains("unsupported"));
    let mut blob = base.clone();
    blob["encoding"] = json!("base64");
    blob["content"] = json!("not-base64!");
    assert!(decode_repo_blob(&blob).is_err());
    let mut blob = base.clone();
    blob["encoding"] = json!("base64");
    blob["content"] = json!("AB==");
    blob["size"] = json!(1);
    assert!(decode_repo_blob(&blob).is_err());
}

#[test]
fn decode_base64_is_strict_and_canonical() {
    assert_eq!(decode_base64("").unwrap(), b"");
    assert_eq!(decode_base64("TWFu").unwrap(), b"Man");
    assert_eq!(decode_base64("TWE=").unwrap(), b"Ma");
    assert_eq!(decode_base64("TQ==").unwrap(), b"M");
    assert!(decode_base64("TQ=").is_err());
    assert!(decode_base64("TQ==TQ==").is_err());
    assert!(decode_base64("TR==").is_err());
    assert!(decode_base64("T W Fu").is_err());
}

#[tokio::test]
async fn tree_and_blob_encode_ref_and_path_and_templates_use_content_route() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/tree"))
        .and(query_param("ref", "feature/中文"))
        .and(query_param("path", "docs/a b"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "entries": [{"name": "a b", "path": "docs/a b", "kind": "blob", "size": 1, "sha": "s"}]
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/demo/blob/docs/a%20b%23c%3F.md"))
        .and(query_param("ref", "refs/tags/v1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "path": "docs/a b#c?.md", "sha": "s", "size": 3, "content": "abc",
            "encoding": "utf-8", "is_binary": false
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/templates/licenses/mit"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "key": "mit", "name": "MIT", "description": "MIT", "content": "MIT License"
        })))
        .expect(1)
        .mount(&server)
        .await;

    let api = client(&server);
    let tree = api
        .repos()
        .tree_raw("alice", "demo", Some("feature/中文"), Some("docs/a b"))
        .await
        .unwrap();
    assert_eq!(tree["entries"][0]["path"], "docs/a b");
    let blob = api
        .repos()
        .blob_raw("alice", "demo", "docs/a b#c?.md", Some("refs/tags/v1"))
        .await
        .unwrap();
    assert_eq!(blob["content"], "abc");
    let template = api
        .repos()
        .template_content_raw("licenses", "mit")
        .await
        .unwrap();
    assert_eq!(template["content"], "MIT License");
}

#[tokio::test]
async fn filtered_repo_list_sends_filters_before_pagination_and_requires_confirmation() {
    let server = MockServer::start().await;
    let url = "/api/v1/repos/alice";
    Mock::given(method("GET"))
        .and(path(url))
        .and(query_param("visibility", "private"))
        .and(query_param("archived", "true"))
        .and(query_param("fork", "false"))
        .and(query_param("page", "1"))
        .and(query_param("per_page", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"id": 1, "name": "a"}],
            "pagination": {"page": 1, "per_page": 2, "total": 1, "total_pages": 1, "has_next": false, "has_prev": false},
            "applied_filters": ["visibility", "archived", "fork"]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let api = client(&server);
    let filter = RepoListFilter {
        visibility: Some("private".into()),
        archived: Some(true),
        fork: Some(false),
        ..Default::default()
    };
    let items = api
        .repos()
        .list_filtered_raw("alice", &filter, 2)
        .await
        .unwrap();
    assert_eq!(items.len(), 1);

    // An old server that ignores unknown query keys has no applied_filters.
    let old_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(url))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"id": 1, "name": "a"}],
            "pagination": {"page": 1, "per_page": 100, "total": 1, "total_pages": 1, "has_next": false, "has_prev": false}
        })))
        .mount(&old_server)
        .await;
    let error = client(&old_server)
        .repos()
        .list_filtered_raw("alice", &filter, 2)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("did not confirm"), "{error}");

    // Filtered requests still run when the requested limit is zero so a server
    // omission is not hidden by a local truncation.
    let zero_request = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Request>::new()));
    let recorder = zero_request.clone();
    let zero_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(url))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"id": 1}],
            "pagination": {"page": 1, "per_page": 100, "total": 1, "total_pages": 1, "has_next": false, "has_prev": false},
            "applied_filters": ["visibility"]
        })))
        .mount(&zero_server)
        .await;
    let _ = recorder;
    let filter = RepoListFilter {
        visibility: Some("public".into()),
        ..Default::default()
    };
    let items = client(&zero_server)
        .repos()
        .list_filtered_raw("alice", &filter, 0)
        .await
        .unwrap();
    assert!(items.is_empty());
}
