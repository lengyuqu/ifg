//! Release lookups use exact tags with a paginated fallback for older servers.
//! Uploads stream the file body. Downloads expose the raw
//! `reqwest::Response` so the caller can hash and write incrementally.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::Error;
use crate::http::Client;
use crate::pagination::Paginator;
use crate::repos::{repo_path, to_body};

/// A release row (server serializes the entity model directly).
#[derive(Debug, Clone, Deserialize)]
pub struct Release {
    pub id: i64,
    pub repo_id: i64,
    pub tag_name: String,
    pub target_commitish: String,
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    pub is_draft: bool,
    pub is_prerelease: bool,
    pub author_id: i64,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    /// True only for the repository's explicit default stable release.
    #[serde(default)]
    pub is_latest: bool,
}

/// `PATCH …/releases/{id}` body (all fields optional).
#[derive(Debug, Default, Serialize)]
pub struct UpdateReleaseOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_draft: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_prerelease: Option<bool>,
    /// Explicit default-stable choice: true pins, false clears, None leaves
    /// unchanged unless the release becomes a draft or pre-release.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_latest: Option<bool>,
}

/// `POST …/releases` request body.
#[derive(Debug, Default, Serialize)]
pub struct CreateReleaseOptions {
    pub tag_name: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_commitish: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_draft: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_prerelease: Option<bool>,
    /// Make this new release the explicit default stable release.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_latest: Option<bool>,
}

/// A release asset (plain JSON array endpoint, not paginated).
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Asset {
    pub id: i64,
    pub release_id: i64,
    pub filename: String,
    pub size: i64,
    pub content_type: String,
    pub download_count: i64,
    /// Hex SHA-256 recorded at upload time; `None` for legacy assets
    /// (unverifiable, not a failure).
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
}

/// `POST …/releases/generate-notes` request body.
#[derive(Debug, Default, Clone, Serialize)]
pub struct GenerateNotesOptions {
    pub tag_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_commitish: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_tag_name: Option<String>,
}

/// Generated notes plus the resolved start tag.
#[derive(Debug, Clone, Deserialize)]
pub struct GeneratedNotes {
    pub tag_name: String,
    #[serde(default)]
    pub name: String,
    pub body: String,
    #[serde(default)]
    pub previous_tag_name: Option<String>,
    #[serde(default)]
    pub commit_count: usize,
}

/// Accessor for release endpoints of one repository.
pub struct Releases<'a> {
    client: &'a Client,
    owner: String,
    repo: String,
}

impl Client {
    /// Release endpoints of `owner/repo`.
    pub fn releases(&self, owner: &str, repo: &str) -> Releases<'_> {
        Releases {
            client: self,
            owner: owner.to_string(),
            repo: repo.to_string(),
        }
    }
}

impl Releases<'_> {
    fn releases_path(&self) -> String {
        format!("{}/releases", repo_path(&self.owner, &self.repo))
    }

    fn release_path(&self, id: i64) -> String {
        format!("{}/{id}", self.releases_path())
    }

    fn assets_path(&self, release_id: i64) -> String {
        format!("{}/assets", self.release_path(release_id))
    }

    fn attestations_path(&self, release_id: i64) -> String {
        format!("{}/attestations", self.release_path(release_id))
    }

    fn asset_path(&self, asset_id: i64) -> String {
        format!(
            "{}/releases/assets/{asset_id}",
            repo_path(&self.owner, &self.repo)
        )
    }

    /// List releases (paginated, newest first server-side).
    pub fn list(&self) -> Paginator<Release> {
        self.client.paginate(self.releases_path())
    }

    /// Raw JSON twin of [`Releases::list`].
    pub fn list_raw(&self) -> Paginator<Value> {
        self.client.paginate(self.releases_path())
    }

    /// `GET …/releases/{id}`.
    pub async fn get(&self, id: i64) -> Result<Release, Error> {
        self.client
            .send(crate::Method::GET, &self.release_path(id), None)
            .await
    }

    /// Raw JSON twin of [`Releases::get`].
    pub async fn get_raw(&self, id: i64) -> Result<Value, Error> {
        self.client
            .send(crate::Method::GET, &self.release_path(id), None)
            .await
    }

    /// `GET …/releases/tags/{tag}`. Servers without the route answer 404,
    /// so a miss falls back to paging through the listing (older behavior).
    pub async fn get_by_tag(&self, tag: &str) -> Result<Option<Release>, Error> {
        // Tags come from the command line and may contain `/` or `?`
        // (`release-1/rc`); unencoded they would change the route.
        let path = format!("{}/tags/{}", self.releases_path(), crate::path_segment(tag));
        match self
            .client
            .send::<Release>(crate::Method::GET, &path, None)
            .await
        {
            Ok(release) => Ok(Some(release)),
            Err(Error::Api { status: 404, .. }) => {
                let releases = self.list().collect().await?;
                Ok(releases.into_iter().find(|release| release.tag_name == tag))
            }
            Err(error) => Err(error),
        }
    }

    /// Alias kept for call sites that predate the by-tag route.
    pub async fn find_by_tag(&self, tag: &str) -> Result<Option<Release>, Error> {
        self.get_by_tag(tag).await
    }

    /// Raw JSON twin of [`Releases::get_by_tag`], including the paginated
    /// fallback for servers that do not implement the by-tag route.
    pub async fn get_by_tag_raw(&self, tag: &str) -> Result<Option<Value>, Error> {
        let path = format!("{}/tags/{}", self.releases_path(), crate::path_segment(tag));
        match self
            .client
            .send::<Value>(crate::Method::GET, &path, None)
            .await
        {
            Ok(release) => Ok(Some(release)),
            Err(Error::Api { status: 404, .. }) => {
                let releases = self.list_raw().collect().await?;
                Ok(releases
                    .into_iter()
                    .find(|release| release.get("tag_name").and_then(Value::as_str) == Some(tag)))
            }
            Err(error) => Err(error),
        }
    }

    /// `PATCH …/releases/{id}`.
    pub async fn update(&self, id: i64, options: &UpdateReleaseOptions) -> Result<Release, Error> {
        self.client
            .send(
                crate::Method::PATCH,
                &self.release_path(id),
                Some(&to_body(options)?),
            )
            .await
    }

    /// Raw JSON twin of [`Releases::update`].
    pub async fn update_raw(
        &self,
        id: i64,
        options: &UpdateReleaseOptions,
    ) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::PATCH,
                &self.release_path(id),
                Some(&to_body(options)?),
            )
            .await
    }

    /// Preview the exact release, tag object and commit before changing a target.
    pub async fn preview_target_raw(&self, id: i64, target: &str) -> Result<Value, Error> {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("target", target)
            .finish();
        let path = format!("{}/target?{query}", self.release_path(id));
        self.client.send(crate::Method::GET, &path, None).await
    }

    /// Apply a target change and metadata edit using a preview's exact values.
    pub async fn edit_target_raw(
        &self,
        id: i64,
        target: &str,
        commit_sha: &str,
        expected: &Value,
        options: &UpdateReleaseOptions,
    ) -> Result<Value, Error> {
        let mut body = to_body(options)?;
        body["target"] = Value::String(target.into());
        body["expected_commit_sha"] = Value::String(commit_sha.into());
        body["expected"] = expected.clone();
        let path = format!("{}/target", self.release_path(id));
        self.client
            .send(crate::Method::PATCH, &path, Some(&body))
            .await
    }

    /// Preview release deletion and optional cleanup of its exact Git tag.
    pub async fn preview_cleanup_raw(&self, id: i64) -> Result<Value, Error> {
        let path = format!("{}/cleanup-tag", self.release_path(id));
        self.client.send(crate::Method::GET, &path, None).await
    }

    /// Delete the release first, then conditionally clean up the tag. The
    /// response reports both outcomes, including partial success.
    pub async fn delete_and_cleanup_raw(&self, id: i64, expected: &Value) -> Result<Value, Error> {
        let path = format!("{}/cleanup-tag", self.release_path(id));
        self.client
            .send(crate::Method::POST, &path, Some(expected))
            .await
    }

    /// `DELETE …/releases/{id}`. Handlers may answer 204 with no body, so
    /// the response is decoded tolerantly (`null` for empty).
    pub async fn delete(&self, id: i64) -> Result<Value, Error> {
        let bytes = self
            .client
            .raw(crate::Method::DELETE, &self.release_path(id), None)
            .await?;
        crate::error::json_or_null(&bytes)
    }

    /// `POST …/releases`.
    pub async fn create(&self, options: &CreateReleaseOptions) -> Result<Release, Error> {
        self.client
            .send(
                crate::Method::POST,
                &self.releases_path(),
                Some(&to_body(options)?),
            )
            .await
    }

    /// Raw JSON twin of [`Releases::create`].
    pub async fn create_raw(&self, options: &CreateReleaseOptions) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &self.releases_path(),
                Some(&to_body(options)?),
            )
            .await
    }

    /// `GET …/releases/{release_id}/assets` — plain array.
    pub async fn assets(&self, release_id: i64) -> Result<Vec<Asset>, Error> {
        self.client
            .send(crate::Method::GET, &self.assets_path(release_id), None)
            .await
    }

    /// Raw JSON twin of [`Releases::assets`].
    pub async fn assets_raw(&self, release_id: i64) -> Result<Value, Error> {
        self.client
            .send(crate::Method::GET, &self.assets_path(release_id), None)
            .await
    }

    /// `POST …/releases/{release_id}/assets` with a streaming body. The
    /// filename rides the `x-asset-filename` header (server also parses
    /// `Content-Disposition`, but the plain header avoids quoting rules).
    /// The file must exist; reading is streamed, never buffered whole.
    pub async fn upload_file(
        &self,
        release_id: i64,
        path: &std::path::Path,
        content_type: &str,
    ) -> Result<Asset, Error> {
        let filename = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| Error::Config(format!("no usable filename in {}", path.display())))?;
        let value = self.upload_file_raw(release_id, path, content_type).await?;
        serde_json::from_value(value).map_err(|source| Error::Decode {
            body_snippet: format!("asset response for {filename}"),
            source,
        })
    }

    /// Raw JSON twin of [`Releases::upload_file`].
    pub async fn upload_file_raw(
        &self,
        release_id: i64,
        path: &std::path::Path,
        content_type: &str,
    ) -> Result<Value, Error> {
        let file = tokio::fs::File::open(path)
            .await
            .map_err(|e| Error::Config(format!("could not open {}: {e}", path.display())))?;
        self.upload_open_file_raw(release_id, path, content_type, file)
            .await
    }

    /// Stream an already-open file. `path` supplies the asset's filename,
    /// allowing callers to open their attachments before creating the release.
    pub async fn upload_open_file_raw(
        &self,
        release_id: i64,
        path: &std::path::Path,
        content_type: &str,
        file: tokio::fs::File,
    ) -> Result<Value, Error> {
        self.store_open_file_raw(release_id, path, content_type, file, None)
            .await
    }

    /// Read actual stored bytes on the server, without increasing download counts.
    /// Old servers may ignore the query and return metadata only. Callers must
    /// check for content_sha256 and content_size, never substitute manifest data.
    pub async fn verify_remote_raw(&self, asset_id: i64) -> Result<Value, Error> {
        let path = format!("{}?verify=true", self.asset_path(asset_id));
        self.client.send(crate::Method::GET, &path, None).await
    }

    /// POST for normal uploads. PUT compares the expected id (zero for a
    /// missing name), so an unsupported server cannot silently append a file.
    pub async fn store_open_file_raw(
        &self,
        release_id: i64,
        path: &std::path::Path,
        content_type: &str,
        file: tokio::fs::File,
        expected_id: Option<i64>,
    ) -> Result<Value, Error> {
        use tokio_util::io::ReaderStream;

        // Default 8 KiB chunks make large assets do thousands of syscalls.
        let body = reqwest::Body::wrap_stream(ReaderStream::with_capacity(file, 64 * 1024));
        let filename = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| Error::Config(format!("no usable filename in {}", path.display())))?;
        let mut headers = vec![(
            reqwest::header::CONTENT_DISPOSITION,
            reqwest::header::HeaderValue::from_str(&format!(
                "attachment; filename*=UTF-8''{}",
                crate::path_segment(filename)
            ))
            .map_err(|_| Error::Config("invalid release asset filename".into()))?,
        )];
        if filename.is_ascii() {
            headers.push((
                reqwest::header::HeaderName::from_static("x-asset-filename"),
                reqwest::header::HeaderValue::from_str(filename)
                    .map_err(|_| Error::Config("invalid release asset filename".into()))?,
            ));
        }
        let method = if let Some(id) = expected_id {
            headers.push((
                reqwest::header::HeaderName::from_static("x-expected-asset-id"),
                id.into(),
            ));
            crate::Method::PUT
        } else {
            crate::Method::POST
        };
        let response = self
            .client
            .raw_with_stream_body(
                method,
                &self.assets_path(release_id),
                body,
                content_type,
                &headers,
            )
            .await?;
        let bytes = response.bytes().await.map_err(Error::Transport)?;
        serde_json::from_slice(&bytes).map_err(|source| Error::Decode {
            body_snippet: crate::error::snippet(&bytes),
            source,
        })
    }

    /// `GET …/releases/assets/{asset_id}/download` — returns the un-read
    /// response: the caller streams, hashes against `x-checksum-sha256`
    /// (also exposed via [`Asset::sha256`]) and writes a `.part` file before
    /// renaming (design doc §4.5).
    pub async fn download(&self, asset_id: i64) -> Result<reqwest::Response, Error> {
        let path = format!("{}/download", self.asset_path(asset_id));
        self.client.download_response(&path).await
    }

    /// `DELETE …/releases/assets/{asset_id}`. The server answers 204 with no
    /// body, so the response is decoded tolerantly (`null` for empty).
    pub async fn delete_asset(&self, asset_id: i64) -> Result<Value, Error> {
        let bytes = self
            .client
            .raw(crate::Method::DELETE, &self.asset_path(asset_id), None)
            .await?;
        crate::error::json_or_null(&bytes)
    }

    /// `GET …/releases/{release_id}/attestations` — stored detached publisher
    /// signatures. The server reports `current` as a hint only; clients verify
    /// signatures and trust independently.
    pub async fn list_attestations_raw(&self, release_id: i64) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::GET,
                &self.attestations_path(release_id),
                None,
            )
            .await
    }

    /// `POST …/releases/{release_id}/attestations` — submit a detached
    /// Ed25519 signature over the canonical release manifest.
    pub async fn submit_attestation_raw(
        &self,
        release_id: i64,
        body: &Value,
    ) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &self.attestations_path(release_id),
                Some(body),
            )
            .await
    }

    /// `POST …/releases/generate-notes` — read-only preview of generated notes.
    pub async fn generate_notes(
        &self,
        options: &GenerateNotesOptions,
    ) -> Result<GeneratedNotes, Error> {
        let value = self.generate_notes_raw(options).await?;
        serde_json::from_value(value).map_err(|source| Error::Decode {
            body_snippet: "generated release notes response".into(),
            source,
        })
    }

    /// Raw JSON twin of [`Releases::generate_notes`].
    pub async fn generate_notes_raw(&self, options: &GenerateNotesOptions) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/generate-notes", self.releases_path()),
                Some(&to_body(options)?),
            )
            .await
    }
}

/// Tag source facts returned by `GET …/git/tags/{tag}`.
#[derive(Debug, Clone, Deserialize)]
pub struct TagSource {
    pub tag: String,
    pub object_sha: String,
    pub commit_sha: String,
    #[serde(default)]
    pub annotated: bool,
    #[serde(default)]
    pub message: String,
}

impl Releases<'_> {
    fn tag_source_path(&self, tag: &str) -> String {
        format!(
            "{}/git/tags/{}",
            repo_path(&self.owner, &self.repo),
            crate::path_segment(tag)
        )
    }

    /// `GET …/git/tags/{tag}`: peeled commit, annotation status and message.
    pub async fn tag_source(&self, tag: &str) -> Result<TagSource, Error> {
        self.client
            .send(crate::Method::GET, &self.tag_source_path(tag), None)
            .await
    }

    /// Raw JSON twin of [`Releases::tag_source`].
    pub async fn tag_source_raw(&self, tag: &str) -> Result<Value, Error> {
        self.client
            .send(crate::Method::GET, &self.tag_source_path(tag), None)
            .await
    }

    /// `GET …/releases/{id}/archive/{archive}` — source archive of the
    /// release's resolved target commit. The caller streams and checks the
    /// `x-commit-sha` header before writing anything.
    pub async fn download_release_archive(
        &self,
        release_id: i64,
        archive: &str,
    ) -> Result<reqwest::Response, Error> {
        let path = format!(
            "{}/archive/{}",
            self.release_path(release_id),
            crate::path_segment(archive)
        );
        self.client.download_response(&path).await
    }
}
