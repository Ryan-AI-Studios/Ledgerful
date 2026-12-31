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

    let mut kept: Vec<(usize, usize)> = vec![(0, head)];
    if !lines[tail..].iter().any(|line| tells_why(line))
        && let Some(found) = lines[head..tail].iter().position(|line| tells_why(line))
    {
        let start = head + found;
        let mut end = start;
        let mut used = 0;
        while end < tail && used + sizes[end] <= REASON_CHARS {
            used += sizes[end];
            end += 1;
        }
        kept.push((start, end));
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
    match line.char_indices().nth(LINE_CHARS) {
        Some((cut, _)) => format!("{}...", &line[..cut]),
        None => line.to_string(),
    }
}

/// A line that begins the report of a failure in a runner Ledgerful plans.
fn tells_why(line: &str) -> bool {
    let line = line.trim_start();
    ["--- FAIL", "FAIL ", "E   ", "failures:", "✖ failing tests"]
        .iter()
        .any(|start| line.starts_with(start))
        || (line.starts_with("● ") && !line.starts_with("● Console"))
        || line.contains("panicked at")
        || line.contains("AssertionError")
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
    }

    #[test]
    fn short_output_is_whole_and_long_lines_are_clipped() {
        let short = "No tests found, exiting with code 1\n";
        assert_eq!(summarize(short), short);
        let long = format!("{}\nlast line\n", "x".repeat(20_000));
        let kept = summarize(&long);
        assert!(kept.ends_with("last line"), "{kept}");
        assert!(kept.chars().count() < 700, "{}", kept.len());
    }
}
