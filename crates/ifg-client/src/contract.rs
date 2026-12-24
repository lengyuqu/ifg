//! The API surface this client uses, for the contract drift test
//! (design doc §6.1): `tests/contract.rs` checks every entry against the
//! OpenAPI snapshot in `fixtures/openapi/`. Endpoints missing from the
//! snapshot must be registered in `fixtures/openapi/uncovered.txt`.
//!
//! Paths are relative to `/api/v1/` and use the server's `{param}` template
//! spelling so they match the OpenAPI document verbatim.

/// (method, path) pairs used by `ifg-client` and the CLI/e2e flows.
pub const USED_PATHS: &[(&str, &str)] = &[
    // Device authorization and token polling used by browser login.
    ("POST", "/oauth/device/code"),
    ("POST", "/oauth/token"),
    // Authenticated repository read used to validate scoped PATs.
    ("GET", "/repos/{owner}/{name}/starred"),
    // Non-CI repository and account management.
    ("POST", "/repos/{owner}/{name}/fork"),
    ("POST", "/repos/{owner}/{name}/fork/sync"),
    ("POST", "/repos/{owner}/{name}/rename"),
    ("POST", "/repos/{owner}/{name}/archive"),
    ("POST", "/repos/{owner}/{name}/unarchive"),
    ("GET", "/repos/templates/available"),
    ("GET", "/repos/templates/gitignores"),
    ("GET", "/repos/templates/licenses"),
    ("GET", "/repos/templates/gitignores/{key}"),
    ("GET", "/repos/templates/licenses/{key}"),
    ("GET", "/repos/{owner}/{name}/tree"),
    ("GET", "/repos/{owner}/{name}/blob/{*path}"),
    ("GET", "/repos/templates/readmes"),
    ("GET", "/repos/templates/labels"),
    ("PUT", "/repos/{owner}/{name}/template"),
    ("GET", "/repos/{owner}/{name}/branches"),
    ("GET", "/repos/{owner}/{name}/tags"),
    // Repository deploy keys and branch/tag protection rules.
    ("GET", "/repos/{owner}/{name}/keys"),
    ("POST", "/repos/{owner}/{name}/keys"),
    ("DELETE", "/repos/{owner}/{name}/keys/{id}"),
    ("GET", "/repos/{owner}/{name}/branches/protection"),
    ("POST", "/repos/{owner}/{name}/branches/protection"),
    ("PATCH", "/repos/{owner}/{name}/branches/protection/{id}"),
    ("DELETE", "/repos/{owner}/{name}/branches/protection/{id}"),
    ("GET", "/repos/{owner}/{name}/tags/protection"),
    ("POST", "/repos/{owner}/{name}/tags/protection"),
    ("PATCH", "/repos/{owner}/{name}/tags/protection/{id}"),
    ("DELETE", "/repos/{owner}/{name}/tags/protection/{id}"),
    ("GET", "/repos/{owner}/{name}/protection/check"),
    ("POST", "/imports"),
    ("GET", "/imports"),
    ("GET", "/imports/{id}"),
    ("POST", "/imports/{id}/retry"),
    ("GET", "/users/ssh-keys"),
    ("POST", "/users/ssh-keys"),
    ("DELETE", "/users/ssh-keys/{id}"),
    ("GET", "/repos/{owner}/{name}/hooks"),
    ("POST", "/repos/{owner}/{name}/hooks"),
    ("GET", "/repos/{owner}/{name}/hooks/{id}"),
    ("PATCH", "/repos/{owner}/{name}/hooks/{id}"),
    ("DELETE", "/repos/{owner}/{name}/hooks/{id}"),
    ("GET", "/orgs/{name}/teams"),
    ("POST", "/orgs/{name}/teams"),
    ("GET", "/orgs/{name}/teams/{team_id}"),
    ("DELETE", "/orgs/{name}/teams/{team_id}"),
    ("GET", "/orgs/{name}/teams/{team_id}/members"),
    ("POST", "/orgs/{name}/teams/{team_id}/members"),
    ("DELETE", "/orgs/{name}/teams/{team_id}/members/{user_id}"),
    ("GET", "/orgs/{name}/teams/{team_id}/repositories"),
    ("PUT", "/orgs/{name}/teams/{team_id}/repositories"),
    // Branch deletion: first used by the fork-mirror E2E setup, now also
    // `ifg branch delete`.
    ("DELETE", "/repos/{owner}/{name}/branches/{branch}"),
    // Commit writing and PR readiness.
    ("POST", "/repos/{owner}/{name}/commits"),
    ("POST", "/repos/{owner}/{name}/commits/apply-patch"),
    ("POST", "/repos/{owner}/{name}/commits/{sha}/cherry-pick"),
    ("POST", "/repos/{owner}/{name}/commits/{sha}/revert"),
    (
        "GET",
        "/repos/{owner}/{name}/pulls/{number}/merge-readiness",
    ),
    ("POST", "/repos/{owner}/{name}/pulls/{number}/update-branch"),
    // Wiki: revision-by-id is intentionally not used because the server must
    // verify that the requested revision belongs to the authorized page.
    ("GET", "/repos/{owner}/{name}/wiki"),
    ("POST", "/repos/{owner}/{name}/wiki"),
    ("GET", "/repos/{owner}/{name}/wiki/{title}"),
    ("PATCH", "/repos/{owner}/{name}/wiki/{title}"),
    ("DELETE", "/repos/{owner}/{name}/wiki/{title}"),
    ("GET", "/repos/{owner}/{name}/wiki/{title}/history"),
    ("GET", "/collaboration/capabilities"),
    ("GET", "/repos/{owner}/{name}/collaboration/capabilities"),
    // Collaboration P0
    ("GET", "/repos/{owner}/{name}/collaboration/sessions"),
    ("POST", "/repos/{owner}/{name}/collaboration/sessions"),
    (
        "POST",
        "/repos/{owner}/{name}/collaboration/sessions/{id}/heartbeat",
    ),
    (
        "POST",
        "/repos/{owner}/{name}/collaboration/sessions/{id}/end",
    ),
    ("GET", "/repos/{owner}/{name}/collaboration/tasks"),
    ("POST", "/repos/{owner}/{name}/collaboration/tasks"),
    ("GET", "/repos/{owner}/{name}/collaboration/tasks/{id}"),
    ("PATCH", "/repos/{owner}/{name}/collaboration/tasks/{id}"),
    (
        "GET",
        "/repos/{owner}/{name}/collaboration/tasks/{id}/messages",
    ),
    (
        "POST",
        "/repos/{owner}/{name}/collaboration/tasks/{id}/messages",
    ),
    ("PUT", "/repos/{owner}/{name}/collaboration/tasks/{id}/read"),
    (
        "GET",
        "/repos/{owner}/{name}/collaboration/tasks/{id}/handoffs",
    ),
    (
        "POST",
        "/repos/{owner}/{name}/collaboration/tasks/{id}/handoffs",
    ),
    (
        "POST",
        "/repos/{owner}/{name}/collaboration/handoffs/{id}/accept",
    ),
    (
        "POST",
        "/repos/{owner}/{name}/collaboration/handoffs/{id}/cancel",
    ),
    ("GET", "/repos/{owner}/{name}/collaboration/inbox"),
    ("GET", "/repos/{owner}/{name}/collaboration/inbox/user"),
    (
        "GET",
        "/repos/{owner}/{name}/collaboration/tasks/{id}/questions",
    ),
    (
        "POST",
        "/repos/{owner}/{name}/collaboration/tasks/{id}/questions",
    ),
    ("GET", "/repos/{owner}/{name}/collaboration/questions/{id}"),
    (
        "POST",
        "/repos/{owner}/{name}/collaboration/questions/{id}/answer",
    ),
    (
        "POST",
        "/repos/{owner}/{name}/collaboration/questions/{id}/cancel",
    ),
    (
        "GET",
        "/repos/{owner}/{name}/collaboration/tasks/{id}/takeovers",
    ),
    (
        "POST",
        "/repos/{owner}/{name}/collaboration/tasks/{id}/takeovers",
    ),
    (
        "POST",
        "/repos/{owner}/{name}/collaboration/tasks/{id}/reassign",
    ),
    // users
    ("GET", "/users/me"),
    ("GET", "/users/me/work"),
    ("GET", "/users/me/work-items"),
    ("GET", "/users/{username}"),
    ("GET", "/users/tokens"),
    ("POST", "/users/register"),
    ("POST", "/users/login"),
    ("POST", "/users/tokens"),
    // repos
    ("POST", "/repos"),
    ("GET", "/repos/explore"),
    ("GET", "/repos/{owner}"),
    ("GET", "/repos/{owner}/{name}"),
    ("PATCH", "/repos/{owner}/{name}"),
    ("DELETE", "/repos/{owner}/{name}"),
    ("GET", "/repos/{owner}/{name}/collaborators"),
    ("POST", "/repos/{owner}/{name}/collaborators"),
    ("PATCH", "/repos/{owner}/{name}/collaborators/{id}"),
    ("DELETE", "/repos/{owner}/{name}/collaborators/{user_id}"),
    ("GET", "/repos/{owner}/{name}/events"),
    // issues
    ("GET", "/repos/{owner}/{name}/issues"),
    ("POST", "/repos/{owner}/{name}/issues"),
    ("GET", "/repos/{owner}/{name}/issue_templates"),
    ("GET", "/repos/{owner}/{name}/issues/{number}"),
    ("PATCH", "/repos/{owner}/{name}/issues/{number}"),
    ("GET", "/repos/{owner}/{name}/issues/{number}/relations"),
    ("PUT", "/repos/{owner}/{name}/issues/{number}/parent"),
    ("DELETE", "/repos/{owner}/{name}/issues/{number}/parent"),
    ("POST", "/repos/{owner}/{name}/issues/{number}/dependencies"),
    (
        "DELETE",
        "/repos/{owner}/{name}/issues/{number}/dependencies/{issue_number}",
    ),
    ("POST", "/repos/{owner}/{name}/issues/{number}/pin"),
    ("POST", "/repos/{owner}/{name}/issues/{number}/unpin"),
    ("POST", "/repos/{owner}/{name}/issues/{number}/lock"),
    ("POST", "/repos/{owner}/{name}/issues/{number}/unlock"),
    ("POST", "/repos/{owner}/{name}/issues/{number}/transfer"),
    ("POST", "/repos/{owner}/{name}/issues/{number}/develop"),
    ("GET", "/repos/{owner}/{name}/issues/{number}/branches"),
    ("GET", "/repos/{owner}/{name}/issues/{number}/comments"),
    ("GET", "/repos/{owner}/{name}/issues/{number}/assets"),
    ("POST", "/repos/{owner}/{name}/issues/{number}/assets"),
    (
        "GET",
        "/repos/{owner}/{name}/issues/comments/{comment_id}/assets",
    ),
    (
        "POST",
        "/repos/{owner}/{name}/issues/comments/{comment_id}/assets",
    ),
    (
        "GET",
        "/repos/{owner}/{name}/issues/{number}/assets/{attachment_id}",
    ),
    ("GET", "/repos/{owner}/{name}/pulls/{number}/assets"),
    ("POST", "/repos/{owner}/{name}/pulls/{number}/assets"),
    (
        "GET",
        "/repos/{owner}/{name}/pulls/{number}/assets/{attachment_id}",
    ),
    (
        "PATCH",
        "/repos/{owner}/{name}/issues/comments/{comment_id}",
    ),
    (
        "DELETE",
        "/repos/{owner}/{name}/issues/comments/{comment_id}",
    ),
    ("POST", "/repos/{owner}/{name}/issues/{number}/comments"),
    // pulls
    ("GET", "/repos/{owner}/{name}/pulls"),
    ("GET", "/repos/{owner}/{name}/review-requests"),
    ("POST", "/repos/{owner}/{name}/pulls"),
    ("GET", "/repos/{owner}/{name}/pulls/{number}"),
    ("PATCH", "/repos/{owner}/{name}/pulls/{number}"),
    ("GET", "/repos/{owner}/{name}/pulls/{number}/reviewers"),
    ("POST", "/repos/{owner}/{name}/pulls/{number}/reviewers"),
    (
        "DELETE",
        "/repos/{owner}/{name}/pulls/{number}/reviewers/{username}",
    ),
    ("GET", "/repos/{owner}/{name}/pulls/{number}/diff"),
    ("POST", "/repos/{owner}/{name}/pulls/{number}/merge"),
    ("PUT", "/repos/{owner}/{name}/pulls/{number}/auto-merge"),
    ("DELETE", "/repos/{owner}/{name}/pulls/{number}/auto-merge"),
    ("GET", "/repos/{owner}/{name}/merge-queue"),
    ("PUT", "/repos/{owner}/{name}/pulls/{number}/merge-queue"),
    ("DELETE", "/repos/{owner}/{name}/pulls/{number}/merge-queue"),
    ("POST", "/repos/{owner}/{name}/pulls/{number}/comments"),
    (
        "PATCH",
        "/repos/{owner}/{name}/pulls/{number}/comments/{id}/resolution",
    ),
    (
        "POST",
        "/repos/{owner}/{name}/pulls/{number}/comments/{id}/suggestion/apply",
    ),
    (
        "POST",
        "/repos/{owner}/{name}/pulls/{number}/suggestions/apply",
    ),
    (
        "POST",
        "/repos/{owner}/{name}/pulls/{number}/suggestions/preview",
    ),
    ("GET", "/repos/{owner}/{name}/pulls/{number}/reviews"),
    ("POST", "/repos/{owner}/{name}/pulls/{number}/reviews"),
    ("GET", "/repos/{owner}/{name}/commits/{sha}/status"),
    // ci (M3)
    ("GET", "/repos/{owner}/{name}/pipelines"),
    // Workflow definitions (what the repository declares), added in the P1
    // workflow-management work. A definition is not a run, so these are
    // separate routes from /pipelines above.
    ("GET", "/repos/{owner}/{name}/workflows"),
    ("GET", "/repos/{owner}/{name}/workflows/{workflow_id}"),
    (
        "PUT",
        "/repos/{owner}/{name}/workflows/{workflow_id}/enabled",
    ),
    (
        "DELETE",
        "/repos/{owner}/{name}/workflows/{workflow_id}/enabled",
    ),
    (
        "POST",
        "/repos/{owner}/{name}/workflows/{workflow_id}/dispatches",
    ),
    ("POST", "/repos/{owner}/{name}/pipelines"),
    ("GET", "/repos/{owner}/{name}/pipelines/{id}"),
    // CI artifacts, secrets, variables and caches
    ("GET", "/repos/{owner}/{name}/pipelines/{id}/artifacts"),
    ("GET", "/artifacts/{id}"),
    ("GET", "/artifacts/{id}/download"),
    ("DELETE", "/artifacts/{id}"),
    ("GET", "/repos/{owner}/{name}/actions/secrets"),
    ("PUT", "/repos/{owner}/{name}/actions/secrets/{secret_name}"),
    (
        "DELETE",
        "/repos/{owner}/{name}/actions/secrets/{secret_name}",
    ),
    ("GET", "/repos/{owner}/{name}/actions/variables"),
    (
        "GET",
        "/repos/{owner}/{name}/actions/variables/{variable_name}",
    ),
    (
        "PUT",
        "/repos/{owner}/{name}/actions/variables/{variable_name}",
    ),
    (
        "DELETE",
        "/repos/{owner}/{name}/actions/variables/{variable_name}",
    ),
    ("GET", "/repos/{owner}/{name}/actions/caches"),
    ("DELETE", "/repos/{owner}/{name}/actions/caches/{cache_id}"),
    ("POST", "/repos/{owner}/{name}/pipelines/{id}/retry"),
    ("POST", "/repos/{owner}/{name}/pipelines/{id}/cancel"),
    ("GET", "/repos/{owner}/{name}/pipelines/{id}/jobs/{job_id}"),
    (
        "POST",
        "/repos/{owner}/{name}/pipelines/{id}/jobs/{job_id}/play",
    ),
    (
        "POST",
        "/repos/{owner}/{name}/pipelines/{pipeline_id}/jobs/{job_id}/rerun",
    ),
    (
        "POST",
        "/repos/{owner}/{name}/pipelines/{pipeline_id}/jobs/{job_id}/approve",
    ),
    // releases (M3)
    ("GET", "/repos/{owner}/{name}/releases"),
    ("POST", "/repos/{owner}/{name}/releases"),
    ("GET", "/repos/{owner}/{name}/releases/tags/{tag}"),
    ("POST", "/repos/{owner}/{name}/releases/generate-notes"),
    ("GET", "/repos/{owner}/{name}/git/tags/{tag}"),
    (
        "GET",
        "/repos/{owner}/{name}/releases/{id}/archive/{archive}",
    ),
    ("PATCH", "/repos/{owner}/{name}/releases/{id}"),
    ("DELETE", "/repos/{owner}/{name}/releases/{id}"),
    ("GET", "/repos/{owner}/{name}/releases/{id}"),
    ("GET", "/repos/{owner}/{name}/releases/{release_id}/assets"),
    ("POST", "/repos/{owner}/{name}/releases/{release_id}/assets"),
    ("PUT", "/repos/{owner}/{name}/releases/{release_id}/assets"),
    ("GET", "/repos/{owner}/{name}/releases/assets/{asset_id}"),
    ("DELETE", "/repos/{owner}/{name}/releases/assets/{asset_id}"),
    (
        "GET",
        "/repos/{owner}/{name}/releases/assets/{asset_id}/download",
    ),
    // repository boards (Kanban): the 13 existing server operations
    ("GET", "/repos/{owner}/{name}/boards"),
    ("POST", "/repos/{owner}/{name}/boards"),
    ("GET", "/repos/{owner}/{name}/boards/{id}"),
    ("PATCH", "/repos/{owner}/{name}/boards/{id}"),
    ("DELETE", "/repos/{owner}/{name}/boards/{id}"),
    ("POST", "/repos/{owner}/{name}/boards/{id}/columns"),
    (
        "PATCH",
        "/repos/{owner}/{name}/boards/{id}/columns/{col_id}",
    ),
    (
        "DELETE",
        "/repos/{owner}/{name}/boards/{id}/columns/{col_id}",
    ),
    (
        "POST",
        "/repos/{owner}/{name}/boards/{id}/columns/{col_id}/cards",
    ),
    ("PATCH", "/repos/{owner}/{name}/boards/{id}/cards/{card_id}"),
    (
        "POST",
        "/repos/{owner}/{name}/boards/{id}/cards/{card_id}/move",
    ),
    ("POST", "/repos/{owner}/{name}/boards/{id}/cards/reorder"),
    (
        "DELETE",
        "/repos/{owner}/{name}/boards/{id}/cards/{card_id}",
    ),
    // labels
    ("GET", "/repos/{owner}/{name}/labels"),
    ("POST", "/repos/{owner}/{name}/labels"),
    ("PATCH", "/repos/{owner}/{name}/labels/{id}"),
    ("DELETE", "/repos/{owner}/{name}/labels/{id}"),
    // milestones
    ("GET", "/repos/{owner}/{name}/milestones"),
    ("POST", "/repos/{owner}/{name}/milestones"),
    ("PATCH", "/repos/{owner}/{name}/milestones/{id}"),
    ("DELETE", "/repos/{owner}/{name}/milestones/{id}"),
    // notifications (read is POST, not PATCH — see the snapshot)
    ("GET", "/notifications"),
    ("GET", "/notifications/unread-count"),
    ("POST", "/notifications/{id}/read"),
    ("POST", "/notifications/mark-all-read"),
    ("DELETE", "/notifications/{id}"),
    // orgs
    ("GET", "/orgs"),
    ("POST", "/orgs"),
    ("GET", "/orgs/{name}"),
    ("GET", "/orgs/{name}/members"),
    ("POST", "/orgs/{name}/members"),
    ("DELETE", "/orgs/{name}/members/{user_id}"),
    // Skill registry: discovery, per-repository reads, resolution, manifests,
    // text files, archives and publish-from-ref.
    ("GET", "/skills"),
    ("GET", "/repos/{owner}/{name}/skills"),
    ("POST", "/repos/{owner}/{name}/skills/publish"),
    ("GET", "/repos/{owner}/{name}/skills/{skill}"),
    ("GET", "/repos/{owner}/{name}/skills/{skill}/resolve"),
    (
        "GET",
        "/repos/{owner}/{name}/skills/{skill}/versions/{version}",
    ),
    (
        "GET",
        "/repos/{owner}/{name}/skills/{skill}/versions/{version}/content",
    ),
    (
        "GET",
        "/repos/{owner}/{name}/skills/{skill}/versions/{version}/files/{path}",
    ),
    (
        "GET",
        "/repos/{owner}/{name}/skills/{skill}/versions/{version}/archive",
    ),
    // search
    ("GET", "/search"),
    // Repository-scoped commit search.
    ("GET", "/repos/{owner}/{name}/search/commits"),
    // Agent accounts, draft namespaces and notification preferences.
    ("GET", "/agents"),
    ("POST", "/agents"),
    ("GET", "/agents/{username}"),
    ("PATCH", "/agents/{username}"),
    ("GET", "/agents/{username}/tokens"),
    ("POST", "/agents/{username}/tokens"),
    ("DELETE", "/agents/{username}/tokens/{id}"),
    ("GET", "/repos/{owner}/{name}/agent-drafts"),
    ("POST", "/repos/{owner}/{name}/agent-drafts"),
    ("PATCH", "/repos/{owner}/{name}/agent-drafts/{id}"),
    ("DELETE", "/repos/{owner}/{name}/agent-drafts/{id}"),
    ("GET", "/user/notification-preferences"),
    ("PUT", "/user/notification-preferences"),
    // AI aggregates. The snapshot keys the first three routes with the
    // `/api/v1` prefix and the PR context route without it, so these entries
    // are spelled exactly as the snapshot has them.
    ("GET", "/api/v1/ai/repos/{owner}/{name}/summary"),
    ("GET", "/api/v1/ai/repos/{owner}/{name}/tree"),
    ("GET", "/api/v1/ai/repos/{owner}/{name}/search/code"),
    ("POST", "/api/v1/ai/repos/{owner}/{name}/index"),
    ("GET", "/api/v1/ai/repos/{owner}/{name}/map"),
    ("GET", "/api/v1/ai/repos/{owner}/{name}/symbols"),
    ("GET", "/ai/repos/{owner}/{name}/pulls/{number}/context"),
];
