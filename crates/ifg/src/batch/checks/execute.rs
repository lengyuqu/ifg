use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::batch::changes::git;
use crate::error::AppError;

use super::impact::Selection;
use super::storage::{is_link, readonly};
use super::{digest, usage};

const OUTPUT_LIMIT: u64 = 4 * 1024 * 1024;
const FILE_LIMIT: u64 = 4 * 1024 * 1024;
const TEST_TIMEOUT: Duration = Duration::from_secs(30 * 60);

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Counts {
    pub(super) passed: u64,
    pub(super) failed: u64,
    pub(super) skipped: u64,
    pub(super) filtered: u64,
    pub(super) covered_cases: BTreeSet<String>,
    pub(super) failed_cases: BTreeSet<String>,
    pub(super) skipped_cases: BTreeSet<String>,
}

impl Counts {
    pub(super) fn ran(&self) -> BTreeSet<&str> {
        self.covered_cases
            .union(&self.failed_cases)
            .map(String::as_str)
            .collect()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct ResultFacts {
    pub(super) outcome: String,
    pub(super) execution_outcome: String,
    pub(super) exit_code: Option<i32>,
    pub(super) counts: Option<Counts>,
    pub(super) steps: BTreeMap<String, bool>,
    pub(super) reasons: Vec<String>,
}

impl ResultFacts {
    fn with_code(outcome: &str, exit_code: Option<i32>, reason: Option<&str>) -> Self {
        Self {
            outcome: outcome.into(),
            execution_outcome: outcome.into(),
            exit_code,
            counts: None,
            steps: BTreeMap::new(),
            reasons: reason.into_iter().map(str::to_owned).collect(),
        }
    }
}

pub(super) fn run(
    root: &Path,
    base: &str,
    head: &str,
    paths: &[&str],
    selection: Selection,
    case: Option<&str>,
) -> ResultFacts {
    match selection {
        Selection::Docs => docs(root, base, head, paths),
        Selection::Cargo(package, target) => cargo(root, package, target, case),
    }
}

fn docs(root: &Path, base: &str, head: &str, paths: &[&str]) -> ResultFacts {
    let mut args = vec![
        "--literal-pathspecs",
        "diff",
        "--check",
        "--no-ext-diff",
        "--no-textconv",
        base,
        head,
        "--",
    ];
    args.extend(paths);
    let diff = git(root, &args);
    let content = !paths.is_empty() && paths.iter().all(|path| markdown(root, Path::new(path)));
    let diff_ok = diff.as_ref().is_ok_and(|output| output.status.success());
    let mut result = ResultFacts::with_code(
        if diff.is_err() {
            "unknown"
        } else if diff_ok && content {
            "passed"
        } else {
            "failed"
        },
        diff.ok()
            .and_then(|output| output.status.code())
            .map(|status| if status == 0 && !content { 1 } else { status }),
        (!diff_ok || !content).then_some("DOCS_CHECK_INCOMPLETE"),
    );
    result.steps.insert("git_diff_check".into(), diff_ok);
    result
        .steps
        .insert("markdown_content_and_links".into(), content);
    result
}

pub(in crate::batch) fn markdown(root: &Path, path: &Path) -> bool {
    let absolute = root.join(path);
    match fs::symlink_metadata(&absolute) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return true,
        Err(_) => return false,
        Ok(metadata) if !metadata.is_file() || is_link(&metadata) => return false,
        Ok(_) => {}
    }
    let Some(text) = read_file(root, path).and_then(|bytes| String::from_utf8(bytes).ok()) else {
        return false;
    };
    if text.contains('\0') || text.lines().any(|line| line.starts_with("<<<<<<< ")) {
        return false;
    }
    let mut fenced = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        for link in line
            .split("](")
            .skip(1)
            .filter_map(|part| part.split_once(')'))
        {
            let to = link.0.split_ascii_whitespace().next().unwrap_or_default();
            let to = to
                .trim_matches(['<', '>'])
                .split('#')
                .next()
                .unwrap_or_default();
            if to.is_empty() || to.starts_with('/') || to.contains([':', '%', '{', '`', '\\']) {
                continue;
            }
            let mut local = path.parent().unwrap_or_else(|| Path::new("")).to_path_buf();
            for part in Path::new(to).components() {
                match part {
                    Component::Normal(part) => local.push(part),
                    Component::CurDir => {}
                    Component::ParentDir if local.pop() => {}
                    _ => return false,
                }
            }
            if safe_metadata(root, &local).is_none() {
                return false;
            }
        }
    }
    true
}

fn safe_metadata(root: &Path, path: &Path) -> Option<fs::Metadata> {
    let mut absolute = root.to_owned();
    let mut metadata = fs::symlink_metadata(root).ok()?;
    for part in path.components() {
        let Component::Normal(part) = part else {
            return None;
        };
        if !metadata.is_dir() {
            return None;
        }
        absolute.push(part);
        metadata = fs::symlink_metadata(&absolute).ok()?;
        if is_link(&metadata) {
            return None;
        }
    }
    Some(metadata)
}

fn read_file(root: &Path, path: &Path) -> Option<Vec<u8>> {
    let metadata = safe_metadata(root, path)?;
    if !metadata.is_file() || metadata.len() > FILE_LIMIT {
        return None;
    }
    limited_read(readonly(&root.join(path)).ok()?, FILE_LIMIT)
}

fn limited_read(file: File, limit: u64) -> Option<Vec<u8>> {
    let mut buffer = Vec::new();
    file.take(limit + 1).read_to_end(&mut buffer).ok()?;
    (buffer.len() as u64 <= limit).then_some(buffer)
}

fn cargo(root: &Path, package: &str, target: &str, case: Option<&str>) -> ResultFacts {
    let mut command = cargo_command(root, "cargo");
    // This fixed suite pushes to and fetches from its own temporary bare
    // repository. Match the isolated runner without permitting remote Git.
    if (package, target) == ("ifg", "collab_batch_workflow") {
        command.env("GIT_ALLOW_PROTOCOL", "file");
    }
    let target_path = root.join("target");
    if (target_path.exists() || fs::symlink_metadata(&target_path).is_ok())
        && !safe_metadata(root, Path::new("target")).is_some_and(|entry| entry.is_dir())
    {
        return ResultFacts::with_code("unknown", None, Some("UNSAFE_TARGET_DIRECTORY"));
    }
    let manifest = format!("crates/{package}/Cargo.toml");
    if !standard_harness(root, &manifest, target) {
        return ResultFacts::with_code("unknown", None, Some("TEST_HARNESS_UNVERIFIED"));
    }
    command
        .args([
            "test",
            "--locked",
            "--offline",
            "-p",
            package,
            "--test",
            target,
            "--target-dir",
        ])
        .arg(target_path)
        .args(["--", "--format", "pretty", "--color", "never"]);
    if let Some(case) = case {
        command.args(["--exact", case]);
    }
    let Some((status, output)) = capture(command, TEST_TIMEOUT) else {
        return ResultFacts::with_code(
            "unknown",
            None,
            Some("PROCESS_UNAVAILABLE_OR_OUTPUT_TRUNCATED"),
        );
    };
    let counts = parse_libtest(&output);
    let (outcome, reason) = match (&counts, status.code()) {
        (_, None) => ("unknown", Some("PROCESS_INTERRUPTED")),
        (_, Some(code)) if code != 0 => ("failed", Some("CHECK_FAILED")),
        (Some(counts), Some(0)) if counts.failed != 0 => ("failed", Some("TEST_REPORTED_FAILURE")),
        (Some(counts), Some(0)) if counts.passed == 0 => ("failed", Some("CHECK_NOT_EXECUTED")),
        (Some(counts), Some(0)) if case.is_none() && counts.filtered > 0 => {
            ("failed", Some("TEST_SELECTION_FILTERED"))
        }
        (Some(_), Some(0)) => ("passed", None),
        _ => ("unknown", Some("LIBTEST_OUTPUT_UNRECOGNIZED")),
    };
    let mut facts = ResultFacts::with_code(outcome, status.code(), reason);
    facts.counts = counts;
    if facts.outcome == "failed" && facts.counts.is_none() && output.is_empty() {
        facts.steps.insert("no_test_transcript".into(), true);
    }
    facts
}

pub(in crate::batch) fn standard_harness(root: &Path, manifest: &str, target: &str) -> bool {
    let Some(source) = read_file(root, Path::new(manifest)) else {
        return false;
    };
    let Some(manifest) = std::str::from_utf8(&source)
        .ok()
        .and_then(|text| toml::from_str::<toml::Value>(text).ok())
    else {
        return false;
    };
    manifest
        .get("test")
        .and_then(toml::Value::as_array)
        .is_none_or(|tests| {
            tests
                .iter()
                .filter(|test| test.get("name").and_then(toml::Value::as_str) == Some(target))
                .all(|test| test.get("harness").and_then(toml::Value::as_bool) != Some(false))
        })
}

fn number(text: &str, ending: &str) -> Option<u64> {
    text.trim().strip_suffix(ending)?.trim().parse().ok()
}

fn parse_libtest(bytes: &[u8]) -> Option<Counts> {
    let mut counts = Counts::default();
    let mut result = None;
    let mut started = None;
    for line in std::str::from_utf8(bytes).ok()?.lines() {
        if let Some(line) = line.strip_prefix("running ") {
            let number = number(line, " tests").or_else(|| number(line, " test"))?;
            if started.replace(number).is_some() {
                return None;
            }
        } else if let Some((name, status)) = line
            .strip_prefix("test ")
            .and_then(|line| line.rsplit_once(" ... "))
        {
            if started.is_none()
                || result.is_some()
                || name.is_empty()
                || name.chars().any(char::is_control)
            {
                return None;
            }
            let names = match status {
                "ok" => &mut counts.covered_cases,
                "FAILED" => &mut counts.failed_cases,
                "ignored" => &mut counts.skipped_cases,
                other if other.starts_with("ignored, ") => &mut counts.skipped_cases,
                _ => return None,
            };
            if !names.insert(name.to_owned()) {
                return None;
            }
        } else if let Some(line) = line.strip_prefix("test result: ") {
            let mut fields = line.split(';');
            let (final_status, passed) = fields.next()?.split_once(' ')?;
            let observed = (
                number(passed, " passed")?,
                number(fields.next()?, " failed")?,
                number(fields.next()?, " ignored")?,
                number(fields.next()?, " measured")?,
                number(fields.next()?, " filtered out")?,
            );
            if !matches!((final_status, observed.1), ("ok.", 0) | ("FAILED.", 1..))
                || result.replace(observed).is_some()
                || fields
                    .next()
                    .is_none_or(|field| !field.trim().starts_with("finished in "))
            {
                return None;
            }
        }
    }
    let (passed, failed, skipped, measured, filtered) = result?;
    if measured != 0
        || passed != counts.covered_cases.len() as u64
        || failed != counts.failed_cases.len() as u64
        || skipped != counts.skipped_cases.len() as u64
        || counts.ran().len() as u64 != passed.checked_add(failed)?
        || !counts.skipped_cases.is_disjoint(&counts.covered_cases)
        || !counts.skipped_cases.is_disjoint(&counts.failed_cases)
        || started? != passed.checked_add(failed)?.checked_add(skipped)?
    {
        return None;
    }
    counts.passed = passed;
    counts.failed = failed;
    counts.skipped = skipped;
    counts.filtered = filtered;
    Some(counts)
}

fn environment_variables() -> BTreeMap<OsString, OsString> {
    std::env::vars_os()
        .filter(|(key, _)| {
            let key = key.to_string_lossy();
            matches!(
                key.as_ref(),
                "PATH"
                    | "HOME"
                    | "USERPROFILE"
                    | "LOCALAPPDATA"
                    | "APPDATA"
                    | "SystemRoot"
                    | "SYSTEMROOT"
                    | "SystemDrive"
                    | "COMSPEC"
                    | "PATHEXT"
                    | "TMPDIR"
                    | "TMP"
                    | "TEMP"
                    | "RUSTUP_HOME"
                    | "RUSTUP_TOOLCHAIN"
                    | "CARGO_HOME"
                    | "RUSTC"
                    | "RUSTC_WRAPPER"
                    | "RUSTFLAGS"
                    | "CARGO_ENCODED_RUSTFLAGS"
                    | "CARGO_BUILD_TARGET"
                    | "CARGO_BUILD_JOBS"
                    | "CARGO_TARGET_DIR"
                    | "CC"
                    | "CXX"
                    | "AR"
                    | "SDKROOT"
                    | "MACOSX_DEPLOYMENT_TARGET"
                    | "SCCACHE_DIR"
                    | "SCCACHE_CACHE_SIZE"
            )
        })
        .collect()
}

pub(in crate::batch) fn cargo_command(root: &Path, tool: &str) -> Command {
    let mut command = Command::new(tool);
    command
        .current_dir(root)
        .env_clear()
        .envs(environment_variables())
        .env_remove("CARGO_TARGET_DIR")
        .env("CARGO_INCREMENTAL", "0")
        .env("CARGO_NET_OFFLINE", "true")
        .env("RUSTUP_AUTO_INSTALL", "0")
        .env("RUSTUP_NO_UPDATE_CHECK", "1")
        .env("TERM", "dumb")
        .env("LC_ALL", "C")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_ALLOW_PROTOCOL", "");
    command
}

pub(in crate::batch) fn fingerprint(root: &Path, selection: Selection) -> Result<String, AppError> {
    let mut hash = Sha256::new();
    hash.update(format!(
        "{}/{}\n",
        std::env::consts::OS,
        std::env::consts::ARCH
    ));
    if selection != Selection::Docs {
        for (key, value) in environment_variables() {
            if key == "CARGO_TARGET_DIR" {
                continue;
            }
            let key = key.as_encoded_bytes();
            let value = value.as_encoded_bytes();
            hash.update(key.len().to_le_bytes());
            hash.update(key);
            hash.update(value.len().to_le_bytes());
            hash.update(value);
        }
        if !read_file(root, Path::new("Cargo.lock")).is_some_and(|bytes| {
            hash.update(bytes);
            true
        }) {
            return Err(usage(
                "CARGO_LOCK_UNAVAILABLE: a fixed lock file is required",
            ));
        }
        let mut homes = root
            .ancestors()
            .map(|dir| dir.join(".cargo"))
            .collect::<Vec<_>>();
        if let Some(home) = std::env::var_os("CARGO_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cargo")))
        {
            homes.push(home);
        }
        for path in homes
            .iter()
            .flat_map(|home| [home.join("config"), home.join("config.toml")])
            .chain(
                root.ancestors()
                    .flat_map(|dir| [dir.join("rust-toolchain"), dir.join("rust-toolchain.toml")]),
            )
        {
            match fs::metadata(&path) {
                Ok(metadata) if metadata.is_file() && metadata.len() <= FILE_LIMIT => {
                    let bytes = File::open(path)
                        .ok()
                        .and_then(|file| limited_read(file, FILE_LIMIT))
                        .ok_or_else(|| {
                            usage("CHECK_ENVIRONMENT_UNAVAILABLE: cannot read build configuration")
                        })?;
                    hash.update(digest(&bytes));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    hash.update(b"missing")
                }
                _ => {
                    return Err(usage(
                        "CHECK_ENVIRONMENT_UNAVAILABLE: invalid build configuration",
                    ))
                }
            }
        }
        hash_tool(&mut hash, "cargo")?;
        hash_tool(&mut hash, "rustc")?;
        for tool in ["RUSTC", "RUSTC_WRAPPER", "CC", "CXX", "AR"] {
            if let Ok(binary) = std::env::var(tool) {
                if !binary.is_empty() {
                    hash_tool(&mut hash, &binary)?;
                }
            }
        }
        if let Some(home) = std::env::var_os("RUSTUP_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".rustup")))
        {
            match File::open(home.join("settings.toml")) {
                Ok(file) => {
                    let settings = limited_read(file, FILE_LIMIT).ok_or_else(|| {
                        usage("CHECK_ENVIRONMENT_UNAVAILABLE: invalid Rustup settings")
                    })?;
                    hash.update(digest(&settings));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => {
                    return Err(usage(
                        "CHECK_ENVIRONMENT_UNAVAILABLE: Rustup settings unavailable",
                    ))
                }
            }
            if let Ok(toolchains) = fs::read_dir(home.join("toolchains")) {
                let mut installed = toolchains
                    .map(|entry| entry.map(|entry| entry.path()))
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|_| {
                        usage("CHECK_ENVIRONMENT_UNAVAILABLE: cannot inspect installed toolchains")
                    })?;
                installed.sort();
                if installed.len() > 128 {
                    return Err(usage(
                        "CHECK_ENVIRONMENT_UNAVAILABLE: too many installed toolchains",
                    ));
                }
                for dir in installed {
                    for name in [executable("rustc"), executable("cargo")] {
                        let binary = dir.join("bin").join(name);
                        if binary.is_file() {
                            hash_binary(&mut hash, &binary)?;
                        }
                    }
                }
            }
        }
    } else {
        let version = git(root, &["--version"])
            .and_then(|output| output.text())
            .map_err(|_| usage("CHECK_ENVIRONMENT_UNAVAILABLE: Git version could not be read"))?;
        hash.update(version);
    }
    Ok(format!("sha256:{:x}", hash.finalize()))
}

fn executable(name: &str) -> String {
    if cfg!(windows) && Path::new(name).extension().is_none() {
        format!("{name}.exe")
    } else {
        name.to_owned()
    }
}

fn hash_tool(hash: &mut Sha256, tool: &str) -> Result<(), AppError> {
    let binary = if Path::new(tool).is_absolute() {
        Some(PathBuf::from(tool))
    } else {
        let name = executable(tool);
        std::env::var_os("PATH")
            .into_iter()
            .flat_map(|value| std::env::split_paths(&value).collect::<Vec<_>>())
            .map(|dir| dir.join(&name))
            .find(|path| path.is_absolute() && path.is_file())
    };
    let binary =
        binary.ok_or_else(|| usage("CHECK_ENVIRONMENT_UNAVAILABLE: executable is unavailable"))?;
    hash_binary(hash, &binary)
}

fn hash_binary(hash: &mut Sha256, binary: &Path) -> Result<(), AppError> {
    let path = binary.canonicalize().map_err(|_| {
        usage("CHECK_ENVIRONMENT_UNAVAILABLE: executable identity could not be read")
    })?;
    let metadata = fs::metadata(&path).map_err(|_| {
        usage("CHECK_ENVIRONMENT_UNAVAILABLE: executable metadata could not be read")
    })?;
    let modified = metadata.modified().map_err(|_| {
        usage("CHECK_ENVIRONMENT_UNAVAILABLE: executable metadata could not be read")
    })?;
    hash.update(path.as_os_str().as_encoded_bytes());
    hash.update(metadata.len().to_le_bytes());
    hash.update(format!("{modified:?}"));
    Ok(())
}

pub(in crate::batch) fn capture(
    mut command: Command,
    timeout: Duration,
) -> Option<(ExitStatus, Vec<u8>)> {
    let output = tempfile::tempfile().ok()?;
    command
        .stdin(Stdio::null())
        .stdout(output.try_clone().ok()?)
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn().ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        match (child.try_wait(), output.metadata()) {
            (Ok(status), Ok(metadata)) if metadata.len() <= OUTPUT_LIMIT => {
                if let Some(status) = status {
                    use std::io::{Seek, SeekFrom};
                    let mut output = output;
                    output.seek(SeekFrom::Start(0)).ok()?;
                    return Some((status, limited_read(output, OUTPUT_LIMIT)?));
                }
            }
            _ => break,
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    #[cfg(unix)]
    if let Some(pid) = rustix::process::Pid::from_raw(i32::try_from(child.id()).ok()?) {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

#[cfg(test)]
mod tests {
    use super::parse_libtest;

    #[test]
    fn parser_cross_checks_names_counts_and_complete_output() {
        let transcript = b"\nrunning 3 tests\ntest a ... ok\ntest b ... ignored, expensive\ntest c ... FAILED\n\ntest result: FAILED. 1 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s\n";
        let counts = parse_libtest(transcript).unwrap();
        assert_eq!(counts.ran().len(), 2);
        assert!(counts.skipped_cases.contains("b"));
        assert!(parse_libtest(&transcript[..75]).is_none());
        assert!(parse_libtest(b"running 2 tests\ntest a ... ok\ntest a ... ok\ntest result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n").is_none());
    }
}
