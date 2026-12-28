//! `repos` resource group. DTOs mirror the server's `RepoResponse` /
//! `CreateRepoRequest` field names; only fields the CLI displays are
//! declared (D4: unknown fields ignored).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::Error;
use crate::http::Client;
use crate::pagination::{Paginator, PER_PAGE};

/// Repository view (`GET /repos/{owner}/{name}`, list item, create result).
#[derive(Debug, Clone, Deserialize)]
pub struct Repo {
    pub id: i64,
    pub owner_id: i64,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub site: Option<String>,
    pub is_private: bool,
    #[serde(default)]
    pub archived: bool,
    pub default_branch: String,
    #[serde(default)]
    pub settings_version: Option<String>,
    #[serde(default)]
    pub supports_repo_merge_policy: bool,
    #[serde(default)]
    pub supports_repo_homepage: bool,
    #[serde(default)]
    pub issues_enabled: Option<bool>,
    #[serde(default)]
    pub wiki_enabled: Option<bool>,
    #[serde(default)]
    pub feature_settings_version: Option<i64>,
    #[serde(default)]
    pub merge_policy: Option<MergePolicy>,
    #[serde(default)]
    pub topics: Option<Vec<String>>,
    pub stars_count: i64,
    pub forks_count: i64,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
}

/// Effective pull request merge settings from a repository detail response.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct MergePolicy {
    pub version: i64,
    pub default_merge_method: String,
    pub allow_merge: bool,
    pub allow_squash: bool,
    pub allow_rebase: bool,
    pub delete_branch_on_merge: bool,
}

/// Repository collaborator row. `id` is the collaborator record ID, whereas
/// `user_id` identifies the user and is used by the delete endpoint.
#[derive(Debug, Clone, Deserialize)]
pub struct Collaborator {
    pub id: i64,
    pub repo_id: i64,
    pub user_id: i64,
    pub permission: String,
}

/// `POST /repos` request body. Field names match the server exactly;
/// `Option` fields are omitted from the JSON when unset.
#[derive(Debug, Default, Serialize)]
pub struct CreateRepoOptions {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_private: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub org: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_init: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gitignores: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub readme: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue_labels: Option<String>,
    /// Copy an existing template repository (its numeric id).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template_repo_id: Option<i64>,
}

pub(crate) fn to_body<T: Serialize>(value: &T) -> Result<Value, Error> {
    serde_json::to_value(value).map_err(|e| Error::Config(format!("could not encode request: {e}")))
}

/// Accessor for repository endpoints; borrows the client, holds no state.
pub struct Repos<'a> {
    client: &'a Client,
}

impl Client {
    /// Repository endpoints.
    pub fn repos(&self) -> Repos<'_> {
        Repos { client: self }
    }
}

impl Repos<'_> {
    /// Read whether the authenticated caller starred the repository.
    pub async fn starred(&self, owner: &str, name: &str) -> Result<bool, Error> {
        #[derive(Deserialize)]
        struct StarStatus {
            starred: bool,
        }

        let response: StarStatus = self
            .client
            .send(
                crate::Method::GET,
                &format!("{}/starred", repo_path(owner, name)),
                None,
            )
            .await?;
        Ok(response.starred)
    }

    pub async fn fork(&self, owner: &str, name: &str) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/fork", repo_path(owner, name)),
                None,
            )
            .await
    }

    /// Fork into an organization namespace (`POST …/fork` with `{org}`).
    pub async fn fork_into(&self, owner: &str, name: &str, org: &str) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/fork", repo_path(owner, name)),
                Some(&serde_json::json!({ "org": org })),
            )
            .await
    }

    /// Request fork options only after the repository advertises support.
    pub async fn fork_with_options(
        &self,
        owner: &str,
        name: &str,
        options: &Value,
    ) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/fork", repo_path(owner, name)),
                Some(options),
            )
            .await
    }

    /// Request a specific state so retries and concurrent callers do not toggle it off.
    pub async fn star_raw(&self, owner: &str, name: &str) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::PUT,
                &format!("{}/star?starred=true", repo_path(owner, name)),
                None,
            )
            .await
    }

    /// `DELETE /repos/{owner}/{name}/star` — idempotent unstar.
    pub async fn unstar_raw(&self, owner: &str, name: &str) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::DELETE,
                &format!("{}/star", repo_path(owner, name)),
                None,
            )
            .await
    }

    /// `GET /repos/{owner}/{name}/watch` — current watch state object.
    pub async fn watch_status_raw(&self, owner: &str, name: &str) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::GET,
                &format!("{}/watch", repo_path(owner, name)),
                None,
            )
            .await
    }

    /// `PUT /repos/{owner}/{name}/watch` with `{state}`.
    pub async fn set_watch_raw(
        &self,
        owner: &str,
        name: &str,
        state: &str,
    ) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::PUT,
                &format!("{}/watch", repo_path(owner, name)),
                Some(&serde_json::json!({ "state": state })),
            )
            .await
    }

    /// `DELETE /repos/{owner}/{name}/watch` — stop watching.
    pub async fn unwatch_raw(&self, owner: &str, name: &str) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::DELETE,
                &format!("{}/watch", repo_path(owner, name)),
                None,
            )
            .await
    }

    /// Paginated stargazers (`GET …/stargazers`).
    pub fn stargazers_raw(&self, owner: &str, name: &str) -> Paginator<Value> {
        self.client
            .paginate(format!("{}/stargazers", repo_path(owner, name)))
    }

    /// Paginated active watchers (`GET …/watchers`).
    pub fn watchers_raw(&self, owner: &str, name: &str) -> Paginator<Value> {
        self.client
            .paginate(format!("{}/watchers", repo_path(owner, name)))
    }

    /// `POST /repos/{owner}/{name}/transfer`.
    pub async fn transfer_raw(
        &self,
        owner: &str,
        name: &str,
        new_owner: &str,
    ) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/transfer", repo_path(owner, name)),
                Some(&serde_json::json!({ "new_owner": new_owner })),
            )
            .await
    }

    /// Pull-mirror configuration (`GET /repos/{owner}/{name}/mirror`).
    pub async fn get_mirror_raw(&self, owner: &str, name: &str) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::GET,
                &format!("{}/mirror", repo_path(owner, name)),
                None,
            )
            .await
    }

    /// Pull-mirror configuration (`POST /repos/{owner}/{name}/mirror`).
    pub async fn create_mirror_raw(
        &self,
        owner: &str,
        name: &str,
        body: &Value,
    ) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/mirror", repo_path(owner, name)),
                Some(body),
            )
            .await
    }

    /// Pull-mirror configuration (`PATCH /repos/{owner}/{name}/mirror`).
    pub async fn update_mirror_raw(
        &self,
        owner: &str,
        name: &str,
        body: &Value,
    ) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::PATCH,
                &format!("{}/mirror", repo_path(owner, name)),
                Some(body),
            )
            .await
    }

    /// Pull-mirror configuration (`DELETE /repos/{owner}/{name}/mirror`).
    pub async fn delete_mirror_raw(&self, owner: &str, name: &str) -> Result<(), Error> {
        let bytes = self
            .client
            .raw(
                crate::Method::DELETE,
                &format!("{}/mirror", repo_path(owner, name)),
                None,
            )
            .await?;
        crate::error::json_or_null(&bytes)?;
        Ok(())
    }

    /// Trigger one pull-mirror sync (`POST …/mirror/sync`).
    pub async fn sync_mirror_raw(&self, owner: &str, name: &str) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/mirror/sync", repo_path(owner, name)),
                None,
            )
            .await
    }

    /// Push-mirror configuration (`GET /repos/{owner}/{name}/push-mirror`).
    pub async fn get_push_mirror_raw(&self, owner: &str, name: &str) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::GET,
                &format!("{}/push-mirror", repo_path(owner, name)),
                None,
            )
            .await
    }

    /// Push-mirror configuration (`POST /repos/{owner}/{name}/push-mirror`).
    pub async fn create_push_mirror_raw(
        &self,
        owner: &str,
        name: &str,
        body: &Value,
    ) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/push-mirror", repo_path(owner, name)),
                Some(body),
            )
            .await
    }

    /// Push-mirror configuration (`PATCH /repos/{owner}/{name}/push-mirror`).
    pub async fn update_push_mirror_raw(
        &self,
        owner: &str,
        name: &str,
        body: &Value,
    ) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::PATCH,
                &format!("{}/push-mirror", repo_path(owner, name)),
                Some(body),
            )
            .await
    }

    /// Push-mirror configuration (`DELETE /repos/{owner}/{name}/push-mirror`).
    pub async fn delete_push_mirror_raw(&self, owner: &str, name: &str) -> Result<(), Error> {
        let bytes = self
            .client
            .raw(
                crate::Method::DELETE,
                &format!("{}/push-mirror", repo_path(owner, name)),
                None,
            )
            .await?;
        crate::error::json_or_null(&bytes)?;
        Ok(())
    }

    /// Trigger one push-mirror sync (`POST …/push-mirror/sync`).
    pub async fn sync_push_mirror_raw(&self, owner: &str, name: &str) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/push-mirror/sync", repo_path(owner, name)),
                None,
            )
            .await
    }

    /// Repository autolinks (`GET …/autolinks`, `POST …/autolinks`,
    /// `GET|PATCH|DELETE …/autolinks/{id}`).
    pub async fn list_autolinks_raw(&self, owner: &str, name: &str) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::GET,
                &format!("{}/autolinks", repo_path(owner, name)),
                None,
            )
            .await
    }

    pub async fn get_autolink_raw(&self, owner: &str, name: &str, id: i64) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::GET,
                &format!("{}/autolinks/{id}", repo_path(owner, name)),
                None,
            )
            .await
    }

    pub async fn create_autolink_raw(
        &self,
        owner: &str,
        name: &str,
        body: &Value,
    ) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/autolinks", repo_path(owner, name)),
                Some(body),
            )
            .await
    }

    pub async fn update_autolink_raw(
        &self,
        owner: &str,
        name: &str,
        id: i64,
        body: &Value,
    ) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::PATCH,
                &format!("{}/autolinks/{id}", repo_path(owner, name)),
                Some(body),
            )
            .await
    }

    pub async fn delete_autolink_raw(
        &self,
        owner: &str,
        name: &str,
        id: i64,
        dry_run: bool,
    ) -> Result<Value, Error> {
        let mut path = format!("{}/autolinks/{id}", repo_path(owner, name));
        if dry_run {
            path.push_str("?dry_run=true");
        }
        self.client.send(crate::Method::DELETE, &path, None).await
    }

    pub async fn list_branches(&self, owner: &str, name: &str) -> Result<Vec<String>, Error> {
        self.client
            .send(
                crate::Method::GET,
                &format!("{}/branches", repo_path(owner, name)),
                None,
            )
            .await
    }

    pub async fn list_tags(&self, owner: &str, name: &str) -> Result<Vec<String>, Error> {
        self.client
            .send(
                crate::Method::GET,
                &format!("{}/tags", repo_path(owner, name)),
                None,
            )
            .await
    }

    pub async fn collaborators(&self, owner: &str, name: &str) -> Result<Vec<Collaborator>, Error> {
        self.client
            .send(
                crate::Method::GET,
                &format!("{}/collaborators", repo_path(owner, name)),
                None,
            )
            .await
    }

    pub async fn collaborators_raw(&self, owner: &str, name: &str) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::GET,
                &format!("{}/collaborators", repo_path(owner, name)),
                None,
            )
            .await
    }

    pub async fn add_collaborator(
        &self,
        owner: &str,
        name: &str,
        username: &str,
        permission: &str,
    ) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/collaborators", repo_path(owner, name)),
                Some(&serde_json::json!({"username": username, "permission": permission})),
            )
            .await
    }

    pub async fn update_collaborator(
        &self,
        owner: &str,
        name: &str,
        collaborator_id: i64,
        permission: &str,
    ) -> Result<Value, Error> {
        let response: Value = self
            .client
            .send(
                crate::Method::PATCH,
                &format!("{}/collaborators/{collaborator_id}", repo_path(owner, name)),
                Some(&serde_json::json!({"permission": permission})),
            )
            .await?;
        let actual = self.collaborators(owner, name).await?;
        let persisted = actual.iter().find(|entry| entry.id == collaborator_id);
        if !persisted.is_some_and(|entry| entry.permission == permission) {
            return Err(Error::StateMismatch(format!("collaborator {collaborator_id} permission is not {permission}; re-read the repository collaborators")));
        }
        Ok(response)
    }

    pub async fn remove_collaborator(
        &self,
        owner: &str,
        name: &str,
        user_id: i64,
    ) -> Result<(), Error> {
        let bytes = self
            .client
            .raw(
                crate::Method::DELETE,
                &format!("{}/collaborators/{user_id}", repo_path(owner, name)),
                None,
            )
            .await?;
        crate::error::json_or_null(&bytes)?;
        Ok(())
    }
    /// List a user's or organization's repositories (paginated).
    pub fn list(&self, owner: &str) -> Paginator<Repo> {
        self.client
            .paginate(format!("repos/{}", crate::path_segment(owner)))
    }

    /// Raw JSON twin of [`Repos::list`] for `--json` (D5).
    pub fn list_raw(&self, owner: &str) -> Paginator<Value> {
        self.client
            .paginate(format!("repos/{}", crate::path_segment(owner)))
    }

    /// `GET /repos/{owner}/{name}`.
    pub async fn get(&self, owner: &str, name: &str) -> Result<Repo, Error> {
        self.client
            .send(crate::Method::GET, &repo_path(owner, name), None)
            .await
    }

    /// Recheck read access and validate the bounded repository response.
    pub async fn check_read_scoped(
        &self,
        owner: &str,
        name: &str,
        max_response_bytes: usize,
    ) -> Result<Repo, Error> {
        let mut response = self
            .client
            .scoped_response(&repo_path(owner, name), max_response_bytes)
            .await?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(Error::Transport)? {
            if chunk.len() > max_response_bytes.saturating_sub(bytes.len()) {
                return Err(Error::Config(
                    "repository recheck response exceeded its byte budget".into(),
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice::<Repo>(&bytes).map_err(|source| Error::Decode {
            body_snippet: crate::error::snippet(&bytes),
            source,
        })
    }

    /// Raw JSON twin of [`Repos::get`].
    pub async fn get_raw(&self, owner: &str, name: &str) -> Result<Value, Error> {
        self.client
            .send(crate::Method::GET, &repo_path(owner, name), None)
            .await
    }

    /// Request the readable fork source in addition to the repository details.
    pub async fn get_with_upstream(&self, owner: &str, name: &str) -> Result<Value, Error> {
        let path = format!("{}?include_upstream=true", repo_path(owner, name));
        self.client.send(crate::Method::GET, &path, None).await
    }

    /// `GET …/commits/{sha}/status` — combined commit status, returned as the
    /// server's JSON object. The OpenAPI snapshot does not publish its
    /// response schema, so no typed twin exists.
    pub async fn combined_status_raw(
        &self,
        owner: &str,
        name: &str,
        sha: &str,
    ) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::GET,
                &format!(
                    "{}/commits/{}/status?include_ci=true",
                    repo_path(owner, name),
                    crate::path_segment(sha)
                ),
                None,
            )
            .await
    }

    /// Update repository settings with the version read from GET.
    pub async fn update_settings(
        &self,
        owner: &str,
        name: &str,
        body: &Value,
    ) -> Result<Value, Error> {
        self.client
            .send(crate::Method::PATCH, &repo_path(owner, name), Some(body))
            .await
    }

    /// `POST /repos`.
    pub async fn create(&self, options: &CreateRepoOptions) -> Result<Repo, Error> {
        self.client
            .send(crate::Method::POST, "repos", Some(&to_body(options)?))
            .await
    }

    /// Raw JSON twin of [`Repos::create`].
    pub async fn create_raw(&self, options: &CreateRepoOptions) -> Result<Value, Error> {
        self.client
            .send(crate::Method::POST, "repos", Some(&to_body(options)?))
            .await
    }

    /// `POST /repos/{owner}/{name}/rename` with the settings version read
    /// from the repository.
    pub async fn rename(
        &self,
        owner: &str,
        name: &str,
        new_name: &str,
        expected_version: &str,
    ) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/rename", repo_path(owner, name)),
                Some(&serde_json::json!({
                    "new_name": new_name,
                    "expected_version": expected_version,
                })),
            )
            .await
    }

    /// `POST /repos/{owner}/{name}/archive` — read-only until unarchived.
    pub async fn archive(&self, owner: &str, name: &str) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/archive", repo_path(owner, name)),
                None,
            )
            .await
    }

    /// `POST /repos/{owner}/{name}/unarchive` — admin only.
    pub async fn unarchive(&self, owner: &str, name: &str) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/unarchive", repo_path(owner, name)),
                None,
            )
            .await
    }

    /// `POST /repos/{owner}/{name}/fork/sync` — fast-forward a fork branch from
    /// its upstream on the server (not a mirror refresh).
    pub async fn sync_fork(
        &self,
        owner: &str,
        name: &str,
        branch: Option<&str>,
    ) -> Result<Value, Error> {
        let body = match branch {
            Some(branch) => serde_json::json!({ "branch": branch }),
            None => serde_json::json!({}),
        };
        self.client
            .send(
                crate::Method::POST,
                &format!("{}/fork/sync", repo_path(owner, name)),
                Some(&body),
            )
            .await
    }

    /// `GET /repos/templates/available` — raw server object `{data: [...]}` for `--json`.
    pub async fn available_templates_raw(&self) -> Result<Value, Error> {
        self.client
            .send(crate::Method::GET, "repos/templates/available", None)
            .await
    }

    /// `GET /repos/templates/{kind}` for kind `gitignores`, `licenses`,
    /// `readmes` or `labels`; raw server object `{data: [...]}`.
    pub async fn template_options_raw(&self, kind: &str) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::GET,
                &format!("repos/templates/{}", crate::path_segment(kind)),
                None,
            )
            .await
    }

    /// `PUT /repos/{owner}/{name}/template` — admin-only template flag.
    pub async fn set_template(
        &self,
        owner: &str,
        name: &str,
        is_template: bool,
    ) -> Result<Value, Error> {
        self.client
            .send(
                crate::Method::PUT,
                &format!("{}/template", repo_path(owner, name)),
                Some(&serde_json::json!({ "is_template": is_template })),
            )
            .await
    }

    /// `DELETE /repos/{owner}/{name}` — used by e2e cleanup.
    pub async fn delete(&self, owner: &str, name: &str) -> Result<(), Error> {
        let bytes = self
            .client
            .raw(crate::Method::DELETE, &repo_path(owner, name), None)
            .await?;
        crate::error::json_or_null(&bytes)?;
        Ok(())
    }
}

/// Filter for repository listings. Every set field is sent to the server as
/// a query parameter and applied before counting and pagination.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoListFilter {
    /// `public` or `private` (validated by the caller).
    pub visibility: Option<String>,
    pub archived: Option<bool>,
    pub fork: Option<bool>,
    /// Exact topic matched by the server before counting and pagination.
    pub topic: Option<String>,
    /// Language present in the repository code index.
    pub language: Option<String>,
}

impl RepoListFilter {
    pub fn is_empty(&self) -> bool {
        self.visibility.is_none()
            && self.archived.is_none()
            && self.fork.is_none()
            && self.topic.is_none()
            && self.language.is_none()
    }

    fn requested_keys(&self) -> Vec<&'static str> {
        let mut keys = Vec::new();
        if self.visibility.is_some() {
            keys.push("visibility");
        }
        if self.archived.is_some() {
            keys.push("archived");
        }
        if self.fork.is_some() {
            keys.push("fork");
        }
        if self.topic.is_some() {
            keys.push("topic");
        }
        if self.language.is_some() {
            keys.push("language");
        }
        keys
    }

    fn query(&self) -> String {
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        if let Some(visibility) = &self.visibility {
            serializer.append_pair("visibility", visibility);
        }
        if let Some(archived) = self.archived {
            serializer.append_pair("archived", if archived { "true" } else { "false" });
        }
        if let Some(fork) = self.fork {
            serializer.append_pair("fork", if fork { "true" } else { "false" });
        }
        if let Some(topic) = &self.topic {
            serializer.append_pair("topic", topic);
        }
        if let Some(language) = &self.language {
            serializer.append_pair("language", language);
        }
        serializer.finish()
    }
}

/// One entry from `GET /repos/{owner}/{name}/tree`.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct RepoTreeEntry {
    pub name: String,
    pub path: String,
    pub kind: String,
    #[serde(default)]
    pub size: Option<i64>,
    #[serde(default)]
    pub sha: Option<String>,
}

/// Decoded blob content, already checked for completeness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedBlob {
    pub path: String,
    pub sha: String,
    pub commit_sha: Option<String>,
    pub size: i64,
    pub is_binary: bool,
    pub bytes: Vec<u8>,
}

/// Strict base64 decoder (standard alphabet, required padding, no whitespace).
pub fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let bytes = input.as_bytes();
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    if !bytes.len().is_multiple_of(4) {
        return Err("base64 payload length is not a multiple of four".into());
    }
    let value = |byte: u8| -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for (index, chunk) in bytes.chunks(4).enumerate() {
        let last = index + 1 == bytes.len() / 4;
        let pad = if chunk[2] == b'=' && chunk[3] == b'=' {
            2
        } else if chunk[3] == b'=' {
            1
        } else {
            0
        };
        if pad > 0 && !last {
            return Err("base64 padding before the final quartet".into());
        }
        let a = value(chunk[0]).ok_or_else(|| "invalid base64 character".to_string())?;
        let b = value(chunk[1]).ok_or_else(|| "invalid base64 character".to_string())?;
        out.push((a << 2) | (b >> 4));
        if pad < 2 {
            let c = value(chunk[2]).ok_or_else(|| "invalid base64 character".to_string())?;
            out.push(((b & 0x0F) << 4) | (c >> 2));
            if pad == 0 {
                let d = value(chunk[3]).ok_or_else(|| "invalid base64 character".to_string())?;
                out.push(((c & 0x03) << 6) | d);
            } else if (c & 0x03) != 0 {
                return Err("non-canonical base64 trailing bits".into());
            }
        } else if (b & 0x0F) != 0 {
            return Err("non-canonical base64 trailing bits".into());
        }
    }
    Ok(out)
}

/// Validate and decode a blob response object. Rejects unsupported encodings,
/// server-side truncation markers, malformed base64, and any length mismatch
/// with the declared blob `size`, so a partial payload is never accepted as a
/// complete file.
pub fn decode_repo_blob(blob: &Value) -> Result<DecodedBlob, String> {
    for key in ["truncated", "is_truncated"] {
        if blob.get(key).and_then(Value::as_bool) == Some(true) {
            return Err(
                "server response is truncated; refusing to treat it as the complete file".into(),
            );
        }
    }
    for key in ["complete", "content_complete"] {
        if blob.get(key).and_then(Value::as_bool) == Some(false) {
            return Err(
                "server response is incomplete; refusing to treat it as the complete file".into(),
            );
        }
    }
    let path = blob
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let sha = blob
        .get("sha")
        .and_then(Value::as_str)
        .ok_or_else(|| "blob response lacks sha".to_string())?
        .to_string();
    let size = blob
        .get("size")
        .and_then(Value::as_i64)
        .ok_or_else(|| "blob response lacks size; cannot verify completeness".to_string())?;
    if size < 0 {
        return Err("blob response has a negative size".into());
    }
    let encoding = blob
        .get("encoding")
        .and_then(Value::as_str)
        .ok_or_else(|| "blob response lacks encoding".to_string())?;
    let content = blob
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| "blob response lacks content".to_string())?;
    let bytes = match encoding {
        "utf-8" => content.as_bytes().to_vec(),
        "base64" => {
            decode_base64(content).map_err(|error| format!("invalid base64 content: {error}"))?
        }
        other => {
            return Err(format!(
                "unsupported blob encoding '{other}'; expected utf-8 or base64"
            ))
        }
    };
    if bytes.len() as i64 != size {
        return Err(format!(
            "blob content is {} bytes but the server declared {}; response may be truncated",
            bytes.len(),
            size
        ));
    }
    let is_binary = blob
        .get("is_binary")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || bytes.contains(&0)
        || std::str::from_utf8(&bytes).is_err();
    let commit_sha = blob
        .get("commit_sha")
        .and_then(Value::as_str)
        .map(str::to_string);
    Ok(DecodedBlob {
        path,
        sha,
        commit_sha,
        size,
        is_binary,
        bytes,
    })
}

impl Repos<'_> {
    /// `GET /repos/{owner}/{name}/tree` with optional ref and sub-path. The
    /// response is the server's JSON object (`{entries: [...]}`) unchanged.
    pub async fn tree_raw(
        &self,
        owner: &str,
        name: &str,
        git_ref: Option<&str>,
        path: Option<&str>,
    ) -> Result<Value, Error> {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        if let Some(git_ref) = git_ref {
            query.append_pair("ref", git_ref);
        }
        if let Some(sub_path) = path.filter(|value| !value.is_empty()) {
            query.append_pair("path", sub_path);
        }
        let query = query.finish();
        let mut route = format!("{}/tree", repo_path(owner, name));
        if !query.is_empty() {
            route.push('?');
            route.push_str(&query);
        }
        self.client.send(crate::Method::GET, &route, None).await
    }

    /// `GET /repos/{owner}/{name}/blob/{path}` for one file at an optional ref.
    pub async fn blob_raw(
        &self,
        owner: &str,
        name: &str,
        path: &str,
        git_ref: Option<&str>,
    ) -> Result<Value, Error> {
        if path.is_empty() {
            return Err(Error::Config("file path must not be empty".into()));
        }
        let encoded_path = path
            .split('/')
            .map(crate::path_segment)
            .collect::<Vec<_>>()
            .join("/");
        let mut route = format!("{}/blob/{}", repo_path(owner, name), encoded_path);
        if let Some(git_ref) = git_ref {
            let query = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("ref", git_ref)
                .finish();
            route.push('?');
            route.push_str(&query);
        }
        self.client.send(crate::Method::GET, &route, None).await
    }

    /// `GET /repos/templates/{kind}/{key}` — one template with its content.
    pub async fn template_content_raw(&self, kind: &str, key: &str) -> Result<Value, Error> {
        if key.is_empty() {
            return Err(Error::Config("template key must not be empty".into()));
        }
        let route = format!(
            "repos/templates/{}/{}",
            crate::path_segment(kind),
            crate::path_segment(key)
        );
        self.client.send(crate::Method::GET, &route, None).await
    }

    /// Filtered repository listing. Each page is checked for server
    /// confirmation (`applied_filters`) of every requested filter; a server
    /// that ignores unknown query parameters is reported as an error rather
    /// than returning unfiltered rows as if they matched.
    pub async fn list_filtered_raw(
        &self,
        owner: &str,
        filter: &RepoListFilter,
        limit: u64,
    ) -> Result<Vec<Value>, Error> {
        let requested = filter.requested_keys();
        if limit == 0 && requested.is_empty() {
            return Ok(Vec::new());
        }
        let base = format!("repos/{}", crate::path_segment(owner));
        let filter_query = filter.query();
        let per_page = if limit > 0 {
            limit.min(PER_PAGE)
        } else {
            PER_PAGE
        };
        let mut items: Vec<Value> = Vec::new();
        let mut page = 1u64;
        loop {
            let mut query = String::new();
            if !filter_query.is_empty() {
                query.push_str(&filter_query);
                query.push('&');
            }
            query.push_str(&format!("page={page}&per_page={per_page}"));
            let route = format!("{base}?{query}");
            let bytes = self.client.raw(crate::Method::GET, &route, None).await?;
            let value: Value = serde_json::from_slice(&bytes).map_err(|source| Error::Decode {
                body_snippet: crate::error::snippet(&bytes),
                source,
            })?;
            if !requested.is_empty() {
                let applied = value
                    .get("applied_filters")
                    .and_then(Value::as_array)
                    .map(|keys| {
                        keys.iter()
                            .filter_map(Value::as_str)
                            .collect::<std::collections::HashSet<_>>()
                    });
                for key in &requested {
                    if !applied.as_ref().is_some_and(|set| set.contains(key)) {
                        return Err(Error::Config(format!(
                            "server did not confirm the {key} filter; upgrade IronForge before filtering repository lists with it"
                        )));
                    }
                }
            }
            let data = value.get("data").and_then(Value::as_array).ok_or_else(|| {
                Error::Config("invalid repository list response: data must be an array".into())
            })?;
            items.extend(data.iter().cloned());
            let has_next = value
                .pointer("/pagination/has_next")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if data.is_empty() || !has_next || limit == 0 {
                break;
            }
            if limit > 0 && items.len() as u64 >= limit {
                break;
            }
            page += 1;
        }
        items.truncate(limit as usize);
        Ok(items)
    }

    /// Typed twin of [`Repos::list_filtered_raw`].
    pub async fn list_filtered(
        &self,
        owner: &str,
        filter: &RepoListFilter,
        limit: u64,
    ) -> Result<Vec<Repo>, Error> {
        let values = self.list_filtered_raw(owner, filter, limit).await?;
        values
            .into_iter()
            .map(|value| {
                serde_json::from_value(value).map_err(|source| Error::Decode {
                    body_snippet: "repository list item".into(),
                    source,
                })
            })
            .collect()
    }
}

/// `repos/{owner}/{name}` with both segments encoded. Without this, an owner
/// or name containing `..` or `?` rewrites the request route: `-R '../users'`
/// used to reach `/api/v1/users`, and `-R 'x/y?per_page=1'` turned the rest
/// of the path into a query string.
pub(crate) fn repo_path(owner: &str, name: &str) -> String {
    format!(
        "repos/{}/{}",
        crate::path_segment(owner),
        crate::path_segment(name)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A segment must never be able to add a path separator or a query.
    #[test]
    fn repo_path_encodes_route_changing_segments() {
        assert_eq!(repo_path("alice", "demo"), "repos/alice/demo");
        assert_eq!(repo_path("..", "demo"), "repos/%252E%252E/demo");
        assert_eq!(repo_path("../users", "demo"), "repos/..%2Fusers/demo");
        assert_eq!(repo_path("a", "b?x=1"), "repos/a/b%3Fx%3D1");
        assert_eq!(repo_path("a/b", "c"), "repos/a%2Fb/c");
    }
}
