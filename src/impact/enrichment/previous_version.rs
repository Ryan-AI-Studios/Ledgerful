//! Read the previous version of each changed file once, for every provider that
//! compares with it. Uses `gix` only (0088 §2.3).

use crate::git::blob::read_blob_at;
use crate::impact::packet::{
    AnalysisStatus, ChangedFile, FileBasis, ImpactPacket, PreviousContent, SymbolChange,
    SymbolComparison, primary_changes, symbol_id, symbol_match_key,
};
use crate::index::languages;
use crate::index::symbols::Symbol;
use crate::util::fs::{decode_bytes_with_encoding, read_to_string_with_encoding};
use std::collections::{BTreeMap, HashSet};
use std::ops::Range;
use std::path::Path;

/// Fill `packet.change_basis.files`. Does nothing when already filled.
pub(crate) fn load(project_root: &Path, packet: &mut ImpactPacket) {
    if packet.change_basis.files.is_some() {
        return;
    }

    let repo = crate::git::repo::open_repo(project_root).ok();
    let base = packet.change_basis.base_commit.as_deref();
    // A range run without its base must not fall back to HEAD, which already
    // holds the change.
    let base_missing =
        base.is_none() && matches!(packet.analysis_mode.as_str(), "base_ref" | "range");
    // Prospective paths have no edit to compare.
    let comparable = packet.analysis_mode != "prospective";

    let mut files = BTreeMap::new();
    for change in primary_changes(&packet.changes) {
        // For renames, the previous content lives at old_path.
        let old_path = change.old_path.as_deref().unwrap_or(change.path.as_path());
        let previous = if change.status == "Added" {
            PreviousContent::Absent
        } else if base_missing {
            PreviousContent::Unknown
        } else {
            repo.as_ref()
                .and_then(|repo| read_blob_at(repo, base, old_path))
                .and_then(|bytes| decode_bytes_with_encoding(&bytes).ok())
                .map_or(PreviousContent::Unknown, PreviousContent::Text)
        };

        let mut previous_symbols = None;
        let mut comparison = SymbolComparison::default();
        let unreadable_now = matches!(
            change.analysis_status.symbols,
            AnalysisStatus::ReadFailed | AnalysisStatus::ExtractionFailed
        );
        // A new file is compared with an empty one.
        let previous_text = match &previous {
            PreviousContent::Text(text) => Some(text.as_str()),
            PreviousContent::Absent => Some(""),
            PreviousContent::Unknown => None,
        };
        if let Some(text) = previous_text
            && (change.symbols.is_some() || unreadable_now)
        {
            let parsed = languages::parse_symbols(old_path, text).ok().flatten();
            if comparable && let Some(symbols) = &parsed {
                comparison = match &change.symbols {
                    Some(current) => compare_with_worktree(
                        project_root,
                        change,
                        old_path,
                        text,
                        symbols,
                        current,
                    ),
                    None => nothing_to_compare(symbols),
                };
            }
            if matches!(previous, PreviousContent::Text(_)) {
                previous_symbols = parsed;
            }
        }

        files.insert(
            change.path.clone(),
            FileBasis {
                previous,
                previous_symbols,
                comparison,
            },
        );
    }

    packet.change_basis.files = Some(files);
}

/// The current file gave no symbols: what it had may or may not still be there.
fn nothing_to_compare(previous: &[Symbol]) -> SymbolComparison {
    SymbolComparison {
        missing: previous.iter().filter(|s| is_surface(s)).cloned().collect(),
        ..SymbolComparison::default()
    }
}

/// Symbols that get a reason of their own, also when they are removed.
fn is_surface(sym: &Symbol) -> bool {
    sym.is_public || sym.entrypoint_kind.is_some()
}

fn compare_with_worktree(
    project_root: &Path,
    change: &ChangedFile,
    old_path: &Path,
    previous_text: &str,
    previous: &[Symbol],
    current: &[Symbol],
) -> SymbolComparison {
    // Same read as `analyze_file`, so the byte offsets fit.
    let Ok(current_text) = read_to_string_with_encoding(&project_root.join(&change.path)) else {
        return nothing_to_compare(previous);
    };
    let (Some(before), Some(after)) = (
        languages::syntax_facts(old_path, previous_text),
        languages::syntax_facts(&change.path, &current_text),
    ) else {
        return nothing_to_compare(previous);
    };

    let python = change.path.extension().is_some_and(|e| e == "py");
    let old = Version::new(previous_text, previous, &before.comments, python);
    let new = Version::new(&current_text, current, &after.comments, python);
    let renamed = old_path != change.path.as_path();
    let mut result = compare_symbols(&old, &new, renamed);
    result.outside_changed = old.outside() != new.outside();

    // A broken current file cuts symbols short or hides them.
    if after.has_errors {
        result
            .symbol_changes
            .retain(|_, c| *c == SymbolChange::Unchanged);
    }
    // A symbol can be missing from a previous version only because the grammar
    // could not read it, so neither "added" nor "removed" is proven then.
    if before.has_errors {
        result
            .symbol_changes
            .retain(|_, c| *c != SymbolChange::Added);
    }
    result.removal_proven = !after.has_errors && !before.has_errors;
    result
}

/// One side of the comparison.
struct Version<'a> {
    /// The source with comments blanked out, so that offsets still fit.
    code: String,
    symbols: &'a [Symbol],
    /// The bytes each symbol is compared by. What no span holds is compared by
    /// [`Version::outside`], so no code is left out of both.
    spans: Vec<Option<Range<usize>>>,
    python: bool,
}

impl<'a> Version<'a> {
    fn new(original: &str, symbols: &'a [Symbol], comments: &[Range<usize>], python: bool) -> Self {
        let code = blank_out(original, comments);
        let spans = consumed_spans(original, &code, symbols, python);
        Self {
            code,
            symbols,
            spans,
            python,
        }
    }

    fn fingerprint(&self, index: usize) -> Option<Fingerprint> {
        let span = self.spans.get(index)?.clone()?;
        let sym = self.symbols.get(index)?;
        Some(Fingerprint {
            // Also drops the CR of a CRLF work tree.
            text: self
                .code
                .get(span)?
                .lines()
                .map(str::trim_end)
                .filter(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
                .trim_start()
                .to_string(),
            is_public: sym.is_public,
            metadata: sym
                .metadata
                .iter()
                .map(|(k, v)| (k.clone(), v.replace('\r', "")))
                .collect(),
        })
    }

    /// The sorted lines that no symbol span holds, so that moved code compares
    /// as equal.
    fn outside(&self) -> Vec<&str> {
        let mut spans: Vec<&Range<usize>> = self.spans.iter().flatten().collect();
        spans.sort_by_key(|span| span.start);

        let mut gaps: Vec<&str> = Vec::new();
        let mut at = 0;
        for span in spans {
            if span.start > at {
                gaps.extend(self.code.get(at..span.start));
            }
            at = at.max(span.end);
        }
        gaps.extend(self.code.get(at..));

        let mut lines: Vec<&str> = gaps
            .into_iter()
            .flat_map(str::lines)
            // Indentation is code in Python.
            .map(|line| {
                if self.python {
                    line.trim_end()
                } else {
                    line.trim()
                }
            })
            // A lone terminator stays behind when the value before it is a symbol.
            .filter(|line| {
                !line
                    .chars()
                    .all(|c| c.is_whitespace() || c == ';' || c == ',')
            })
            .collect();
        lines.sort_unstable();
        lines
    }
}

fn blank_out(content: &str, ranges: &[Range<usize>]) -> String {
    let mut bytes = content.as_bytes().to_vec();
    for range in ranges {
        if let Some(part) = bytes.get_mut(range.clone()) {
            for byte in part.iter_mut().filter(|b| **b != b'\n') {
                *byte = b' ';
            }
        }
    }
    // Whole characters were replaced, so this stays valid UTF-8.
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The range of each symbol, widened by its leading text.
fn consumed_spans(
    original: &str,
    code: &str,
    symbols: &[Symbol],
    python: bool,
) -> Vec<Option<Range<usize>>> {
    let ranges: Vec<Option<Range<usize>>> = symbols
        .iter()
        .map(|sym| {
            let start = usize::try_from(sym.byte_start?).ok()?;
            let end = usize::try_from(sym.byte_end?).ok()?;
            code.get(start..end)?;
            Some(start..end)
        })
        .collect();
    ranges
        .iter()
        .map(|range| {
            let range = range.as_ref()?;
            Some(leading_start(original, code, range, &ranges, python)..range.end)
        })
        .collect()
}

/// Where the leading text of a symbol begins: the rest of its first line
/// (`export default `, `export const X = `) and the lines directly above
/// (decorators, attributes, `template <..>`), up to a blank line or a line that
/// ends a statement or opens or closes a block.
fn leading_start(
    original: &str,
    code: &str,
    own: &Range<usize>,
    all: &[Option<Range<usize>>],
    python: bool,
) -> usize {
    let line_start = code
        .get(..own.start)
        .and_then(|head| head.rfind('\n'))
        .map_or(0, |at| at + 1);
    // The text before a nested symbol on its line belongs to the outer one.
    if all
        .iter()
        .flatten()
        .any(|o| o.start < own.start && o.end >= own.end && o.start >= line_start)
    {
        return own.start;
    }
    // Never reach into a symbol that ends before this one.
    let floor = all
        .iter()
        .flatten()
        .filter(|o| o.end <= own.start)
        .map(|o| o.end)
        .max()
        .unwrap_or(0);
    if floor > line_start {
        return floor;
    }

    let mut start = line_start;
    let mut at = line_start;
    while at > floor {
        let begin = code
            .get(..at.saturating_sub(1))
            .and_then(|head| head.rfind('\n'))
            .map_or(0, |found| found + 1);
        if begin < floor {
            break;
        }
        let (Some(raw), Some(line)) = (original.get(begin..at), code.get(begin..at)) else {
            break;
        };
        let line = line.trim();
        if raw.trim().is_empty()
            || line.ends_with([';', '{', '}'])
            || (python && line.ends_with(':'))
        {
            break;
        }
        at = begin;
        // A comment line is blank here and does not widen the span by itself.
        if !line.is_empty() {
            start = begin;
        }
    }
    start
}

#[derive(PartialEq, Eq)]
struct Fingerprint {
    text: String,
    is_public: bool,
    metadata: Vec<(String, String)>,
}

/// Match by key. A current symbol equal to a not yet used previous one is
/// unchanged; previous ones beyond the current count are missing. A change
/// entry is left out when the texts cannot be compared.
fn compare_symbols(old: &Version, new: &Version, renamed: bool) -> SymbolComparison {
    let mut unused: BTreeMap<String, Vec<(Option<Fingerprint>, &Symbol)>> = BTreeMap::new();
    for (index, sym) in old.symbols.iter().enumerate() {
        unused
            .entry(symbol_match_key(sym))
            .or_default()
            .push((old.fingerprint(index), sym));
    }
    let known: HashSet<String> = unused.keys().cloned().collect();

    let mut result = SymbolComparison::default();
    let mut added = Vec::new();
    let mut edited = Vec::new();
    // Equal texts are paired first, so that an edited twin cannot take them.
    for (index, sym) in new.symbols.iter().enumerate() {
        let key = symbol_match_key(sym);
        let mine = new.fingerprint(index);
        if !known.contains(&key) {
            added.push((sym, mine));
            continue;
        }
        let equal = unused.get_mut(&key).and_then(|candidates| {
            let at = candidates
                .iter()
                .position(|(theirs, _)| mine.is_some() && *theirs == mine)?;
            Some(candidates.swap_remove(at))
        });
        if equal.is_some() {
            result
                .symbol_changes
                .insert(symbol_id(sym), SymbolChange::Unchanged);
        } else {
            edited.push((sym, key, mine));
        }
    }

    for (sym, key, mine) in edited {
        if !is_surface(sym) {
            result.private_changed = true;
        }
        let Some(candidates) = unused.get_mut(&key) else {
            continue;
        };
        let comparable = mine.is_some() && candidates.iter().all(|(theirs, _)| theirs.is_some());
        if comparable {
            result
                .symbol_changes
                .insert(symbol_id(sym), SymbolChange::Modified);
        }
        // The previous symbol this one replaces; a public one for a private
        // one means that callers lost access.
        let public_at = candidates.iter().position(|(_, old)| old.is_public);
        let at = public_at.unwrap_or(0);
        if at < candidates.len() {
            candidates.swap_remove(at);
            if !sym.is_public && public_at.is_some() {
                result.narrowed.insert(symbol_id(sym));
            }
        }
    }

    for (sym, mine) in added {
        // A renamed file changes the key of names built from the path, such as
        // an anonymous default export.
        let same = renamed
            && mine.is_some()
            && unused.values_mut().any(|candidates| {
                let at = candidates.iter().position(|(theirs, old)| {
                    old.kind == sym.kind && old.name == sym.name && *theirs == mine
                });
                at.map(|at| candidates.swap_remove(at)).is_some()
            });
        let change = if same {
            SymbolChange::Unchanged
        } else {
            if !is_surface(sym) {
                result.private_changed = true;
            }
            SymbolChange::Added
        };
        result.symbol_changes.insert(symbol_id(sym), change);
    }

    // What is left over has no counterpart.
    result.private_changed |= unused.values().flatten().any(|(_, old)| !is_surface(old));
    result.missing = old
        .symbols
        .iter()
        .filter(|sym| {
            is_surface(sym)
                && unused
                    .get(&symbol_match_key(sym))
                    .is_some_and(|left| left.iter().any(|(_, old)| std::ptr::eq(*old, *sym)))
        })
        .cloned()
        .collect();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::model::Config;
    use crate::impact::analysis::ImpactProvider;
    use crate::impact::analysis::semantic::SemanticImpactProvider;
    use crate::impact::enrichment::signature_delta::SignatureDeltaProvider;
    use crate::impact::enrichment::{EnrichmentContext, EnrichmentProvider};
    use crate::impact::packet::RiskImpact;
    use crate::policy::rules::Rules;
    use crate::state::storage::StorageManager;
    use std::collections::HashMap;
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;
    use tempfile::{TempDir, tempdir};

    const BASE: &str = "pub fn alpha() -> u32 {\n    1\n}\n\npub fn beta() -> u32 {\n    2\n}\n\npub fn gamma() -> u32 {\n    3\n}\n\nfn helper() -> u32 {\n    4\n}\n";

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .expect("git command");
        assert!(output.status.success(), "git {args:?} failed");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn repo_with(content: &str) -> TempDir {
        let dir = tempdir().unwrap();
        git(dir.path(), &["init", "-b", "main"]);
        git(dir.path(), &["config", "core.autocrlf", "false"]);
        fs::write(dir.path().join("lib.rs"), content).unwrap();
        git(dir.path(), &["add", "lib.rs"]);
        git(dir.path(), &["commit", "-m", "base", "--no-gpg-sign"]);
        dir
    }

    fn packet_for(dir: &Path, path: &str, status: &str, old_path: Option<&str>) -> ImpactPacket {
        let content = fs::read_to_string(dir.join(path)).unwrap();
        ImpactPacket {
            changes: vec![ChangedFile {
                path: PathBuf::from(path),
                status: status.to_string(),
                old_path: old_path.map(PathBuf::from),
                symbols: languages::parse_symbols(Path::new(path), &content).unwrap(),
                ..ChangedFile::default()
            }],
            ..ImpactPacket::default()
        }
    }

    fn score(packet: &ImpactPacket) -> RiskImpact {
        SemanticImpactProvider
            .analyze(packet, &Rules::default(), &Config::default())
            .unwrap()
    }

    fn loaded(dir: &Path, path: &str, status: &str, old_path: Option<&str>) -> ImpactPacket {
        let mut packet = packet_for(dir, path, status, old_path);
        load(dir, &mut packet);
        packet
    }

    #[test]
    fn a_file_without_public_symbols_does_not_count_more_than_before() {
        let base = "use std::fmt;\n\nfn checks() {\n    1;\n}\n";
        let edited = base.replace("fmt", "io").replace("1;", "2;");

        let dir = repo_with(base);
        fs::write(dir.path().join("lib.rs"), base.replace("1;", "2;")).unwrap();
        let private = score(&loaded(dir.path(), "lib.rs", "Modified", None));
        assert_eq!((private.weight, private.reasons), (0, Vec::new()));
        fs::write(dir.path().join("lib.rs"), &edited).unwrap();
        let outside = score(&loaded(dir.path(), "lib.rs", "Modified", None));
        assert_eq!(
            outside.reasons,
            vec!["Code outside known symbols changed: lib.rs"]
        );

        // The same edit in a test file.
        fs::create_dir(dir.path().join("tests")).unwrap();
        fs::write(dir.path().join("tests").join("t.rs"), &edited).unwrap();
        let test_file = score(&loaded(dir.path(), "tests/t.rs", "Renamed", Some("lib.rs")));
        assert_eq!((test_file.weight, test_file.reasons), (0, Vec::new()));
    }

    #[test]
    fn private_edit_leaves_public_symbols_alone() {
        let dir = repo_with(BASE);
        fs::write(dir.path().join("lib.rs"), BASE.replace("    4", "    40")).unwrap();
        let impact = score(&loaded(dir.path(), "lib.rs", "Modified", None));
        assert_eq!(impact.reasons, vec!["Private code changed: lib.rs"]);
        assert_eq!(impact.weight, 30);
    }

    #[test]
    fn moved_and_crlf_functions_are_unchanged() {
        let dir = repo_with(BASE);
        let alpha = "pub fn alpha() -> u32 {\n    1\n}\n\n";
        let moved = format!("{}\n{alpha}", BASE.replace(alpha, ""));
        fs::write(dir.path().join("lib.rs"), moved.replace('\n', "\r\n")).unwrap();
        let impact = score(&loaded(dir.path(), "lib.rs", "Modified", None));
        assert!(impact.reasons.is_empty(), "{:?}", impact.reasons);
    }

    #[test]
    fn renamed_file_names_only_the_edited_function() {
        let dir = repo_with(BASE);
        fs::remove_file(dir.path().join("lib.rs")).unwrap();
        fs::write(dir.path().join("new.rs"), BASE.replace("    2", "    20")).unwrap();
        let impact = score(&loaded(dir.path(), "new.rs", "Renamed", Some("lib.rs")));
        assert_eq!(impact.reasons, vec!["Public symbol modified: beta"]);
        assert_eq!(impact.weight, 30);
    }

    #[test]
    fn new_function_is_added() {
        let dir = repo_with(BASE);
        fs::write(
            dir.path().join("lib.rs"),
            format!("{BASE}\npub fn delta() {{}}\n"),
        )
        .unwrap();
        let impact = score(&loaded(dir.path(), "lib.rs", "Modified", None));
        assert_eq!(impact.reasons, vec!["Public symbol added: delta"]);
    }

    #[test]
    fn changed_attribute_is_a_change() {
        let base = "#[must_use]\npub fn alpha() -> u32 {\n    1\n}\n";
        let dir = repo_with(base);
        fs::write(
            dir.path().join("lib.rs"),
            base.replace("#[must_use]", "#[inline]"),
        )
        .unwrap();
        let impact = score(&loaded(dir.path(), "lib.rs", "Modified", None));
        assert_eq!(impact.reasons, vec!["Public symbol modified: alpha"]);
    }

    #[test]
    fn same_name_symbols_compare_as_a_multiset() {
        let base = "#[cfg(unix)]\npub fn run() -> u32 {\n    1\n}\n#[cfg(windows)]\npub fn run() -> u32 {\n    2\n}\n";
        let dir = repo_with(base);
        fs::write(dir.path().join("lib.rs"), base.replace("    2", "    20")).unwrap();
        let impact = score(&loaded(dir.path(), "lib.rs", "Modified", None));
        assert_eq!(impact.reasons, vec!["Public symbol modified: run"]);
    }

    #[test]
    fn unparseable_previous_version_claims_no_change() {
        let dir = repo_with("}}} ((( not rust\n");
        fs::write(dir.path().join("lib.rs"), "pub fn alpha() {}\n").unwrap();
        let impact = score(&loaded(dir.path(), "lib.rs", "Modified", None));
        assert!(
            impact
                .reasons
                .contains(&"Public symbol in a changed file: alpha".to_string()),
            "{:?}",
            impact.reasons
        );
        assert!(!impact.reasons.iter().any(|r| r.contains("added")));
    }

    /// Reasons after `file` changes from `before` to `after`.
    fn edit(file: &str, before: &str, after: &str) -> Vec<String> {
        let dir = tempdir().unwrap();
        git(dir.path(), &["init", "-b", "main"]);
        git(dir.path(), &["config", "core.autocrlf", "false"]);
        fs::write(dir.path().join(file), before).unwrap();
        git(dir.path(), &["add", file]);
        git(dir.path(), &["commit", "-m", "base", "--no-gpg-sign"]);
        fs::write(dir.path().join(file), after).unwrap();
        score(&loaded(dir.path(), file, "Modified", None)).reasons
    }

    #[test]
    fn edited_constant_beside_functions_is_reported() {
        let before = "pub const MAX_RETRIES: u32 = 3;\n\npub fn a() {}\n\npub fn b() {}\n";
        assert_eq!(
            edit("lib.rs", before, &before.replace("= 3", "= 30")),
            vec!["Code outside known symbols changed: lib.rs"]
        );
    }

    #[test]
    fn edited_macro_is_reported() {
        let before = "#[macro_export]\nmacro_rules! one {\n    () => {\n        1\n    };\n}\n\npub fn a() {}\n";
        assert_eq!(
            edit("lib.rs", before, &before.replace("        1", "        2")),
            vec!["Code outside known symbols changed: lib.rs"]
        );
    }

    #[test]
    fn file_of_constants_only_is_reported() {
        assert_eq!(
            edit(
                "config.ts",
                "export const X = 5;\n",
                "export const X = 50;\n"
            ),
            vec!["Code outside known symbols changed: config.ts"]
        );
    }

    #[test]
    fn decorator_above_exported_class_belongs_to_it() {
        let before = "@Controller('users')\nexport class UsersController {\n  list() {\n    return 1;\n  }\n}\n";
        assert_eq!(
            edit("users.ts", before, &before.replace("'users'", "'people'")),
            vec!["Public symbol modified: UsersController"]
        );
    }

    #[test]
    fn multi_line_decorator_belongs_to_its_function() {
        let before = "@router.get(\n    \"/users\",\n    response_model=A,\n)\ndef list_users():\n    return 1\n";
        assert_eq!(
            edit("routes.py", before, &before.replace("/users", "/people")),
            vec!["Public symbol modified: list_users"]
        );
    }

    #[test]
    fn default_export_keyword_is_a_change() {
        assert_eq!(
            edit(
                "lib.ts",
                "export function foo() {}\n",
                "export default function foo() {}\n"
            ),
            vec!["Public symbol modified: foo"]
        );
    }

    #[test]
    fn template_parameter_is_a_change() {
        let before = "template <typename T>\nint size_of() {\n    return 1;\n}\n";
        assert_eq!(
            edit(
                "lib.cpp",
                before,
                &before.replace("typename T>", "typename T, int N>")
            ),
            vec!["Public symbol modified: size_of"]
        );
    }

    #[test]
    fn comment_edits_and_moved_constants_give_nothing() {
        let commented = BASE.replace("    2", "    // why\n    2 // two");
        assert!(edit("lib.rs", BASE, &commented).is_empty());
        assert!(
            edit(
                "lib.rs",
                "const LIMIT: u32 = 1;\n\npub fn a() {}\n",
                "pub fn a() {}\n\nconst LIMIT: u32 = 1;\n"
            )
            .is_empty()
        );
    }

    #[test]
    fn edited_import_gives_the_file_reason() {
        let before = "use std::fs;\n\npub fn a() {}\n";
        assert_eq!(
            edit("lib.rs", before, &before.replace("std::fs", "std::io")),
            vec!["Code outside known symbols changed: lib.rs"]
        );
    }

    #[test]
    fn rename_with_unstaged_edit_is_read_through_the_rename_in_any_order() {
        let dir = repo_with(BASE);
        fs::remove_file(dir.path().join("lib.rs")).unwrap();
        fs::write(dir.path().join("new.rs"), BASE.replace("    2", "    20")).unwrap();
        for reversed in [false, true] {
            let mut packet = packet_for(dir.path(), "new.rs", "Renamed", Some("lib.rs"));
            let mut unstaged = packet_for(dir.path(), "new.rs", "Modified", None);
            packet.changes.append(&mut unstaged.changes);
            if reversed {
                packet.changes.reverse();
            }
            load(dir.path(), &mut packet);
            assert_eq!(score(&packet).reasons, vec!["Public symbol modified: beta"]);
        }
    }

    #[test]
    fn pure_rename_of_an_anonymous_default_export_gives_nothing() {
        let dir = tempdir().unwrap();
        git(dir.path(), &["init", "-b", "main"]);
        git(dir.path(), &["config", "core.autocrlf", "false"]);
        fs::write(dir.path().join("a.ts"), "export default () => 1;\n").unwrap();
        git(dir.path(), &["add", "a.ts"]);
        git(dir.path(), &["commit", "-m", "base", "--no-gpg-sign"]);
        git(dir.path(), &["mv", "a.ts", "b.ts"]);
        let impact = score(&loaded(dir.path(), "b.ts", "Renamed", Some("a.ts")));
        assert!(impact.reasons.is_empty(), "{:?}", impact.reasons);
    }

    #[test]
    fn committed_change_is_compared_with_its_base() {
        let dir = repo_with(BASE);
        let base = git(dir.path(), &["rev-parse", "HEAD"]);
        fs::write(
            dir.path().join("lib.rs"),
            BASE.replace("pub fn beta() -> u32", "pub fn beta() -> u64"),
        )
        .unwrap();
        git(dir.path(), &["commit", "-am", "change", "--no-gpg-sign"]);

        let repo = crate::git::repo::open_repo(dir.path()).unwrap();
        let merge_base = crate::git::repo::merge_base_with_head(&repo, "HEAD~1");
        assert_eq!(merge_base.as_deref(), Some(base.as_str()));

        let mut packet = packet_for(dir.path(), "lib.rs", "Modified", None);
        packet.analysis_mode = "base_ref".to_string();
        packet.change_basis.base_commit = merge_base;

        let storage =
            StorageManager::init_from_conn(rusqlite::Connection::open_in_memory().unwrap());
        let config = Config::default();
        let context = EnrichmentContext {
            storage: &storage,
            config: &config,
            file_id_map: HashMap::new(),
            project_root: dir.path().to_path_buf(),
            warnings: Default::default(),
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(120),
            skip_git_history_enrichment: false,
            history_budget: None,
            overall_deadline: None,
        };
        SignatureDeltaProvider
            .enrich(&context, &mut packet)
            .unwrap();

        assert_eq!(packet.signature_deltas.len(), 1);
        let reasons = score(&packet).reasons;
        assert!(reasons.contains(&"Public symbol modified: beta".to_string()));
        assert!(!reasons.iter().any(|r| r.ends_with(": alpha")));
    }

    #[test]
    fn removed_public_function_keeps_its_weight() {
        let dir = repo_with(BASE);
        let gamma = "pub fn gamma() -> u32 {\n    3\n}\n\n";
        fs::write(dir.path().join("lib.rs"), BASE.replace(gamma, "")).unwrap();
        let impact = score(&loaded(dir.path(), "lib.rs", "Modified", None));
        assert_eq!(impact.reasons, vec!["Public symbol removed: gamma"]);
        assert_eq!(impact.weight, 30);
    }

    #[test]
    fn function_made_private_is_reported() {
        let dir = repo_with(BASE);
        fs::write(
            dir.path().join("lib.rs"),
            BASE.replace("pub fn beta", "fn beta"),
        )
        .unwrap();
        let impact = score(&loaded(dir.path(), "lib.rs", "Modified", None));
        assert_eq!(impact.reasons, vec!["Public symbol modified: beta"]);
        assert_eq!(impact.weight, 30);
    }

    #[test]
    fn renamed_function_is_one_removed_and_one_added() {
        let dir = repo_with(BASE);
        fs::write(
            dir.path().join("lib.rs"),
            BASE.replace("fn beta", "fn delta"),
        )
        .unwrap();
        let impact = score(&loaded(dir.path(), "lib.rs", "Modified", None));
        assert_eq!(impact.reasons.len(), 2, "{:?}", impact.reasons);
        assert!(
            impact
                .reasons
                .contains(&"Public symbol added: delta".to_string())
        );
        assert!(
            impact
                .reasons
                .contains(&"Public symbol removed: beta".to_string())
        );
        assert_eq!(impact.weight, 60);
    }

    #[test]
    fn unparseable_current_file_claims_no_removal() {
        let dir = repo_with(BASE);
        fs::write(dir.path().join("lib.rs"), "}}} ((( not rust\n").unwrap();
        let impact = score(&loaded(dir.path(), "lib.rs", "Modified", None));
        assert!(
            impact
                .reasons
                .contains(&"Public symbol in a changed file: alpha".to_string()),
            "{:?}",
            impact.reasons
        );
        assert!(!impact.reasons.iter().any(|r| r.contains("removed")));
    }

    #[test]
    fn range_run_without_a_base_is_unknown() {
        let dir = repo_with(BASE);
        let mut packet = packet_for(dir.path(), "lib.rs", "Modified", None);
        packet.analysis_mode = "base_ref".to_string();
        load(dir.path(), &mut packet);
        assert!(
            score(&packet)
                .reasons
                .contains(&"Public symbol in a changed file: alpha".to_string())
        );
    }
}
