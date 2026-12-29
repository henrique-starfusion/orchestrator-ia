//! Identifica falhas pela saída integral, antes de cortar o trecho persistido.

use regex::Regex;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, sync::LazyLock};

macro_rules! re {
    ($pattern:literal) => {{
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new($pattern).unwrap());
        &*RE
    }};
}

pub(crate) fn clean(text: &str) -> String {
    re!(r"\x1b\[[0-?]*[ -/]*[@-~]")
        .replace_all(text, "")
        .replace("\r\n", "\n")
}

pub(crate) fn digest(stdout: &str, stderr: &str) -> String {
    let mut hash = Sha256::new();
    for stream in [stdout, stderr] {
        let mut lines: Vec<_> = stream.lines().map(|line| {
            let line = re!(r#"(?i)(?:[a-z]:\\[^\s]*?\\temp\\|/(?:tmp|var/tmp)/)[^\s'"]+"#).replace_all(line.trim(), "<temp>");
            let line = re!(r"(\bin \d+(?:\.\d+)?s) \((?:\d+ days?, )?\d+:\d{2}:\d{2}\)").replace_all(&line, "${1}");
            let line = re!(r"\b(?:\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?Z?|\d{2}:\d{2}:\d{2}(?:\.\d+)?)\b").replace_all(&line, "<time>");
            let line = re!(r"\b\d+(?:\.\d+)?\s*(?:ns|µs|ms|s|sec|secs|seconds|m|min)\b").replace_all(&line, "<duration>");
            let line = re!(r"(Makefile:)\d+:").replace_all(&line, "${1}<line>:");
            let line = re!(r"(target[/\\][^\s]+[/\\]deps[/\\][^\s]+)-[0-9a-f]{8,}\b").replace_all(&line, "${1}-<hash>");
            re!(r"\b0x[0-9a-fA-F]+\b").replace_all(&line, "<address>").into_owned()
        }).collect();
        lines.sort_unstable();
        hash.update(lines.len().to_le_bytes());
        for line in lines {
            hash.update(line.len().to_le_bytes());
            hash.update(line);
        }
    }
    use std::fmt::Write as _;

    let mut digest = String::with_capacity(64);
    for byte in hash.finalize() {
        write!(digest, "{byte:02x}").expect("escrever em String é infalível");
    }
    digest
}

pub(crate) fn difference(before: &[String], after: &[String]) -> Vec<String> {
    let mut counts = BTreeMap::new();
    for name in before {
        *counts.entry(name).or_insert(0_usize) += 1;
    }
    after
        .iter()
        .filter(|name| match counts.get_mut(name) {
            Some(count) if *count > 0 => {
                *count -= 1;
                false
            }
            _ => true,
        })
        .cloned()
        .collect()
}

pub(crate) fn parse(args: &[String], stdout: &str, stderr: &str) -> Option<Vec<String>> {
    let mut names = match args.first()?.as_str() {
        "cargo" => cargo(stdout, stderr),
        "pytest" => pytest(stdout),
        "python" if args.get(2).is_some_and(|arg| arg == "pytest") => pytest(stdout),
        "dotnet" => dotnet(stdout),
        "npm" => npm(&format!("{stdout}\n{stderr}")),
        _ => None,
    }?;
    names.sort_unstable();
    Some(names)
}

fn checked(names: Vec<String>, expected: usize) -> Option<Vec<String>> {
    (expected > 0 && names.len() == expected).then_some(names)
}

fn sum_matches(regex: &Regex, text: &str) -> Option<usize> {
    regex
        .captures_iter(text)
        .try_fold(0_usize, |sum, row| sum.checked_add(row[1].parse().ok()?))
}

fn cargo(stdout: &str, stderr: &str) -> Option<Vec<String>> {
    if stderr.lines().any(|line| {
        line.starts_with("error: could not compile")
            || line.contains("process didn't exit successfully")
    }) {
        return None;
    }
    let targets: Vec<_> = re!(r"(?m)^\s*(?:Running .*?\(([^()]+)\)|Doc-tests (\S+))\s*$")
        .captures_iter(stderr)
        .map(|row| {
            let target = row.get(1).or_else(|| row.get(2)).unwrap().as_str();
            re!(r"-[0-9a-f]{8,}(?:\.exe)?$")
                .replace(&target.replace('\\', "/"), "")
                .into_owned()
        })
        .collect();
    let runs: Vec<_> = re!(r"(?m)^running \d+ tests?\s*$")
        .find_iter(stdout)
        .collect();
    let results: Vec<_> = re!(r"(?m)^test result: (?:ok|FAILED)\. \d+ passed; (\d+) failed;")
        .captures_iter(stdout)
        .collect();
    if runs.len() != results.len() {
        return None;
    }
    let mut names = Vec::new();
    let mut failed_targets = 0;
    for (index, (run, result)) in runs.iter().zip(results).enumerate() {
        let end = result.get(0)?.start();
        let block = stdout.get(run.end()..end)?;
        if runs.get(index + 1).is_some_and(|next| next.start() < end) {
            return None;
        }
        let count: usize = result[1].parse().ok()?;
        if count == 0 {
            continue;
        }
        failed_targets += 1;
        let (_, list) = block.rsplit_once("\nfailures:\n")?;
        let group = list
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                let name = re!(r"\(line \d+\)").replace_all(line.trim(), "(line)");
                if targets.len() == runs.len() {
                    format!("{} :: {name}", targets[index])
                } else {
                    name.into_owned()
                }
            })
            .collect();
        names.extend(checked(group, count)?);
    }
    let errors = stderr
        .lines()
        .filter(|line| line.starts_with("error: test failed") && !line.contains(" target"))
        .count();
    let summary = sum_matches(re!(r"(?m)^error: (\d+) targets? failed"), stderr)?;
    (failed_targets >= errors.max(summary) && !names.is_empty()).then_some(names)
}

fn pytest(text: &str) -> Option<Vec<String>> {
    let (_, summary) = text.rsplit_once("short test summary info")?;
    let footer = summary.lines().rev().find(|line| {
        re!(r"\bin \d+(?:\.\d+)?s(?: \((?:\d+ days?, )?\d+:\d{2}:\d{2}\))?(?:\s*=+)?\s*$")
            .is_match(line)
    })?;
    if summary.contains("stopping after") || summary.contains("Interrupted:") {
        return None;
    }
    let expected = sum_matches(re!(r"\b(\d+) (?:failed|errors?)\b"), footer)?;
    let names = re!(r"(?m)^(FAILED|ERROR) (.+)$")
        .captures_iter(summary)
        .map(|row| {
            let name = &row[2];
            let mut depth = 0_usize;
            let mut end = name.len();
            for (index, ch) in name.char_indices() {
                match ch {
                    '[' => depth += 1,
                    ']' => depth = depth.saturating_sub(1),
                    ' ' if depth == 0 && name[index..].starts_with(" - ") => {
                        end = index;
                        break;
                    }
                    _ => {}
                }
            }
            format!("{} {}", &row[1], &name[..end])
        })
        .collect();
    checked(names, expected)
}

fn dotnet(text: &str) -> Option<Vec<String>> {
    let expected = sum_matches(
        re!(r"(?m)^\s*(?:Failed!|Passed!)\s+- Failed:\s*(\d+)\b"),
        text,
    )?;
    let names = re!(r"(?m)^\s*Failed (.+?) \[<?\s*[\d.,]+\s*(?:ms|s|m|h)[^\]\n]*\]\s*$")
        .captures_iter(text)
        .map(|row| row[1].to_owned())
        .collect();
    checked(names, expected)
}

fn npm(text: &str) -> Option<Vec<String>> {
    if re!(r"(?m)^Tests:\s").is_match(text) {
        let test_count = sum_matches(re!(r"(?m)^Tests:\s*(\d+) failed"), text)?;
        let suite_count = sum_matches(re!(r"(?m)^Test Suites:\s*(\d+) failed"), text)?;
        let mut names = Vec::new();
        let mut broken_suites = 0;
        let mut failed_suites = 0;
        let mut current = "";
        for line in text.lines() {
            if let Some(file) = line.strip_prefix("FAIL ") {
                current = file.split_whitespace().next()?;
                failed_suites += 1;
            } else if let Some(title) = line.trim_start().strip_prefix("● ") {
                if current.is_empty() {
                    return None;
                }
                if title == "Test suite failed to run" {
                    broken_suites += 1;
                }
                names.push(format!("{current} :: {title}"));
            }
        }
        if failed_suites != suite_count {
            return None;
        }
        return checked(names, test_count.checked_add(broken_suites)?);
    }
    if re!(r"(?m)^\s*Test Files\s+").is_match(text) {
        let tests = sum_matches(re!(r"(?m)^\s*Tests\s+(\d+) failed"), text)?;
        let names = re!(r"(?m)^\s*FAIL\s+(\S+)(?:\s+>\s+(.+))?\s*$")
            .captures_iter(text)
            .map(|row| {
                row.get(2).map_or_else(
                    || row[1].to_owned(),
                    |name| format!("{} :: {}", &row[1], name.as_str()),
                )
            })
            .collect::<Vec<_>>();
        if names.iter().filter(|name| name.contains(" :: ")).count() != tests {
            return None;
        }
        return checked(
            names.clone(),
            tests + names.iter().filter(|name| !name.contains(" :: ")).count(),
        );
    }
    if let Some(row) = re!(r"(?m)^\s*(\d+) failing\s*$").captures(text) {
        let details = &text[row.get(0)?.end()..];
        let names = re!(r"(?m)^  \d+\) (.+?(?:\n {7,}\S[^\n]*?)*?):[ \t]*$")
            .captures_iter(details)
            .map(|row| {
                row[1]
                    .lines()
                    .map(str::trim)
                    .collect::<Vec<_>>()
                    .join(" :: ")
            })
            .collect();
        return checked(names, row[1].parse().ok()?);
    }
    if text.contains("TAP version") {
        let count = sum_matches(re!(r"(?m)^# fail (\d+)\s*$"), text)?;
        let names = re!(r"(?m)^ *not ok \d+ - (.+)$")
            .captures_iter(text)
            .map(|row| row[1].to_owned())
            .collect();
        return checked(names, count);
    }
    let count = sum_matches(re!(r"(?m)^ℹ fail (\d+)\s*$"), text)?;
    let (_, details) = text.split_once("failing tests:")?;
    let names = re!(r"(?m)^✖ ([^\n]+)$")
        .captures_iter(details)
        .map(|row| {
            re!(r" \(\d+(?:\.\d+)?ms\)$")
                .replace(&row[1], "")
                .into_owned()
        })
        .collect();
    checked(names, count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognized_summaries_require_all_failure_names() {
        let fixtures = [
            (
                "cargo",
                "running 2 tests\n\nfailures:\n    alpha\n    beta\n\ntest result: FAILED. 0 passed; 2 failed;\n",
                "    beta\n",
            ),
            (
                "pytest",
                "=== short test summary info ===\nFAILED test_x.py::alpha[a - b] - first error\nFAILED test_x.py::beta - second error\n=== 2 failed in 0.01s ===\n",
                "FAILED test_x.py::beta - second error\n",
            ),
            (
                "dotnet",
                "  Failed alpha [2 ms]\n  Failed beta [< 1 ms]\nFailed! - Failed: 2, Passed: 0\n",
                "  Failed beta [< 1 ms]\n",
            ),
            (
                "npm",
                "FAIL example.test.js\n  ● alpha\n  ● beta\nTest Suites: 1 failed, 1 total\nTests: 2 failed, 2 total\n",
                "  ● beta\n",
            ),
            (
                "npm",
                " FAIL  example.test.js > alpha\n FAIL  example.test.js > beta\n Test Files  1 failed (1)\n      Tests  2 failed (2)\n",
                " FAIL  example.test.js > beta\n",
            ),
            (
                "npm",
                "  2 failing\n\n  1) outer\n       inner\n         alpha:\n     AssertionError: first error\n\n  2) other\n       beta:\n     AssertionError: second error\n",
                "  2) other\n       beta:\n",
            ),
            (
                "npm",
                "TAP version 13\nnot ok 1 - alpha\nnot ok 2 - beta\n# fail 2\n",
                "not ok 2 - beta\n",
            ),
            (
                "npm",
                "ℹ fail 2\nfailing tests:\n✖ alpha\n✖ beta\n",
                "✖ beta\n",
            ),
        ];
        for (tool, stdout, missing) in fixtures {
            let args = [tool.to_owned()];
            let names = parse(&args, stdout, "").unwrap_or_else(|| panic!("{stdout}"));
            assert_eq!(names.len(), 2);
            assert_eq!(difference(&names[..1], &names), names[1..]);
            assert!(parse(&args, &stdout.replace(missing, ""), "").is_none());
        }
    }

    #[test]
    fn pytest_long_runs_keep_the_same_failure_names_and_digest() {
        let args = ["pytest".to_owned()];
        let summary = "=== short test summary info ===\nFAILED test_x.py::alpha - error\n";
        let before = format!("{summary}=== 1 failed, 9 passed in 65.32s (0:01:05) ===\n");
        let after = format!("{summary}=== 1 failed, 9 passed in 90066.70s (1 day, 1:01:06) ===\n");
        let later =
            format!("{summary}=== 1 failed, 9 passed in 176466.70s (2 days, 1:01:06) ===\n");
        let expected = vec!["FAILED test_x.py::alpha".to_owned()];
        for output in [&before, &after, &later] {
            assert_eq!(parse(&args, output, "").as_ref(), Some(&expected));
            assert_eq!(digest(output, ""), digest(&before, ""));
        }
    }

    #[test]
    fn pytest_ignores_brackets_in_failure_messages() {
        let before = "=== short test summary info ===\nFAILED test_x.py::alpha - AssertionError: assert ['/tmp/a1/x'] == []\nFAILED test_x.py::beta[a - b] - AssertionError: assert [1] == []\n=== 2 failed in 0.01s ===\n";
        let after = before
            .replace("/tmp/a1/x", "/tmp/a2/x")
            .replace("[1]", "[2]");
        let baseline = pytest(before).unwrap();
        let current = pytest(&after).unwrap();
        assert_eq!(
            baseline,
            ["FAILED test_x.py::alpha", "FAILED test_x.py::beta[a - b]"]
        );
        assert!(difference(&baseline, &current).is_empty());
    }

    #[test]
    fn mocha_keeps_nested_failure_names_when_passing_count_changes() {
        let before = "  1 passing (12ms)\n  2 failing\n\n  1) outer\n       inner\n         alpha:\n     AssertionError: expected 1 to equal 2\n\n  2) standalone:\n     Error: failed\n";
        let after = before.replace("1 passing (12ms)", "2 passing (22ms)");
        let baseline = npm(before).unwrap();
        let current = npm(&after).unwrap();
        assert_eq!(baseline, ["outer :: inner :: alpha", "standalone"]);
        assert!(difference(&baseline, &current).is_empty());
    }

    #[test]
    fn node_spec_keeps_test_names_when_durations_change() {
        let args = ["npm".to_owned()];
        let before = "ℹ fail 2\nfailing tests:\n✖ alpha (1.23ms)\n✖ beta (10ms) (4ms)\n";
        let after = "ℹ fail 2\nfailing tests:\n✖ beta (10ms) (8.91ms)\n✖ alpha (2ms)\n";
        let baseline = parse(&args, before, "").unwrap();
        let current = parse(&args, after, "").unwrap();
        assert_eq!(baseline, ["alpha", "beta (10ms)"]);
        assert!(difference(&baseline, &current).is_empty());
    }

    #[test]
    fn output_comparison_ignores_volatile_fields_and_order() {
        let before = digest(
            "falha A /tmp/first/output (12 ms)\nfalha B 11:22:33",
            "Makefile:4: Error 1",
        );
        let after = digest(
            "falha B 22:33:44\nfalha A /tmp/second/output (28 ms)",
            "Makefile:8: Error 1",
        );
        assert_eq!(before, after);
        assert_ne!(digest("1 failed", ""), digest("2 failed", ""));
    }
}
