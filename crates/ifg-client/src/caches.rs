//! Repository CI cache management (`actions/caches`): list metadata and delete
//! one cache archive. Archives are addressed by their opaque entry id; the
//! server matches each entry to the authenticated repository.

use serde::Deserialize;
use serde_json::Value;

use crate::error::Error;
use crate::http::Client;
use crate::repos::repo_path;

/// A CI cache entry. `key_hash` is the SHA-256 of the cache key.
#[derive(Debug, Clone, Deserialize)]
pub struct CacheEntry {
    pub id: i64,
    pub key_hash: String,
    pub size: i64,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub last_accessed_at: Option<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
}

/// Accessor for the CI caches of one repository.
pub struct Caches<'a> {
    client: &'a Client,
    owner: String,
    repo: String,
}

impl Client {
    /// CI cache management endpoints of `owner/repo`.
    pub fn caches(&self, owner: &str, repo: &str) -> Caches<'_> {
        Caches {
            client: self,
            owner: owner.to_string(),
            repo: repo.to_string(),
        }
    }
}

impl Caches<'_> {
    fn base_path(&self) -> String {
        format!("{}/actions/caches", repo_path(&self.owner, &self.repo))
    }

    /// `GET …/actions/caches` — raw list of cache metadata.
    pub async fn list_raw(&self) -> Result<Value, Error> {
        self.client
            .send(crate::Method::GET, &self.base_path(), None)
            .await
    }

    /// Versioned, complete metadata inventory for a bulk-delete preview.
    pub async fn inventory_raw(&self) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::GET,
                &format!("{}?inventory=true", self.base_path()),
                None,
            )
            .await
    }

    /// Typed twin of [`Caches::list_raw`].
    pub async fn list(&self) -> Result<Vec<CacheEntry>, Error> {
        self.client
            .send(crate::Method::GET, &self.base_path(), None)
            .await
    }

    /// `DELETE …/actions/caches/{id}`; 204 becomes `null`.
    pub async fn delete_raw(&self, id: i64) -> Result<Value, Error> {
        let bytes = self
            .client
            .raw(
                crate::Method::DELETE,
                &format!("{}/{}", self.base_path(), id),
                None,
            )
            .await?;
        crate::error::json_or_null(&bytes)
    }

    /// Conditional delete; a version-2 inventory must be confirmed first.
    pub async fn delete_for_ref_raw(&self, id: i64, reference: &str) -> Result<Value, Error> {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("ref", reference)
            .finish();
        let bytes = self
            .client
            .raw(
                crate::Method::DELETE,
                &format!("{}/{id}/ref-exclusive?{query}", self.base_path()),
                None,
            )
            .await?;
        crate::error::json_or_null(&bytes)
    }
}
