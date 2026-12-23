//! Skill registry client methods: discovery query encoding, resolution and
//! manifest reads, archive digest headers, and publish-from-ref requests.

use ifg_client::{Client, Secret, SkillDiscoveryQuery};
use serde_json::json;
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn client(server: &MockServer) -> Client {
    Client::builder(server.uri())
        .token(Secret::new("ifp_test"))
        .build()
        .unwrap()
}

#[tokio::test]
async fn discovery_sends_filters_and_preserves_server_fields() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/skills"))
        .and(query_param("q", "pdf tools"))
        .and(query_param("owner", "alice"))
        .and(query_param("repo", "skills"))
        .and(query_param("limit", "7"))
        .and(query_param("cursor", "42"))
        .and(header("authorization", "Bearer ifp_test"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "entries": [{
                "owner": "alice",
                "repo": "skills",
                "name": "pdf-tools",
                "latest_version": "1.0.0",
                "unknown_future_field": {"kept": true}
            }],
            "next_cursor": "43",
            "applied_filters": ["owner", "repo"]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let page = client(&server)
        .skills()
        .discover(&SkillDiscoveryQuery {
            q: Some("pdf tools"),
            owner: Some("alice"),
            repo: Some("skills"),
            limit: Some(7),
            cursor: Some("42"),
        })
        .await
        .unwrap();
    assert_eq!(page["entries"][0]["unknown_future_field"]["kept"], true);
    assert_eq!(page["next_cursor"], "43");
    assert_eq!(page["applied_filters"], json!(["owner", "repo"]));
}

#[tokio::test]
async fn resolve_manifest_and_text_reads_use_encoded_segments() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/repos/alice/skills/skills/pdf-tools/resolve"))
        .and(query_param("constraint", "^1.2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "pdf-tools", "version": "1.2.3"
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(
            "/api/v1/repos/alice/skills/skills/pdf-tools/versions/1.2.3",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"name": "pdf-tools"})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(
            "/api/v1/repos/alice/skills/skills/pdf-tools/versions/1.2.3/content",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"content": "hello"})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(
            "/api/v1/repos/alice/skills/skills/pdf-tools/versions/1.2.3/files/scripts/run.py",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"content": "print(1)"})))
        .expect(1)
        .mount(&server)
        .await;
    let client = Client::builder(server.uri()).build().unwrap();
    let resolved = client
        .skills()
        .resolve("alice", "skills", "pdf-tools", Some("^1.2"))
        .await
        .unwrap();
    assert_eq!(resolved["version"], "1.2.3");
    let manifest = client
        .skills()
        .manifest("alice", "skills", "pdf-tools", "1.2.3")
        .await
        .unwrap();
    assert_eq!(manifest["name"], "pdf-tools");
    let content = client
        .skills()
        .content("alice", "skills", "pdf-tools", "1.2.3")
        .await
        .unwrap();
    assert_eq!(content["content"], "hello");
    let file = client
        .skills()
        .file("alice", "skills", "pdf-tools", "1.2.3", "scripts/run.py")
        .await
        .unwrap();
    assert_eq!(file["content"], "print(1)");
}

#[tokio::test]
async fn archive_keeps_digest_headers_and_bytes() {
    let server = MockServer::start().await;
    let body = b"fake-gzip-bytes".to_vec();
    Mock::given(method("GET"))
        .and(path(
            "/api/v1/repos/alice/skills/skills/pdf-tools/versions/1.0.0/archive",
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "application/gzip")
                .insert_header("x-checksum-sha256", "a".repeat(64))
                .insert_header("x-content-digest", format!("sha256:{}", "b".repeat(64)))
                .set_body_bytes(body.clone()),
        )
        .expect(1)
        .mount(&server)
        .await;
    let archive = client(&server)
        .skills()
        .archive("alice", "skills", "pdf-tools", "1.0.0")
        .await
        .unwrap();
    assert_eq!(archive.bytes, body);
    assert_eq!(archive.checksum_sha256, Some("a".repeat(64)));
    assert_eq!(
        archive.content_digest,
        Some(format!("sha256:{}", "b".repeat(64)))
    );
    assert_eq!(archive.content_type.as_deref(), Some("application/gzip"));

    // Headers the server did not send stay None so callers can refuse them.
    let bare = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(
            "/api/v1/repos/alice/skills/skills/pdf-tools/versions/1.0.0/archive",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"bytes".to_vec()))
        .mount(&bare)
        .await;
    let archive = client(&bare)
        .skills()
        .archive("alice", "skills", "pdf-tools", "1.0.0")
        .await
        .unwrap();
    assert!(archive.checksum_sha256.is_none());
    assert!(archive.content_digest.is_none());
}

#[tokio::test]
async fn publish_posts_ref_path_and_version_and_keeps_the_response() {
    let server = MockServer::start().await;
    let outcome = json!({
        "name": "pdf-tools",
        "version": "1.0.0",
        "content_digest": format!("sha256:{}", "a".repeat(64)),
        "archive_digest": format!("sha256:{}", "b".repeat(64)),
        "commit": "0123456789abcdef0123456789abcdef01234567",
        "existing": true,
        "package_id": 3,
        "version_id": 4,
        "extra": "kept"
    });
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/skills/skills/publish"))
        .and(body_json(json!({
            "path": "skills/pdf",
            "ref": "main",
            "version": "1.0.0"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(outcome.clone()))
        .expect(1)
        .mount(&server)
        .await;
    let response = client(&server)
        .skills()
        .publish("alice", "skills", "skills/pdf", "main", Some("1.0.0"))
        .await
        .unwrap();
    assert_eq!(response, outcome);

    // Without a version the body omits the field so the server uses
    // metadata.version from SKILL.md.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/repos/alice/skills/skills/publish"))
        .and(body_json(json!({"path": "", "ref": "main"})))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"existing": false})))
        .expect(1)
        .mount(&server)
        .await;
    let response = client(&server)
        .skills()
        .publish("alice", "skills", "", "main", None)
        .await
        .unwrap();
    assert_eq!(response["existing"], false);
}
