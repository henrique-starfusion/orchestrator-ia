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

fn signal(line: &str) -> Option<usize> {
    let trimmed = line.trim();
    if trimmed.starts_with('✔')
        || trimmed.starts_with('√')
        || trimmed.starts_with("--- PASS:")
        // Cabeçalhos do node:test descrevem nomes, não resultados.
        || trimmed.starts_with("# Subtest:")
        || trimmed.starts_with('▶')
        || re!(r"(?i)^(?:Passed|Aprovado)\s+.+\s+\[[^\]]+\]$").is_match(trimmed)
        || re!(r"(?i)(?:::| > ).*\sPASSED(?:\s+\[\s*\d+%\])?$").is_match(trimmed)
        || trimmed.starts_with('✓')
        || trimmed.starts_with("PASS ")
        || trimmed.starts_with("test result: ok")
        || trimmed.ends_with(" ... ok")
        || re!(r"^ok \d+\b|^not ok\b.*(?i:#\s*(?:TODO|SKIP)\b)").is_match(trimmed)
    {
        return None;
    }
    // Contadores positivos prevalecem sobre outros contadores zerados na mesma linha.
    let count = re!(r"(?i)\b[1-9]\d*\s+(?:failed|failing|errors?|erros?)\b|\b(?:failed|com falha|fail):\s*[1-9]\d*\b").find(trimmed);
    let offset = line.len() - line.trim_start().len();
    if let Some(found) = count {
        return Some(offset + found.start());
    }
    // Não confundir um total com o nome de um teste que termina em `0`.
    if re!(r"(?i)^(?:fail(?:ed)?\s*:?\s+0|fail(?:ed)?:\s*0)\b|(?:^|[,(;:]|\b\d+\s+passed\s+)\s*0\s+FAILED\b")
        .is_match(trimmed)
    {
        return None;
    }
    let diagnostic = re!(r"(?i)\berror\]?\s+[a-z]+\d+:|^(?:error:|npm (?:err!(?:\s|$)|error\b)|traceback \(most recent call last\):|(?:failed|com falha)\s+.+\s+\[[^\]]+\]$)|^[✖✘✗✕×](?:\s|$)|\bFAILED\.?$").find(trimmed)
        .or_else(|| re!(r"^(?:[\w.]+)?(?:Error|Exception):").find(trimmed));
    if let Some(found) = diagnostic {
        return Some(offset + found.start());
    }
    re!(r"\b[1-9]\d* (?:failed|failing|errors?)\b|\bFailed:\s*[1-9]\d*\b|^(?:#|ℹ) fail [1-9]\d*\b|^(?:--- FAIL:|FAIL(?:\s|:|$)|FAILED\s|ERROR\s|E\s{2,}|not ok\b|✖(?:\s|$)|failing tests:|error: (?:test failed|could not compile)|error\[E\d+\]|_{2,}\s+.+\s+_{2,}$|---- .* stdout ----$)|^Failed .+ \[.+\]$|^\d+\) \S|process didn't exit successfully|^(?:failures:|Summary of all failing tests)$|^error: [1-9]\d* targets? failed\b|\b(?:panicked|AssertionError)\b|\[ERRO\]|\.\.\. FAILED$|^●\s+|^[^\p{L}\p{N}]*Unhandled Errors\b")
        .find(trimmed)
        .filter(|_| trimmed != "● Console")
        .map(|found| line.len() - line.trim_start().len() + found.start())
}

/// Contexto diagnóstico, separado da identificação usada para comparar falhas.
pub(crate) fn excerpt(stdout: &str, stderr: &str, max: usize) -> String {
    const CUT: &str = "[… saída omitida …]\n";
    const LINE_CUT: &str = "…";
    let mut excerpt = String::new();
    for (label, stream) in [("stdout:\n", stdout), ("stderr:\n", stderr)] {
        let lines: Vec<_> = stream.lines().collect();
        let karma_progress =
            |line: &str| re!(r"(?i)\bExecuted\s+\d+\s+of\s+\d+\s+\(\d+\s+FAILED\)").is_match(line);
        let last_progress = lines.iter().rposition(|line| karma_progress(line));
        let signals: Vec<_> = lines
            .iter()
            .enumerate()
            .map(|(index, line)| {
                if Some(index) != last_progress && karma_progress(line) {
                    None
                } else {
                    signal(line)
                }
            })
            .collect();
        if !signals.iter().any(Option::is_some) {
            continue;
        }
        let budget =
            if label.starts_with("stdout") && stderr.lines().any(|line| signal(line).is_some()) {
                max / 2
            } else {
                max
            };
        if excerpt.len() + label.len() + 2 * CUT.len() >= budget {
            continue;
        }
        excerpt.push_str(label);
        let mut until = 0;
        let mut candidates = Vec::new();
        for (index, at) in signals.iter().enumerate() {
            if at.is_some() {
                until = index.saturating_add(9).min(lines.len());
            }
            if index < until
                || signals[index..(index + 3).min(lines.len())]
                    .iter()
                    .any(Option::is_some)
            {
                candidates.push(index);
            }
        }
        let render = |index: usize| {
            let line = lines[index];
            let start = line.ceil_char_boundary(
                signals[index]
                    .unwrap_or(0)
                    .saturating_sub(120)
                    .min(line.len().saturating_sub(640)),
            );
            let end = line.floor_char_boundary((start + 640).min(line.len()));
            let prefix = if start == 0 { "" } else { LINE_CUT };
            let suffix = if end == line.len() { "" } else { LINE_CUT };
            format!("{prefix}{}{suffix}\n", &line[start..end])
        };
        // Prioritize actual failure lines over surrounding output. Alternate ends
        // within each priority so a noisy first failure cannot hide every later one.
        let mut selected = std::collections::BTreeMap::new();
        let mut used = excerpt.len() + CUT.len();
        for priority in [true, false] {
            let mut rows = candidates
                .iter()
                .copied()
                .filter(|&i| signals[i].is_some() == priority);
            let mut front = true;
            while let Some(index) = if front { rows.next() } else { rows.next_back() } {
                front = !front;
                let line = render(index);
                let before = index == 0 || selected.contains_key(&(index - 1));
                let after = index + 1 == lines.len() || selected.contains_key(&(index + 1));
                let cost = used + line.len() + usize::from(!before && !after) * CUT.len()
                    - usize::from(before && after) * CUT.len();
                if cost <= budget {
                    selected.insert(index, line);
                    used = cost;
                }
            }
        }
        let mut covered = 0;
        for (index, line) in selected {
            if covered < index {
                excerpt.push_str(CUT);
            }
            excerpt.push_str(&line);
            covered = index + 1;
        }
        if covered < lines.len() {
            excerpt.push_str(CUT);
        }
    }
    excerpt
}

#[test]
fn excerpt_recognizes_failure_formats_without_treating_zero_totals_as_failures() {
    for line in [
        "test module::case ... FAILED",
        "---- module::case stdout ----",
        "thread 'case' panicked at src/lib.rs:10",
        "test result: FAILED. 1 failed; 0 ignored",
        "error[E0425]: missing name",
        "FAILED tests/test_example.py::test_example",
        "ERROR tests/test_example.py",
        "E   unexpected value",
        "____ test_example ____",
        "Failed Example.Test [5 ms]",
        "Failed! - Failed: 1, Passed: 2",
        "FAIL test/example.test.js",
        "● Example › test",
        "── Unhandled Errors ──",
        "1 failing",
        "  1) Example:",
        "✖ Example",
        "not ok 1 - Example",
        "# fail 1",
        "ℹ fail 1",
        "FAIL: Example",
        "--- FAIL: TestX (0.00s)",
        "    --- FAIL: TestX/subtest (0.00s)",
        "AssertionError: unexpected value",
        "[ERRO] Example",
        "Program.cs(10,5): error CS1002: ; expected",
        "error MSB4018: mensagem",
        "error NETSDK1045: SDK incompatível",
        "error NU1101: pacote ausente",
        "Error NG8001: elemento desconhecido",
        "1 Error(s)",
        "1 Erro(s)",
        "Com falha Exemplo.Teste [5 ms]",
        "Com falha! – Com falha: 1, Aprovado: 2",
        "Com falha: 0; 1 Error(s)",
        "Error: src/app/a.ts:3:1 - error TS2304: Cannot find name",
        "✘ [ERROR] TS2304: Cannot find name",
        "Chrome Headless 120.0 (Linux) AppComponent should create FAILED",
        "AppComponent should return 0 FAILED",
        "ExampleTest > rejectsInvalidInput FAILED",
        "Executed 3 of 5 (1 FAILED) (0.1 secs)",
        "Traceback (most recent call last):",
        "ValueError: motivo",
        "× soma 3ms",
        "✕ soma (3 ms)",
        "error: cannot find crate",
        "npm ERR! code 1",
        "BUILD FAILED",
        "Build FAILED.",
    ] {
        assert!(excerpt(line, "", 8000).contains(line), "{line}");
    }
    for line in [
        "# fail 0",
        "ℹ fail 0",
        "0 failed, 10 passed",
        "0 failing",
        "Failed: 0",
        "test result: ok. 0 failed",
        "✔ Example with FAIL: in its title",
        "ok 1 - FAIL: in its title",
        "not ok 1 - Example # TODO later",
        "not ok 1 - Example # SKIP disabled",
        "● Console",
        "0 Error(s)",
        "0 Erro(s)",
        "Com falha: 0",
        "0 FAILED",
        "TOTAL: 0 FAILED",
        "Tests: 0 failed",
        "5 passed 0 failed",
        "# Subtest: mostra BUILD FAILED",
        "▶ quando o build FAILED",
        "Executed 3 of 5 (0 FAILED) (0.1 secs)",
        "FAIL: 0",
        "FAIL 0",
        "FAILED: 0",
        "√ mensagem error CS1002: exemplo",
        "--- PASS: Test1 with 1 error",
        "Passed Example.with 1 error [5 ms]",
        "Aprovado Exemplo.Com falha: 1 [5 ms]",
        "tests/test_example.py::test_1 error PASSED [100%]",
        "ExampleTest > test 1 error PASSED",
    ] {
        assert!(excerpt(line, "", 8000).is_empty(), "{line}");
    }
}

#[test]
fn excerpt_preserves_later_nested_mocha_failure_after_long_stack() {
    let input = format!(
        "  2 failing\n\n  1) outer\n       inner\n         alpha:\n     Error: first failure\n{}\n  2) other\n       nested\n         beta:\n     TypeError: second failure reason\n{}",
        "      at example (example.js:12:3)\n".repeat(16),
        "unrelated output\n".repeat(600),
    );
    let shown = excerpt(&input, "", 8000);
    for expected in [
        "  1) outer\n       inner\n         alpha:\n     Error: first failure",
        "  2) other\n       nested\n         beta:\n     TypeError: second failure reason",
    ] {
        assert!(shown.contains(expected), "missing {expected:?}: {shown}");
    }
}

#[test]
fn excerpt_preserves_go_failure_details_before_the_package_summary() {
    let input = format!(
        "=== RUN   TestFirst\n--- FAIL: TestFirst (0.00s)\n    first_test.go:12: unexpected value\n    --- FAIL: TestFirst/subtest (0.00s)\n        first_test.go:19: unexpected state\n--- FAIL: TestSecond (0.00s)\n    second_test.go:24: missing result\n{}FAIL\texample\t0.01s\nFAIL\n",
        "unrelated output\n".repeat(600),
    );
    let shown = excerpt(&input, "", 8000);
    for expected in [
        "--- FAIL: TestFirst (0.00s)",
        "first_test.go:12: unexpected value",
        "    --- FAIL: TestFirst/subtest (0.00s)",
        "first_test.go:19: unexpected state",
        "--- FAIL: TestSecond (0.00s)",
        "second_test.go:24: missing result",
        "[… saída omitida …]",
        "FAIL\texample\t0.01s",
    ] {
        assert!(shown.contains(expected), "missing {expected:?}: {shown}");
    }
}

#[test]
fn excerpt_merges_neighboring_windows_and_preserves_utf8_with_a_shared_budget() {
    let input = format!(
        "{}FAIL: first\nshared context\n[ERRO] second\n{}",
        "unrelated\n".repeat(20),
        "unrelated\n".repeat(20),
    );
    let shown = excerpt(&input, "", 8000);
    assert_eq!(shown.matches("shared context").count(), 1);
    assert_eq!(shown.matches("saída omitida").count(), 2);
    let large = format!(
        "{}AssertionError: motivo{}",
        "🧪".repeat(500),
        "á".repeat(600)
    );
    let shown = excerpt(&large, "FAIL: stderr", 1600);
    assert!(shown.len() <= 1600);
    assert!(shown.contains("AssertionError: motivo"));
    assert!(shown.contains("FAIL: stderr"));
    assert!(shown.contains('…'));
}

pub(crate) fn digest(stdout: &str, stderr: &str) -> String {
    let mut hash = Sha256::new();
    for stream in [stdout, stderr] {
        let mut lines: Vec<_> = stream.lines().map(|line| {
            let line = re!(r#"(?i)(?:[a-z]:\\[^\s]*?\\temp\\|/(?:tmp|var/tmp)/)[^\s'"]+"#).replace_all(line.trim(), "<temp>");
            let line = re!(r"(\bin \d+(?:\.\d+)?s) \((?:\d+ days?, )?\d+:\d{2}:\d{2}\)").replace_all(&line, "${1}");
            let line = re!(r"\b(?:\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?Z?|\d{2}:\d{2}:\d{2}(?:\.\d+)?)\b").replace_all(&line, "<time>");
            let line = re!(r"\b\d+(?:\.\d+)?\s*(?:ns|µs|ms|s|sec|secs|seconds|m|min)\b").replace_all(&line, "<duration>");
            let line = re!(r"^((?:# |ℹ )?duration_ms:?) [\d.]+$").replace_all(&line, "${1} <duration>");
            let line = re!(r"^(Time:.*), estimated <duration>$").replace_all(&line, "${1}");
            let line = re!(r"^((?:PASS |FAIL |[✓✕√×] ).*) \(<duration>\)$").replace_all(&line, "${1}");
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

pub(crate) fn parse(args: &[String], stdout: &str, stderr: &str) -> (Option<Vec<String>>, bool) {
    let (mut names, ambiguous) = match args.first().map(String::as_str) {
        Some("cargo") => (cargo(stdout, stderr), false),
        Some("pytest") => pytest_report(stdout),
        Some("python") if args.get(2).is_some_and(|arg| arg == "pytest") => pytest_report(stdout),
        Some("dotnet") => (dotnet(stdout), false),
        Some("npm") => npm_report(&format!("{stdout}\n{stderr}")),
        _ => (None, false),
    };
    if let Some(names) = &mut names {
        names.sort_unstable();
    }
    (names, ambiguous)
}

fn pytest_report(stdout: &str) -> (Option<Vec<String>>, bool) {
    let mut ambiguous = false;
    let names = pytest(stdout, &mut ambiguous);
    (names, ambiguous)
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

fn pytest(text: &str, ambiguous: &mut bool) -> Option<Vec<String>> {
    let (details, summary) = text.rsplit_once("short test summary info")?;
    let headings: std::collections::BTreeSet<_> = re!(r"(?m)^_{2,}[ \t]+(.+?)[ \t]+_{2,}[ \t]*$")
        .captures_iter(details)
        .filter_map(|row| row.get(1))
        .map(|heading| {
            let title = heading.as_str();
            ["ERROR at setup of ", "ERROR at teardown of "]
                .iter()
                .find_map(|prefix| title.strip_prefix(prefix))
                .unwrap_or(title)
        })
        .collect();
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
            let name = pytest_name(&row[2], &headings);
            *ambiguous |= name.is_none();
            name.map(|name| format!("{} {name}", &row[1]))
        })
        .collect::<Option<Vec<_>>>()?;
    checked(names, expected)
}

fn pytest_name<'a>(line: &'a str, headings: &std::collections::BTreeSet<&str>) -> Option<&'a str> {
    let first = line.split_once(" - ").map_or(line, |(name, _)| name);
    let Some(open) = first.find('[') else {
        return Some(first);
    };
    let prefix = &line[..open];
    let parts: Vec<_> = prefix.split("::").skip(1).collect();
    let qualified = parts.join(".");
    let test = parts.last().copied().unwrap_or(prefix);
    let mut candidates = Vec::new();
    let mut matched = Vec::new();
    let mut balanced = None;
    let mut depth = 0_usize;
    for (index, ch) in line[open..].char_indices() {
        match ch {
            '[' => depth += 1,
            ']' => {
                depth = depth.saturating_sub(1);
                let end = open + index + 1;
                if end != line.len() && !line[end..].starts_with(" - ") {
                    continue;
                }
                let parameter = &line[open..end];
                candidates.push(end);
                if headings.contains(format!("{test}{parameter}").as_str())
                    || headings.contains(format!("{qualified}{parameter}").as_str())
                {
                    matched.push(end);
                }
                if depth == 0 && balanced.is_none() {
                    balanced = Some(end);
                }
            }
            _ => {}
        }
    }
    let end = match matched.as_slice() {
        [end] => Some(*end),
        [] => balanced.or(match candidates.as_slice() {
            [end] => Some(*end),
            _ => None,
        }),
        _ => None,
    }?;
    Some(&line[..end])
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

fn jest(text: &str) -> Option<Vec<String>> {
    let test_totals =
        re!(r"(?m)^Tests:[ \t]+(?:\d+ (?:failed|passed|skipped|todo|total)\b|no tests\b)");
    let suite_totals = re!(r"(?m)^Test Suites:[ \t]+\d+ (?:failed|passed|skipped|total)\b");
    if !test_totals.is_match(text) || !suite_totals.is_match(text) {
        return None;
    }
    let test_count = sum_matches(re!(r"(?m)^Tests:[ \t]*(\d+) failed\b"), text)?;
    let suite_count = sum_matches(re!(r"(?m)^Test Suites:[ \t]*(\d+) failed\b"), text)?;
    let mut names = Vec::new();
    let mut broken_suites = 0;
    let mut failed_suites = 0;
    let mut current = None;
    let mut in_summary = false;
    for line in text.lines() {
        if line.trim() == "Summary of all failing tests" {
            in_summary = true;
            current = None;
        } else if line.starts_with("Test Suites:") {
            in_summary = false;
            current = None;
        } else if in_summary {
            continue;
        } else if let Some(file) = line.strip_prefix("FAIL ") {
            current = Some(file.split_whitespace().next()?);
            failed_suites += 1;
        } else if line.starts_with("PASS ") {
            current = None;
        } else if let Some(title) = line.trim_start().strip_prefix("● ") {
            if title == "Console" {
                continue;
            }
            let file = current?;
            if title == "Test suite failed to run" {
                broken_suites += 1;
            }
            names.push(format!("{file} :: {title}"));
        }
    }
    if failed_suites != suite_count {
        return None;
    }
    (names.len() == test_count.checked_add(broken_suites)?).then_some(names)
}

fn vitest(text: &str) -> Option<Vec<String>> {
    if re!(r"(?m)^[^\p{L}\p{N}\r\n]*Unhandled Errors\b|^[ \t]*Errors[ \t]+[1-9]\d* errors?\b")
        .is_match(text)
    {
        return None;
    }
    let file_totals = re!(r"(?m)^[ \t]*Test Files[ \t]+(\d+) failed\b");
    let test_totals = re!(r"(?m)^[ \t]*Tests[ \t]+(\d+) failed\b");
    if !file_totals.is_match(text)
        && !re!(r"(?m)^[ \t]*Test Files[ \t]+(?:no tests|\d+ (?:passed|skipped))\b").is_match(text)
    {
        return None;
    }
    let expected_files = sum_matches(file_totals, text)?;
    let expected_tests = sum_matches(test_totals, text)?;
    if !test_totals.is_match(text)
        && !re!(r"(?m)^[ \t]*Tests[ \t]+(?:no tests|\d+ (?:passed|skipped|todo))\b").is_match(text)
    {
        return None;
    }
    let mut files = std::collections::BTreeSet::new();
    let mut names = Vec::new();
    let mut tests = 0;
    for line in text.lines().map(str::trim) {
        if !re!(r"^FAIL(?:[ \t]|$)").is_match(line) {
            continue;
        }
        let row = re!(r"^FAIL[ \t]+(\S+)(?:[ \t]+>[ \t]+(.+)|[ \t]+\[[ \t]+(.+?)[ \t]+\])?$")
            .captures(line)?;
        let file = row.get(1)?.as_str();
        files.insert(file);
        if let Some(title) = row.get(2) {
            tests += 1;
            names.push(format!("{file} :: {}", title.as_str()));
        } else {
            names.push(file.to_owned());
        }
    }
    (files.len() == expected_files && tests == expected_tests).then_some(names)
}

fn npm_report(text: &str) -> (Option<Vec<String>>, bool) {
    let names = if re!(r"(?m)^Tests:[ \t]").is_match(text) {
        jest(text)
    } else if re!(r"(?m)^[ \t]*Test Files[ \t]+").is_match(text) {
        vitest(text)
    } else if let Some(report) = node(text) {
        return report;
    } else {
        return (mocha(text), false);
    };
    let ambiguous = names.is_none();
    (names.filter(|names| !names.is_empty()), ambiguous)
}

fn mocha(text: &str) -> Option<Vec<String>> {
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
    None
}

// A saída reconhecida pode listar falhas sem identificar a origem de todas elas.
fn node(text: &str) -> Option<(Option<Vec<String>>, bool)> {
    let parsed = if text.lines().any(|line| line.starts_with("TAP version ")) {
        node_tap(text)
    } else if text
        .lines()
        .any(|line| matches!(line, "✖ failing tests:" | "failing tests:"))
        || re!(r"(?m)^ℹ fail \d+[ \t]*$").is_match(text)
    {
        node_spec(text)
    } else {
        return None;
    };
    Some(parsed.map_or((None, true), |(names, ambiguous)| {
        ((!names.is_empty()).then_some(names), ambiguous)
    }))
}

fn node_file(location: &str) -> Option<String> {
    let row = re!(r"^(.+):\d+:\d+$").captures(location)?;
    Some(row[1].replace("\\\\", "\\").replace('\\', "/"))
}

fn node_name(file: &str, suites: impl Iterator<Item = impl AsRef<str>>, title: &str) -> String {
    let mut name = file.to_owned();
    for suite in suites {
        name.push_str(" :: ");
        name.push_str(suite.as_ref());
    }
    name.push_str(" :: ");
    name.push_str(title);
    name
}

fn node_tap(text: &str) -> Option<(Vec<String>, bool)> {
    let totals = re!(r"(?m)^# fail (\d+)[ \t]*$");
    if !totals.is_match(text) {
        return None;
    }
    let count = sum_matches(totals, text)?;
    if count == 0 && re!(r"(?m)^ *not ok \d+ - ").is_match(text) {
        return None;
    }
    let mut suites = Vec::new();
    let mut lines = text.lines().peekable();
    let mut names = Vec::new();
    let mut ambiguous = false;
    while let Some(line) = lines.next() {
        let trimmed = line.trim_start_matches(' ');
        let indent = line.len() - trimmed.len();
        if let Some(title) = trimmed.strip_prefix("# Subtest: ") {
            suites.retain(|&(level, _)| level < indent);
            suites.push((indent, title));
            continue;
        }
        let Some(row) = re!(r"^(not ok|ok) \d+ - (.+)$").captures(trimmed) else {
            continue;
        };
        suites.retain(|&(level, _)| level < indent);
        if &row[1] == "ok" {
            continue;
        }
        let mut file = None;
        let mut suite = false;
        let mut children_failed = false;
        if lines.peek().is_some_and(|line| line.trim() == "---") {
            lines.next();
            for diagnostic in lines.by_ref() {
                if diagnostic.trim() == "..." {
                    break;
                }
                if diagnostic.len() - diagnostic.trim_start_matches(' ').len() != indent + 2 {
                    continue;
                }
                let diagnostic = diagnostic.trim();
                suite |= diagnostic == "type: 'suite'";
                children_failed |= diagnostic == "failureType: 'subtestsFailed'";
                if let Some(location) = diagnostic.strip_prefix("location: ") {
                    file = node_file(location.trim_matches(['\'', '"']));
                }
            }
        }
        if suite && children_failed {
            continue;
        }
        let title = &row[2];
        if let Some(file) = file
            .filter(|_| indent == 0 || suites.last().is_some_and(|&(level, _)| level + 4 == indent))
        {
            names.push(node_name(
                &file,
                suites.iter().map(|&(_, name)| name),
                title,
            ));
        } else {
            ambiguous = true;
            names.push(title.to_owned());
        }
    }
    (names.len() == count).then_some((names, ambiguous))
}

fn spec_title(line: &str) -> &str {
    re!(r" \(\d+(?:\.\d+)?ms\)$")
        .find(line)
        .map_or(line, |duration| &line[..duration.start()])
}

fn node_spec(text: &str) -> Option<(Vec<String>, bool)> {
    let totals = re!(r"(?m)^ℹ fail (\d+)[ \t]*$");
    if !totals.is_match(text) {
        return None;
    }
    let count = sum_matches(totals, text)?;
    if count == 0 {
        let has_failure_marker = text
            .lines()
            .take_while(|line| !totals.is_match(line))
            .any(|line| line.trim_start().starts_with('✖'));
        let has_failure_section = text
            .lines()
            .any(|line| matches!(line, "✖ failing tests:" | "failing tests:"));
        return (!has_failure_marker && !has_failure_section).then_some((Vec::new(), false));
    }
    let mut lines = text.lines();
    let mut suites = Vec::new();
    let mut leaves = Vec::new();
    for line in lines.by_ref() {
        if matches!(line, "✖ failing tests:" | "failing tests:") {
            break;
        }
        let trimmed = line.trim_start_matches(' ');
        let indent = line.len() - trimmed.len();
        let Some((mark, title)) = trimmed.split_once(' ') else {
            continue;
        };
        if !matches!(mark, "▶" | "✖" | "✔") {
            continue;
        }
        let title = spec_title(title);
        let closes_suite = suites
            .iter()
            .any(|&(level, name)| level == indent && name == title);
        suites.retain(|&(level, _)| level < indent);
        if mark == "▶" {
            suites.push((indent, title));
        } else if mark == "✖" && !closes_suite {
            leaves.push((title, suites.clone()));
        }
    }
    let mut file = None;
    let mut details = Vec::new();
    for line in lines {
        if let Some(location) = line.strip_prefix("test at ") {
            file = node_file(location);
        } else if let Some(title) = line.strip_prefix("✖ ") {
            details.push((file.take(), spec_title(title)));
        }
    }
    let tree_matches = leaves.len() == details.len()
        && leaves
            .iter()
            .zip(&details)
            .all(|((leaf, _), (_, title))| leaf == title);
    let mut ambiguous = false;
    let names: Vec<_> = details
        .into_iter()
        .enumerate()
        .map(|(index, (file, title))| {
            if let Some(file) = file.filter(|_| tree_matches) {
                node_name(&file, leaves[index].1.iter().map(|&(_, name)| name), title)
            } else {
                ambiguous = true;
                title.to_owned()
            }
        })
        .collect();
    (names.len() == count).then_some((names, ambiguous))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[String], stdout: &str, stderr: &str) -> Option<Vec<String>> {
        super::parse(args, stdout, stderr).0
    }

    fn pytest(text: &str) -> Option<Vec<String>> {
        pytest_report(text).0
    }

    fn npm(text: &str) -> Option<Vec<String>> {
        npm_report(text).0
    }

    #[test]
    fn inconsistent_zero_failure_reports_are_ambiguous() {
        for output in [
            "FAIL example.test.js\n  ● alpha\nTest Suites: 1 passed, 1 total\nTests: 1 passed, 1 total\n",
            " FAIL  example.test.js > alpha\n Test Files  1 passed (1)\n      Tests  1 passed (1)\n",
            "Unhandled Errors\n Test Files  1 passed (1)\n      Tests  1 passed (1)\n",
            "TAP version 13\nok 1 - alpha\n# pass 1\n",
            "TAP version 13\nnot ok 1 - alpha\n# fail 0\n",
            "✖ alpha\nℹ fail 0\n",
        ] {
            assert_eq!(npm_report(output), (None, true), "{output}");
        }
        let (_, ambiguous) = npm_report("TAP version 13\nnot ok 1 - alpha\n# fail 1\n");
        assert!(ambiguous);
    }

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
    fn vitest_accepts_brackets_in_failed_file_paths() {
        let test_failure = " FAIL  app/[id]/page.test.tsx > alpha\n Test Files  1 failed (1)\n      Tests  1 failed (1)\n";
        let load_failure = " FAIL  app/[id]/page.test.tsx [ app/[id]/page.test.tsx ]\n Test Files  1 failed (1)\n      Tests  no tests\n";
        assert_eq!(
            npm(test_failure).as_deref(),
            Some(["app/[id]/page.test.tsx :: alpha".to_owned()].as_slice())
        );
        assert_eq!(
            npm(load_failure).as_deref(),
            Some(["app/[id]/page.test.tsx".to_owned()].as_slice())
        );
    }

    #[test]
    fn vitest_detects_a_new_file_that_fails_to_load() {
        let baseline =
            " FAIL  a.test.js > alpha\n Test Files  1 failed (1)\n      Tests  1 failed (1)\n";
        let current = " FAIL  b.test.js [ b.test.js ]\n FAIL  a.test.js > alpha\n Test Files  2 failed (2)\n      Tests  1 failed (1)\n";
        assert_eq!(
            difference(&npm(baseline).unwrap(), &npm(current).unwrap()),
            ["b.test.js"]
        );
        assert!(npm(&current.replace("2 failed (2)", "3 failed (3)")).is_none());
        assert!(npm(&format!("Unhandled Errors\n{current}")).is_none());
    }

    #[test]
    fn jest_ignores_console_and_does_not_count_failure_summary_twice() {
        let details = "FAIL a.test.js\n  ● Console\n  ● alpha\nPASS c.test.js\n  ● Console\nFAIL b.test.js\n  ● Test suite failed to run\n";
        let totals =
            "Test Suites: 2 failed, 19 passed, 21 total\nTests: 1 failed, 20 passed, 21 total\n";
        for output in [
            format!("{details}{totals}"),
            format!(
                "{details}Summary of all failing tests\nFAIL a.test.js\n  ● alpha\nFAIL b.test.js\n  ● Test suite failed to run\n{totals}"
            ),
        ] {
            assert_eq!(
                npm(&output).unwrap(),
                [
                    "a.test.js :: alpha",
                    "b.test.js :: Test suite failed to run"
                ]
            );
        }
    }

    #[test]
    fn pytest_uses_failure_heading_for_unbalanced_parameter_brackets() {
        let before = "__________________________________ test_x[[] __________________________________\n=========================== short test summary info ===========================\nFAILED test_x.py::test_x[[] - assert 1 == 2\n1 failed in 0.12s\n";
        let after = before.replace("assert 1 == 2", "assert [1] == [] - details");
        for output in [before, &after] {
            assert_eq!(pytest(output).unwrap(), ["FAILED test_x.py::test_x[[]"]);
        }
        assert_eq!(
            pytest_report(after.split_once('\n').unwrap().1),
            (None, true)
        );
    }

    #[test]
    fn node_reports_distinguish_test_file_and_suite() {
        let tap = "TAP version 13\n# Subtest: group\n    # Subtest: same\n    not ok 1 - same\n      ---\n      type: 'test'\n      location: 'a.test.cjs:1:64'\n      failureType: 'testCodeFailure'\n      ...\n    1..1\nnot ok 1 - group\n  ---\n  type: 'suite'\n  location: 'a.test.cjs:1:43'\n  failureType: 'subtestsFailed'\n  ...\n1..1\n# tests 1\n# suites 1\n# fail 1\n";
        let spec = "▶ group\n  ✖ same (1.1647ms)\n✖ group (3.4184ms)\nℹ fail 1\n\n✖ failing tests:\n\ntest at a.test.cjs:1:64\n✖ same (1.1647ms)\n  Error: first\n";
        for output in [tap, spec] {
            let before = npm(output).unwrap();
            assert_eq!(before, ["a.test.cjs :: group :: same"]);
            let moved_line = npm(&output.replace(":1:64", ":8:64")).unwrap();
            assert_eq!(before, moved_line);
            let other_file = npm(&output.replace("a.test.cjs", "b.test.cjs")).unwrap();
            assert_eq!(
                difference(&before, &other_file),
                ["b.test.cjs :: group :: same"]
            );
            let other_suite = npm(&output.replace("group", "other")).unwrap();
            assert_eq!(
                difference(&before, &other_suite),
                ["a.test.cjs :: other :: same"]
            );
        }
    }

    #[test]
    fn jest_status_markers_ignore_optional_durations() {
        for marker in ['✓', '✕', '√', '×'] {
            assert_eq!(
                digest(&format!("{marker} alpha (12 ms)"), ""),
                digest(&format!("{marker} alpha"), ""),
                "{marker}"
            );
        }
        assert_ne!(digest("√ alpha", ""), digest("× alpha", ""));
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
