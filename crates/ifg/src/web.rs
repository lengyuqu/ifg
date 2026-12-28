//! Browser helpers for `--web` (design doc §5.4): print the URL, then hand
//! it to the platform opener. Failure to open is not an error — the URL is
//! already on screen.

use crate::context::RepoContext;
use crate::error::AppError;
use crate::output;

/// `{base}/{owner}/{repo}` — the SPA route tree mirrors the API layout.
pub fn repo_url(base: &str, repo: &RepoContext) -> String {
    format!(
        "{}/{}/{}",
        base.trim_end_matches('/'),
        repo.owner,
        repo.name
    )
}

pub fn repo_ref_url(base: &str, repo: &RepoContext, git_ref: &str) -> String {
    ref_url(repo_url(base, repo), git_ref)
}

pub fn repo_blob_url(base: &str, repo: &RepoContext, path: &str, git_ref: &str) -> String {
    let path = path
        .split('/')
        .map(ifg_client::path_segment)
        .collect::<Vec<_>>()
        .join("/");
    ref_url(format!("{}/blob/{path}", repo_url(base, repo)), git_ref)
}

fn ref_url(url: String, git_ref: &str) -> String {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("ref", git_ref)
        .finish();
    format!("{url}?{query}")
}

pub fn issue_url(base: &str, repo: &RepoContext, number: i64) -> String {
    format!("{}/issues/{number}", repo_url(base, repo))
}

pub fn pr_url(base: &str, repo: &RepoContext, number: i64) -> String {
    format!("{}/pulls/{number}", repo_url(base, repo))
}

/// A tag such as release/v1+qa is one encoded component of the SPA route.
pub fn release_url(base: &str, repo: &RepoContext, tag: &str) -> String {
    format!(
        "{}/tag/{}",
        releases_url(base, repo),
        ifg_client::path_segment(tag)
    )
}

pub fn releases_url(base: &str, repo: &RepoContext) -> String {
    format!("{}/releases", repo_url(base, repo))
}

/// The list page accepts only its visible state tabs.
pub fn validate_list_state(state: Option<&str>, supported: &[&str]) -> Result<(), AppError> {
    if let Some(state) = state.filter(|state| !supported.contains(state)) {
        return Err(AppError::Usage(format!(
            "--web cannot represent --state {state:?}; supported states: {}",
            supported.join(", ")
        )));
    }
    Ok(())
}

/// Open a SPA route with encoded, browser-supported parameters.
pub fn open_with_query<'a>(
    mut url: String,
    pairs: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<(), AppError> {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish();
    if !query.is_empty() {
        url.push('?');
        url.push_str(&query);
    }
    open(&url)
}

/// Print and open `url`; returns Ok even when no opener exists.
///
/// Only http(s) reaches the opener: the URL is built from user-supplied
/// owner/name segments, and a Windows `cmd /c start` cannot be made safe for
/// arbitrary text.
pub fn open(url: &str) -> Result<(), AppError> {
    validate_http(url)?;
    output::line!("{url}");
    if let Err(error) = launch(url) {
        eprintln!("ifg: could not open a browser ({error}); visit the URL above");
    }
    Ok(())
}

/// Whether `url` may be handed to the platform opener: only http(s).
pub fn validate_http(url: &str) -> Result<(), AppError> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(AppError::Usage(format!(
            "refusing to open a non-HTTP URL: {url}"
        )));
    }
    Ok(())
}

/// Hand `url` to the platform opener without printing it or failing when no
/// opener exists; returns the opener's error message for callers that report
/// a warning or a structured `opened` flag.
pub fn launch(url: &str) -> Result<(), String> {
    validate_http(url).map_err(|error| error.to_string())?;
    open_command(url)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

#[cfg(target_os = "macos")]
fn open_command(url: &str) -> std::io::Result<std::process::Child> {
    std::process::Command::new("open").arg(url).spawn()
}

// No `cmd /c start`: cmd.exe re-parses its arguments, so a URL containing
// `&` or `|` would run a second command. rundll32 takes the URL as a plain
// argument and hands it to the shell handler without a command interpreter.
#[cfg(target_os = "windows")]
fn open_command(url: &str) -> std::io::Result<std::process::Child> {
    std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler"])
        .arg(url)
        .spawn()
}

#[cfg(all(unix, not(target_os = "macos")))]
fn open_command(url: &str) -> std::io::Result<std::process::Child> {
    std::process::Command::new("xdg-open").arg(url).spawn()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> RepoContext {
        RepoContext {
            owner: "alice".into(),
            name: "demo".into(),
        }
    }

    #[test]
    fn non_http_urls_are_refused_before_the_opener() {
        assert!(open("javascript:alert(1)").is_err());
        assert!(open("file:///etc/passwd").is_err());
        assert!(open("not a url").is_err());
    }

    #[test]
    fn urls_follow_the_spa_routes() {
        assert_eq!(
            repo_url("http://h:8080", &repo()),
            "http://h:8080/alice/demo"
        );
        assert_eq!(
            repo_url("http://h:8080/", &repo()),
            "http://h:8080/alice/demo"
        );
        assert_eq!(
            issue_url("http://h:8080", &repo(), 7),
            "http://h:8080/alice/demo/issues/7"
        );
        assert_eq!(
            pr_url("http://h:8080", &repo(), 3),
            "http://h:8080/alice/demo/pulls/3"
        );
        assert_eq!(
            release_url("https://forge.test/forge/", &repo(), "release/v1+qa"),
            "https://forge.test/forge/alice/demo/releases/tag/release%2Fv1%2Bqa"
        );
        assert_eq!(
            releases_url("http://h:8080", &repo()),
            "http://h:8080/alice/demo/releases"
        );
    }
}
