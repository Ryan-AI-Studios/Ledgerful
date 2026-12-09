//! Licence-wording guard (track 0618).
//!
//! Ledgerful is **source-available**, not open source. Tracked first-party
//! source and documentation must not describe the project with the phrase
//! "open source" or "open-source". This test enumerates the tracked files
//! under the first-party roots with `git ls-files`, reads every UTF-8 text
//! file, and fails with every `path:line` that uses the phrase.
//!
//! To admit a justified exception (for example, a sentence that quotes a third
//! party), add the repo-relative path and the reason to [`ALLOWED`] in the same
//! commit so the exception is visible in review.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

/// First-party roots (repo-relative) whose tracked files are scanned.
const ROOTS: &[&str] = &["src", "crates", "docs", "mcp-server", "README.md"];

/// Tracked paths deliberately not scanned, with the reason.
const EXCLUDED: &[(&str, &str)] = &[(
    "mcp-server/LICENSE",
    "licence text is scoped by the licence owner, not by this guard",
)];

/// Justified exceptions: (repo-relative path with `/` separators, reason).
const ALLOWED: &[(&str, &str)] = &[];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Tracked files under [`ROOTS`], as repo-relative `/` paths. Panics when
/// `git ls-files` cannot run, so the guard never passes on an empty scan.
fn tracked_files() -> Vec<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_root())
        .args(["ls-files", "-z", "--"])
        .args(ROOTS)
        .output()
        .unwrap_or_else(|e| panic!("licence guard: cannot run `git ls-files`: {e}"));
    assert!(
        output.status.success(),
        "licence guard: `git ls-files` failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut files: Vec<String> = output
        .stdout
        .split(|b| *b == 0)
        .filter(|entry| !entry.is_empty())
        .map(|entry| String::from_utf8_lossy(entry).into_owned())
        .collect();
    files.sort();
    files
}

/// True when `line` contains "open source" or "open-source" (any ASCII case)
/// on word boundaries, so "reopen sources" and `open_source` do not match.
fn uses_open_source_phrase(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    for needle in ["open source", "open-source"] {
        let mut from = 0;
        while let Some(found) = lower[from..].find(needle) {
            let start = from + found;
            let end = start + needle.len();
            let before_ok = start == 0 || !is_word(bytes[start - 1]);
            let after_ok = end == bytes.len() || !is_word(bytes[end]);
            if before_ok && after_ok {
                return true;
            }
            from = start + 1;
        }
    }
    false
}

struct Scan {
    hits: Vec<String>,
    scanned_per_root: Vec<(&'static str, usize)>,
}

fn scan() -> Scan {
    let root = repo_root();
    let mut hits = Vec::new();
    let mut scanned_per_root: Vec<(&'static str, usize)> = ROOTS.iter().map(|r| (*r, 0)).collect();
    for rel in tracked_files() {
        if EXCLUDED.iter().any(|(path, _)| *path == rel) {
            continue;
        }
        let bytes = fs::read(root.join(&rel))
            .unwrap_or_else(|e| panic!("licence guard: cannot read tracked file {rel}: {e}"));
        // Binary (NUL-bearing) and non-UTF-8 files are not prose; skip them explicitly.
        if bytes.contains(&0) {
            continue;
        }
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };
        // Count coverage before applying ALLOWED so an exception cannot hide a root.
        if let Some(entry) = scanned_per_root
            .iter_mut()
            .find(|(r, _)| rel == *r || rel.starts_with(&format!("{r}/")))
        {
            entry.1 += 1;
        }
        if ALLOWED.iter().any(|(path, _)| *path == rel) {
            continue;
        }
        for (index, line) in text.lines().enumerate() {
            if uses_open_source_phrase(line) {
                hits.push(format!("{rel}:{}: {}", index + 1, line.trim()));
            }
        }
    }
    Scan {
        hits,
        scanned_per_root,
    }
}

#[test]
fn first_party_text_never_calls_the_project_open_source() {
    let scan = scan();
    for (root, count) in &scan.scanned_per_root {
        assert!(
            *count > 0,
            "licence guard scanned no tracked UTF-8 file under `{root}`; coverage is broken"
        );
    }
    assert!(
        scan.hits.is_empty(),
        "Ledgerful is source-available; replace \"open source\" wording (or add a justified \
         entry to ALLOWED in tests/ci/licence_wording.rs):\n{}",
        scan.hits.join("\n")
    );
}

#[test]
fn phrase_matcher_recognises_each_spelling() {
    assert!(uses_open_source_phrase("the CLI is open-source"));
    assert!(uses_open_source_phrase("An Open Source project"));
    assert!(uses_open_source_phrase("(open source)"));
    assert!(!uses_open_source_phrase("source-available under PolyForm"));
    assert!(!uses_open_source_phrase("reopen sources"));
    assert!(!uses_open_source_phrase("a binding named open_source"));
    assert!(!uses_open_source_phrase(
        "open sourced-ish identifiers like open_sources"
    ));
}

#[test]
fn scan_reads_the_engine_sources() {
    let files = tracked_files();
    assert!(
        files.iter().any(|f| f == "src/commands/usage.rs"),
        "the guard must enumerate src/commands/usage.rs"
    );
    assert!(
        files.iter().all(|f| !f.contains('\\')),
        "git ls-files paths must use `/` separators"
    );
}

/// The required `fmt` CI job runs the same classifier as this test
/// (`scripts/check-licence-wording.mjs`), so docs-only pull requests (which
/// skip the Rust suites) are still checked and a late-NUL file cannot be
/// prose for one guard and binary for the other. This test compares the
/// script's reported scope with [`ROOTS`]/[`EXCLUDED`]/[`ALLOWED`] exactly, and
/// checks that the script is the `fmt` job's own run step.
#[test]
fn ci_fmt_job_runs_the_shared_licence_wording_guard() {
    let script = repo_root()
        .join("scripts")
        .join("check-licence-wording.mjs");
    let output = Command::new("node")
        .arg(&script)
        .arg("--scope")
        .output()
        .unwrap_or_else(|e| panic!("licence guard: cannot run node for {script:?}: {e}"));
    assert!(
        output.status.success(),
        "licence guard scope probe failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut got: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    let mut expected: Vec<String> = Vec::new();
    for root in ROOTS {
        expected.push(format!("root={root}"));
    }
    for (path, _) in EXCLUDED {
        expected.push(format!("exclude={path}"));
    }
    for (path, _) in ALLOWED {
        expected.push(format!("allow={path}"));
    }
    got.sort();
    expected.sort();
    assert_eq!(
        got, expected,
        "scripts/check-licence-wording.mjs scope drifted from this guard"
    );

    let ci = include_str!("../../.github/workflows/ci.yml");
    let lines: Vec<&str> = ci.lines().collect();
    let fmt_start = lines
        .iter()
        .position(|line| *line == "  fmt:")
        .unwrap_or_else(|| panic!("ci.yml has no `fmt:` job"));
    let fmt_end = lines[fmt_start + 1..]
        .iter()
        .position(|line| {
            line.starts_with("  ")
                && !line.starts_with("    ")
                && line.trim_end().ends_with(':')
                && !line.trim().is_empty()
        })
        .map(|offset| fmt_start + 1 + offset)
        .unwrap_or(lines.len());
    let fmt_block = &lines[fmt_start..fmt_end];
    assert!(
        fmt_block
            .iter()
            .any(|line| line.trim() == "run: node scripts/check-licence-wording.mjs"),
        "the `fmt` job must run `node scripts/check-licence-wording.mjs` as its own step"
    );
}
