#![allow(dead_code)]

use std::path::{Path, PathBuf};

use assert_cmd::Command;
use tempfile::TempDir;

pub fn bin() -> Command {
    Command::cargo_bin("ifg").unwrap()
}

/// A command pointed at `server` with a private config dir and explicit token.
pub fn with_token(server: &wiremock::MockServer, home: &TempDir, token: &str) -> Command {
    let mut cmd = bin();
    cmd.env("IRONFORGE_URL", server.uri())
        .env("IRONFORGE_PAT", token)
        .env("XDG_CONFIG_HOME", home.path())
        .env("HOME", home.path())
        .env_remove("IRONFORGE_CONFIG_DIR")
        .env_remove("IFG_NO_INPUT")
        .current_dir(home.path());
    cmd
}

/// A command pointed at `server` with no credentials at all.
pub fn anonymous(server: &wiremock::MockServer, home: &TempDir) -> Command {
    let mut cmd = bin();
    cmd.env("IRONFORGE_URL", server.uri())
        .env_remove("IRONFORGE_PAT")
        .env("IRONFORGE_CONFIG_DIR", home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env("HOME", home.path())
        .env_remove("IFG_NO_INPUT")
        .current_dir(home.path());
    cmd
}

pub fn files_under(root: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, &mut out);
    out.sort();
    out
}

pub fn stdout_text(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

pub fn stderr_text(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

pub fn query_pairs(url: &url::Url) -> Vec<(String, String)> {
    url.query_pairs().into_owned().collect()
}
