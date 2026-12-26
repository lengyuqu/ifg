//! Real REST and CLI verification against a disposable IronForge instance.

use std::hash::{BuildHasher, RandomState};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use ifg_client::{ApiRequest, Client, HeaderValue, Method, Secret};
use serde_json::{json, Value};
use tempfile::TempDir;

struct Server {
    url: String,
    ifg: String,
    config: TempDir,
}

impl Server {
    fn isolated() -> Self {
        let url = std::env::var("IFG_E2E_URL").expect("isolated loopback IFG_E2E_URL required");
        let client = Client::builder(&url).build().unwrap();
        let base = client.base_url();
        assert!(
            base.host_str()
                .and_then(|host| host
                    .trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .ok())
                .is_some_and(|ip| ip.is_loopback()),
            "expected a loopback test server"
        );
        let ifg = std::env::var("CARGO_BIN_EXE_ifg").expect("C group test binary required");
        assert!(std::path::Path::new(&ifg).is_absolute());
        Self {
            url,
            ifg,
            config: TempDir::new().unwrap(),
        }
    }

    fn client(&self, token: Option<&str>) -> Client {
        let mut builder = Client::builder(&self.url).max_retries(0);
        if let Some(token) = token {
            builder = builder.token(Secret::new(token));
        }
        builder.build().unwrap()
    }

    fn cli(&self, token: &str, args: &[&str]) -> Output {
        let mut cmd = Command::new(&self.ifg);
        cmd.env_clear()
            .env("IRONFORGE_URL", &self.url)
            .env("IRONFORGE_PAT", token)
            .env("IRONFORGE_CONFIG_DIR", self.config.path())
            .arg("--no-input")
            .args(args);
        let result = cmd.output().expect("run the isolated ifg binary");
        assert!(
            !String::from_utf8_lossy(&result.stdout).contains(token)
                && !String::from_utf8_lossy(&result.stderr).contains(token),
            "ifg output exposed the test PAT"
        );
        result
    }

    async fn register(&self, name: &str) -> Account {
        let password = format!("Zq7!{:016x}", RandomState::new().hash_one(name));
        let response = ok(
            &self.client(None),
            Method::POST,
            "users/register",
            Some(json!({
                "username": name, "email": format!("{name}@ifg.invalid"), "password": password,
            })),
        )
        .await;
        let jwt = response["token"].as_str().unwrap();
        let api = self.client(Some(jwt));
        let id = api.users().me().await.unwrap().id;
        Account {
            id,
            api,
            cookie: HeaderValue::from_str(&format!("ironforge_token={jwt}")).unwrap(),
        }
    }

    async fn decision(&self, account: &Account, path: &str, approve: bool) -> (u16, Value) {
        let result = self
            .client(None)
            .send_api(&ApiRequest {
                method: Method::POST,
                path: format!("{path}/decision"),
                body: Some(json!({ "approve": approve })),
                headers: vec![(
                    ifg_client::HeaderName::from_static("cookie"),
                    account.cookie.clone(),
                )],
            })
            .await;
        match result {
            Ok(response) => (
                response.status.as_u16(),
                serde_json::from_slice(&response.body).unwrap_or(Value::Null),
            ),
            Err(error) => (
                error
                    .status()
                    .expect("consent request returned an HTTP status"),
                Value::Null,
            ),
        }
    }
}

struct Account {
    id: i64,
    api: Client,
    cookie: HeaderValue,
}

async fn ok(client: &Client, method: Method, path: &str, body: Option<Value>) -> Value {
    let bytes = client
        .raw(method, path, body.as_ref())
        .await
        .unwrap_or_else(|error| {
            panic!("{path}: HTTP {:?}, code {:?}", error.status(), error.code())
        });
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

async fn repository(owner: &Account, name: &str, org: Option<&str>) -> i64 {
    let value = ok(
        &owner.api,
        Method::POST,
        "repos",
        Some(json!({
            "name": name, "org": org, "is_private": true, "auto_init": true,
        })),
    )
    .await;
    value["id"].as_i64().unwrap()
}

async fn pat(account: &Account, body: Value) -> String {
    ok(&account.api, Method::POST, "users/tokens", Some(body)).await["token"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn output(result: Output) -> Value {
    assert!(
        result.status.success(),
        "ifg exited with {:?}",
        result.status.code()
    );
    serde_json::from_slice(&result.stdout).expect("JSON response from ifg")
}

fn millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
}

fn denied(error: ifg_client::Error) {
    assert!(
        matches!(error.status(), Some(401 | 403 | 404 | 409 | 410)),
        "expected authorization denial, got HTTP {:?}",
        error.status()
    );
}

fn status_code(response: (u16, Value), expected: u16) -> Value {
    assert_eq!(response.0, expected);
    response.1
}

#[tokio::test]
#[ignore = "requires isolated IronForge with organization grants and exact build metadata"]
async fn organization_grants_consent_and_business_enforcement() {
    let server = Server::isolated();
    let tag = millis();
    let alice_name = format!("alice-{tag}");
    let owner_name = format!("owner-{tag}");
    let primary = format!("primary-{tag}");
    let secondary = format!("secondary-{tag}");
    let expiry =
        std::env::var("IFG_E2E_GRANT_EXPIRES_AT").expect("future RFC3339 grant expiration");
    let narrow_expiry = std::env::var("IFG_E2E_GRANT_NARROW_EXPIRES_AT")
        .expect("earlier future RFC3339 grant expiration");

    let owner = server.register(&owner_name).await;
    let alice = server.register(&alice_name).await;
    let capabilities = owner.api.capabilities().await.unwrap();
    assert_eq!(
        capabilities["build_commit"],
        std::env::var("IFG_E2E_BUILD_COMMIT").expect("full IronForge SHA")
    );
    assert_eq!(capabilities["build_dirty"], false);

    for name in [&primary, &secondary] {
        ok(
            &owner.api,
            Method::POST,
            "orgs",
            Some(json!({ "name": name, "visibility": "private" })),
        )
        .await;
        owner
            .api
            .orgs()
            .add_member(name, alice.id, Some("admin"))
            .await
            .unwrap();
    }

    let first = repository(&owner, "core", Some(&primary)).await;
    let second = repository(&owner, "other", Some(&secondary)).await;
    let hidden = repository(&owner, "extra", Some(&primary)).await;
    repository(&alice, "personal", None).await;

    let first_path = format!("repos/{primary}/core");
    let first_issues = format!("{first_path}/issues");
    let other_path = format!("repos/{secondary}/other");
    let hidden_path = format!("repos/{primary}/extra");
    let personal_path = format!("repos/{alice_name}/personal");

    let default_pat = pat(&alice, json!({ "name": "Default", "scopes": "repo,user" })).await;
    let restricted_pat = pat(
        &alice,
        json!({
            "name": "Restricted", "scopes": "repo",
            "repos": [format!("{primary}/core")], "refs": ["main"],
        }),
    )
    .await;
    let alice_api = server.client(Some(&default_pat));
    let restricted_api = server.client(Some(&restricted_pat));
    let read_pat = pat(&alice, json!({ "name": "Read", "scopes": "repo:read" })).await;

    // A token cannot request another organization repository or write on a read scope.
    for (token, org, id) in [
        (&restricted_pat, &primary, hidden),
        (&read_pat, &primary, first),
    ] {
        let refused = server.cli(
            token,
            &[
                "auth",
                "grant",
                "request",
                org,
                "--permission",
                "write",
                "--repo-id",
                &id.to_string(),
                "--expires-at",
                &expiry,
            ],
        );
        assert!(!refused.status.success(), "out-of-bounds request succeeded");
    }

    let request = output(server.cli(
        &restricted_pat,
        &[
            "auth",
            "grant",
            "request",
            &primary,
            "--permission",
            "write",
            "--repo-id",
            &first.to_string(),
            "--expires-at",
            &expiry,
        ],
    ));
    assert_eq!(request["state"], "pending");
    let recovered = output(server.cli(
        &restricted_pat,
        &[
            "auth",
            "grant",
            "view",
            &primary,
            request["id"].as_str().unwrap(),
            "--request",
            "--json",
        ],
    ));
    assert!(request["approval_url"].is_string());
    assert_eq!(recovered["approval_url"], request["approval_url"]);
    let grant_id = request["grant_id"].as_i64().unwrap();
    let request_path = format!(
        "orgs/{primary}/grants/requests/{}",
        request["id"].as_str().unwrap()
    );
    assert_eq!(
        ok(&restricted_api, Method::GET, &request_path, None).await["state"],
        "pending"
    );
    denied(
        restricted_api
            .org_grants(&primary)
            .scoped_client(grant_id, 1)
            .await
            .err()
            .unwrap(),
    );

    // Even the organization owner cannot approve another human account's request.
    assert!(matches!(
        server.decision(&owner, &request_path, true).await.0,
        403 | 404
    ));
    status_code(server.decision(&alice, &request_path, true).await, 200);
    status_code(server.decision(&alice, &request_path, true).await, 200);
    let granted = restricted_api
        .org_grants(&primary)
        .scoped_client(grant_id, 1)
        .await
        .unwrap();

    let listing = ok(
        &granted,
        Method::GET,
        &format!("orgs/{primary}/grants/repositories"),
        None,
    )
    .await;
    assert_eq!(listing.as_array().unwrap().len(), 1);
    assert_eq!(listing[0]["id"], first);
    let issue = ok(
        &granted,
        Method::POST,
        &first_issues,
        Some(json!({ "title": "Allowed by the organization grant" })),
    )
    .await;
    assert_eq!(issue["title"], "Allowed by the organization grant");
    let status = output(server.cli(
        &default_pat,
        &["auth", "status", "--org", &primary, "--json"],
    ));
    assert_eq!(status["membership"]["role"], "admin");
    assert_eq!(status["organization_grants"][0]["state"], "active");
    assert_eq!(
        status["organization_grants"][0]["bounds"]["repository_ids"],
        json!([first])
    );
    let selector = format!("{primary}/{grant_id}/1");
    assert_eq!(
        output(server.cli(
            &restricted_pat,
            &["api", &first_path, "--org-grant", &selector]
        ))["id"],
        first
    );
    for path in [&hidden_path, &other_path, &personal_path] {
        denied(granted.raw(Method::GET, path, None).await.unwrap_err());
    }

    // A repository write grant does not include project administration,
    // CI configuration or release evidence. Exercise the integrated routes
    // with a valid session that just successfully created an issue.
    for path in [
        "projects".to_string(),
        format!("orgs/{primary}/actions/variables"),
        format!("{first_path}/actions/configuration/effective"),
        format!("{first_path}/build-provenance"),
    ] {
        let error = granted.raw(Method::GET, &path, None).await.unwrap_err();
        assert_eq!(error.status(), Some(403), "{path}");
    }

    let proposal = output(server.cli(
        &default_pat,
        &[
            "auth",
            "grant",
            "request",
            &primary,
            "--permission",
            "write",
            "--repo-id",
            &first.to_string(),
            "--repo-id",
            &hidden.to_string(),
            "--expires-at",
            &expiry,
        ],
    ));
    let proposal_path = format!(
        "orgs/{primary}/grants/requests/{}",
        proposal["id"].as_str().unwrap()
    );
    let before = ok(&granted, Method::GET, &first_issues, None).await;
    denied(
        granted
            .raw(
                Method::POST,
                &format!("{hidden_path}/issues"),
                Some(&json!({ "title": "Must never be created" })),
            )
            .await
            .unwrap_err(),
    );
    status_code(server.decision(&alice, &proposal_path, false).await, 200);
    assert_eq!(ok(&granted, Method::GET, &first_issues, None).await, before);
    let other_issues = ok(
        &alice_api,
        Method::GET,
        &format!("{hidden_path}/issues"),
        None,
    )
    .await;
    assert!(!other_issues.to_string().contains("Must never be created"));

    let narrowed = server.cli(
        &restricted_pat,
        &[
            "auth",
            "grant",
            "narrow",
            &primary,
            &grant_id.to_string(),
            "--version",
            "1",
            "--permission",
            "read",
            "--repo-id",
            &first.to_string(),
            "--expires-at",
            &narrow_expiry,
        ],
    );
    assert!(narrowed.status.success(), "ifg grant narrowing failed");
    denied(
        granted
            .raw(Method::GET, &first_path, None)
            .await
            .unwrap_err(),
    );
    let reduced = restricted_api
        .org_grants(&primary)
        .scoped_client(grant_id, 2)
        .await
        .unwrap();
    let post = json!({ "title": "Must not be written after narrowing" });
    denied(
        reduced
            .raw(Method::POST, &first_issues, Some(&post))
            .await
            .unwrap_err(),
    );

    // Start an independent grant in the second organization before revoking the first.
    let other = output(server.cli(
        &default_pat,
        &[
            "auth",
            "grant",
            "request",
            &secondary,
            "--permission",
            "read",
            "--repo-id",
            &second.to_string(),
            "--expires-at",
            &expiry,
        ],
    ));
    let other_review = format!(
        "orgs/{secondary}/grants/requests/{}",
        other["id"].as_str().unwrap()
    );
    status_code(server.decision(&alice, &other_review, true).await, 200);
    let other_grant = alice_api
        .org_grants(&secondary)
        .scoped_client(other["grant_id"].as_i64().unwrap(), 1)
        .await
        .unwrap();

    let read_in_flight = reduced.raw(Method::GET, &first_path, None);
    let org_grants = owner.api.org_grants(&primary);
    let revoke = org_grants.revoke(grant_id, 2);
    let (_, revoked) = tokio::join!(read_in_flight, revoke);
    revoked.unwrap();
    denied(
        reduced
            .raw(Method::GET, &first_path, None)
            .await
            .unwrap_err(),
    );
    denied(
        restricted_api
            .org_grants(&primary)
            .scoped_client(grant_id, 2)
            .await
            .err()
            .unwrap(),
    );
    assert_eq!(
        ok(&other_grant, Method::GET, &other_path, None).await["id"],
        second
    );
    assert_eq!(
        ok(&alice_api, Method::GET, &personal_path, None).await["owner_id"],
        alice.id
    );
    assert_eq!(
        ok(&alice_api, Method::GET, &first_path, None).await["id"],
        first
    );
    let renewed = output(server.cli(
        &default_pat,
        &[
            "auth",
            "grant",
            "request",
            &primary,
            "--permission",
            "read",
            "--repo-id",
            &first.to_string(),
            "--expires-at",
            &expiry,
        ],
    ));
    let renewed_review = format!(
        "orgs/{primary}/grants/requests/{}",
        renewed["id"].as_str().unwrap()
    );
    status_code(server.decision(&alice, &renewed_review, true).await, 200);
    let own = alice_api.org_grants(&primary);
    let active = own.view(grant_id).await.unwrap();
    let version = active["grant"]["version"].as_i64().unwrap();
    let renewed_session = own.scoped_client(grant_id, version).await.unwrap();
    assert_eq!(
        ok(&renewed_session, Method::GET, &first_path, None).await["id"],
        first
    );

    owner
        .api
        .orgs()
        .remove_member(&primary, alice.id)
        .await
        .unwrap();
    denied(
        renewed_session
            .raw(Method::GET, &first_path, None)
            .await
            .unwrap_err(),
    );
    owner
        .api
        .orgs()
        .add_member(&primary, alice.id, Some("admin"))
        .await
        .unwrap();
    denied(
        renewed_session
            .raw(Method::GET, &first_path, None)
            .await
            .unwrap_err(),
    );
    denied(own.scoped_client(grant_id, version).await.err().unwrap());

    assert!(server.config.path().read_dir().unwrap().next().is_none());
}
