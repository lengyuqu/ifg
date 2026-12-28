//! Search: the global endpoint and the repository-scoped ones.
//!
//! Two shapes exist. `GET /search` answers repositories, issues, pull requests
//! and wiki pages in one uniform envelope (`SearchResult`), which is what the
//! combined CLI table renders. `GET /repos/{owner}/{name}/search/commits` is
//! repository-scoped and answers its own page shape, because a commit has
//! fields the global envelope has no room for.
//!
//! Both return the server's JSON unchanged under `*_raw`: the CLI's `--json`
//! prints server field names so `jq` expressions from the API docs work, and a
//! hand-written DTO would drop fields it does not know about (D4/D5).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::Error;
use crate::http::Client;

impl Client {
    /// Request the ordinary list row shape with advanced repository predicates.
    /// Check the server acknowledgement before trusting a successful response.
    pub async fn advanced_item_list_page(
        &self,
        (owner, repo): (&str, &str),
        pulls: bool,
        filters: &[(&str, &str)],
        page: u64,
        per_page: u64,
    ) -> Result<Value, Error> {
        let path = crate::repos::repo_path(owner, repo);
        let section = if pulls { "pulls" } else { "issues" };
        let mut path = format!("{path}/{section}?page={page}&per_page={per_page}");
        for (key, value) in filters {
            path.push_str(&format!("&{}={}", urlencode(key), urlencode(value)));
        }
        self.send(crate::Method::GET, &path, None).await
    }
}

/// One search hit.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SearchHit {
    /// `repo` / `issue` / `pull` / `wiki`
    pub result_type: String,
    pub id: i64,
    pub title: String,
    #[serde(default)]
    pub excerpt: Option<String>,
    #[serde(default)]
    pub repo_owner: Option<String>,
    #[serde(default)]
    pub repo_name: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub number: Option<i64>,
}

impl SearchHit {
    /// `OWNER/NAME` when the hit belongs to a repository.
    pub fn repo_label(&self) -> String {
        match (&self.repo_owner, &self.repo_name) {
            (Some(owner), Some(name)) => format!("{owner}/{name}"),
            _ => "—".to_string(),
        }
    }
}

/// The paginated search envelope.
#[derive(Debug, Clone, Deserialize)]
pub struct SearchPage {
    pub results: Vec<SearchHit>,
    #[serde(default)]
    pub total: u64,
    #[serde(default)]
    pub page: u64,
    #[serde(default)]
    pub per_page: u64,
}

/// Everything one search request filters on.
///
/// Every field is optional; unset fields are left out of the request so the
/// server's defaults apply. The qualifiers a caller types in the query text
/// (`repo:`, `state:`, …) are parsed server-side; these are the explicit
/// spellings of the same filters, which a script can pin without building a
/// query string.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct SearchQuery {
    pub issue_type: Option<String>,
    /// Free text plus optional qualifiers.
    pub q: String,
    /// `all` / `repos` / `issues` / `prs` / `wiki`.
    pub kind: Option<String>,
    pub include_prs: bool,
    /// Repository filter, `owner/name`.
    pub repo: Option<String>,
    /// Author filter: a username, or `@me` for the caller.
    pub author: Option<String>,
    /// Issue or PR assignee filter: a username, or `@me` for the caller.
    pub assignee: Option<String>,
    /// Issue/PR state: `open`, `closed` or `merged`.
    pub state: Option<String>,
    /// Labels; a row must carry all of them.
    pub label: Vec<String>,
    /// Sort key.
    pub sort: Option<String>,
    /// Sort direction: `asc` or `desc`.
    pub order: Option<String>,
    /// Created-date filter.
    pub created: Option<String>,
    /// Updated-date filter.
    pub updated: Option<String>,
    /// Merged-date filter (pull requests only).
    pub merged: Option<String>,
    /// Draft state (pull requests only).
    pub draft: Option<String>,
    /// Base branch (pull requests only).
    pub base: Option<String>,
    /// Head branch (pull requests only).
    pub head: Option<String>,
    /// Issues/PRs: only items with no assignee.
    pub no_assignee: bool,
    /// Issues/PRs: only items with no label.
    pub no_label: bool,
    /// Issues/PRs: milestone title, `none` or `*`.
    pub milestone: Option<String>,
    /// Issues/PRs: user mentioned as `@username` (resolved before sending).
    pub mentions: Option<String>,
    /// Issues/PRs: author, assignee/reviewer or commenter username.
    pub participant: Option<String>,
    /// Repository namespace scope (user or organization); repeated query keys.
    pub owners: Vec<String>,
    /// Pull requests: reviewer username, or `@me` for the caller.
    pub review_requested: Option<String>,
    pub reviewed_by: Option<String>,
    pub review_status: Option<String>,
    /// Pull requests: combined CI state of the head commit (`pending`,
    /// `success` or `failure`).
    pub checks: Option<String>,
    /// Repository visibility (`public` or `private`) for repositories and issue/PR items.
    pub visibility: Option<String>,
    /// Archived state (repositories only).
    pub archived: Option<String>,
    /// Repository star count or inclusive range.
    pub stars: Option<String>,
    pub topic: Option<String>,
    /// Language label in the code index of a repository or an issue/PR's repository.
    pub language: Option<String>,
    pub no_project: bool,
    pub project: Option<String>,
    pub locked: Option<String>,
    pub commenter: Option<String>,
    pub comments: Option<String>,
    pub team_mentions: Option<String>,
    pub interactions: Option<String>,
    pub reactions: Option<String>,
    pub closed: Option<String>,
    pub match_fields: Option<String>,
    pub license: Option<String>,
    pub forks: Option<String>,
    pub topics: Option<String>,
    pub size: Option<String>,
}

impl SearchQuery {
    /// The query string for one page, without the leading `?`.
    pub fn to_query_string(&self, page: u64, per_page: u64) -> String {
        let mut pairs: Vec<String> = Vec::new();
        pairs.push(format!("q={}", urlencode(&self.q)));
        pairs.push(format!("page={page}"));
        pairs.push(format!("per_page={per_page}"));
        for (key, value) in [
            ("type", self.kind.as_deref()),
            ("repo", self.repo.as_deref()),
            ("author", self.author.as_deref()),
            ("assignee", self.assignee.as_deref()),
            ("state", self.state.as_deref()),
            ("sort", self.sort.as_deref()),
            ("order", self.order.as_deref()),
            ("created", self.created.as_deref()),
            ("updated", self.updated.as_deref()),
            ("merged", self.merged.as_deref()),
            ("draft", self.draft.as_deref()),
            ("base", self.base.as_deref()),
            ("head", self.head.as_deref()),
            ("visibility", self.visibility.as_deref()),
            ("archived", self.archived.as_deref()),
            ("issue_type", self.issue_type.as_deref()),
            ("stars", self.stars.as_deref()),
            ("topic", self.topic.as_deref()),
            ("language", self.language.as_deref()),
            ("review_requested", self.review_requested.as_deref()),
            ("reviewed_by", self.reviewed_by.as_deref()),
            ("review_status", self.review_status.as_deref()),
            ("checks", self.checks.as_deref()),
            ("milestone", self.milestone.as_deref()),
            ("mentions", self.mentions.as_deref()),
            ("participant", self.participant.as_deref()),
            ("project", self.project.as_deref()),
            ("locked", self.locked.as_deref()),
            ("commenter", self.commenter.as_deref()),
            ("comments", self.comments.as_deref()),
            ("team_mentions", self.team_mentions.as_deref()),
            ("interactions", self.interactions.as_deref()),
            ("reactions", self.reactions.as_deref()),
            ("closed", self.closed.as_deref()),
            ("match", self.match_fields.as_deref()),
            ("license", self.license.as_deref()),
            ("forks", self.forks.as_deref()),
            ("topics", self.topics.as_deref()),
            ("size", self.size.as_deref()),
        ] {
            if let Some(value) = value {
                pairs.push(format!("{key}={}", urlencode(value)));
            }
        }
        if self.include_prs {
            pairs.push("include_prs=true".to_string());
        }
        if self.no_assignee {
            pairs.push("no_assignee=true".to_string());
        }
        if self.no_project {
            pairs.push("no_project=true".to_string());
        }
        if self.no_label {
            pairs.push("no_label=true".to_string());
        }
        for label in &self.label {
            pairs.push(format!("label={}", urlencode(label)));
        }
        for owner in &self.owners {
            pairs.push(format!("owner={}", urlencode(owner)));
        }
        pairs.join("&")
    }
}

/// Query for `repos/{owner}/{name}/search/commits`.
#[derive(Debug, Clone, Default)]
pub struct CommitSearchQuery {
    /// Free text plus qualifiers (`author:`, `created:`, `sort:`, `path:`).
    pub q: String,
    /// Branch, tag or commit SHA (default: the default branch).
    pub git_ref: Option<String>,
    /// Only commits touching this path.
    pub path: Option<String>,
    /// Author filter: name or email substring.
    pub author: Option<String>,
    /// Sort key: `created` or `updated`.
    pub sort: Option<String>,
    /// Sort direction: `asc` or `desc`.
    pub order: Option<String>,
    pub limit: Option<u64>,
    pub offset: Option<u64>,
    /// Ask the server to bound path-history traversal.
    pub bounded: bool,
    /// Accept a confirmed unborn repository in a guarded default-ref search.
    pub allow_empty: bool,
    pub refinements: CommitRefinements,
}

impl CommitSearchQuery {
    fn to_query_string(&self) -> String {
        let mut pairs: Vec<String> = Vec::new();
        if !self.q.is_empty() {
            pairs.push(format!("q={}", urlencode(&self.q)));
        }
        for (key, value) in [
            ("ref", self.git_ref.as_deref()),
            ("path", self.path.as_deref()),
            ("author", self.author.as_deref()),
            ("sort", self.sort.as_deref()),
            ("order", self.order.as_deref()),
        ] {
            if let Some(value) = value {
                pairs.push(format!("{key}={}", urlencode(value)));
            }
        }
        for (key, value) in self.refinements.params() {
            if let Some(value) = value {
                pairs.push(format!("{key}={}", urlencode(value)));
            }
        }
        for (key, value) in [("limit", self.limit), ("offset", self.offset)] {
            if let Some(value) = value {
                pairs.push(format!("{key}={value}"));
            }
        }
        if self.bounded {
            pairs.push("bounded=true".to_string());
        }
        if self.allow_empty {
            pairs.push("allow_empty=true".to_string());
        }
        pairs.join("&")
    }
}

#[derive(Debug, Clone, Default)]
pub struct CommitRefinements {
    pub hash: Option<String>,
    pub tree: Option<String>,
    pub author_name: Option<String>,
    pub committer_name: Option<String>,
    pub committer_email: Option<String>,
    pub author_email: Option<String>,
    pub committer: Option<String>,
    pub author_date: Option<String>,
    pub committer_date: Option<String>,
    pub parent: Option<String>,
    pub merge: Option<String>,
}

impl CommitRefinements {
    pub fn params(&self) -> [(&'static str, Option<&str>); 11] {
        [
            ("hash", self.hash.as_deref()),
            ("tree", self.tree.as_deref()),
            ("author_name", self.author_name.as_deref()),
            ("committer_name", self.committer_name.as_deref()),
            ("committer_email", self.committer_email.as_deref()),
            ("author_email", self.author_email.as_deref()),
            ("committer", self.committer.as_deref()),
            ("author_date", self.author_date.as_deref()),
            ("committer_date", self.committer_date.as_deref()),
            ("parent", self.parent.as_deref()),
            ("merge", self.merge.as_deref()),
        ]
    }
}

/// Accessor for the search endpoints.
pub struct Search<'a> {
    client: &'a Client,
}

impl Client {
    /// Search endpoints.
    pub fn search(&self) -> Search<'_> {
        Search { client: self }
    }
}

impl Search<'_> {
    /// `GET /search?q=&type=&page=&per_page=`, typed.
    pub async fn query(
        &self,
        query: &str,
        search_type: &str,
        page: u64,
        per_page: u64,
    ) -> Result<SearchPage, Error> {
        let encoded = urlencode(query);
        let type_encoded = urlencode(search_type);
        self.client
            .send(
                crate::Method::GET,
                &format!("search?q={encoded}&type={type_encoded}&page={page}&per_page={per_page}"),
                None,
            )
            .await
    }

    /// Raw JSON twin of [`Search::query`].
    pub async fn query_raw(
        &self,
        query: &str,
        search_type: &str,
        page: u64,
        per_page: u64,
    ) -> Result<Value, Error> {
        let encoded = urlencode(query);
        let type_encoded = urlencode(search_type);
        self.client
            .send(
                crate::Method::GET,
                &format!("search?q={encoded}&type={type_encoded}&page={page}&per_page={per_page}"),
                None,
            )
            .await
    }

    /// One page of the global search with the full filter set.
    pub async fn page(
        &self,
        query: &SearchQuery,
        page: u64,
        per_page: u64,
    ) -> Result<Value, Error> {
        let qs = query.to_query_string(page, per_page);
        self.client
            .send(crate::Method::GET, &format!("search?{qs}"), None)
            .await
    }

    /// One permission-filtered page of repository identities in an owner namespace.
    pub async fn owner_repositories_page(
        &self,
        owner: &str,
        page: u64,
        per_page: u64,
        max_bytes: usize,
    ) -> Result<Value, Error> {
        let query = SearchQuery {
            kind: Some("repos".to_owned()),
            owners: vec![owner.to_owned()],
            ..Default::default()
        };
        let path = format!("search?{}", query.to_query_string(page, per_page));
        self.read_bounded(&path, max_bytes, "repository discovery")
            .await
    }

    /// One page of a repository's commit search.
    pub async fn commits(
        &self,
        owner: &str,
        name: &str,
        query: &CommitSearchQuery,
    ) -> Result<Value, Error> {
        let qs = query.to_query_string();
        let path = if qs.is_empty() {
            format!("repos/{}/{}/search/commits", seg(owner), seg(name))
        } else {
            format!("repos/{}/{}/search/commits?{qs}", seg(owner), seg(name))
        };
        self.client.send(crate::Method::GET, &path, None).await
    }

    /// Commit search with a bounded response body, for explicit multi-repo scans.
    pub async fn commits_bounded(
        &self,
        owner: &str,
        name: &str,
        query: &CommitSearchQuery,
        max_bytes: usize,
    ) -> Result<Value, Error> {
        let qs = query.to_query_string();
        let path = if qs.is_empty() {
            format!("repos/{}/{}/search/commits", seg(owner), seg(name))
        } else {
            format!("repos/{}/{}/search/commits?{qs}", seg(owner), seg(name))
        };
        self.read_bounded(&path, max_bytes, "commit search").await
    }

    async fn read_bounded(
        &self,
        path: &str,
        max_bytes: usize,
        operation: &str,
    ) -> Result<Value, Error> {
        let mut response = self.client.scoped_response(path, max_bytes).await?;
        if response
            .content_length()
            .is_some_and(|n| n > max_bytes as u64)
        {
            return Err(Error::Config(format!(
                "{operation} response exceeded its byte budget"
            )));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(Error::Transport)? {
            if chunk.len() > max_bytes.saturating_sub(bytes.len()) {
                return Err(Error::Config(format!(
                    "{operation} response exceeded its byte budget"
                )));
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|source| Error::Decode {
            body_snippet: crate::error::snippet(&bytes),
            source,
        })
    }
}

fn seg(value: &str) -> String {
    crate::path_segment(value)
}

/// Percent-encode everything but RFC 3986 unreserved characters.
pub(crate) fn urlencode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            b' ' => out.push('+'),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_queries() {
        assert_eq!(urlencode("fix bug"), "fix+bug");
        assert_eq!(urlencode("a/b?c=d"), "a%2Fb%3Fc%3Dd");
        assert_eq!(
            urlencode("平滑 重构"),
            "%E5%B9%B3%E6%BB%91+%E9%87%8D%E6%9E%84"
        );
    }

    #[test]
    fn a_bare_query_only_sends_what_was_set() {
        let query = SearchQuery {
            q: "fix bug".to_string(),
            ..Default::default()
        };
        assert_eq!(query.to_query_string(1, 30), "q=fix+bug&page=1&per_page=30");
    }

    #[test]
    fn filters_and_repeated_labels_are_sent() {
        let query = SearchQuery {
            q: "needle".to_string(),
            kind: Some("issues".to_string()),
            repo: Some("alice/demo".to_string()),
            author: Some("@me".to_string()),
            label: vec!["bug".to_string(), "good first issue".to_string()],
            ..Default::default()
        };
        assert_eq!(
            query.to_query_string(2, 50),
            "q=needle&page=2&per_page=50&type=issues&repo=alice%2Fdemo&author=%40me&label=bug&label=good+first+issue"
        );
    }

    #[test]
    fn a_commit_query_omits_unset_fields() {
        let query = CommitSearchQuery {
            q: "fix".to_string(),
            git_ref: Some("main".to_string()),
            limit: Some(20),
            ..Default::default()
        };
        assert_eq!(query.to_query_string(), "q=fix&ref=main&limit=20");
    }
}
