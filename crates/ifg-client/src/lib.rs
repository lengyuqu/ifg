//! Typed REST client for the IronForge API (`/api/v1/`).
//!
//! Layout (design doc §4): `http` holds the transport (auth header, retries,
//! error-body parsing), `pagination` the page iteration, and the resource
//! groups (`users`, `repos`, `issues`, `pulls`) the typed endpoints with
//! `*_raw` JSON twins for `--json` (D5). DTOs are hand-written and only
//! declare fields the client uses; unknown fields are ignored (D4).

mod agents;
mod ai;
mod api;
mod api_paginate;
mod api_path;
mod attachments;
mod boards;
pub mod build_provenance;
mod caches;
mod ci;
mod ci_scopes;
mod collab;
mod collab_registry;
mod commits;
mod contract;
mod dashboard;
mod drafts;
mod environments;
mod error;
mod events;
mod http;
mod idempotency;
mod issue_artifacts;
mod issues;
mod labels;
mod mcp_registry;
mod milestones;
mod notifications;
mod org_grants;
mod orgs;
mod pagination;
mod project_lifecycle;
mod project_planning;
mod projects;
mod pulls;
mod releases;
mod repos;
mod retention;
mod search;
mod secret;
mod secrets;
mod skills;
mod text;
mod users;
mod variables;
mod wiki;
mod workflows;

pub use agents::{AgentTokenRequest, Agents};
pub use ai::{
    Ai, AiListQuery, CodeSearchFilters, CodeSearchPage, CodeSearchQuery, MapQuery, PrContextQuery,
    SymbolsQuery, TreeQuery,
};
pub use api::{is_reserved_request_header, ApiRequest, ApiResponse, RESERVED_REQUEST_HEADERS};
pub use api_paginate::{paginate_api, ApiPagination, ApiPaginationError, MAX_API_PAGES};
pub use api_path::{placeholder_needs, resolve_api_path, PathNeeds, PathPlaceholders};
pub use attachments::{
    Attachment, AttachmentTarget, Attachments, RecoverableUpload, IDEMPOTENT_UPLOAD_MAX,
    MAX_ATTACHMENT_SIZE,
};
pub use boards::{
    Board, BoardCard, BoardCardFull, BoardColumn, BoardColumnFull, BoardFull, Boards,
    UpdateBoardOptions, UpdateCardOptions, UpdateColumnOptions,
};
pub use caches::{CacheEntry as CiCacheEntry, Caches};
pub use ci::{
    Artifact, Ci, FailureSummary, Job, Pipeline, PipelineDetail, PipelineFilters, Stage,
    StageWithJobs,
};
pub use ci_scopes::CiRepositoryScope;
/// Path-segment encoder for resource routes (`repos/{owner}/{name}`, `orgs/{name}`).
/// Untrusted segments must never be able to change the route, so every
/// user-supplied segment goes through the same encoder as collaboration IDs.
pub use collab::segment as path_segment;
pub use collab::{segment as collab_segment, Collaboration, SessionCredentials, StartedSession};
pub use commits::{Branches, Commits, PickKind, PickRequest, Tags};
pub use contract::USED_PATHS;
pub use drafts::Drafts;
pub use environments::Environments;
pub use error::Error;
pub use events::Events;
pub use http::{Client, ClientBuilder, DEFAULT_BACKOFF, DEFAULT_MAX_RETRIES, DEFAULT_TIMEOUT};
pub use idempotency::{IdempotencyKey, InvalidIdempotencyKey};
pub use issue_artifacts::IssueArtifacts;
pub use issues::{
    Comment, CreateIssueOptions, DevelopIssueOptions, Issue, IssueBranch, IssueBranches,
    IssueListFilter, Issues, RelationChange, TransferIssueOptions, UpdateIssueOptions,
};
pub use labels::{Label, LabelOptions, LabelPatch, Labels};
pub use mcp_registry::{split_server_name, McpDiscoveryQuery, McpRegistry};
pub use milestones::{Milestone, MilestoneOptions, Milestones};
pub use notifications::{Notification, Notifications};
pub use org_grants::{OrgGrantBounds, OrgGrantPermission, OrgGrants};
pub use orgs::{
    CreateOrgOptions, OrgAccess, OrgAccessMembership, OrgAccessOrganization, OrgAccessRequest,
    OrgAccessSummary, OrgMember, OrgRepositoryAccess, Organization, Orgs,
};
pub use pagination::{Page, PaginationMeta, Paginator, PER_PAGE};
pub use project_lifecycle::ProjectLinkKind;
pub use project_planning::PlanningCollection;
pub use projects::{
    AddProjectItem, ListProjectItemsOptions, ListProjectsOptions, Project, ProjectItem,
    ProjectItemsPage, ProjectStatusCounts, Projects, ProjectsPage, UpdateProjectItemOptions,
    UpdateProjectOptions,
};
pub use pulls::{
    CreatePrOptions, CreateReviewCommentOptions, MergeOutcome, MergeStrategy, PullListFilter,
    PullRequest, Pulls, ReviewAction, ReviewComment, UpdatePrOptions,
};
pub use releases::{
    Asset, CreateReleaseOptions, GenerateNotesOptions, GeneratedNotes, Release, Releases,
    TagSource, UpdateReleaseOptions,
};
pub use repos::{
    decode_base64, decode_repo_blob, Collaborator, CreateRepoOptions, DecodedBlob, Repo,
    RepoListFilter, RepoTreeEntry, Repos,
};
pub use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
pub use reqwest::Method;
pub use reqwest::Version;
pub use retention::Retention;
pub use search::{
    CommitRefinements, CommitSearchQuery, Search, SearchHit, SearchPage, SearchQuery,
};
pub use secret::Secret;
pub use secrets::{SecretEntry, Secrets};
pub use skills::{SkillArchive, SkillDiscoveryQuery, Skills};
pub use text::sanitize;
pub use users::{has_scope, CredentialInfo, CredentialToken, TokenInfo, UserProfile, Users};
pub use variables::{CiVariable, Variables};
pub use wiki::Wiki;
pub use workflows::{
    Workflow, WorkflowDispatch, WorkflowInput, WorkflowList, WorkflowState, WorkflowTriggers,
    Workflows,
};
