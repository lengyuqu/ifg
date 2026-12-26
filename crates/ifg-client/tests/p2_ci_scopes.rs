use ifg_client::{CiRepositoryScope, Client, Error, Secret};
use wiremock::MockServer;

#[tokio::test]
async fn scoped_methods_refuse_payloads_that_a_legacy_repo_route_could_ignore() {
    let server = MockServer::start().await;
    let client = Client::builder(server.uri()).build().unwrap();
    let scope = CiRepositoryScope::Private;
    let secret = Secret::new("disposable-test-input");

    assert!(matches!(
        client
            .secrets("team", "service")
            .set_with_scope("DEPLOY", &secret, Some(&scope))
            .await,
        Err(Error::Config(_))
    ));
    assert!(matches!(
        client.org_secrets("team").set_raw("DEPLOY", &secret).await,
        Err(Error::Config(_))
    ));
    assert!(matches!(
        client
            .variables("team", "service")
            .set_with_scope("MODE", "test", None, Some(&scope))
            .await,
        Err(Error::Config(_))
    ));
    assert!(matches!(
        client
            .org_variables("team")
            .set_with_scope("MODE", "test", Some("staging"), Some(&scope))
            .await,
        Err(Error::Config(_))
    ));
    assert!(matches!(
        client
            .org_variables("team")
            .delete_raw("MODE", Some("staging"))
            .await,
        Err(Error::Config(_))
    ));
    assert!(server.received_requests().await.unwrap().is_empty());
}
