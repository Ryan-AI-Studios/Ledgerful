use crate::policy::error::PolicyError;
use crate::policy::rules::Rules;
use crate::policy::validate::validate_rules;
use crate::state::layout::Layout;
use miette::Result;
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::sync::{Mutex, OnceLock};

/// Shared prefix of every "misplaced `protected_paths`" warning (0615).
pub const RULES_PROTECTED_PATHS_MOVED_WARN: &str = "rules.toml: protected_paths";

/// Warning for a list placed after `[global]` (the pre-0615 `init` default).
pub const RULES_PROTECTED_PATHS_GLOBAL_WARN: &str = "rules.toml: protected_paths under [global] is deprecated and now applied; merge its entries into one protected_paths list above the first [section] header and delete this one";

/// Warning for a list placed inside the last `[[overrides]]` entry.
pub const RULES_PROTECTED_PATHS_OVERRIDE_WARN: &str = "rules.toml: protected_paths inside the last [[overrides]] entry is deprecated and now applied; merge its entries into one protected_paths list above the first [section] header and delete this one";

const GLOBAL_LOCATION: &str = "[global].protected_paths";
const OVERRIDE_LOCATION: &str = "protected_paths in the last [[overrides]] entry";

/// Parses `rules.toml` text and normalizes `protected_paths`.
///
/// TOML assigns a bare key to the most recent table header, so a list written
/// after `[global]` or after the last `[[overrides]]` never reached
/// [`Rules::protected_paths`]. Both historical placements are recovered here:
/// the top-level list, then the `[global]` list, then the final-override list,
/// each in file order, deduplicated by exact string keeping the first
/// occurrence. Each recovered placement adds one warning. The merged globs are
/// validated with the rest of the rules.
pub fn parse_rules(content: &str) -> Result<(Rules, Vec<String>)> {
    let mut rules: Rules =
        toml::from_str(content).map_err(|e| PolicyError::ParseFailed { source: e })?;
    let table: toml::Table =
        toml::from_str(content).map_err(|e| PolicyError::ParseFailed { source: e })?;

    let global_list = recovered_list(
        table
            .get("global")
            .and_then(toml::Value::as_table)
            .and_then(|global| global.get("protected_paths")),
        GLOBAL_LOCATION,
    )?;
    let override_list = recovered_list(
        table
            .get("overrides")
            .and_then(toml::Value::as_array)
            .and_then(|overrides| overrides.last())
            .and_then(toml::Value::as_table)
            .and_then(|last| last.get("protected_paths")),
        OVERRIDE_LOCATION,
    )?;

    let mut warnings = Vec::new();
    if global_list.is_some() {
        warnings.push(RULES_PROTECTED_PATHS_GLOBAL_WARN.to_string());
    }
    if override_list.is_some() {
        warnings.push(RULES_PROTECTED_PATHS_OVERRIDE_WARN.to_string());
    }

    let mut seen = HashSet::new();
    let merged: Vec<String> = rules
        .protected_paths
        .iter()
        .chain(global_list.iter().flatten())
        .chain(override_list.iter().flatten())
        .filter(|glob| seen.insert(glob.as_str()))
        .cloned()
        .collect();
    rules.protected_paths = merged;

    validate_rules(&rules)?;
    Ok((rules, warnings))
}

/// Reads a deprecated `protected_paths` placement. `None` when absent; an error
/// naming `location` when the value is not an array of strings.
fn recovered_list(value: Option<&toml::Value>, location: &str) -> Result<Option<Vec<String>>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let Some(items) = value.as_array() else {
        return Err(PolicyError::ValidationFailed {
            reason: format!("{location} must be an array of glob strings"),
        }
        .into());
    };
    let mut globs = Vec::with_capacity(items.len());
    for item in items {
        let Some(glob) = item.as_str() else {
            return Err(PolicyError::ValidationFailed {
                reason: format!("{location} must contain only strings, found {item}"),
            }
            .into());
        };
        globs.push(glob.to_string());
    }
    Ok(Some(globs))
}

/// Loads the rules and returns the misplaced-list warnings without emitting
/// them. If the rules file does not exist, returns the default rules.
pub fn load_rules_with_warnings(layout: &Layout) -> Result<(Rules, Vec<String>)> {
    let path = layout.rules_file();

    if !path.exists() {
        return Ok((Rules::default(), Vec::new()));
    }

    let content = fs::read_to_string(&path).map_err(|e| PolicyError::ReadFailed {
        path: path.to_string(),
        source: e,
    })?;

    let (mut rules, warnings) = parse_rules(&content)?;

    // Route legacy default through automatic policy. Both sides are normalized,
    // so the historical file is recognised with its recovered globs.
    let (legacy_rules, _) = parse_rules(crate::policy::defaults::LEGACY_DEFAULT_RULES)?;
    if rules == legacy_rules {
        rules.overrides.clear();
        rules.was_legacy_default = true;
        tracing::debug!(
            "Detected historical generated rules.toml default; stripping obsolete overrides to route through auto_policy."
        );
    }

    Ok((rules, warnings))
}

/// Emits each rules warning to the tracing layer (stderr) once per process.
pub fn emit_rules_warnings(path: impl std::fmt::Display, warnings: &[String]) {
    static WARNED: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();
    let warned = WARNED.get_or_init(|| Mutex::new(BTreeSet::new()));
    for warning in warnings {
        let message = format!("{warning} ({path})");
        let first = match warned.lock() {
            Ok(mut seen) => seen.insert(message.clone()),
            Err(_) => true,
        };
        if first {
            tracing::warn!("{message}");
        }
    }
}

/// Loads the rules from the workspace root.
/// If the rules file does not exist, it returns the default rules.
/// Misplaced `protected_paths` lists are honoured and warned about on stderr.
pub fn load_rules(layout: &Layout) -> Result<Rules> {
    let (rules, warnings) = load_rules_with_warnings(layout)?;
    emit_rules_warnings(layout.rules_file(), &warnings);
    Ok(rules)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::mode::Mode;
    use camino::Utf8Path;
    use tempfile::tempdir;

    #[test]
    fn test_load_default_rules_if_missing() {
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let layout = Layout::new(root);

        let rules = load_rules(&layout).unwrap();
        assert_eq!(rules.global.mode, Mode::Analyze);
    }

    #[test]
    fn test_load_custom_rules() {
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let layout = Layout::new(root);
        layout.ensure_state_dir().unwrap();

        let rules_path = layout.rules_file();
        fs::write(rules_path, "[global]\nmode = \"enforce\"").unwrap();

        let rules = load_rules(&layout).unwrap();
        assert_eq!(rules.global.mode, Mode::Enforce);
    }

    #[test]
    fn test_load_rules_rejects_invalid_pattern() {
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let layout = Layout::new(root);
        layout.ensure_state_dir().unwrap();

        fs::write(
            layout.rules_file(),
            r#"
[global]
mode = "analyze"

[[overrides]]
pattern = "["
"#,
        )
        .unwrap();

        assert!(load_rules(&layout).is_err());
    }

    /// `DEFAULT_RULES` as written by `init` before 0615 (list under `[global]`).
    const PRE_0615_DEFAULT_RULES: &str = r#"[global]
mode = "analyze"
required_verifications = []

protected_paths = [
    "Cargo.lock",
    ".github/workflows/**",
    ".ledgerful/**"
]
"#;

    fn default_globs() -> Vec<String> {
        vec![
            "Cargo.lock".to_string(),
            ".github/workflows/**".to_string(),
            ".ledgerful/**".to_string(),
        ]
    }

    fn load_text(content: &str) -> Result<Rules> {
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let layout = Layout::new(root);
        layout.ensure_state_dir().unwrap();
        fs::write(layout.rules_file(), content).unwrap();
        load_rules(&layout)
    }

    #[test]
    fn legacy_global_placement_is_honoured() {
        let rules = load_text(PRE_0615_DEFAULT_RULES).unwrap();
        assert_eq!(rules.protected_paths, default_globs());
        assert!(rules.overrides.is_empty());
        assert!(!rules.was_legacy_default);
    }

    #[test]
    fn legacy_override_placement_is_honoured() {
        let rules = load_text(crate::policy::defaults::LEGACY_DEFAULT_RULES).unwrap();
        assert_eq!(rules.protected_paths, default_globs());
        assert!(rules.was_legacy_default);
        assert!(rules.overrides.is_empty());
    }

    /// The engine repo's own (untracked) local rules shape: four overrides and
    /// a list inside the last one, naming the stale `.changeguard/**`.
    const ENGINE_SHAPED_RULES: &str = r#"[global]
mode = "analyze"
required_verifications = []

[[overrides]]
pattern = "Cargo.toml"
mode = "review"
required_verifications = ["cargo build"]

[[overrides]]
pattern = "src/**/*.rs"
required_verifications = ["cargo clippy --all-targets --all-features -- -D warnings"]

[[overrides]]
pattern = "tests/**/*.rs"
required_verifications = ["cargo nextest run --workspace --all-features --profile ci"]

[[overrides]]
pattern = "docs/**"
required_verifications = ["cargo fmt --all -- --check"]

protected_paths = [
    "Cargo.lock",
    ".github/workflows/**",
    ".changeguard/**"
]
"#;

    /// Legacy overrides with the three globs moved to the top level by hand.
    const HAND_CORRECTED_LEGACY_RULES: &str = r#"protected_paths = [
    "Cargo.lock",
    ".github/workflows/**",
    ".ledgerful/**"
]

[global]
mode = "analyze"
required_verifications = []

[[overrides]]
pattern = "Cargo.toml"
mode = "review"
required_verifications = ["build"]

[[overrides]]
pattern = "src/**/*.rs"
required_verifications = ["lint", "test"]
"#;

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn err_text(content: &str) -> String {
        let err = parse_rules(content).expect_err("rules must be rejected");
        let mut text = err.to_string();
        for cause in err.chain().skip(1) {
            text.push_str(" | ");
            text.push_str(&cause.to_string());
        }
        text
    }

    #[test]
    fn engine_shaped_rules_keep_overrides_and_literal_globs() {
        let rules = load_text(ENGINE_SHAPED_RULES).unwrap();
        assert_eq!(
            rules.protected_paths,
            strings(&["Cargo.lock", ".github/workflows/**", ".changeguard/**"])
        );
        assert_eq!(rules.overrides.len(), 4);
        assert!(!rules.was_legacy_default);
    }

    #[rstest::rstest]
    #[case::sample_fixture("tests/fixtures/sample_rules.toml")]
    #[case::docs_example("docs/examples/rules.toml")]
    fn top_level_controls_parse_unchanged_without_warnings(#[case] relative: &str) {
        // Read at run time: an `include_str!` of a docs path would make it
        // verify-material (see INCLUDE_STR_MATERIAL).
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(relative);
        let owned = fs::read_to_string(path).unwrap();
        let text = owned.as_str();
        let typed: Rules = toml::from_str(text).unwrap();
        let (rules, warnings) = parse_rules(text).unwrap();
        assert_eq!(rules, typed, "normalized rules equal the typed parse");
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(!rules.protected_paths.is_empty());
    }

    #[test]
    fn union_dedup_order_across_placements() {
        let text = r#"protected_paths = ["a", "b"]

[global]
mode = "analyze"
protected_paths = ["b", "c"]

[[overrides]]
pattern = "x/**"

[[overrides]]
pattern = "y/**"
protected_paths = ["c", "d"]
"#;
        let (rules, warnings) = parse_rules(text).unwrap();
        assert_eq!(rules.protected_paths, strings(&["a", "b", "c", "d"]));
        assert_eq!(
            warnings,
            strings(&[
                RULES_PROTECTED_PATHS_GLOBAL_WARN,
                RULES_PROTECTED_PATHS_OVERRIDE_WARN
            ])
        );
        assert_eq!(rules.overrides.len(), 2, "overrides are untouched");
        let (again, again_warnings) = parse_rules(text).unwrap();
        assert_eq!(rules, again, "parsing is deterministic");
        assert_eq!(warnings, again_warnings);
    }

    #[test]
    fn shuffled_duplicates_keep_first_occurrence() {
        let text = r#"protected_paths = ["d", "a", "d"]

[global]
mode = "analyze"
protected_paths = ["c", "a", "b", "c"]
"#;
        let (rules, warnings) = parse_rules(text).unwrap();
        assert_eq!(rules.protected_paths, strings(&["d", "a", "c", "b"]));
        assert_eq!(warnings.len(), 1);
    }

    #[test]
    fn non_final_override_list_is_not_recovered() {
        let text = r#"[global]
mode = "analyze"

[[overrides]]
pattern = "x/**"
protected_paths = ["ignored"]

[[overrides]]
pattern = "y/**"
"#;
        let (rules, warnings) = parse_rules(text).unwrap();
        assert!(rules.protected_paths.is_empty());
        assert!(warnings.is_empty());
    }

    #[test]
    fn warnings_one_per_recovered_placement_none_for_top_level() {
        let (_, top) = parse_rules(crate::policy::defaults::DEFAULT_RULES).unwrap();
        assert!(top.is_empty(), "{top:?}");
        let (_, global) = parse_rules(PRE_0615_DEFAULT_RULES).unwrap();
        assert_eq!(global, strings(&[RULES_PROTECTED_PATHS_GLOBAL_WARN]));
        let (_, last) = parse_rules(crate::policy::defaults::LEGACY_DEFAULT_RULES).unwrap();
        assert_eq!(last, strings(&[RULES_PROTECTED_PATHS_OVERRIDE_WARN]));
        assert!(RULES_PROTECTED_PATHS_GLOBAL_WARN.starts_with(RULES_PROTECTED_PATHS_MOVED_WARN));
        assert!(RULES_PROTECTED_PATHS_OVERRIDE_WARN.starts_with(RULES_PROTECTED_PATHS_MOVED_WARN));
        assert!(
            RULES_PROTECTED_PATHS_GLOBAL_WARN.ends_with("merge its entries into one protected_paths list above the first [section] header and delete this one")
        );
        assert!(
            RULES_PROTECTED_PATHS_OVERRIDE_WARN
                .ends_with("merge its entries into one protected_paths list above the first [section] header and delete this one")
        );
    }

    #[test]
    fn default_rules_template_has_three_top_level_globs() {
        let typed: Rules = toml::from_str(crate::policy::defaults::DEFAULT_RULES).unwrap();
        assert_eq!(typed.protected_paths, default_globs());
        let (rules, warnings) = parse_rules(crate::policy::defaults::DEFAULT_RULES).unwrap();
        assert_eq!(rules.protected_paths, default_globs());
        assert!(warnings.is_empty());
        let loaded = load_text(crate::policy::defaults::DEFAULT_RULES).unwrap();
        assert!(!loaded.was_legacy_default);
    }

    #[test]
    fn load_rules_with_warnings_returns_warnings_and_missing_file_is_default() {
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let layout = Layout::new(root);
        let (rules, warnings) = load_rules_with_warnings(&layout).unwrap();
        assert_eq!(rules, Rules::default());
        assert!(warnings.is_empty());

        layout.ensure_state_dir().unwrap();
        fs::write(layout.rules_file(), PRE_0615_DEFAULT_RULES).unwrap();
        let (rules, warnings) = load_rules_with_warnings(&layout).unwrap();
        assert_eq!(rules.protected_paths, default_globs());
        assert_eq!(warnings, strings(&[RULES_PROTECTED_PATHS_GLOBAL_WARN]));
    }

    #[rstest::rstest]
    #[case::exact(crate::policy::defaults::LEGACY_DEFAULT_RULES.to_string())]
    #[case::whitespace(crate::policy::defaults::LEGACY_DEFAULT_RULES.replace(" = ", "="))]
    #[case::crlf(crate::policy::defaults::LEGACY_DEFAULT_RULES.replace('\n', "\r\n"))]
    #[case::hand_corrected(HAND_CORRECTED_LEGACY_RULES.to_string())]
    fn legacy_variants_route_to_historical_fallback(#[case] text: String) {
        let rules = load_text(&text).unwrap();
        assert!(rules.was_legacy_default);
        assert!(rules.overrides.is_empty());
        assert_eq!(rules.protected_paths, default_globs());
    }

    #[test]
    fn customized_legacy_override_is_not_historical() {
        let custom = format!(
            "{}\n[[overrides]]\npattern = \"src/**/*.rs\"\nrequired_verifications = [\"cargo check --workspace\"]\n",
            HAND_CORRECTED_LEGACY_RULES
        );
        let rules = load_text(&custom).unwrap();
        assert!(!rules.was_legacy_default);
        assert_eq!(rules.overrides.len(), 3);
        assert_eq!(rules.protected_paths, default_globs());
    }

    #[rstest::rstest]
    #[case::global("[global]\nmode = \"analyze\"\nprotected_paths = [\"[\"]\n")]
    #[case::last_override(
        "[global]\nmode = \"analyze\"\n\n[[overrides]]\npattern = \"src/**\"\nprotected_paths = [\"[\"]\n"
    )]
    fn invalid_recovered_glob_is_rejected(#[case] text: &str) {
        let message = err_text(text);
        assert!(
            message.contains("Invalid glob pattern: ["),
            "unexpected error: {message}"
        );
    }

    #[rstest::rstest]
    #[case::global_not_array(
        "[global]\nmode = \"analyze\"\nprotected_paths = \"Cargo.lock\"\n",
        GLOBAL_LOCATION
    )]
    #[case::global_mixed(
        "[global]\nmode = \"analyze\"\nprotected_paths = [\"Cargo.lock\", 1]\n",
        GLOBAL_LOCATION
    )]
    #[case::last_override_not_array(
        "[global]\nmode = \"analyze\"\n\n[[overrides]]\npattern = \"src/**\"\nprotected_paths = 7\n",
        OVERRIDE_LOCATION
    )]
    #[case::last_override_mixed(
        "[global]\nmode = \"analyze\"\n\n[[overrides]]\npattern = \"src/**\"\nprotected_paths = [\"Cargo.lock\", 1]\n",
        OVERRIDE_LOCATION
    )]
    fn malformed_recovered_list_names_location(#[case] text: &str, #[case] location: &str) {
        let message = err_text(text);
        assert!(
            message.starts_with("Invalid policy:") && message.contains(location),
            "unexpected error: {message}"
        );
    }

    #[test]
    fn test_legacy_default_rules_migration() {
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let layout = Layout::new(root);
        layout.ensure_state_dir().unwrap();

        // Exact legacy default
        fs::write(
            layout.rules_file(),
            crate::policy::defaults::LEGACY_DEFAULT_RULES,
        )
        .unwrap();
        let rules = load_rules(&layout).unwrap();
        assert!(
            rules.overrides.is_empty(),
            "Exact legacy rules should be stripped of overrides"
        );

        // Whitespace-equivalent legacy default
        let whitespace_legacy = crate::policy::defaults::LEGACY_DEFAULT_RULES.replace(" = ", "=");
        fs::write(layout.rules_file(), whitespace_legacy).unwrap();
        let rules = load_rules(&layout).unwrap();
        assert!(
            rules.overrides.is_empty(),
            "Whitespace-equivalent legacy rules should be stripped"
        );

        // One-field-modified custom rules (e.g. changed mode)
        let custom_rules = crate::policy::defaults::LEGACY_DEFAULT_RULES
            .replace("mode = \"analyze\"", "mode = \"enforce\"");
        fs::write(layout.rules_file(), custom_rules).unwrap();
        let rules = load_rules(&layout).unwrap();
        assert!(
            !rules.overrides.is_empty(),
            "Customized legacy rules should retain overrides"
        );
    }
}
