use crate::batch::run_record::{hash, required_steps, Counts, Step};

pub(super) fn step(
    id: &str,
    code: Option<i32>,
    bytes: Option<&[u8]>,
    e2e_targets: &[String],
) -> Step {
    let scaled = bytes.and_then(|bytes| std::str::from_utf8(bytes).ok());
    let parser = match id {
        "nextest" => Some("nextest-status/1"),
        "cargo_test" | "doc_tests" | "e2e" => Some("cargo-libtest/1"),
        _ => None,
    };
    let counts = match (parser, scaled) {
        (Some("nextest-status/1"), Some(text)) => nextest(text, e2e_targets),
        (Some(_), Some(text)) => cargo(text, e2e_targets),
        _ => None,
    };
    let complete = code.is_some() && bytes.is_some() && (parser.is_none() || counts.is_some());
    Step {
        id: id.into(),
        exit_code: code,
        complete,
        counts,
        output_sha256: bytes.map(hash),
        parser: parser.map(ToOwned::to_owned),
    }
}

pub(super) fn full(
    profile: &str,
    code: Option<i32>,
    bytes: Option<&[u8]>,
    e2e_targets: &[String],
) -> Vec<Step> {
    let mut sections = Vec::new();
    let mut finish = false;
    if let Some(text) = bytes.and_then(|bytes| std::str::from_utf8(bytes).ok()) {
        let mut lines = text.split_inclusive('\n').peekable();
        while let Some(line) = lines.next() {
            let Some(title) = line.trim_end().strip_prefix("==> ") else {
                continue;
            };
            if title == "all checks passed"
                || (title.starts_with("checks passed in ") && title.ends_with(" (full)"))
            {
                finish = lines.all(|line| line.trim().is_empty());
                break;
            }
            let mut section = String::new();
            while lines.peek().is_some_and(|line| !line.starts_with("==> ")) {
                section.push_str(lines.next().expect("peeked line"));
            }
            sections.push((marker(profile, title), section));
        }
    }
    let is_nextest = sections.iter().any(|(id, _)| *id == Some("nextest"));
    let expected = required_steps("full", profile, is_nextest).unwrap_or_default();
    let known = expected.split_last().map_or(&[][..], |(_, steps)| steps);
    let exact = sections
        .iter()
        .map(|(id, _)| *id)
        .eq(known.iter().copied().map(Some));
    let sealed = code == Some(0) && finish && exact;
    let mut steps = sections
        .iter()
        .enumerate()
        .filter_map(|(index, (id, text))| {
            let id = (*id)?;
            let reached_next = index + 1 < sections.len() || finish;
            let step_code = if reached_next {
                Some(0)
            } else {
                code.filter(|code| *code != 0)
            };
            let mut measured = step(id, step_code, Some(text.as_bytes()), e2e_targets);
            if id == "audit"
                && text
                    .lines()
                    .any(|line| line.contains("cargo-audit not installed"))
            {
                measured.complete = false;
                measured.exit_code = None;
            }
            Some(measured)
        })
        .collect::<Vec<_>>();
    // Unexpected or repeated markers cannot certify an exact gate.
    let mut seen = std::collections::BTreeSet::new();
    steps.retain(|step| seen.insert(step.id.clone()));
    let mut final_step = step("full_gate", code, bytes, e2e_targets);
    final_step.complete = sealed;
    steps.push(final_step);
    steps
}

fn marker(profile: &str, title: &str) -> Option<&'static str> {
    match (profile, title) {
        ("ifg", "cargo fmt --check") | ("ironforge", "cargo fmt --all --check") => Some("fmt"),
        ("ifg", "cargo clippy")
        | ("ironforge", "cargo clippy --workspace --all-targets -D warnings") => Some("clippy"),
        ("ifg", "man pages are generated") => Some("man"),
        ("ifg", "release packaging") => Some("release"),
        ("ifg", "cargo audit") => Some("audit"),
        ("ifg", "ifg-client dependency boundary") => Some("dependency_boundary"),
        ("ifg", "cargo test") | ("ironforge", "cargo test --workspace") => Some("cargo_test"),
        ("ironforge", "python3 scripts/check-docs.py") => Some("docs"),
        ("ironforge", "cargo nextest run --workspace") => Some("nextest"),
        ("ironforge", "cargo test --doc --workspace") => Some("doc_tests"),
        _ => None,
    }
}

#[derive(Default)]
struct Suite {
    name: String,
    isolated_e2e: bool,
    count: Option<u64>,
    cases: Vec<(String, bool, bool)>,
}

fn cargo(text: &str, e2e_targets: &[String]) -> Option<Counts> {
    let mut total = Counts::default();
    let mut suite = Suite::default();
    let mut summaries = 0;
    for line in text.lines() {
        let line = line.trim();
        if let Some(header) = line
            .strip_prefix("Running ")
            .or_else(|| line.strip_prefix("Doc-tests "))
        {
            if suite.count.is_some() || !suite.name.is_empty() {
                return None;
            }
            let name = target_name(header)?;
            suite.isolated_e2e =
                e2e_targets.iter().any(|target| target == name) && e2e_artifact(header);
            suite.name = if suite.isolated_e2e {
                format!("ifg-e2e::{name}")
            } else {
                name.to_owned()
            };
        } else if let Some(number) = line.strip_prefix("running ") {
            if let Some(number) = number
                .strip_suffix(" tests")
                .or_else(|| number.strip_suffix(" test"))
            {
                if suite.count.replace(number.parse().ok()?).is_some() {
                    return None;
                }
            }
        } else if let Some((name, status)) = line
            .strip_prefix("test ")
            .and_then(|line| line.rsplit_once(" ... "))
        {
            if suite.count.is_none() {
                continue;
            }
            let (failed, skipped) = match status {
                "ok" => (false, false),
                "FAILED" => (true, false),
                "ignored" => (false, true),
                other if other.starts_with("ignored, ") => (false, true),
                _ => continue,
            };
            if !valid_case(name) || suite.cases.iter().any(|(previous, _, _)| previous == name) {
                return None;
            }
            suite.cases.push((name.into(), failed, skipped));
        } else if let Some(result) = line.strip_prefix("test result: ") {
            let fields = result.split(';').map(str::trim).collect::<Vec<_>>();
            let [status, failed, ignored, measured, filtered, tail] = fields.as_slice() else {
                return None;
            };
            let (status, passed) = status.split_once(' ')?;
            let passed = count(passed, " passed")?;
            let failed = count(failed, " failed")?;
            let ignored = count(ignored, " ignored")?;
            let filtered = count(filtered, " filtered out")?;
            if !tail.starts_with("finished in ")
                || !matches!((status, failed), ("ok.", 0) | ("FAILED.", 1..))
                || count(measured, " measured")? != 0
                || suite.count? != passed.checked_add(failed)?.checked_add(ignored)?
                || suite.cases.len() as u64 != suite.count?
                || suite.cases.iter().filter(|case| case.1).count() as u64 != failed
                || suite.cases.iter().filter(|case| case.2).count() as u64 != ignored
            {
                return None;
            }
            for (name, case_failed, skipped) in std::mem::take(&mut suite.cases) {
                let name = if suite.name.is_empty() {
                    name
                } else {
                    format!("{}::{name}", suite.name)
                };
                if skipped {
                    if suite.isolated_e2e {
                        total.ignored_e2e_cases.push(name.clone());
                    }
                    total.skipped_cases.push(name);
                } else {
                    if case_failed {
                        total.failed_cases.push(name.clone());
                    }
                    total.cases.push(name);
                }
            }
            total.passed = total.passed.checked_add(passed)?;
            total.failed = total.failed.checked_add(failed)?;
            total.skipped = total.skipped.checked_add(ignored)?;
            total.filtered = total.filtered.checked_add(filtered)?;
            suite = Suite::default();
            summaries += 1;
        }
    }
    if summaries == 0 || suite.count.is_some() || !suite.name.is_empty() {
        return None;
    }
    total.ignored_e2e = total.ignored_e2e_cases.len() as u64;
    Some(total)
}

// The CLI and E2E crates can have identically named suites and cases.
// Cargo's build/<package>/<hash>/out layout identifies the package. A
// legacy deps/<binary> path cannot prove that a skip belongs to ifg-e2e.
fn e2e_artifact(header: &str) -> bool {
    let Some((_, binary)) = header.rsplit_once(" (") else {
        return false;
    };
    let mut parts = binary.rsplit(['/', '\\']).skip(1);
    matches!(
        (parts.next(), parts.next(), parts.next(), parts.next()),
        (Some("out"), Some(_), Some("ifg-e2e"), Some("build"))
    )
}

fn target_name(header: &str) -> Option<&str> {
    if let Some((_, binary)) = header.rsplit_once(" (") {
        let binary = binary.strip_suffix(')')?.rsplit(['/', '\\']).next()?;
        let binary = binary.strip_suffix(".exe").unwrap_or(binary);
        return Some(binary.rsplit_once('-').map_or(binary, |(name, hash)| {
            if hash.len() >= 8 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                name
            } else {
                binary
            }
        }));
    }
    valid_case(header).then_some(header)
}

fn count(field: &str, ending: &str) -> Option<u64> {
    field.trim().strip_suffix(ending)?.parse().ok()
}

fn valid_case(name: &str) -> bool {
    !name.is_empty() && name.len() <= 512 && !name.chars().any(char::is_control)
}

fn nextest(text: &str, e2e_targets: &[String]) -> Option<Counts> {
    let mut result = Counts::default();
    let mut summary = None;
    let mut failures = std::collections::BTreeSet::new();
    let mut cases = std::collections::BTreeSet::new();
    let mut skipped = std::collections::BTreeSet::new();
    for line in text.lines().map(str::trim) {
        if let Some(line) = line.strip_prefix("Summary [") {
            let (_, totals) = line.split_once(']')?;
            let (run, fields) = totals
                .trim_start()
                .split_once(" tests run: ")
                .or_else(|| totals.trim_start().split_once(" test run: "))?;
            let fields = fields.split(',').map(str::trim).collect::<Vec<_>>();
            let passed = fields
                .iter()
                .find_map(|field| nextest_count(field, "passed"))?;
            let failed = fields
                .iter()
                .find_map(|field| nextest_count(field, "failed"))
                .unwrap_or(0);
            let skipped = fields
                .iter()
                .find_map(|field| nextest_count(field, "skipped"))
                .unwrap_or(0);
            if run.parse::<u64>().ok()? != passed.checked_add(failed)?
                || summary.replace((passed, failed, skipped)).is_some()
            {
                return None;
            }
        } else if let Some((kind, case)) = nextest_case(line) {
            if kind == "SKIP" {
                skipped.insert(case);
            } else {
                if kind != "PASS" {
                    failures.insert(case.clone());
                }
                cases.insert(case);
            }
        }
    }
    let (passed, failed, skipped_count) = summary?;
    if passed.checked_add(failed)? != cases.len() as u64
        || failed != failures.len() as u64
        || skipped_count != skipped.len() as u64
        || !cases.is_disjoint(&skipped)
    {
        return None;
    }
    result.passed = passed;
    result.failed = failed;
    result.skipped = skipped_count;
    result.cases = cases.into_iter().collect();
    result.failed_cases = failures.into_iter().collect();
    result.skipped_cases = skipped.into_iter().collect();
    result.ignored_e2e_cases = result
        .skipped_cases
        .iter()
        .filter(|case| {
            case.split_once(' ').is_some_and(|(binary, _)| {
                binary == "ifg-e2e"
                    || binary
                        .strip_prefix("ifg-e2e::")
                        .is_some_and(|name| e2e_targets.iter().any(|target| target == name))
            })
        })
        .cloned()
        .collect();
    result.ignored_e2e = result.ignored_e2e_cases.len() as u64;
    Some(result)
}

fn nextest_count(field: &str, label: &str) -> Option<u64> {
    let (number, rest) = field.split_once(' ')?;
    (rest == label || rest.starts_with(&format!("{label} (")))
        .then(|| number.parse().ok())
        .flatten()
}

fn nextest_case(line: &str) -> Option<(&str, String)> {
    let (status, tail) = line.split_once(' ')?;
    if !matches!(status, "PASS" | "FAIL" | "TIMEOUT" | "LEAK" | "SKIP") {
        return None;
    }
    let tail = tail.trim_start();
    let plain = if tail.starts_with('[') {
        tail.split_once(']')?.1.trim_start()
    } else {
        tail
    };
    let plain = if plain.starts_with('(') {
        plain.split_once(')')?.1.trim_start()
    } else {
        plain
    };
    let (binary, name) = plain.split_once(' ')?;
    let name = name.trim_start();
    (valid_case(binary) && valid_case(name)).then(|| (status, format!("{binary} {name}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_complete_cargo_targets_and_refuses_truncated_or_compressed_reports() {
        let logs = concat!(
            "     Running tests/foo.rs (target/debug/build/ifg-e2e/1a2b3c4d/out/foo-1a2b3c4d)\n",
            "running 2 tests\ntest first ... ok\ntest second ... ignored, fixture\n",
            "test result: ok. 1 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.01s\n",
            "   Doc-tests ifg\nrunning 1 test\ntest a.rs - b ... ok\n",
            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.02s\n"
        );
        let counts = cargo(logs, &["foo".into()]).unwrap();
        assert_eq!((counts.passed, counts.ignored_e2e), (2, 1));
        assert_eq!(counts.skipped_cases, ["ifg-e2e::foo::second"]);
        assert!(cargo(&logs[..logs.rfind("test result:").unwrap()], &[]).is_none());
        assert!(cargo("test result: ok. 8 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.22s", &[]).is_none());
    }

    #[test]
    fn cargo_distinguishes_same_named_tests_in_client_and_e2e_packages() {
        let mut raw = String::new();
        for path in [
            "target/debug/build/ifg/11111111/out/search-11111111",
            r"target\debug\build\ifg-e2e\22222222\out\search-22222222.exe",
            "target/debug/deps/search-33333333",
        ] {
            raw.push_str(&format!("Running tests/search.rs ({path})\n"));
            raw.push_str("running 1 test\ntest deadline ... ignored\n");
            raw.push_str("test result: ok. 0 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.0s\n");
        }
        let counts = cargo(&raw, &["search".into()]).unwrap();
        assert_eq!(counts.skipped, 3);
        assert_eq!(counts.ignored_e2e, 1);
        assert_eq!(counts.ignored_e2e_cases, ["ifg-e2e::search::deadline"]);
        assert!(!counts
            .ignored_e2e_cases
            .contains(&"search::deadline".to_owned()));
    }

    #[test]
    fn nextest_requires_named_outcomes_and_the_exact_summary() {
        let raw = " PASS [0.005s] (1/1) ifg::test x\n SKIP [       ] (───) ifg-e2e::case y\n Summary [0.012s] 1 test run: 1 passed, 1 skipped\n SKIP [       ] (───) ifg-e2e::case y\n";
        let counts = nextest(raw, &["case".into()]).unwrap();
        assert_eq!(
            (counts.passed, counts.skipped, counts.ignored_e2e),
            (1, 1, 1)
        );
        assert!(nextest(raw.lines().nth(2).unwrap(), &[]).is_none());
    }

    #[test]
    fn nextest_preserves_the_failing_case_once_across_summary_repeats() {
        let logs = "FAIL [0.5s] (1/1) ifg::cli example\nSummary [0.5s] 1 test run: 0 passed, 1 failed, 0 skipped\nFAIL [0.5s] ifg::cli example\n";
        let counts = nextest(logs, &[]).unwrap();
        assert_eq!(counts.failed_cases, ["ifg::cli example"]);
    }

    #[test]
    fn full_requires_all_markers_and_reports_missing_audit() {
        let raw = b"==> cargo fmt --check\n==> cargo clippy\n==> man pages are generated\n==> release packaging\n==> cargo test\n==> cargo audit\ncargo-audit not installed; skipped\n==> ifg-client dependency boundary\n==> all checks passed\n";
        let steps = full("ifg", Some(0), Some(raw), &[]);
        assert!(steps[7].complete);
        assert!(!steps[5].complete);
        assert!(!steps[4].complete);
        let missing = full("ifg", Some(0), Some(&raw[50..]), &[]);
        assert!(!missing.last().unwrap().complete);
    }
}
