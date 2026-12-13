use crate::search::definition_line::{self, WitnessCandidate};
use crate::search::encoding::{normalize_to_utf8, strip_control_characters};
use crate::search::tantivy_engine::TantivySearchEngine;
use crate::search::trigram::regex_to_trigrams;
use camino::Utf8Path;
use miette::{IntoDiagnostic, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::fs;

/// Max candidate paths from trigram prefilter or all_paths scan.
pub const REGEX_CANDIDATE_CAP: usize = 5000;

/// Max trigram candidates the definition-witness walk will consider.
pub const WITNESS_FILE_CAP: usize = 256;

const LINE_PREVIEW_MAX_BYTES: usize = 1000;
const PREVIEW_OMISSION: &str = "…";

/// How [`RegexFilter`] selects candidate paths before line-level matching.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RegexCandidateSource {
    /// Trigrams when `regex_to_trigrams` yields Some, else all_paths.
    #[default]
    Auto,
    /// Force all_paths (identifier-literal empty fallback).
    AllPaths,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct RegexMatch {
    pub path: String,
    pub line_number: usize,
    pub content: String,
}

/// Result of a regex candidate + line scan, including candidate-cap honesty.
#[derive(Debug)]
pub struct RegexSearchResult {
    pub matches: Vec<RegexMatch>,
    /// True when the candidate list hit [`REGEX_CANDIDATE_CAP`].
    pub candidates_truncated: bool,
}

pub(crate) struct DetailedRegexMatch {
    pub(crate) hit: RegexMatch,
    pub(crate) is_long_line: bool,
}

pub(crate) struct DetailedRegexSearchResult {
    pub(crate) matches: Vec<DetailedRegexMatch>,
    pub(crate) candidates_truncated: bool,
}

pub struct RegexFilter<'a> {
    engine: &'a TantivySearchEngine,
}

impl<'a> RegexFilter<'a> {
    pub fn new(engine: &'a TantivySearchEngine) -> Self {
        Self { engine }
    }

    /// Search with default [`RegexCandidateSource::Auto`].
    pub fn search(&self, root: &Utf8Path, pattern: &str, limit: usize) -> Result<Vec<RegexMatch>> {
        Ok(self
            .search_with(root, pattern, limit, RegexCandidateSource::Auto)?
            .matches)
    }

    /// Search with an explicit candidate source; reports candidate-cap truncation.
    pub fn search_with(
        &self,
        root: &Utf8Path,
        pattern: &str,
        limit: usize,
        source: RegexCandidateSource,
    ) -> Result<RegexSearchResult> {
        let result = self.search_with_details(root, pattern, limit, source)?;
        Ok(RegexSearchResult {
            matches: result.matches.into_iter().map(|m| m.hit).collect(),
            candidates_truncated: result.candidates_truncated,
        })
    }

    /// Keep the original normalized line length classification for hybrid retrieval.
    pub(crate) fn search_with_details(
        &self,
        root: &Utf8Path,
        pattern: &str,
        limit: usize,
        source: RegexCandidateSource,
    ) -> Result<DetailedRegexSearchResult> {
        let regex = Regex::new(pattern).into_diagnostic()?;
        let candidates = self.candidate_paths(pattern, source)?;

        let candidates_truncated = candidates.len() >= REGEX_CANDIDATE_CAP;

        let mut matches = Vec::new();
        let mut seen_paths = std::collections::HashSet::new();

        for path_str in candidates {
            if seen_paths.contains(&path_str) {
                continue;
            }
            seen_paths.insert(path_str.clone());

            if matches.len() >= limit {
                break;
            }

            let full_path = root.join(&path_str);
            if let Ok(content_bytes) = fs::read(&full_path) {
                let content = normalize_to_utf8(&content_bytes);
                let clean_content = strip_control_characters(&content);

                for (idx, line) in clean_content.lines().enumerate() {
                    let Some(span) = regex.find(line) else {
                        continue;
                    };
                    let is_long_line = line.len() > LINE_PREVIEW_MAX_BYTES;
                    let content = if is_long_line {
                        long_line_preview(line, span)
                    } else {
                        line.trim().to_string()
                    };
                    matches.push(DetailedRegexMatch {
                        hit: RegexMatch {
                            path: path_str.clone(),
                            line_number: idx + 1,
                            content,
                        },
                        is_long_line,
                    });
                    if matches.len() >= limit {
                        break;
                    }
                }
            }
        }

        Ok(DetailedRegexSearchResult {
            matches,
            candidates_truncated,
        })
    }

    /// Walk Auto trigram candidates and return one definition witness.
    ///
    /// At most [`WITNESS_FILE_CAP`] candidate paths are considered. An
    /// ineligible extension still consumes a slot and is not read. Line
    /// handling shares UTF-8 normalization and control stripping with
    /// [`Self::search_with`]. The witness scanner separately requires lines
    /// of at most 1000 bytes. The ordinary search limit is independent.
    pub(crate) fn definition_witness(
        &self,
        root: &Utf8Path,
        token: &str,
    ) -> Result<Option<WitnessCandidate>> {
        let pattern = regex::escape(token);
        let candidates = self.candidate_paths(&pattern, RegexCandidateSource::Auto)?;
        let mut seen_paths = std::collections::HashSet::new();
        let mut considered = 0usize;
        let mut declarations = Vec::new();
        for path_str in candidates {
            if !seen_paths.insert(path_str.clone()) {
                continue;
            }
            if considered >= WITNESS_FILE_CAP {
                break;
            }
            considered += 1;
            if !definition_line::extension_eligible(&path_str) {
                continue;
            }
            let full_path = root.join(&path_str);
            if let Ok(content_bytes) = fs::read(&full_path) {
                let content = normalize_to_utf8(&content_bytes);
                let clean_content = strip_control_characters(&content);
                declarations.extend(definition_line::scan_file(&path_str, &clean_content, token));
            }
        }
        Ok(definition_line::choose_witness(&declarations))
    }

    fn candidate_paths(&self, pattern: &str, source: RegexCandidateSource) -> Result<Vec<String>> {
        match source {
            RegexCandidateSource::AllPaths => self.engine.all_paths(REGEX_CANDIDATE_CAP),
            RegexCandidateSource::Auto => {
                if let Some(trigrams) = regex_to_trigrams(pattern) {
                    self.engine.search_trigrams(&trigrams, REGEX_CANDIDATE_CAP)
                } else {
                    self.engine.all_paths(REGEX_CANDIDATE_CAP)
                }
            }
        }
    }
}

/// Keep the first match, or its prefix if it is too wide for the preview.
/// An empty match provides the same context anchor without selecting any text.
fn long_line_preview(line: &str, span: regex::Match<'_>) -> String {
    let edge_budget = LINE_PREVIEW_MAX_BYTES - PREVIEW_OMISSION.len();
    let interior_budget = edge_budget - PREVIEW_OMISSION.len();
    let (start, end) = if span.len() <= interior_budget {
        let left_context = (interior_budget - span.len()) / 2;
        let start = span
            .start()
            .saturating_sub(left_context)
            .min(line.len() - interior_budget);
        let end = start + interior_budget;
        // When context reaches an edge, use that marker's bytes on the other side.
        if start == 0 {
            (0, edge_budget)
        } else if end == line.len() {
            (line.len() - edge_budget, line.len())
        } else {
            (start, end)
        }
    } else if span.end() <= edge_budget {
        (0, edge_budget)
    } else if line.len() - span.start() <= edge_budget {
        (line.len() - edge_budget, line.len())
    } else {
        let budget = if span.start() == 0 {
            edge_budget
        } else {
            interior_budget
        };
        (span.start(), span.start() + budget)
    };

    // Round inward. A complete regex span already lies on character boundaries.
    let start = line.ceil_char_boundary(start);
    let end = line.floor_char_boundary(end);
    let mut preview = String::with_capacity(LINE_PREVIEW_MAX_BYTES);
    if start > 0 {
        preview.push_str(PREVIEW_OMISSION);
    }
    preview.push_str(&line[start..end]);
    if end < line.len() {
        preview.push_str(PREVIEW_OMISSION);
    }
    preview
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::tantivy_engine::TantivySearchEngine;
    use crate::search::trigram::extract_trigrams;
    use tantivy::schema::TantivyDocument;
    use tempfile::TempDir;

    fn make_engine(dir: &TempDir) -> TantivySearchEngine {
        TantivySearchEngine::open_or_create_for_write(dir.path()).expect("open_or_create")
    }

    fn index_doc(engine: &TantivySearchEngine, path: &str, content: &str) {
        index_doc_copies(engine, path, content, 1);
    }

    fn index_doc_copies(engine: &TantivySearchEngine, path: &str, content: &str, copies: usize) {
        let schema = engine.schema();
        let path_field = schema.get_field("path").expect("path field");
        let content_field = schema.get_field("content").expect("content field");
        let line_count_field = schema.get_field("line_count").expect("line_count field");
        let trigrams_field = schema.get_field("trigrams").expect("trigrams field");

        let tgrams_str = extract_trigrams(content)
            .into_iter()
            .collect::<Vec<_>>()
            .join(" ");

        let mut writer = engine.get_writer(15_000_000).expect("writer");
        let mut doc = TantivyDocument::default();
        doc.add_text(path_field, path);
        doc.add_text(content_field, content);
        doc.add_u64(line_count_field, 1);
        doc.add_text(trigrams_field, &tgrams_str);
        for _ in 0..copies {
            writer.add_document(doc.clone()).expect("add_document");
        }
        writer.commit().expect("commit");
        engine.reload_reader().expect("reload_reader");
    }

    #[test]
    fn identifier_all_paths_fallback_finds_indexed_file() {
        let dir = TempDir::new().expect("tempdir");
        let engine = make_engine(&dir);
        // Write a real file under root so RegexFilter can read it.
        let root = dir.path().join("repo");
        std::fs::create_dir_all(root.join("src")).expect("mkdir");
        let file_rel = "src/ident.rs";
        let body = "fn verify_step_key() { /* unique_id_xyz */ }";
        std::fs::write(root.join(file_rel), body).expect("write");
        index_doc(&engine, file_rel, body);

        let filter = RegexFilter::new(&engine);
        let root_utf8 = camino::Utf8Path::from_path(&root).expect("utf8 root");
        let escaped = regex::escape("verify_step_key");
        let result = filter
            .search_with(root_utf8, &escaped, 10, RegexCandidateSource::AllPaths)
            .expect("search_with AllPaths");
        assert!(
            !result.matches.is_empty(),
            "AllPaths identifier literal must find indexed file"
        );
        assert_eq!(result.matches[0].path, file_rel);
        assert!(!result.candidates_truncated);
    }

    #[test]
    fn regex_filter_auto_finds_trait_impact_provider() {
        let dir = TempDir::new().expect("tempdir");
        let engine = make_engine(&dir);
        let root = dir.path().join("repo");
        std::fs::create_dir_all(root.join("src")).expect("mkdir");
        let file_rel = "src/impact.rs";
        let body = "pub trait ImpactProvider {";
        std::fs::write(root.join(file_rel), body).expect("write");
        index_doc(&engine, file_rel, body);

        let filter = RegexFilter::new(&engine);
        let root_utf8 = camino::Utf8Path::from_path(&root).expect("utf8 root");
        let matches = filter
            .search(root_utf8, "trait ImpactProvider", 10)
            .expect("auto search");
        assert!(
            matches.iter().any(|m| m.path == file_rel),
            "AND of non-space trigrams must open the trait file: {matches:?}"
        );
    }

    #[test]
    fn regex_filter_auto_all_paths_when_every_trigram_has_ascii_space() {
        let dir = TempDir::new().expect("tempdir");
        let engine = make_engine(&dir);
        let root = dir.path().join("repo");
        std::fs::create_dir_all(&root).expect("mkdir");
        let file_rel = "src_let.rs";
        let body = "let a = b;";
        std::fs::write(root.join(file_rel), body).expect("write");
        index_doc(&engine, file_rel, body);

        let filter = RegexFilter::new(&engine);
        let root_utf8 = camino::Utf8Path::from_path(&root).expect("utf8 root");
        let matches = filter.search(root_utf8, "a = b", 10).expect("auto search");
        assert!(
            matches.iter().any(|m| m.path == file_rel),
            "empty queryable trigrams must use AllPaths: {matches:?}"
        );
    }

    #[test]
    fn regex_filter_finds_long_lines_preserving_scope_coordinates_and_limit() {
        let dir = TempDir::new().expect("tempdir");
        let engine = make_engine(&dir);
        let root = Utf8Path::from_path(dir.path()).expect("utf8 root");
        let indexed = format!(
            "needle{}needle\r\n{}needle{}\nno match\r\n  needle  \n{}needle",
            "a".repeat(1_500),
            "b".repeat(997),
            "c".repeat(1_500),
            "d".repeat(1_500)
        );
        std::fs::write(root.join("indexed.txt"), &indexed).expect("write indexed");
        index_doc(&engine, "indexed.txt", &indexed);
        index_doc(&engine, "indexed.txt", &indexed);
        std::fs::write(root.join("stale.txt"), &indexed).expect("write stale");
        index_doc(&engine, "stale.txt", "unrelated indexed content");
        std::fs::write(root.join("unindexed.txt"), &indexed).expect("write unindexed");
        let filter = RegexFilter::new(&engine);

        for (source, expected_paths) in [
            (RegexCandidateSource::Auto, vec!["indexed.txt"]),
            (
                RegexCandidateSource::AllPaths,
                vec!["indexed.txt", "stale.txt"],
            ),
        ] {
            let mut result = filter
                .search_with(root, "needle", 100, source)
                .expect("search long lines");
            assert!(!result.candidates_truncated);
            result.matches.sort_by(|left, right| {
                (&left.path, left.line_number).cmp(&(&right.path, right.line_number))
            });
            let (hit_groups, remainder) = result.matches.as_chunks::<4>();
            assert!(remainder.is_empty());
            assert_eq!(hit_groups.len(), expected_paths.len());
            for (hits, path) in hit_groups.iter().zip(expected_paths) {
                assert!(hits.iter().all(|hit| hit.path == path));
                assert_eq!(
                    hits.iter().map(|hit| hit.line_number).collect::<Vec<_>>(),
                    [1, 2, 4, 5]
                );
                assert!(hits.iter().all(|hit| hit.content.len() <= 1000));
                assert!(hits[0].content.starts_with("needle"));
                assert!(hits[0].content.ends_with('…'));
                assert_eq!(hits[0].content.matches("needle").count(), 1);
                assert!(hits[1].content.starts_with('…') && hits[1].content.ends_with('…'));
                assert!(hits[1].content.contains("bneedlec"));
                assert_eq!(hits[2].content, "needle");
                assert!(hits[3].content.starts_with('…'));
                assert!(hits[3].content.ends_with("needle"));
            }
        }

        let limited = filter.search(root, "needle", 1).expect("limited search");
        assert_eq!(limited.len(), 1);
        assert_eq!(limited[0].line_number, 1);
        assert!(
            filter
                .search(root, "^missing$", 10)
                .expect("no match")
                .is_empty()
        );
    }

    #[test]
    fn regex_filter_keeps_whitespace_in_long_matches_and_trims_short_lines() {
        let dir = TempDir::new().expect("tempdir");
        let engine = make_engine(&dir);
        let root = Utf8Path::from_path(dir.path()).expect("utf8 root");
        let short = format!(" \tneedle{}", "x".repeat(992));
        let long = format!("{short}x");
        assert_eq!((short.len(), long.len()), (1000, 1001));
        let body = format!("{short}\n{long}");
        std::fs::write(root.join("whitespace.txt"), &body).expect("write fixture");
        index_doc(&engine, "whitespace.txt", &body);

        let matches = RegexFilter::new(&engine)
            .search(root, r"^[ \t]+needle", 10)
            .expect("search whitespace");
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].content, short.trim());
        assert_eq!(matches[1].content.len(), 1000);
        assert!(matches[1].content.starts_with(" \tneedle"));
        assert!(matches[1].content.ends_with('…'));
    }

    #[test]
    fn regex_filter_centers_on_the_first_zero_width_match() {
        let dir = TempDir::new().expect("tempdir");
        let engine = make_engine(&dir);
        let root = Utf8Path::from_path(dir.path()).expect("utf8 root");
        let body = format!("{}needle{}", " ".repeat(1_300), " ".repeat(1_300));
        std::fs::write(root.join("anchors.txt"), &body).expect("write fixture");
        index_doc(&engine, "anchors.txt", &body);
        let filter = RegexFilter::new(&engine);

        for (pattern, expected) in [
            ("^", format!("{}…", " ".repeat(997))),
            ("$", format!("…{}", " ".repeat(997))),
            (
                r"\b",
                format!("…{}needle{}…", " ".repeat(497), " ".repeat(491)),
            ),
            ("^|needle", format!("{}…", " ".repeat(997))),
        ] {
            let result = filter
                .search_with(root, pattern, 10, RegexCandidateSource::AllPaths)
                .expect("search anchor");
            assert_eq!(result.matches.len(), 1, "{pattern}");
            assert_eq!(result.matches[0].content, expected, "{pattern}");
        }
    }

    #[test]
    fn regex_filter_respects_marker_budget_and_utf8_boundaries() {
        let dir = TempDir::new().expect("tempdir");
        let engine = make_engine(&dir);
        let root = Utf8Path::from_path(dir.path()).expect("utf8 root");
        let marker_limited = format!(
            "{}{}z{}",
            "x".repeat(1_200),
            "q".repeat(994),
            "y".repeat(1_200)
        );
        let near_edge = format!("x{}z{}", "q".repeat(994), "y".repeat(1_200));
        let unicode = format!("{}token{}", "🙂".repeat(500), "é".repeat(500));
        let body = format!("{marker_limited}\n{near_edge}\n{unicode}");
        std::fs::write(root.join("markers.txt"), &body).expect("write fixture");
        index_doc(&engine, "markers.txt", &body);
        let filter = RegexFilter::new(&engine);

        let matches = filter
            .search(root, "q{994}z", 10)
            .expect("search long spans");
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].content, format!("…{}…", "q".repeat(994)));
        assert_eq!(matches[1].content, format!("x{}zy…", "q".repeat(994)));

        let matches = filter.search(root, "token", 10).expect("search unicode");
        assert_eq!(matches.len(), 1);
        assert_eq!(
            matches[0].content,
            format!("…{}token{}…", "🙂".repeat(123), "é".repeat(247))
        );
        assert!(matches[0].content.len() <= 1000);
    }

    #[test]
    fn regex_filter_bounds_preview_for_multi_megabyte_logical_line() {
        let dir = TempDir::new().expect("tempdir");
        let engine = make_engine(&dir);
        let root = Utf8Path::from_path(dir.path()).expect("utf8 root");
        let body = format!("{} needle", "x".repeat(2 * 1024 * 1024));
        std::fs::write(root.join("huge.txt"), &body).expect("write fixture");
        index_doc(&engine, "huge.txt", "needle");

        let matches = RegexFilter::new(&engine)
            .search(root, "needle$", 10)
            .expect("search multi-megabyte line");
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].path, "huge.txt");
        assert_eq!(matches[0].line_number, 1);
        assert_eq!(matches[0].content, format!("…{} needle", "x".repeat(990)));
    }

    #[test]
    fn regex_filter_signals_candidate_cap_with_or_without_matches() {
        let dir = TempDir::new().expect("tempdir");
        let engine = make_engine(&dir);
        let root = Utf8Path::from_path(dir.path()).expect("utf8 root");
        let body = format!("{} needle", "x".repeat(1_200));
        std::fs::write(root.join("candidate.txt"), &body).expect("write fixture");
        // Saturate the candidate list without creating thousands of files to scan.
        index_doc_copies(&engine, "candidate.txt", "needle", REGEX_CANDIDATE_CAP);
        let filter = RegexFilter::new(&engine);

        for (pattern, expected_hits) in [("needle$", 1), ("^missing$", 0)] {
            let result = filter
                .search_with(root, pattern, 10, RegexCandidateSource::AllPaths)
                .expect("search capped candidates");
            assert!(result.candidates_truncated, "{pattern}");
            assert_eq!(result.matches.len(), expected_hits, "{pattern}");
        }
    }

    #[test]
    fn definition_witness_later_body_beats_signature_and_test_local() {
        assert_eq!(WITNESS_FILE_CAP, 256);
        assert_eq!(REGEX_CANDIDATE_CAP, 5000);
        let dir = TempDir::new().expect("tempdir");
        let engine = make_engine(&dir);
        let root = dir.path().join("repo");
        let files = [
            ("Readme.md", "function widget_open() {\n    return 1;\n}\n"),
            ("types/early.d.ts", "widget_open(source: Widget): void;\n"),
            (
                "tests/early.test.js",
                "test(\"opens\", () => {\n    widget_open(source) {\n        return 1;\n    }\n});\n",
            ),
            (
                "pkg/later.js",
                "widget_open(source) {\n    return source;\n}\n",
            ),
        ];
        for (path, body) in files {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
            std::fs::write(&full, body).expect("write");
            index_doc(&engine, path, body);
        }
        let filter = RegexFilter::new(&engine);
        let root_utf8 = camino::Utf8Path::from_path(&root).expect("utf8 root");
        let witness = filter
            .definition_witness(root_utf8, "widget_open")
            .expect("witness walk")
            .expect("a body exists");
        assert_eq!(witness.path, "pkg/later.js");
        assert!(witness.has_body);
        assert!(!witness.test_local);
    }
}
