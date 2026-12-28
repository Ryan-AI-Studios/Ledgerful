//! 0615: the `protected_paths` list written by `init` must actually protect
//! `Cargo.lock`, `.github/workflows/**` and `.ledgerful/**`, and historical
//! misplaced lists (under `[global]` or inside the last `[[overrides]]`) must be
//! honoured. Every CLI call goes through the isolated child helpers.

use crate::common::{git_add_and_commit, nested_repo_root, run_cli_isolated, setup_git_repo};
use ledgerful::config::model::Config;
use ledgerful::impact::analysis::ImpactProvider;
use ledgerful::impact::analysis::git::GitImpactProvider;
use ledgerful::impact::packet::{ChangedFile, ImpactPacket, RiskLevel};
use ledgerful::policy::defaults::{DEFAULT_RULES, LEGACY_DEFAULT_RULES};
use ledgerful::policy::rules::Rules;
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// Rules with no protected list at all (the "no protection" control arm).
const UNPROTECTED_RULES: &str = "[global]\nmode = \"analyze\"\n";

/// The historical legacy default corrected by hand: the two legacy overrides
/// with the three globs moved to the top level.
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

struct Fixture {
    _tmp: TempDir,
    root: PathBuf,
}

impl Fixture {
    fn rules_path(&self) -> PathBuf {
        self.root.join(".ledgerful").join("rules.toml")
    }

    fn write_rules(&self, content: &str) {
        fs::write(self.rules_path(), content).expect("write rules.toml");
    }
}

/// Seeded git repo, committed, then isolated `init`. No commit follows `init`
/// (it installs hooks in the fixture). `home/` is the isolated child's
/// synthetic home inside the fixture, ignored so it never shows up as a change.
fn initialized_fixture(rust_manifest: bool) -> Fixture {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = nested_repo_root(tmp.path());
    setup_git_repo(&root);
    fs::write(root.join(".gitignore"), ".ledgerful/\nhome/\n").expect(".gitignore");
    fs::write(
        root.join("Cargo.lock"),
        "# lockfile\nversion = 4\n\n[[package]]\nname = \"fixture\"\nversion = \"0.1.0\"\n",
    )
    .expect("Cargo.lock");
    fs::create_dir_all(root.join(".github/workflows")).expect("workflows dir");
    fs::write(
        root.join(".github/workflows/ci.yml"),
        "name: ci\non: [push]\njobs:\n  build:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo ok\n",
    )
    .expect("ci.yml");
    fs::create_dir_all(root.join("src")).expect("src dir");
    fs::write(
        root.join("src/lib.rs"),
        "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n",
    )
    .expect("src/lib.rs");
    if rust_manifest {
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .expect("Cargo.toml");
    }
    git_add_and_commit(&root, "seed");

    let (stdout, stderr, code) = run_cli_isolated(&root, &["init"]);
    assert_eq!(
        code, 0,
        "init must succeed; stdout={stdout} stderr={stderr}"
    );
    let fixture = Fixture { _tmp: tmp, root };
    let written = fs::read_to_string(fixture.rules_path()).expect("init writes rules.toml");
    assert_eq!(written, DEFAULT_RULES, "init writes DEFAULT_RULES verbatim");
    fixture
}

fn append_line(path: &Path, line: &str) {
    let mut text = fs::read_to_string(path).expect("read file to modify");
    text.push_str(line);
    fs::write(path, text).expect("modify file");
}

fn parse_stdout_json(stdout: &str, stderr: &str) -> Value {
    serde_json::from_str(stdout.trim()).unwrap_or_else(|err| {
        panic!("one JSON object expected: {err}; stdout={stdout:?} stderr={stderr}")
    })
}

struct ScanRun {
    json: Value,
    stdout: String,
    stderr: String,
}

fn scan_impact_json(root: &Path, extra: &[&str]) -> ScanRun {
    let mut args = vec!["scan", "--impact", "--json"];
    args.extend_from_slice(extra);
    let (stdout, stderr, code) = run_cli_isolated(root, &args);
    assert_eq!(
        code, 0,
        "scan {args:?} must exit 0; stdout={stdout} stderr={stderr}"
    );
    let json = parse_stdout_json(&stdout, &stderr);
    assert!(
        json.get("riskLevel").is_some() && json.get("riskReasons").is_some(),
        "scan JSON carries riskLevel/riskReasons: {json}"
    );
    ScanRun {
        json,
        stdout,
        stderr,
    }
}

fn risk_reasons(json: &Value) -> Vec<String> {
    json["riskReasons"]
        .as_array()
        .expect("riskReasons array")
        .iter()
        .map(|r| r.as_str().expect("reason string").to_string())
        .collect()
}

fn risk_rank(json: &Value) -> u8 {
    match json["riskLevel"].as_str().expect("riskLevel string") {
        "low" => 0,
        "medium" => 1,
        "high" => 2,
        other => panic!("unexpected riskLevel {other:?}"),
    }
}

fn has_protected_hit(reasons: &[String]) -> bool {
    reasons.iter().any(|r| r.starts_with("Protected path hit"))
}

#[test]
fn init_rules_protect_cargo_lock_live() {
    let fx = initialized_fixture(false);
    append_line(&fx.root.join("Cargo.lock"), "# touched\n");

    let protected = scan_impact_json(&fx.root, &[]);
    let reasons = risk_reasons(&protected.json);
    assert!(
        reasons
            .iter()
            .any(|r| r == "Protected path hit: Cargo.lock (weight: 1)"),
        "init-written rules must protect Cargo.lock; riskLevel={} riskReasons={reasons:?}",
        protected.json["riskLevel"]
    );
    assert_eq!(
        protected.json["riskLevel"], "high",
        "riskReasons={reasons:?}"
    );

    fx.write_rules(UNPROTECTED_RULES);
    let control = scan_impact_json(&fx.root, &[]);
    let control_reasons = risk_reasons(&control.json);
    assert!(
        !has_protected_hit(&control_reasons),
        "control has no protected list: {control_reasons:?}"
    );
    assert!(
        risk_rank(&control.json) < risk_rank(&protected.json),
        "control riskLevel {} must be strictly lower than protected {}",
        control.json["riskLevel"],
        protected.json["riskLevel"]
    );
}

#[test]
fn init_rules_protect_workflow_live() {
    let fx = initialized_fixture(false);
    append_line(
        &fx.root.join(".github/workflows/ci.yml"),
        "      - run: echo touched\n",
    );

    let protected = scan_impact_json(&fx.root, &[]);
    let reasons = risk_reasons(&protected.json);
    assert!(
        reasons
            .iter()
            .any(|r| r == "Protected path hit: .github/workflows/ci.yml (weight: 0.3)"),
        "init-written rules must protect workflows; riskLevel={} riskReasons={reasons:?}",
        protected.json["riskLevel"]
    );

    fx.write_rules(UNPROTECTED_RULES);
    let control = scan_impact_json(&fx.root, &[]);
    let control_reasons = risk_reasons(&control.json);
    assert!(
        !has_protected_hit(&control_reasons),
        "control has no protected list: {control_reasons:?}"
    );
    assert!(
        risk_rank(&protected.json) >= risk_rank(&control.json),
        "protected riskLevel {} must be >= control {}",
        protected.json["riskLevel"],
        control.json["riskLevel"]
    );
}

#[test]
fn init_rules_protect_state_dir_via_paths() {
    let fx = initialized_fixture(false);

    let protected = scan_impact_json(&fx.root, &["--paths", ".ledgerful/rules.toml"]);
    let reasons = risk_reasons(&protected.json);
    assert!(
        reasons
            .iter()
            .any(|r| r.starts_with("Protected path hit: .ledgerful/rules.toml")),
        "init-written rules must protect .ledgerful/** on --paths; riskLevel={} riskReasons={reasons:?}",
        protected.json["riskLevel"]
    );

    fx.write_rules(UNPROTECTED_RULES);
    let control = scan_impact_json(&fx.root, &["--paths", ".ledgerful/rules.toml"]);
    let control_reasons = risk_reasons(&control.json);
    assert!(
        !has_protected_hit(&control_reasons),
        "control has no protected list: {control_reasons:?}"
    );
}

fn one_change_packet(path: &str) -> ImpactPacket {
    ImpactPacket {
        changes: vec![ChangedFile {
            path: PathBuf::from(path),
            status: "Modified".to_string(),
            ..Default::default()
        }],
        ..ImpactPacket::default()
    }
}

#[rstest::rstest]
#[case::cargo_lock("Cargo.lock", RiskLevel::High)]
#[case::workflow(".github/workflows/ci.yml", RiskLevel::Medium)]
#[case::state_dir(".ledgerful/rules.toml", RiskLevel::High)]
fn default_rules_protected_levels(#[case] path: &str, #[case] expected: RiskLevel) {
    let config = Config::default();
    let default_rules: Rules = toml::from_str(DEFAULT_RULES).expect("DEFAULT_RULES parses");
    let packet = one_change_packet(path);
    let protected = |rules: &Rules| -> Vec<RiskLevel> {
        GitImpactProvider
            .analyze(&packet, rules, &config)
            .expect("analyze")
            .reasons
            .iter()
            .filter(|reason| reason.text.starts_with("Protected path hit: "))
            .map(|reason| reason.level)
            .collect()
    };
    assert_eq!(protected(&default_rules), [expected], "{path}");
    assert!(protected(&Rules::default()).is_empty(), "{path}");
}

fn verify_full_dry_run(root: &Path) -> Value {
    let (stdout, stderr, code) =
        run_cli_isolated(root, &["verify", "--scope", "full", "--dry-run", "--json"]);
    assert_eq!(
        code, 0,
        "verify --dry-run must exit 0; stdout={stdout} stderr={stderr}"
    );
    let json = parse_stdout_json(&stdout, &stderr);
    assert!(
        json["executionAssurance"]["planSource"].is_string(),
        "dry-run JSON carries executionAssurance.planSource: {json}"
    );
    json
}

fn step_commands(json: &Value) -> Vec<String> {
    json["steps"]
        .as_array()
        .expect("steps array")
        .iter()
        .map(|s| s["command"].as_str().expect("step command").to_string())
        .collect()
}

fn assert_historical_route(json: &Value, label: &str) {
    let commands = step_commands(json);
    assert_eq!(
        json["executionAssurance"]["planSource"], "historical-rules-fallback",
        "{label}: planSource; steps={commands:?}"
    );
    for bare in ["build", "lint", "test"] {
        assert!(
            !commands.iter().any(|c| c == bare),
            "{label}: legacy override command {bare:?} must not be planned: {commands:?}"
        );
    }
}

#[test]
fn legacy_hand_corrected_routes_historical_live() {
    let fx = initialized_fixture(true);
    fx.write_rules(HAND_CORRECTED_LEGACY_RULES);
    let json = verify_full_dry_run(&fx.root);
    assert_historical_route(&json, "hand-corrected legacy");
}

/// The three globs written after `[global]` (pre-0615 `init` output).
const GLOBAL_PLACED_RULES: &str = r#"[global]
mode = "analyze"
required_verifications = []

protected_paths = [
    "Cargo.lock",
    ".github/workflows/**",
    ".ledgerful/**"
]
"#;

/// The three globs inside the last `[[overrides]]` entry (custom override, so
/// not the legacy default).
const OVERRIDE_PLACED_RULES: &str = r#"[global]
mode = "analyze"
required_verifications = []

[[overrides]]
pattern = "docs/**"

protected_paths = [
    "Cargo.lock",
    ".github/workflows/**",
    ".ledgerful/**"
]
"#;

/// The same custom override with the list at the top level.
const TOP_LEVEL_PLACED_RULES: &str = r#"protected_paths = [
    "Cargo.lock",
    ".github/workflows/**",
    ".ledgerful/**"
]

[global]
mode = "analyze"
required_verifications = []

[[overrides]]
pattern = "docs/**"
"#;

const MOVED_WARN_PREFIX: &str = "rules.toml: protected_paths";

fn key_set(json: &Value) -> BTreeSet<String> {
    json.as_object()
        .expect("scan JSON object")
        .keys()
        .cloned()
        .collect()
}

#[rstest::rstest]
#[case::global(GLOBAL_PLACED_RULES)]
#[case::last_override(OVERRIDE_PLACED_RULES)]
fn placement_parity_scan_json_and_stderr_warning(#[case] deprecated: &str) {
    let fx = initialized_fixture(false);
    append_line(&fx.root.join("Cargo.lock"), "# touched\n");

    fx.write_rules(TOP_LEVEL_PLACED_RULES);
    let top = scan_impact_json(&fx.root, &[]);
    fx.write_rules(deprecated);
    let moved = scan_impact_json(&fx.root, &[]);

    let top_reasons = risk_reasons(&top.json);
    assert!(
        top_reasons
            .iter()
            .any(|r| r == "Protected path hit: Cargo.lock (weight: 1)"),
        "top-level list protects Cargo.lock: {top_reasons:?}"
    );
    assert!(
        !top.stdout.contains(MOVED_WARN_PREFIX) && !top.stderr.contains(MOVED_WARN_PREFIX),
        "top-level placement emits no warning: {}",
        top.stderr
    );
    assert_eq!(key_set(&moved.json), key_set(&top.json), "key set");
    assert_eq!(moved.json["riskLevel"], top.json["riskLevel"]);
    assert_eq!(risk_reasons(&moved.json), top_reasons);
    assert!(
        !moved.stdout.contains(MOVED_WARN_PREFIX),
        "warning must not reach stdout"
    );
    assert!(
        moved.stderr.contains(MOVED_WARN_PREFIX)
            && moved
                .stderr
                .contains("merge its entries into one protected_paths list above the first [section] header and delete this one"),
        "stderr carries the move warning: {}",
        moved.stderr
    );
}

#[test]
fn config_verify_warns_in_human_mode_and_keeps_json_stdout() {
    let fx = initialized_fixture(false);

    fx.write_rules(TOP_LEVEL_PLACED_RULES);
    let (top_json, top_err, top_code) = run_cli_isolated(&fx.root, &["config", "verify", "--json"]);
    assert_eq!(top_code, 0, "stdout={top_json} stderr={top_err}");
    parse_stdout_json(&top_json, &top_err);

    fx.write_rules(GLOBAL_PLACED_RULES);
    let (human, human_err, human_code) = run_cli_isolated(&fx.root, &["config", "verify"]);
    assert_eq!(human_code, 0, "stdout={human} stderr={human_err}");
    assert!(
        human.contains("rules.toml is valid")
            && human.contains(
                "rules.toml: protected_paths under [global] is deprecated and now applied; merge its entries into one protected_paths list above the first [section] header and delete this one"
            ),
        "human config verify prints the warning: {human}"
    );

    let (json_out, json_err, json_code) =
        run_cli_isolated(&fx.root, &["config", "verify", "--json"]);
    assert_eq!(json_code, 0, "stdout={json_out} stderr={json_err}");
    assert_eq!(
        json_out, top_json,
        "config verify --json stdout is byte-equal to the top-level run"
    );
    assert!(
        json_err.contains(MOVED_WARN_PREFIX),
        "JSON mode sends the warning to stderr: {json_err}"
    );
}

#[test]
fn legacy_default_routes_historical_live() {
    let fx = initialized_fixture(true);
    fx.write_rules(LEGACY_DEFAULT_RULES);
    let json = verify_full_dry_run(&fx.root);
    assert_historical_route(&json, "legacy default");
}

#[test]
fn customized_legacy_override_is_not_historical_live() {
    let fx = initialized_fixture(true);
    fx.write_rules(&format!(
        "{HAND_CORRECTED_LEGACY_RULES}\n[[overrides]]\npattern = \"src/**/*.rs\"\nrequired_verifications = [\"cargo check --workspace\"]\n"
    ));
    let json = verify_full_dry_run(&fx.root);
    assert_ne!(
        json["executionAssurance"]["planSource"], "historical-rules-fallback",
        "customized override keeps its own routing: {json}"
    );
}

const INVALID_GLOBAL_GLOB_RULES: &str = "[global]\nmode = \"analyze\"\nprotected_paths = [\"[\"]\n";

#[test]
fn invalid_recovered_glob_keeps_caller_contracts() {
    let fx = initialized_fixture(false);
    append_line(&fx.root.join("Cargo.lock"), "# touched\n");
    fx.write_rules(INVALID_GLOBAL_GLOB_RULES);

    let (stdout, stderr, code) = run_cli_isolated(&fx.root, &["config", "verify", "--json"]);
    assert_ne!(
        code, 0,
        "config verify must fail; stdout={stdout} stderr={stderr}"
    );
    let json = parse_stdout_json(&stdout, &stderr);
    assert_eq!(json["kind"], "configVerify", "{json}");
    assert_eq!(json["ok"], false, "{json}");
    assert_eq!(json["success"], false, "{json}");
    let errors: Vec<&str> = json["errors"]
        .as_array()
        .expect("errors array")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        errors
            .iter()
            .any(|e| e.starts_with("rules.toml is invalid:")
                && e.contains("Invalid glob pattern: [")),
        "{errors:?}"
    );

    let scan = scan_impact_json(&fx.root, &[]);
    let warnings: Vec<&str> = scan.json["analysisWarnings"]
        .as_array()
        .expect("analysisWarnings array")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        warnings
            .iter()
            .any(|w| w.starts_with("Failed to load policy rules:")),
        "{warnings:?}"
    );
    assert!(
        !has_protected_hit(&risk_reasons(&scan.json)),
        "invalid rules fall back to defaults: {:?}",
        scan.json["riskReasons"]
    );
}
