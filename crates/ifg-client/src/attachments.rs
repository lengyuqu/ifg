//! Issue and pull-request attachments (`/issues/{number}/assets` and
//! `/pulls/{number}/assets`): list, view, streamed multipart upload and
//! download. Ownership and size/type checks remain server-enforced; this
//! module only carries the request and returns raw/typed JSON.

use std::path::Path;

use serde::Deserialize;
use serde_json::Value;
use tokio_util::io::ReaderStream;

use crate::error::Error;
use crate::http::Client;
use crate::repos::repo_path;

/// Server-side attachment size limit (100 MiB).
pub const MAX_ATTACHMENT_SIZE: u64 = 100 * 1024 * 1024;
/// The server's `Idempotency-Key` middleware buffers the whole request body
/// up to 4 MiB. Multipart framing adds a little overhead, so only requests
/// below this file size carry the key.
pub const IDEMPOTENT_UPLOAD_MAX: u64 = 3 * 1024 * 1024;

/// An issue or pull-request attachment.
#[derive(Debug, Clone, Deserialize)]
pub struct Attachment {
    pub id: i64,
    #[serde(default)]
    pub uuid: Option<String>,
    pub name: String,
    pub size: i64,
    #[serde(default)]
    pub content_type: Option<String>,
    #[serde(default)]
    pub download_count: Option<i64>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub browser_download_url: Option<String>,
}

/// Which resource the attachment hangs off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentTarget {
    Issue,
    PullRequest,
    /// `number` is the comment id under `issues/comments/{id}/assets`.
    IssueComment,
    /// Inline PR review comment ID, distinct from a review ID or PR number.
    ReviewComment,
    /// A top-level PR review or general comment. The ID is the second argument.
    PrReview {
        pull_number: i64,
    },
}

/// Per-file recovery identity. The server verifies both the parent and every
/// byte of the upload before recording it together with its receipt.
pub struct RecoverableUpload<'a> {
    pub expected_object_id: i64,
    pub sha256: &'a str,
    pub recovery_header: &'a str,
}

/// Accessor for attachment endpoints of one repository.
pub struct Attachments<'a> {
    client: &'a Client,
    owner: String,
    repo: String,
}

impl Client {
    /// Attachment endpoints of `owner/repo`.
    pub fn attachments(&self, owner: &str, repo: &str) -> Attachments<'_> {
        Attachments {
            client: self,
            owner: owner.to_string(),
            repo: repo.to_string(),
        }
    }
}

impl Attachments<'_> {
    fn base(&self, target: AttachmentTarget, number: i64) -> String {
        let repo = repo_path(&self.owner, &self.repo);
        match target {
            AttachmentTarget::Issue => format!("{repo}/issues/{number}"),
            AttachmentTarget::PullRequest => format!("{repo}/pulls/{number}"),
            AttachmentTarget::IssueComment => format!("{repo}/issues/comments/{number}"),
            AttachmentTarget::ReviewComment => format!("{repo}/pulls/comments/{number}"),
            AttachmentTarget::PrReview { pull_number } => {
                format!("{repo}/pulls/{pull_number}/reviews/{number}")
            }
        }
    }

    fn assets_path(&self, target: AttachmentTarget, number: i64) -> String {
        format!("{}/assets", self.base(target, number))
    }

    fn asset_path(&self, target: AttachmentTarget, number: i64, attachment_id: i64) -> String {
        format!("{}/{attachment_id}", self.assets_path(target, number))
    }

    /// `GET …/assets` — plain array of attachment metadata.
    pub async fn list(
        &self,
        target: AttachmentTarget,
        number: i64,
    ) -> Result<Vec<Attachment>, Error> {
        self.client
            .send(crate::Method::GET, &self.assets_path(target, number), None)
            .await
    }

    /// Raw JSON twin of [`Attachments::list`].
    pub async fn list_raw(&self, target: AttachmentTarget, number: i64) -> Result<Value, Error> {
        self.client
            .send(crate::Method::GET, &self.assets_path(target, number), None)
            .await
    }

    /// `GET …/assets` and pick the attachment with `attachment_id`; returns
    /// the raw server object. Fails with a not-found style error when absent.
    pub async fn view_raw(
        &self,
        target: AttachmentTarget,
        number: i64,
        attachment_id: i64,
    ) -> Result<Value, Error> {
        let items = self.list_raw(target, number).await?;
        items
            .as_array()
            .and_then(|items| {
                items
                    .iter()
                    .find(|item| item["id"].as_i64() == Some(attachment_id))
            })
            .cloned()
            .ok_or_else(|| Error::StateMismatch(format!("attachment {attachment_id} not found")))
    }

    /// Stream a local file as multipart field `attachment`. `filename` is the
    /// name sent to the server (validated by the caller and by the server).
    pub async fn upload_file_raw(
        &self,
        target: AttachmentTarget,
        number: i64,
        path: &Path,
        filename: &str,
        content_type: &str,
    ) -> Result<Value, Error> {
        self.upload(target, number, path, filename, content_type, None)
            .await
    }

    pub async fn upload_recoverable(
        &self,
        target: AttachmentTarget,
        number: i64,
        path: &Path,
        filename: &str,
        content_type: &str,
        recovery: RecoverableUpload<'_>,
    ) -> Result<Value, Error> {
        self.upload(target, number, path, filename, content_type, Some(recovery))
            .await
    }

    async fn upload(
        &self,
        target: AttachmentTarget,
        number: i64,
        path: &Path,
        filename: &str,
        content_type: &str,
        recovery: Option<RecoverableUpload<'_>>,
    ) -> Result<Value, Error> {
        let file = tokio::fs::File::open(path)
            .await
            .map_err(|error| Error::Config(format!("cannot open {}: {error}", path.display())))?;
        let size = file
            .metadata()
            .await
            .map_err(|error| Error::Config(format!("cannot inspect {}: {error}", path.display())))?
            .len();
        let stream = ReaderStream::new(file);
        let body = reqwest::Body::wrap_stream(stream);
        let part = reqwest::multipart::Part::stream_with_length(body, size)
            .file_name(filename.to_string())
            .mime_str(content_type)
            .map_err(|error| Error::Config(format!("invalid content type: {error}")))?;
        let form = reqwest::multipart::Form::new().part("attachment", part);
        let mut path = self.assets_path(target, number);
        if let Some(recovery) = &recovery {
            let expected = recovery.expected_object_id;
            let query = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("expected_object_id", &expected.to_string())
                .append_pair("sha256", recovery.sha256)
                .finish();
            path.push('?');
            path.push_str(&query);
        }
        let response = self
            .client
            .send_multipart_raw(
                &path,
                form,
                recovery.is_none() && size <= IDEMPOTENT_UPLOAD_MAX,
                recovery.map(|value| value.recovery_header),
            )
            .await?;
        let bytes = response.bytes().await.map_err(Error::Transport)?;
        serde_json::from_slice(&bytes).map_err(|error| Error::Decode {
            body_snippet: crate::error::snippet(&bytes),
            source: error,
        })
    }

    /// Delete only the attachment belonging to the specified parent.
    pub async fn delete(
        &self,
        target: AttachmentTarget,
        number: i64,
        attachment_id: i64,
    ) -> Result<(), Error> {
        let path = self.asset_path(target, number, attachment_id);
        self.client.raw(crate::Method::DELETE, &path, None).await?;
        Ok(())
    }

    /// `GET …/assets/{attachment_id}` as an un-read streaming response.
    pub async fn download(
        &self,
        target: AttachmentTarget,
        number: i64,
        attachment_id: i64,
    ) -> Result<reqwest::Response, Error> {
        let path = self.asset_path(target, number, attachment_id);
        self.client.download_response(&path).await
    }
}
