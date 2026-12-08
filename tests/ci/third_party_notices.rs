//! `THIRD_PARTY_NOTICES` guard (tracks 0625 and 0630).
//!
//! Default-tier tests (they run in every CI `test` job): the placeholder
//! copyright check (`third_party_notices_have_no_unexplained_placeholder_copyright`,
//! with its two characterization tests) and the vis-network attribution check
//! (`third_party_notices_carry_vis_network_attribution`). They read only files
//! of this repository.
//!
//! `third_party_notices_rows_exist_in_cargo_lock` stays `#[ignore]`d: it compares
//! the page with `Cargo.lock`, so it goes stale at every version bump or
//! dependency change. Run it after regenerating the file with the recipe in
//! `about.toml`
//! (`cargo nextest run --test ci --run-ignored only -E 'test(/third_party_notices_rows_exist_in_cargo_lock/)'`).
//!
//! None of these tests claims that the attribution is sufficient; that is an
//! owner-level judgement.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

const VIS_MARKER: &str = "<!-- vis-network notice (0625)";

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// `(name, version)` of every `[[package]]` in `Cargo.lock`.
fn lock_packages() -> HashSet<(String, String)> {
    let lock = read(&repo_root().join("Cargo.lock"));
    let mut packages = HashSet::new();
    let mut name: Option<String> = None;
    for line in lock.lines() {
        if line == "[[package]]" {
            name = None;
        } else if let Some(n) = line
            .strip_prefix("name = \"")
            .and_then(|rest| rest.strip_suffix('"'))
        {
            name = Some(n.to_string());
        } else if let Some(v) = line
            .strip_prefix("version = \"")
            .and_then(|rest| rest.strip_suffix('"'))
            && let Some(n) = name.take()
        {
            packages.insert((n, v.to_string()));
        }
    }
    packages
}

/// `(name, version)` of every crate entry (`<li><a href="...">name version</a></li>`,
/// not the in-page `#` links of the overview).
fn notice_entries(notices: &str) -> Vec<(String, String)> {
    notices
        .lines()
        .map(str::trim)
        .filter_map(|line| {
            let rest = line.strip_prefix("<li><a href=\"")?;
            if rest.starts_with('#') {
                return None;
            }
            let (_, text) = rest.strip_suffix("</a></li>")?.split_once("\">")?;
            let (name, version) = text.trim().rsplit_once(' ')?;
            Some((name.to_string(), version.to_string()))
        })
        .collect()
}

/// The line cargo-about falls back to when it finds no copyright line for a
/// crate. The page HTML-escapes `<` and `>`, so this is the escaped spelling.
const PLACEHOLDER_MARKER: &str = "Copyright (c) &lt;year&gt;";

/// Opens each licence block of the page (`about.hbs`).
const LICENSE_BLOCK: &str = "<li class=\"license\">";

const OBJC2_REASON: &str = "upstream (madsmtm/objc2, at the crate's vcs commit) publishes only LICENSE.md, \
     which states MIT licensing, names no copyright line and has no MIT text; \
     clarifying with it would replace the MIT permission text, so the canonical MIT text is kept (0630)";

/// Crates (by name) that still render the generic copyright line, with what
/// the upstream file says. No holder is inferred here, and the Cargo `authors`
/// field is not a copyright statement.
const RESIDUAL: &[(&str, &str)] = &[
    ("block2", OBJC2_REASON),
    ("objc2", OBJC2_REASON),
    ("objc2-encode", OBJC2_REASON),
    ("objc2-foundation", OBJC2_REASON),
    (
        "quadrature",
        "the package and the upstream tag 0.1.2 (commit 7eec9c4b) contain no licence file; \
         the crate declares BSD-2-Clause; no copyright line exists to show (0630)",
    ),
    (
        "rsqlite-vfs",
        "upstream (Spxg/sqlite-wasm-rs at commit 1bb30978) has a root LICENSE with a copyright line, \
         but the packaged manifest has no repository field, which cargo-about needs to fetch it; \
         fixable by a dependency upgrade or a post-generation fragment, both out of scope (0630)",
    ),
];

/// True when `text` holds the generic template copyright line.
fn has_placeholder_copyright(text: &str) -> bool {
    text.contains(PLACEHOLDER_MARKER)
}

/// Names of the crates listed under every licence block that holds the
/// generic copyright line, and the number of licence blocks parsed.
fn placeholder_crates(notices: &str) -> (BTreeSet<String>, usize) {
    let mut names = BTreeSet::new();
    let mut blocks = 0;
    // The first chunk is the page head and the overview, not a licence block.
    for block in notices.split(LICENSE_BLOCK).skip(1) {
        blocks += 1;
        if has_placeholder_copyright(block) {
            names.extend(notice_entries(block).into_iter().map(|(name, _)| name));
        }
    }
    (names, blocks)
}

#[test]
fn placeholder_detector_flags_template_lines_only() {
    assert!(has_placeholder_copyright(
        "Copyright (c) &lt;year&gt; &lt;owner&gt; \n\nRedistribution and use"
    ));
    assert!(has_placeholder_copyright(
        "Permission is hereby granted\nCopyright (c) &lt;year&gt; &lt;copyright holders&gt;\n"
    ));
    assert!(!has_placeholder_copyright(
        "Copyright [yyyy] [name of copyright owner]"
    ));
    assert!(!has_placeholder_copyright(
        "Copyright 2018 Maciej Hirsz &lt;email&gt;"
    ));
    assert!(!has_placeholder_copyright(
        "Copyright (c) 2021 Mikael Mello"
    ));
}

#[test]
fn placeholder_crates_groups_names_by_block() {
    let page = "<ul class=\"licenses-overview\">\n\
         <li><a href=\"#MIT\">MIT License</a> (2)</li>\n\
         <li class=\"license\">\n\
         <li><a href=\" https://example.invalid/a \">alpha 1.0.0</a></li>\n\
         <li><a href=\" https://example.invalid/b \">beta 2.0.0</a></li>\n\
         <pre class=\"license-text\">Copyright (c) &lt;year&gt; &lt;owner&gt;</pre>\n\
         <li class=\"license\">\n\
         <li><a href=\" https://example.invalid/c \">gamma 3.0.0</a></li>\n\
         <pre class=\"license-text\">Permission is hereby granted</pre>\n";
    let (names, blocks) = placeholder_crates(page);
    assert_eq!(blocks, 2);
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    assert_eq!(names, ["alpha", "beta"]);
}

#[test]
fn third_party_notices_have_no_unexplained_placeholder_copyright() {
    let notices = read(&repo_root().join("THIRD_PARTY_NOTICES"));
    let (found, blocks) = placeholder_crates(&notices);
    let entries = notice_entries(&notices);
    assert!(
        blocks >= 200,
        "expected at least 200 licence blocks in THIRD_PARTY_NOTICES, parsed {blocks} \
         (is it the stock cargo-about layout from about.hbs?)"
    );
    assert!(
        entries.len() >= 500,
        "expected at least 500 crate entries in THIRD_PARTY_NOTICES, parsed {} \
         (is it the stock cargo-about layout from about.hbs?)",
        entries.len()
    );
    let expected: BTreeSet<String> = RESIDUAL
        .iter()
        .map(|(name, _)| String::from(*name))
        .collect();
    assert_eq!(
        expected.len(),
        RESIDUAL.len(),
        "RESIDUAL lists a crate name twice"
    );
    let unexpected: Vec<&str> = found.difference(&expected).map(String::as_str).collect();
    let stale: Vec<&str> = expected.difference(&found).map(String::as_str).collect();
    assert!(
        unexpected.is_empty() && stale.is_empty(),
        "placeholder copyright lines do not match RESIDUAL in tests/ci/third_party_notices.rs \
         (regenerate with the recipe in about.toml, or fix the list):\n\
         unexpected ({}): {:?}\n\
         stale ({}): {:?}",
        unexpected.len(),
        unexpected,
        stale.len(),
        stale
    );
}

#[test]
#[ignore = "stale after any Cargo.lock change or version bump (the ledgerful row); run it after regenerating THIRD_PARTY_NOTICES (0625, 0630)"]
fn third_party_notices_rows_exist_in_cargo_lock() {
    let notices = read(&repo_root().join("THIRD_PARTY_NOTICES"));
    let entries = notice_entries(&notices);
    assert!(
        entries.len() >= 500,
        "expected at least 500 crate entries in THIRD_PARTY_NOTICES, parsed {} \
         (is it the stock cargo-about layout from about.hbs?)",
        entries.len()
    );
    let lock = lock_packages();
    let missing: Vec<String> = entries
        .iter()
        .filter(|entry| !lock.contains(*entry))
        .map(|(n, v)| format!("{n} {v}"))
        .collect();
    assert!(
        missing.is_empty(),
        "{} THIRD_PARTY_NOTICES entries are not packages of Cargo.lock (first 20): {:?}",
        missing.len(),
        missing.iter().take(20).collect::<Vec<_>>()
    );
}

/// The value after `prefix` on the first line that starts with it.
fn line_value<'a>(text: &'a str, prefix: &str) -> &'a str {
    text.lines()
        .find_map(|l| l.strip_prefix(prefix))
        .unwrap_or_else(|| panic!("no line starting with {prefix:?}"))
        .trim()
}

#[test]
fn third_party_notices_carry_vis_network_attribution() {
    let root = repo_root();
    let vis_root = root.join("third_party").join("vis-network");
    let versions: Vec<PathBuf> = fs::read_dir(&vis_root)
        .unwrap_or_else(|e| panic!("read_dir {}: {e}", vis_root.display()))
        .map(|e| e.expect("dir entry").path())
        .filter(|p| p.is_dir())
        .collect();
    assert_eq!(
        versions.len(),
        1,
        "exactly one vendored vis-network version: {versions:?}"
    );
    let dir = &versions[0];

    let pin = read(&dir.join("PIN.txt"));
    let version = line_value(&pin, "version:");
    let sha256 = line_value(&pin, "sha256:");
    let js = read(&dir.join(line_value(&pin, "file:")));
    let js_version = js
        .lines()
        .find_map(|l| l.trim_start().strip_prefix("* @version"))
        .expect("@version line in the JS header")
        .trim();
    let viz = read(&root.join("src").join("commands").join("viz.rs"));
    let viz_token = format!("asset: vis-network {version} (");
    assert_eq!(js_version, version, "PIN.txt version vs JS header @version");
    assert!(
        viz.contains(&viz_token),
        "src/commands/viz.rs must carry {viz_token:?}"
    );

    let notices = read(&root.join("THIRD_PARTY_NOTICES"));
    assert_eq!(
        notices.matches(VIS_MARKER).count(),
        1,
        "THIRD_PARTY_NOTICES must hold the vis-network section exactly once \
         (run node scripts/append-vis-network-notice.mjs)"
    );
    assert!(notices.contains(&format!("vis-network {version}")));
    assert!(notices.contains(sha256), "PIN sha256 must appear");

    // Verbatim texts: both licence files, every block comment in the pinned file
    // (vis-network header, Hammer.JS banner) and every embedded copyright string (core-js).
    let mut verbatim: Vec<(String, String)> = ["LICENSE-MIT", "LICENSE-APACHE-2.0"]
        .iter()
        .map(|f| (f.to_string(), read(&dir.join(f))))
        .collect();
    let mut rest = js.as_str();
    let mut comments = 0;
    while let Some(start) = rest.find("/*") {
        let end = rest[start..]
            .find("*/")
            .map(|e| start + e + 2)
            .expect("unterminated block comment in the pinned JS");
        comments += 1;
        verbatim.push((
            format!("JS block comment {comments}"),
            rest[start..end].to_string(),
        ));
        rest = &rest[end..];
    }
    let mut rest = js.as_str();
    while let Some(start) = rest.find("copyright:\"") {
        let value = &rest[start + "copyright:\"".len()..];
        let end = value.find('"').expect("unterminated copyright string");
        verbatim.push(("JS copyright string".to_string(), value[..end].to_string()));
        rest = &value[end..];
    }
    assert!(
        verbatim.len() >= 5,
        "expected 2 licence files, 2 block comments and 1 copyright string, got {}",
        verbatim.len()
    );
    for (label, text) in &verbatim {
        assert!(
            !text.contains('<') && !text.contains('&'),
            "{label} contains < or &; the notice embeds it unescaped"
        );
        assert!(
            notices.contains(text.as_str()),
            "THIRD_PARTY_NOTICES must contain {label} verbatim"
        );
    }

    let fragment = read(&vis_root.join("NOTICES-SECTION.html"));
    assert!(
        !fragment.contains("<li><a"),
        "the hand-maintained fragment must not add crate entries"
    );

    // The complete notices for every component inside the bundle (BUNDLED-NOTICES.txt,
    // also embedded in each `ledgerful viz` page) appear HTML-escaped in the fragment
    // and therefore in THIRD_PARTY_NOTICES.
    let bundled = read(&dir.join("BUNDLED-NOTICES.txt"));
    let escaped = html_escape(&bundled);
    assert!(
        fragment.contains(&escaped),
        "NOTICES-SECTION.html must hold BUNDLED-NOTICES.txt (HTML-escaped) in full"
    );
    assert!(
        notices.contains(&escaped),
        "THIRD_PARTY_NOTICES must hold BUNDLED-NOTICES.txt (HTML-escaped) in full"
    );

    // Every third-party package the published source map names has its own section.
    let packages = read(&dir.join("SOURCEMAP-PACKAGES.txt"));
    let mut listed = 0;
    for line in packages
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
    {
        let mut fields = line.split_whitespace();
        let name = fields.next().expect("package name");
        let version = fields.next().expect("package version");
        listed += 1;
        let header = format!("==== {name} {version} ");
        assert!(
            bundled.lines().any(|l| l.starts_with(&header)),
            "BUNDLED-NOTICES.txt needs a section {header:?}: the source map names {name} {version}"
        );
    }
    assert!(
        listed >= 9,
        "SOURCEMAP-PACKAGES.txt lists {listed} packages; expected at least 9"
    );
}

fn html_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
