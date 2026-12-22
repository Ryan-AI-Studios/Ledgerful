//! Read the previous version of each changed file once, for every provider that
//! compares with it. Uses `gix` only (0088 §2.3).

use crate::git::blob::read_blob_at;
use crate::impact::packet::{
    AnalysisStatus, ChangedFile, FileBasis, ImpactPacket, PreviousContent, SymbolChange,
    SymbolComparison, symbol_id, symbol_match_key,
};
use crate::index::languages;
use crate::index::symbols::Symbol;
use crate::util::fs::{decode_bytes_with_encoding, read_to_string_with_encoding};
use std::collections::{BTreeMap, HashMap, HashSet};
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
    for change in &packet.changes {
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
        if let PreviousContent::Text(text) = &previous
            && (change.symbols.is_some() || unreadable_now)
        {
            previous_symbols = languages::parse_symbols(old_path, text).ok().flatten();
            if comparable && let Some(symbols) = &previous_symbols {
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

/// Symbols whose removal breaks callers.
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
    let mut result = compare_symbols(previous_text, previous, &current_text, current);

    let edited = result
        .symbol_changes
        .values()
        .any(|c| *c != SymbolChange::Unchanged);
    if !edited && result.missing.is_empty() {
        return result;
    }
    // A broken current file cuts symbols short or hides them.
    let current_broken = languages::has_syntax_errors(&change.path, &current_text);
    if current_broken {
        result
            .symbol_changes
            .retain(|_, c| *c == SymbolChange::Unchanged);
    }
    // A symbol can be missing from a previous version only because the grammar
    // could not read it, so neither "added" nor "removed" is proven then.
    let added = result
        .symbol_changes
        .values()
        .any(|c| *c == SymbolChange::Added);
    let previous_broken = (added || !result.missing.is_empty())
        && languages::has_syntax_errors(old_path, previous_text);
    if previous_broken {
        result
            .symbol_changes
            .retain(|_, c| *c != SymbolChange::Added);
    }
    result.removal_proven = !current_broken && !previous_broken;
    result
}

#[derive(PartialEq, Eq)]
struct Fingerprint {
    text: String,
    is_public: bool,
    metadata: Vec<(String, String)>,
}

fn fingerprint(content: &str, sym: &Symbol) -> Option<Fingerprint> {
    let start = usize::try_from(sym.byte_start?).ok()?;
    let end = usize::try_from(sym.byte_end?).ok()?;
    let body = content.get(start..end)?;
    let mut text = attributes_before(content, start);
    text.push_str(body);
    Some(Fingerprint {
        // The work tree may use CRLF where the blob uses LF.
        text: text.replace('\r', ""),
        is_public: sym.is_public,
        metadata: sym
            .metadata
            .iter()
            .map(|(k, v)| (k.clone(), v.replace('\r', "")))
            .collect(),
    })
}

/// One-line attributes and decorators above a symbol; its byte range leaves
/// them out, and a changed route or derive is a changed symbol.
fn attributes_before(content: &str, start: usize) -> String {
    let mut found = String::new();
    let Some(head) = content.get(..start) else {
        return found;
    };
    for line in head.lines().rev() {
        let line = line.trim();
        if line.starts_with("#[") || line.starts_with('@') {
            found.push_str(line);
            found.push('\n');
        } else if !(line.is_empty() || line.starts_with("//") || line.starts_with("# ")) {
            break;
        }
    }
    found
}

/// Match by key. A current symbol equal to a not yet used previous one is
/// unchanged; previous ones beyond the current count are missing. A change
/// entry is left out when the texts cannot be compared.
fn compare_symbols(
    previous_text: &str,
    previous: &[Symbol],
    current_text: &str,
    current: &[Symbol],
) -> SymbolComparison {
    let mut unused: HashMap<String, Vec<(Option<Fingerprint>, &Symbol)>> = HashMap::new();
    for sym in previous {
        unused
            .entry(symbol_match_key(sym))
            .or_default()
            .push((fingerprint(previous_text, sym), sym));
    }
    let known: HashSet<String> = unused.keys().cloned().collect();

    let mut result = SymbolComparison::default();
    let mut edited = Vec::new();
    // Equal texts are paired first, so that an edited twin cannot take them.
    for sym in current {
        let key = symbol_match_key(sym);
        if !known.contains(&key) {
            result
                .symbol_changes
                .insert(symbol_id(sym), SymbolChange::Added);
            continue;
        }
        let mine = fingerprint(current_text, sym);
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

    // What is left over has no counterpart.
    result.missing = previous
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
    fn private_edit_leaves_public_symbols_alone() {
        let dir = repo_with(BASE);
        fs::write(dir.path().join("lib.rs"), BASE.replace("    4", "    40")).unwrap();
        let impact = score(&loaded(dir.path(), "lib.rs", "Modified", None));
        assert!(impact.reasons.is_empty(), "{:?}", impact.reasons);
        assert_eq!(impact.weight, 0);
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
        assert_eq!(
            impact.reasons,
            vec!["Public symbol in a changed file: alpha"]
        );
        assert_eq!(impact.weight, 30);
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
