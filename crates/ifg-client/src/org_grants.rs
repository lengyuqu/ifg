//! Organization grants and version-bound REST sessions.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::http::{join_path, Client};
use crate::{Error, Method, Secret};

/// Organization grant access. Write includes read; empty access is explicit.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OrgGrantPermission {
    None,
    Read,
    Write,
}

/// Complete bounds. An empty repository list grants no repository access.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct OrgGrantBounds {
    pub permission: OrgGrantPermission,
    pub repository_ids: Vec<i64>,
    pub expires_at: String,
}

/// Organization-scoped grant management with the client's existing identity.
pub struct OrgGrants<'a> {
    client: &'a Client,
    path: String,
}

impl Client {
    /// Discover organization grants independently of the caller's PAT scopes.
    pub async fn supports_org_grants(&self) -> Result<bool, Error> {
        let url = join_path(self.base(), "org-grants/capabilities")?;
        let response = self
            .no_redirect_http()
            .get(url)
            .timeout(self.request_timeout())
            .send()
            .await
            .map_err(Error::Transport)?;
        match response.status().as_u16() {
            404 | 405 => Ok(false),
            200..=299 => {
                let bytes = response.bytes().await.map_err(Error::Transport)?;
                let advertised = serde_json::from_slice::<Value>(&bytes)
                    .ok()
                    .and_then(|value| value["protocol_version"].as_u64());
                Ok(advertised == Some(1))
            }
            status => Err(crate::error::api_error(status, b"")),
        }
    }

    pub fn org_grants(&self, org: &str) -> OrgGrants<'_> {
        OrgGrants {
            client: self,
            path: format!("orgs/{}/grants", crate::path_segment(org)),
        }
    }
}

impl OrgGrants<'_> {
    pub async fn list(&self, all: bool) -> Result<Value, Error> {
        let path = if all {
            format!("{}?all=true", self.path)
        } else {
            self.path.clone()
        };
        self.client.send(Method::GET, &path, None).await
    }

    pub async fn view(&self, id: i64) -> Result<Value, Error> {
        self.client
            .send(Method::GET, &format!("{}/{id}", self.path), None)
            .await
    }

    pub async fn request_view(&self, id: &str) -> Result<Value, Error> {
        self.client
            .send(
                Method::GET,
                &format!("{}/requests/{}", self.path, crate::path_segment(id)),
                None,
            )
            .await
    }

    pub async fn request(
        &self,
        bounds: &OrgGrantBounds,
        request_id: Option<&str>,
    ) -> Result<Value, Error> {
        self.client
            .send(
                Method::POST,
                &format!("{}/requests", self.path),
                Some(&json!({ "bounds": bounds, "request_id": request_id })),
            )
            .await
    }

    pub async fn narrow(
        &self,
        id: i64,
        expected_version: i64,
        bounds: &OrgGrantBounds,
    ) -> Result<Value, Error> {
        self.client
            .send(
                Method::PATCH,
                &format!("{}/{id}", self.path),
                Some(&json!({ "expected_version": expected_version, "bounds": bounds })),
            )
            .await
    }

    pub async fn revoke(&self, id: i64, expected_version: i64) -> Result<Value, Error> {
        self.client
            .send(
                Method::POST,
                &format!("{}/{id}/revoke", self.path),
                Some(&json!({ "expected_version": expected_version })),
            )
            .await
    }

    /// Exchange an approved, explicitly selected version for a short-lived
    /// session. The exchange never follows redirects or includes response
    /// bodies in errors. The result is a separate client, with no fallback.
    pub async fn scoped_client(&self, id: i64, expected_version: i64) -> Result<Client, Error> {
        let url = join_path(self.client.base(), &format!("{}/{id}/sessions", self.path))?;
        let pat = self.client.token_option().ok_or_else(|| {
            Error::Config("organization grant sessions require an existing PAT".into())
        })?;
        let response = self
            .client
            .no_redirect_http()
            .post(url)
            .timeout(self.client.request_timeout())
            .bearer_auth(pat.expose())
            .header("X-IronForge-Grant-Exchange", "1")
            .json(&json!({ "expected_version": expected_version }))
            .send()
            .await
            .map_err(Error::Transport)?;
        if !response.status().is_success() {
            return Err(crate::error::api_error(response.status().as_u16(), b""));
        }
        #[derive(Deserialize)]
        struct Session {
            access_token: String,
        }
        let bytes = response.bytes().await.map_err(Error::Transport)?;
        let session: Session = serde_json::from_slice(&bytes)
            .map_err(|_| Error::Config("server returned an invalid organization session".into()))?;
        session
            .access_token
            .strip_prefix("ifg_org_")
            .filter(|raw| raw.len() == 64 && raw.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .ok_or_else(|| {
                Error::Config("server returned an invalid organization session".into())
            })?;
        Ok(self
            .client
            .with_org_grant_token(Secret::new(session.access_token)))
    }
}
