//! Resolve every issue target against one repository before running a command.

use crate::cli::IssueCommand;
use crate::config::same_base_url;
use crate::context::{resolve_repo, RepoContext, ResolvedHost};
use crate::error::AppError;

struct IssueUrl {
    base_url: String,
    repo: RepoContext,
    number: i64,
}

fn parse_url(raw: &str) -> Option<IssueUrl> {
    let raw = raw.trim();
    let address = raw.split(['?', '#']).next()?;
    let (_, authority_and_path) = address.split_once("://")?;
    let (authority, raw_path) = authority_and_path.split_once('/')?;
    if authority.is_empty()
        || address.contains('\\')
        || address.chars().any(char::is_whitespace)
        || address.chars().any(char::is_control)
    {
        return None;
    }
    let url = url::Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || authority.contains('@')
        // Reject a URL whose path was shortened by normalizing dot segments.
        || url.path_segments()?.count() != raw_path.split('/').count()
    {
        return None;
    }

    let path = url.path().strip_suffix('/').unwrap_or(url.path());
    let mut parts = path.rsplitn(5, '/');
    let number = parts.next()?;
    if parts.next()? != "issues" || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let name = repository_component(parts.next()?, true)?;
    let owner = repository_component(parts.next()?, false)?;
    let base_path = parts.next()?;
    if base_path.split('/').skip(1).any(str::is_empty) {
        return None;
    }
    Some(IssueUrl {
        base_url: format!("{}{base_path}", url.origin().ascii_serialization()),
        repo: RepoContext { owner, name },
        number: positive_number(number)?,
    })
}

fn repository_component(segment: &str, allow_dot: bool) -> Option<String> {
    // URL paths have escaped UTF-8. IronForge allows Unicode alphanumerics
    // in both owner and repository names.
    let mut bytes = segment.bytes();
    let mut decoded = Vec::with_capacity(segment.len());
    while let Some(byte) = bytes.next() {
        decoded.push(if byte == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)?;
            let low = char::from(bytes.next()?).to_digit(16)?;
            (high * 16 + low) as u8
        } else {
            byte
        });
    }
    let value = String::from_utf8(decoded).ok()?;
    (!matches!(value.as_str(), "" | "." | "..")
        && value
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_') || (allow_dot && c == '.')))
    .then_some(value)
}

fn positive_number(raw: &str) -> Option<i64> {
    raw.parse().ok().filter(|number| *number > 0)
}

impl IssueUrl {
    fn check(&self, host: &ResolvedHost, repo: &RepoContext) -> Result<(), AppError> {
        if !same_base_url(&self.base_url, &host.url) {
            return Err(AppError::Usage(format!(
                "issue URL is on {}, but the selected host is {}",
                self.base_url, host.url
            )));
        }
        if self.repo != *repo {
            return Err(AppError::Usage(format!(
                "issue URL points at {}, but the target repository is {repo}",
                self.repo
            )));
        }
        Ok(())
    }
}

enum Selector {
    Number(i64),
    Url(IssueUrl),
}

impl Selector {
    fn parse(raw: &str) -> Result<Self, AppError> {
        let raw = raw.trim();
        if let Some(number) = positive_number(raw) {
            return Ok(Self::Number(number));
        }
        if let Some(url) = parse_url(raw) {
            return Ok(Self::Url(url));
        }
        Err(AppError::Usage(
            "expected a positive issue number or an HTTP(S) URL ending in /OWNER/REPO/issues/NUMBER"
                .into(),
        ))
    }

    fn resolve(&self, host: &ResolvedHost, repo: &RepoContext) -> Result<i64, AppError> {
        match self {
            Self::Number(number) => Ok(*number),
            Self::Url(url) => {
                url.check(host, repo)?;
                Ok(url.number)
            }
        }
    }
}

pub(super) struct Targets(Vec<Selector>);

impl Targets {
    pub(super) fn parse(command: &IssueCommand) -> Result<Self, AppError> {
        let raw = match command {
            IssueCommand::Edit { numbers, .. } => numbers,
            IssueCommand::View { number, .. }
            | IssueCommand::Close { number, .. }
            | IssueCommand::Reopen { number, .. }
            | IssueCommand::Comment { number, .. }
            | IssueCommand::Pin { number }
            | IssueCommand::Unpin { number }
            | IssueCommand::Lock { number, .. }
            | IssueCommand::Unlock { number }
            | IssueCommand::Transfer { number, .. }
            | IssueCommand::Develop { number, .. }
            | IssueCommand::Delete { number, .. }
            | IssueCommand::Restore { number, .. } => std::slice::from_ref(number),
            _ => &[],
        };
        Ok(Self(
            raw.iter()
                .map(|raw| Selector::parse(raw))
                .collect::<Result<_, _>>()?,
        ))
    }

    fn first_url(&self) -> Option<&IssueUrl> {
        self.0.iter().find_map(|target| match target {
            Selector::Number(_) => None,
            Selector::Url(url) => Some(url),
        })
    }

    pub(super) fn host_base(&self) -> Option<&str> {
        self.first_url().map(|url| url.base_url.as_str())
    }

    // A URL supplies the repository for numerical targets in the same batch.
    // Explicit --repo still has to agree. Every selector is checked before any
    // command receives the numbers or can begin writing.
    pub(super) fn resolve(
        &self,
        host: &ResolvedHost,
        repo_arg: Option<&str>,
    ) -> Result<(RepoContext, Vec<i64>), AppError> {
        let repo = match (repo_arg, self.first_url()) {
            (None, Some(url)) => url.repo.clone(),
            _ => resolve_repo(repo_arg, host)?,
        };
        let numbers = self
            .0
            .iter()
            .map(|target| target.resolve(host, &repo))
            .collect::<Result<_, _>>()?;
        Ok((repo, numbers))
    }
}

pub(super) fn related(host: &ResolvedHost, repo: &RepoContext, raw: &str) -> Result<i64, AppError> {
    Selector::parse(raw)?.resolve(host, repo)
}

pub(super) fn related_many(
    host: &ResolvedHost,
    repo: &RepoContext,
    raw: &[String],
) -> Result<Vec<i64>, AppError> {
    raw.iter().map(|raw| related(host, repo, raw)).collect()
}
