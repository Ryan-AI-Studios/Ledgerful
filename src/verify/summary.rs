//! What is kept of the output of a verify step (0888). A test runner writes why
//! it failed at or near the end, so the end is kept, on whole lines.

/// Output up to this many characters is kept as it is.
const WHOLE_CHARS: usize = 4000;
/// Lines that start within this many characters are kept. Readers of the
/// summaries saw the first 500 characters before, and still do.
const HEAD_CHARS: usize = 600;
const TAIL_CHARS: usize = 2400;
/// A reason that stands before the kept end, as `go test ./...` writes it.
const REASON_CHARS: usize = 1000;
const LINE_CHARS: usize = 600;
/// Of a longer line, this much of its end is kept and the rest of the start.
const LINE_END_CHARS: usize = 200;

/// `output` cut to a bounded size; each cut says how many lines it left out.
pub(crate) fn summarize(output: &str) -> String {
    if output.chars().count() <= WHOLE_CHARS {
        return output.to_string();
    }
    let lines: Vec<String> = output.lines().map(clip).collect();
    let sizes: Vec<usize> = lines.iter().map(|line| line.chars().count() + 1).collect();

    let mut head = 0;
    let mut used = 0;
    while head < lines.len() && used < HEAD_CHARS {
        used += sizes[head];
        head += 1;
    }
    let mut tail = lines.len();
    let mut used = 0;
    while tail > head && used + sizes[tail - 1] <= TAIL_CHARS {
        tail -= 1;
        used += sizes[tail];
    }

    // Whatever the end holds: it can name the failure again without its reason.
    let mut kept: Vec<(usize, usize)> = vec![(0, head)];
    if let Some(start) = first_report(&lines).filter(|start| *start < tail) {
        let mut end = start;
        let mut used = 0;
        while end < tail && used + sizes[end] <= REASON_CHARS {
            used += sizes[end];
            end += 1;
        }
        if start < head {
            kept[0].1 = head.max(end);
        } else {
            kept.push((start, end));
        }
    }
    kept.push((tail, lines.len()));

    let mut out = Vec::new();
    let mut at = 0;
    for (start, end) in kept {
        if start > at {
            out.push(format!("... {} lines left out ...", start - at));
        }
        out.extend_from_slice(&lines[start..end]);
        at = end;
    }
    out.join("\n")
}

fn clip(line: &str) -> String {
    let count = line.chars().count();
    if count <= LINE_CHARS {
        return line.to_string();
    }
    let start: String = line.chars().take(LINE_CHARS - LINE_END_CHARS).collect();
    let end: String = line.chars().skip(count - LINE_END_CHARS).collect();
    format!("{start} ... {end}")
}

/// The line that begins the first report of a failure. A line that only holds
/// a word of one can be of a test that passes; it counts when no line begins
/// a report.
fn first_report(lines: &[String]) -> Option<usize> {
    let holds_word = |line: &String| {
        !line.trim_start().starts_with(['\u{2714}', '\u{2713}'])
            && (line.contains("panicked at") || line.contains("AssertionError"))
    };
    lines
        .iter()
        .position(|line| begins_report(line))
        .or_else(|| lines.iter().position(holds_word))
}

/// A line that begins the report of a failure in a runner Ledgerful plans.
fn begins_report(line: &str) -> bool {
    let line = line.trim_start();
    if is_expected_tap_failure(line) {
        return false;
    }
    [
        "--- FAIL",
        "FAIL ",
        "E   ",
        "failures:",
        "✖ failing tests",
        "not ok ",
    ]
    .iter()
    .any(|start| line.starts_with(start))
        || (line.starts_with("● ") && !line.starts_with("● Console"))
        || is_go_compile_error(line)
}

/// `not ok 3 - ships # TODO later`: TAP does not count it as a failure.
fn is_expected_tap_failure(line: &str) -> bool {
    line.starts_with("not ok ")
        && line.rsplit_once(" # ").is_some_and(|(_, directive)| {
            let word = directive.split_whitespace().next().unwrap_or_default();
            word.eq_ignore_ascii_case("todo") || word.eq_ignore_ascii_case("skip")
        })
}

/// `./price.go:10:2: undefined: rate`, as `go test` and `go vet` write it.
fn is_go_compile_error(line: &str) -> bool {
    let Some((place, _)) = line.split_once(": ") else {
        return false;
    };
    let mut parts = place.rsplitn(3, ':');
    let is_number = |part: Option<&str>| {
        part.is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    };
    is_number(parts.next())
        && is_number(parts.next())
        && parts.next().is_some_and(|file| file.ends_with(".go"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn passing(prefix: &str, count: usize) -> String {
        (0..count)
            .map(|n| format!("{prefix} case number {n} of the suite (0.1ms)\n"))
            .collect()
    }

    fn assert_keeps(output: &str, wanted: &[&str]) {
        let kept = summarize(output);
        for line in wanted {
            assert!(kept.contains(line), "{line}: {kept}");
        }
        assert!(kept.contains("lines left out"), "{kept}");
        assert!(kept.chars().count() < WHOLE_CHARS + 800, "{}", kept.len());
    }

    #[test]
    fn the_reason_of_each_runner_is_kept() {
        let node = format!(
            "{}\u{2716} failing tests:\n\ntest at a.test.js:2:24\n\u{2716} ships 50 free\n  \
             AssertionError [ERR_ASSERTION]: shipping\n  499 !== 0\n",
            passing("\u{2714}", 200)
        );
        assert_keeps(&node, &["test at a.test.js:2:24", "499 !== 0"]);

        let vitest = format!(
            "{} FAIL  src/a.test.ts > ships\nAssertionError: expected 499 to be +0\n \
             \u{276f} src/a.test.ts:5:20\n\n Test Files  1 failed (1)\n",
            passing(" \u{2713}", 200)
        );
        assert_keeps(&vitest, &["expected 499 to be +0", "src/a.test.ts:5:20"]);

        let jest = format!(
            "{}  \u{25cf} ships\n\n    Expected: 0\n    Received: 499\n\n      at a.test.js:5:20\n\n\
             Tests:       1 failed, 200 passed\n",
            passing("  \u{2713}", 200)
        );
        assert_keeps(&jest, &["Received: 499", "at a.test.js:5:20"]);

        let pytest = format!(
            "{}=== FAILURES ===\n___ test_ships ___\n>       assert price(5000) == 0\n\
             E       assert 499 == 0\n\ntest_a.py:5: AssertionError\n=== 1 failed in 0.1s ===\n",
            passing("PASSED", 200)
        );
        assert_keeps(&pytest, &["assert 499 == 0", "test_a.py:5"]);

        let cargo = format!(
            "{}\nfailures:\n\n---- ships stdout ----\nthread 'ships' panicked at src/lib.rs:5:9:\n\
             assertion `left == right` failed\n  left: 499\n right: 0\n\ntest result: FAILED.\n",
            passing("test", 200)
        );
        assert_keeps(&cargo, &["src/lib.rs:5:9", "left: 499", "right: 0"]);

        // Go goes on with the other packages after the failure.
        let go = format!(
            "{}--- FAIL: TestShips (0.00s)\n    a_test.go:8: got 499, want 0\nFAIL\n{}",
            passing("=== RUN", 100),
            passing("ok  \texample.com/pkg", 200)
        );
        assert_keeps(&go, &["a_test.go:8: got 499, want 0"]);

        let build = format!(
            "{}# example.com/shop\n./price.go:10:2: undefined: rate\n{}",
            passing("ok  \texample.com/pkg", 100),
            passing("ok  \texample.com/pkg", 200)
        );
        assert_keeps(&build, &["./price.go:10:2: undefined: rate"]);
    }

    #[test]
    fn a_report_that_begins_at_the_end_of_the_first_lines_goes_on() {
        // Whatever the length of the lines before it, the reason is kept.
        for before in 0..20 {
            let go = format!(
                "{}--- FAIL: TestShips (0.00s)\n    a_test.go:8: got 499, want 0\nFAIL\n{}",
                passing("=== RUN", before),
                passing("ok  \texample.com/pkg", 200)
            );
            assert_keeps(
                &go,
                &["--- FAIL: TestShips", "a_test.go:8: got 499, want 0"],
            );
        }
    }

    #[test]
    fn a_report_before_the_end_is_kept_whatever_the_end_names() {
        // The end of cargo's output names the failures again.
        let cargo = format!(
            "{}\nfailures:\n\n---- ships stdout ----\nthread 'ships' panicked at src/lib.rs:5:9:\n\
             assertion `left == right` failed\n{}\nfailures:\n    ships\n\ntest result: FAILED.\n",
            passing("test", 40),
            "    Item { id: 7, price: 499 },\n".repeat(200)
        );
        assert_keeps(
            &cargo,
            &["src/lib.rs:5:9", "`left == right` failed", "test result"],
        );

        // Words of a failure in lines of tests that pass, before and behind it.
        let go = format!(
            "{word}{}--- FAIL: TestShips (0.00s)\n    a_test.go:8: got 499, want 0\nFAIL\n{}{word}",
            passing("=== RUN", 100),
            passing("ok  \texample.com/pkg", 200),
            word = "--- PASS: TestAssertionError (0.00s)\n"
        );
        assert_keeps(&go, &["a_test.go:8: got 499, want 0"]);

        // TAP, as Node writes it into a pipe.
        let tap = format!(
            "ok 1 - throws AssertionError on bad input\n{}not ok 200 - ships\n  ---\n  \
             location: '/a.test.js:5:20'\n  error: |-\n    499 !== 0\n  name: 'AssertionError'\n{}",
            passing("ok", 100),
            passing("ok", 200)
        );
        assert_keeps(&tap, &["location: '/a.test.js:5:20'", "499 !== 0"]);

        // A failure that TAP expects stands in front of the real one.
        let todo = format!("not ok 1 - later # TODO not built\n{tap}");
        assert_keeps(&todo, &["location: '/a.test.js:5:20'", "499 !== 0"]);
        assert!(begins_report("not ok 2 - reads # TODOs"));

        // Mocha has no line that begins its reports.
        let mocha = format!(
            "  \u{2714} throws AssertionError on bad input\n{}  1) ships:\n\n      \
             AssertionError [ERR_ASSERTION]: 499 == 0\n      + actual - expected\n{}",
            passing("  \u{2714}", 200),
            "      at run (a.test.js:5:20)\n".repeat(200)
        );
        assert_keeps(&mocha, &["499 == 0", "+ actual - expected"]);
    }

    #[test]
    fn short_output_is_whole_and_long_lines_are_clipped() {
        let short = "No tests found, exiting with code 1\n";
        assert_eq!(summarize(short), short);
        let long = format!("{}\nlast line\n", "x".repeat(20_000));
        let kept = summarize(&long);
        assert!(kept.ends_with("last line"), "{kept}");
        assert!(kept.chars().count() < 700, "{}", kept.len());

        let one = format!("start {} the end", "x".repeat(20_000));
        let kept = summarize(&one);
        assert!(
            kept.starts_with("start x") && kept.ends_with("x the end"),
            "{kept}"
        );
        assert!(kept.chars().count() < 700, "{}", kept.len());
    }
}
