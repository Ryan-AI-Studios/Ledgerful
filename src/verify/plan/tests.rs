use super::rust_lex::*;
use super::*;
use crate::impact::packet::{ChangedFile, FileAnalysisStatus, ImpactPacket};
use crate::policy::mode::Mode;
use crate::policy::rules::{GlobalRules, PathRule, Rules};
use std::fs;
use std::path::{Path, PathBuf};

fn empty_packet() -> ImpactPacket {
    ImpactPacket {
        changes: vec![ChangedFile {
            path: PathBuf::from("src/main.rs"),
            status: "Modified".to_string(),
            old_path: None,
            is_staged: false,

            symbols: None,
            imports: None,
            runtime_usage: None,
            analysis_status: FileAnalysisStatus::default(),
            analysis_warnings: Vec::new(),
            api_routes: Vec::new(),
            data_models: Vec::new(),
            ci_gates: Vec::new(),
        }],
        ..ImpactPacket::default()
    }
}

#[test]
fn test_build_plan_default_when_no_rules() {
    let packet = empty_packet();
    let rules = Rules::default();
    let config = VerifyConfig {
        prefer_nextest: Some(false),
        ..Default::default()
    };
    let profile = crate::platform::repository::RepositoryProfile::default();
    let plan = build_plan(
        &packet,
        &rules,
        &[],
        &config,
        &profile,
        std::path::Path::new("."),
    );

    assert_eq!(plan.steps.len(), 2);
    // When prefer_nextest is Some(false), falls back to cargo test
}

#[test]
fn test_build_plan_with_global_verifications() {
    let packet = empty_packet();
    let rules = Rules {
        was_legacy_default: false,
        global: GlobalRules {
            mode: Mode::Analyze,
            required_verifications: vec!["cargo test".to_string(), "cargo clippy".to_string()],
        },
        overrides: Vec::new(),
        protected_paths: Vec::new(),
    };
    let config = VerifyConfig {
        prefer_nextest: Some(false),
        ..Default::default()
    };
    let profile = crate::platform::repository::RepositoryProfile::default();

    let plan = build_plan(
        &packet,
        &rules,
        &[],
        &config,
        &profile,
        std::path::Path::new("."),
    );

    assert_eq!(plan.steps.len(), 2);
    assert!(plan.steps.iter().any(|s| s.command == "cargo clippy"));
    assert!(plan.steps.iter().any(|s| s.command == "cargo test"));
}

#[test]
fn test_build_plan_deduplicates() {
    let packet = empty_packet();
    let rules = Rules {
        was_legacy_default: false,
        global: GlobalRules {
            mode: Mode::Analyze,
            required_verifications: vec!["cargo test".to_string()],
        },
        overrides: vec![PathRule {
            pattern: "*.rs".to_string(),
            mode: None,
            required_verifications: vec!["cargo test".to_string()],
        }],
        protected_paths: Vec::new(),
    };
    let config = VerifyConfig {
        prefer_nextest: Some(false),
        ..Default::default()
    };
    let profile = crate::platform::repository::RepositoryProfile::default();

    let plan = build_plan(
        &packet,
        &rules,
        &[],
        &config,
        &profile,
        std::path::Path::new("."),
    );

    assert_eq!(plan.steps.len(), 1);
    assert!(plan.steps.iter().any(|s| s.command == "cargo test"));
}

#[test]
fn test_build_plan_path_rule_matching() {
    let packet = empty_packet(); // src/main.rs matches *.rs
    let rules = Rules {
        was_legacy_default: false,
        global: GlobalRules {
            mode: Mode::Analyze,
            required_verifications: vec!["cargo test".to_string()],
        },
        overrides: vec![PathRule {
            pattern: "*.rs".to_string(),
            mode: None,
            required_verifications: vec!["cargo clippy".to_string()],
        }],
        protected_paths: Vec::new(),
    };
    let config = VerifyConfig {
        prefer_nextest: Some(false),
        ..Default::default()
    };
    let profile = crate::platform::repository::RepositoryProfile::default();

    let plan = build_plan(
        &packet,
        &rules,
        &[],
        &config,
        &profile,
        std::path::Path::new("."),
    );

    assert_eq!(plan.steps.len(), 2);
    assert!(plan.steps.iter().any(|s| s.command == "cargo clippy"));
    assert!(plan.steps.iter().any(|s| s.command == "cargo test"));
}

#[test]
fn test_build_plan_path_rule_no_match() {
    let packet = empty_packet(); // src/main.rs
    let rules = Rules {
        was_legacy_default: false,
        global: GlobalRules {
            mode: Mode::Analyze,
            required_verifications: vec![],
        },
        overrides: vec![PathRule {
            pattern: "*.py".to_string(),
            mode: None,
            required_verifications: vec!["pytest".to_string()],
        }],
        protected_paths: Vec::new(),
    };
    let config = VerifyConfig {
        prefer_nextest: Some(false),
        ..Default::default()
    };
    let profile = crate::platform::repository::RepositoryProfile::default();

    let plan = build_plan(
        &packet,
        &rules,
        &[],
        &config,
        &profile,
        std::path::Path::new("."),
    );

    // No match, falls back to default empty auto policy? Wait!
    // The old test expected it to fall back to 'cargo test' because it was hardcoded.
    // With auto_policy, a neutral repo emits 2 git diff steps.
    // But since we are full scope, append_full_tier_commands will append 'cargo test -j 1 ...' !
    assert_eq!(plan.steps.len(), 2);
}

#[test]
fn test_build_plan_deterministic() {
    let packet = empty_packet();
    let rules = Rules {
        was_legacy_default: false,
        global: GlobalRules {
            mode: Mode::Analyze,
            required_verifications: vec!["z_cmd".to_string(), "a_cmd".to_string()],
        },
        overrides: Vec::new(),
        protected_paths: Vec::new(),
    };
    let config = VerifyConfig {
        prefer_nextest: Some(false),
        ..Default::default()
    };
    let profile = crate::platform::repository::RepositoryProfile::default();

    let plan1 = build_plan(
        &packet,
        &rules,
        &[],
        &config,
        &profile,
        std::path::Path::new("."),
    );
    let plan2 = build_plan(
        &packet,
        &rules,
        &[],
        &config,
        &profile,
        std::path::Path::new("."),
    );

    assert_eq!(plan1, plan2);
    // Sorted alphabetically
    assert!(plan1.steps.iter().any(|s| s.command == "a_cmd"));
    assert!(plan1.steps.iter().any(|s| s.command == "z_cmd"));
}

#[test]
fn test_build_plan_empty_changes_no_path_match() {
    let packet = ImpactPacket {
        changes: vec![],
        ..ImpactPacket::default()
    };

    let rules = Rules {
        was_legacy_default: false,
        global: GlobalRules {
            mode: Mode::Analyze,
            required_verifications: vec!["cargo test".to_string()],
        },
        overrides: vec![PathRule {
            pattern: "*.rs".to_string(),
            mode: None,
            required_verifications: vec!["cargo clippy".to_string()],
        }],
        protected_paths: Vec::new(),
    };
    let config = VerifyConfig {
        prefer_nextest: Some(false),
        ..Default::default()
    };
    let profile = crate::platform::repository::RepositoryProfile::default();

    let plan = build_plan(
        &packet,
        &rules,
        &[],
        &config,
        &profile,
        std::path::Path::new("."),
    );

    // Global is included, path rule doesn't match empty changes
    assert_eq!(plan.steps.len(), 1);
    assert!(plan.steps.iter().any(|s| s.command == "cargo test"));
}

#[test]
fn test_build_plan_with_predicted_files() {
    let packet = empty_packet(); // changed src/main.rs
    let rules = Rules {
        was_legacy_default: false,
        global: GlobalRules::default(),
        overrides: vec![PathRule {
            pattern: "tests/*.rs".to_string(),
            mode: None,
            required_verifications: vec!["cargo test --test '*'".to_string()],
        }],
        protected_paths: Vec::new(),
    };

    use crate::verify::predict::{PredictedFile, PredictionReason};
    let predicted = vec![PredictedFile {
        path: PathBuf::from("tests/integration.rs"),
        reason: PredictionReason::Temporal,
    }];
    let config = VerifyConfig {
        prefer_nextest: Some(false),
        ..Default::default()
    };
    let profile = crate::platform::repository::RepositoryProfile::default();

    let plan = build_plan(
        &packet,
        &rules,
        &predicted,
        &config,
        &profile,
        std::path::Path::new("."),
    );

    // Predicted rule match overrides default, but full scope appends the
    // fallback full-suite cargo test command.
    assert_eq!(plan.steps.len(), 1);
    assert!(
        plan.steps
            .iter()
            .any(|s| s.command == "cargo test --test '*'"),
        "expected cargo test --test '*' but got {:?}",
        plan.steps
    );

    let predicted_step = plan
        .steps
        .iter()
        .find(|s| s.command == "cargo test --test '*'")
        .unwrap();
    assert!(predicted_step.description.contains("Predicted impact"));
}

#[test]
fn test_build_plan_merges_descriptions() {
    let packet = ImpactPacket {
        changes: vec![ChangedFile {
            path: PathBuf::from("src/lib.rs"),
            status: "Modified".to_string(),
            old_path: None,
            is_staged: true,

            symbols: None,
            imports: None,
            runtime_usage: None,
            analysis_status: FileAnalysisStatus::default(),
            analysis_warnings: Vec::new(),
            api_routes: Vec::new(),
            data_models: Vec::new(),
            ci_gates: Vec::new(),
        }],
        ..ImpactPacket::default()
    };

    let rules = Rules {
        was_legacy_default: false,
        global: GlobalRules::default(),
        overrides: vec![PathRule {
            pattern: "src/*.rs".to_string(),
            mode: None,
            required_verifications: vec!["cargo check".to_string()],
        }],
        protected_paths: Vec::new(),
    };

    use crate::verify::predict::{PredictedFile, PredictionReason};
    let predicted = vec![PredictedFile {
        path: PathBuf::from("src/other.rs"),
        reason: PredictionReason::Structural,
    }];
    let config = VerifyConfig {
        prefer_nextest: Some(false),
        ..Default::default()
    };
    let profile = crate::platform::repository::RepositoryProfile::default();

    let plan = build_plan(
        &packet,
        &rules,
        &predicted,
        &config,
        &profile,
        std::path::Path::new("."),
    );

    // 'cargo check' is triggered by BOTH the direct change in src/lib.rs
    // AND the predicted impact on src/other.rs. Full scope also appends the
    // fallback full-suite command, so we expect 2 steps.
    assert_eq!(plan.steps.len(), 1);
    let check_step = plan
        .steps
        .iter()
        .find(|s| s.command == "cargo check")
        .expect("cargo check step");
    assert!(check_step.description.contains("From rules"));
    assert!(check_step.description.contains("Predicted impact"));
    assert!(check_step.description.contains(" | "));
}

#[test]
fn test_nextest_has_profile_multi_table_nextest_toml_detects_ci_and_slow() {
    // Regression for 0067/codex P1: str::parse::<toml::Value> failed on real
    // nextest.toml (multi-table), so profile probes were permanently false.
    let content = r#"
[profile.default]
slow-timeout = { period = "60s", terminate-after = 1 }

[profile.ci]
retries = 1

[profile.slow]
default-filter = 'test(/__slow$/)'
"#;
    assert!(nextest_has_profile(content, "ci"));
    assert!(nextest_has_profile(content, "slow"));
    assert!(!nextest_has_profile(content, "compile-fail"));
    assert!(!nextest_has_profile("not toml {{{", "ci"));
}

#[test]
fn test_resolve_default_test_command_with_ci_profile_uses_profile_ci() {
    if !crate::verify::engine::probe_nextest() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let config_dir = dir.path().join(".config");
    std::fs::create_dir_all(&config_dir).expect("mkdir .config");
    std::fs::write(
        config_dir.join("nextest.toml"),
        "[profile.ci]\nretries = 1\n",
    )
    .expect("write nextest.toml");
    let cmd = resolve_default_test_command(Some(true), dir.path());
    assert_eq!(
        cmd, "cargo nextest run --workspace --all-features --profile ci",
        "must detect [profile.ci] via toml::from_str"
    );
}

#[test]
fn test_append_full_tier_commands_emits_slow_and_doctest_not_compile_fail() {
    if !crate::verify::engine::probe_nextest() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let config_dir = dir.path().join(".config");
    std::fs::create_dir_all(&config_dir).expect("mkdir .config");
    std::fs::write(
        config_dir.join("nextest.toml"),
        "[profile.ci]\nretries = 1\n\n[profile.slow]\ndefault-filter = 'test(/__slow$/)'\n",
    )
    .expect("write nextest.toml");

    let mut steps = Vec::new();
    append_full_tier_commands(&mut steps, Some(true), true, dir.path());
    let cmds: Vec<&str> = steps.iter().map(|s| s.command.as_str()).collect();
    assert!(
        cmds.contains(&"cargo nextest run --workspace --all-features --profile slow"),
        "full tier must emit slow profile: {cmds:?}"
    );
    assert!(
        cmds.contains(&"cargo test --workspace --all-features --doc"),
        "full tier must emit doctests: {cmds:?}"
    );
    assert!(
        cmds.iter().all(|c| !c.contains("compile-fail")),
        "full tier must not emit compile-fail after 0067: {cmds:?}"
    );
}

#[test]
fn test_default_command_fallback_when_nextest_disabled() {
    let cmd = resolve_default_test_command(Some(false), std::path::Path::new("."));
    assert_eq!(cmd, "cargo test --workspace --all-features");
}

#[test]
fn test_default_command_nextest_preferred() {
    // On CI/generic runners nextest might not be installed, but the function
    // should probe and fall back gracefully. We verify the command resolves
    // to a concrete default and contains nextest when probe succeeds.
    let cmd = resolve_default_test_command(None, std::path::Path::new("."));
    assert!(!cmd.is_empty(), "default test command must not be empty");
    assert!(
        cmd.starts_with("cargo "),
        "default command should start with cargo: {cmd}"
    );
    if crate::verify::engine::probe_nextest() {
        assert!(
            cmd.contains("nextest"),
            "with nextest installed command should contain nextest: {cmd}"
        );
    } else {
        assert_eq!(cmd, "cargo test --workspace --all-features");
    }
}

#[test]
fn test_build_plan_from_config_empty() {
    let config = VerifyConfig::default();
    assert!(build_plan_from_config(&config).is_none());
}

#[test]
fn test_build_plan_from_config_with_steps() {
    let config = VerifyConfig {
        mode: None,
        steps: vec![
            crate::config::model::VerifyStep {
                description: "Run tests".to_string(),
                command: "cargo test".to_string(),
                timeout_secs: Some(60),
                shell: false,
            },
            crate::config::model::VerifyStep {
                description: String::new(),
                command: "cargo fmt --check".to_string(),
                timeout_secs: None, // uses default_timeout_secs
                shell: false,
            },
        ],
        default_timeout_secs: 120,
        semantic_weight: 0.3,
        prefer_nextest: None,
        suite_timeout_secs: Some(900),
        ..Default::default()
    };
    let plan = build_plan_from_config(&config).unwrap();
    assert_eq!(plan.steps.len(), 2);
    assert_eq!(plan.steps[0].description, "Run tests");
    assert_eq!(plan.steps[0].timeout_secs, 60);
    assert_eq!(plan.steps[0].budget_source.as_deref(), Some("explicit"));
    assert_eq!(plan.steps[1].description, "From config: cargo fmt --check");
    // None timeout_secs should resolve to default_timeout_secs, not the suite key.
    assert_eq!(plan.steps[1].timeout_secs, 120);
    assert_eq!(plan.steps[1].budget_source.as_deref(), Some("explicit"));
}

// ── Scoped selection tests (Tier 1 + Tier 6) ─────────────────────────

#[test]
fn test_touches_shared_infra_cargo_toml() {
    let packet = ImpactPacket {
        changes: vec![ChangedFile {
            path: PathBuf::from("Cargo.toml"),
            ..Default::default()
        }],
        ..ImpactPacket::default()
    };
    assert!(touches_shared_infra(&packet));
}

#[test]
fn test_touches_shared_infra_cli_args() {
    let packet = ImpactPacket {
        changes: vec![ChangedFile {
            path: PathBuf::from("src/cli/args/mod.rs"),
            ..Default::default()
        }],
        ..ImpactPacket::default()
    };
    assert!(touches_shared_infra(&packet));
}

#[test]
fn test_touches_shared_infra_cli_dispatch_verify() {
    let packet = ImpactPacket {
        changes: vec![ChangedFile {
            path: PathBuf::from("src/cli/dispatch/verify.rs"),
            ..Default::default()
        }],
        ..ImpactPacket::default()
    };
    assert!(touches_shared_infra(&packet));
}

#[test]
fn test_touches_shared_infra_config_glob() {
    let packet = ImpactPacket {
        changes: vec![ChangedFile {
            path: PathBuf::from("src/config/model/coverage.rs"),
            ..Default::default()
        }],
        ..ImpactPacket::default()
    };
    assert!(touches_shared_infra(&packet));
}

#[test]
fn test_touches_shared_infra_normal_source() {
    let packet = empty_packet(); // src/main.rs
    assert!(!touches_shared_infra(&packet));
}

#[test]
fn test_touches_shared_infra_migrations() {
    let packet = ImpactPacket {
        changes: vec![ChangedFile {
            path: PathBuf::from("src/state/migrations/m11.rs"),
            ..Default::default()
        }],
        ..ImpactPacket::default()
    };
    assert!(touches_shared_infra(&packet));
}

#[test]
fn test_touches_shared_infra_storage_subdir() {
    let packet = ImpactPacket {
        changes: vec![ChangedFile {
            path: PathBuf::from("src/state/storage/connection.rs"),
            ..Default::default()
        }],
        ..ImpactPacket::default()
    };
    assert!(touches_shared_infra(&packet));
}

#[test]
fn test_test_file_to_nextest_stem() {
    assert_eq!(
        test_file_to_nextest_stem("tests/integration/cli_scan.rs"),
        Some("cli_scan".to_string())
    );
    assert_eq!(
        test_file_to_nextest_stem("tests\\integration\\cli_dead_code.rs"),
        Some("cli_dead_code".to_string())
    );
    assert_eq!(
        test_file_to_nextest_stem("src/lib.rs"),
        Some("lib".to_string())
    );
    assert_eq!(test_file_to_nextest_stem(""), None);
}

#[test]
fn test_query_scoped_test_files_product_path_uses_symbol_name() {
    let packet = ImpactPacket {
        changes: vec![ChangedFile {
            path: PathBuf::from("src/exec/boundary.rs"),
            ..Default::default()
        }],
        ..ImpactPacket::default()
    };
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute(
        "CREATE TABLE test_mapping (test_symbol_id INTEGER, test_file_id INTEGER, \
             tested_symbol_id INTEGER, tested_file_id INTEGER)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE project_files (id INTEGER PRIMARY KEY, file_path TEXT)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE project_symbols (id INTEGER PRIMARY KEY, symbol_name TEXT, file_id INTEGER)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_files (id, file_path) VALUES (1, 'src/exec/boundary.rs')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_symbols (id, symbol_name, file_id) VALUES (10, 'test_basic_execution', 1)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO test_mapping (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id) \
             VALUES (10, 1, 20, 1)",
        [],
    )
    .unwrap();

    let stems = query_scoped_test_files(&conn, &packet).expect("stems");
    assert_eq!(stems, vec!["test_basic_execution".to_string()]);
    assert!(
        !stems.iter().any(|s| s == "boundary"),
        "product-path in-file tests must stem by function name, not file stem: {stems:?}"
    );
    assert_eq!(
        test_file_to_nextest_stem("src/lib.rs"),
        Some("lib".to_string())
    );
}

#[test]
fn test_build_scoped_nextest_command_single() {
    let cmd = build_scoped_nextest_command(&["cli_scan".to_string()]);
    assert_eq!(
        cmd,
        "cargo nextest run --workspace --all-features -E 'test(cli_scan)'"
    );
}

#[test]
fn test_build_scoped_nextest_command_multiple() {
    let cmd =
        build_scoped_nextest_command(&["cli_scan".to_string(), "dead_code_prune".to_string()]);
    assert_eq!(
        cmd,
        "cargo nextest run --workspace --all-features -E 'test(cli_scan) + test(dead_code_prune)'"
    );
}

#[test]
fn scoped_nextest_step_prepares_direct_without_spawn() {
    let command =
        build_scoped_nextest_command(&["cli_scan".to_string(), "dead_code_prune".to_string()]);
    let step = VerificationStep {
        description: "scoped nextest".to_string(),
        command,
        timeout_secs: 5,
        shell: false,
        budget_source: None,
    };
    let prepared = crate::verify::runner::prepare_rule_step(
        &step,
        false,
        &crate::platform::process_policy::ProcessPolicy::default(),
    )
    .expect("quoted filterset must prepare Direct");
    assert_eq!(
        prepared.execution_mode,
        crate::verify::runner::ExecutionMode::Direct
    );
    assert_eq!(prepared.executable, "cargo");
    assert_eq!(
        prepared.args.last().map(String::as_str),
        Some("test(cli_scan) + test(dead_code_prune)")
    );
}

#[test]
fn test_scoped_clippy_and_nextest_share_feature_flags() {
    // §B regression guard: clippy and scoped nextest must share
    // --all-features so cargo does not recompile the dependency graph
    // between the two steps under a different feature resolution.
    let test_stems = vec!["cli_scan".to_string()];
    let nextest_cmd = build_scoped_nextest_command(&test_stems);
    let clippy_cmd = "cargo clippy --all-targets --all-features -- -D warnings";

    assert!(
        nextest_cmd.contains("--all-features"),
        "scoped nextest must carry --all-features, got: {nextest_cmd}"
    );
    assert!(
        nextest_cmd.contains("--workspace"),
        "scoped nextest must carry --workspace, got: {nextest_cmd}"
    );
    assert!(
        clippy_cmd.contains("--all-features"),
        "scoped clippy must carry --all-features, got: {clippy_cmd}"
    );
    // Both must carry --all-features (the cache-buster was that nextest lacked it).
    // clippy uses --all-targets, nextest uses --workspace — different selection
    // scopes, but the feature resolution must be identical.
}

#[test]
fn test_build_plan_scoped_full_scope_uses_build_plan() {
    let packet = empty_packet();
    let rules = Rules::default();
    let layout = crate::state::layout::Layout::new(".");
    let plan = build_plan_scoped(
        &packet,
        &rules,
        &[],
        &crate::config::model::VerifyConfig::default(),
        &crate::platform::repository::RepositoryProfile::default(),
        VerifyScope::Full,
        None,
        &layout,
    );
    // Full scope → falls through to build_plan → default cargo test command.
    assert_eq!(plan.steps.len(), 2);
}

#[test]
fn test_build_plan_scoped_fast_no_conn_refuses() {
    let packet = empty_packet();
    let rules = Rules::default();
    let layout = crate::state::layout::Layout::new(".");
    let plan = build_plan_scoped(
        &packet,
        &rules,
        &[],
        &crate::config::model::VerifyConfig::default(),
        &rust_profile(),
        VerifyScope::Fast,
        None,
        &layout,
    );
    // No connection → MappingRefuse (not silent full).
    assert!(plan.refused);
    assert!(plan.steps.is_empty());
    let reason = plan.fallback_reason.as_deref().unwrap_or("");
    assert!(
        reason.contains("refusing full suite"),
        "expected refuse reason, got {reason}"
    );
    assert!(reason.contains("test_mapping unavailable"));
}

#[test]
fn test_build_plan_scoped_fast_shared_infra_falls_back() {
    let packet = ImpactPacket {
        changes: vec![ChangedFile {
            path: PathBuf::from("Cargo.toml"),
            ..Default::default()
        }],
        ..ImpactPacket::default()
    };
    let rules = Rules::default();
    // Even with a conn, shared infra → full plan.
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    let layout = crate::state::layout::Layout::new(".");
    let plan = build_plan_scoped(
        &packet,
        &rules,
        &[],
        &crate::config::model::VerifyConfig::default(),
        &crate::platform::repository::RepositoryProfile::default(),
        VerifyScope::Fast,
        Some(&conn),
        &layout,
    );
    // SharedInfra still full (justified).
    assert!(!plan.refused);
    assert_eq!(plan.steps.len(), 2);
    assert!(
        plan.fallback_reason
            .as_deref()
            .unwrap_or("")
            .contains("shared infrastructure"),
        "expected fallback reason to mention shared infrastructure, got {:?}",
        plan.fallback_reason
    );
    assert!(
        plan.fallback_reason
            .as_deref()
            .unwrap_or("")
            .contains("running full"),
        "shared infra should announce running full, got {:?}",
        plan.fallback_reason
    );
}

#[test]
fn test_build_plan_scoped_fast_empty_test_mapping_refuses() {
    let packet = empty_packet(); // src/main.rs, not shared infra
    let rules = Rules::default();
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    // Create the test_mapping table but leave it empty.
    conn.execute(
        "CREATE TABLE test_mapping (test_symbol_id INTEGER, test_file_id INTEGER, \
             tested_symbol_id INTEGER, tested_file_id INTEGER)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE project_files (id INTEGER PRIMARY KEY, file_path TEXT)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE project_symbols (id INTEGER PRIMARY KEY, symbol_name TEXT, file_id INTEGER)",
        [],
    )
    .unwrap();
    let layout = crate::state::layout::Layout::new(".");
    let plan = build_plan_scoped(
        &packet,
        &rules,
        &[],
        &crate::config::model::VerifyConfig::default(),
        &rust_profile(),
        VerifyScope::Fast,
        Some(&conn),
        &layout,
    );
    // Empty mapping → MappingRefuse (0135 / 0145 Empty class).
    assert!(plan.refused);
    assert!(plan.steps.is_empty());
    let reason = plan.fallback_reason.as_deref().unwrap_or("");
    assert!(
        reason.contains("refusing full suite"),
        "expected refuse reason, got {reason}"
    );
    assert!(
        reason.contains("test_mapping is empty")
            || reason.contains("test_mapping is stale or empty")
            || reason.contains("test_mapping has no mappings for the changed files")
            || reason.contains("test_mapping unavailable"),
        "expected fallback reason to explain mapping unavailability, got {:?}",
        plan.fallback_reason
    );
}

#[test]
fn test_build_plan_scoped_fast_empty_changes_cheap_plan() {
    let packet = ImpactPacket::default(); // changes empty
    let rules = Rules::default();
    let layout = crate::state::layout::Layout::new(".");
    let rust_profile = crate::platform::repository::RepositoryProfile {
        rust: Some(crate::platform::repository::RustProfile {
            is_virtual_workspace: false,
        }),
        ..Default::default()
    };
    let plan = build_plan_scoped(
        &packet,
        &rules,
        &[],
        &crate::config::model::VerifyConfig::default(),
        &rust_profile,
        VerifyScope::Fast,
        None,
        &layout,
    );
    assert!(!plan.refused);
    assert_eq!(plan.steps.len(), 2);
    assert!(plan.steps.iter().any(|s| s.command.contains("fmt")));
    assert!(plan.steps.iter().any(|s| s.command.contains("clippy")));
    assert!(
        !plan
            .steps
            .iter()
            .any(|s| s.command.contains("nextest") || s.command.contains("cargo test")),
        "EmptyChanges must not schedule full/scoped tests, got {:?}",
        plan.steps
    );
}

#[test]
fn test_build_plan_scoped_fast_empty_changes_non_rust_no_steps() {
    // Missing packet / empty changes on a non-Rust repo must not invent cargo.
    let packet = ImpactPacket::default();
    let rules = Rules::default();
    let layout = crate::state::layout::Layout::new(".");
    let plan = build_plan_scoped(
        &packet,
        &rules,
        &[],
        &crate::config::model::VerifyConfig::default(),
        &crate::platform::repository::RepositoryProfile::default(),
        VerifyScope::Fast,
        None,
        &layout,
    );
    assert!(!plan.refused);
    assert!(
        plan.steps.is_empty(),
        "non-Rust EmptyChanges must not schedule cargo, got {:?}",
        plan.steps
    );
    assert!(plan.fallback_reason.is_none());
}

#[test]
fn test_build_plan_scoped_fast_allow_full_fallback_empty_mapping() {
    let packet = empty_packet();
    let rules = Rules::default();
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute(
        "CREATE TABLE test_mapping (test_symbol_id INTEGER, test_file_id INTEGER, \
             tested_symbol_id INTEGER, tested_file_id INTEGER)",
        [],
    )
    .unwrap();
    let layout = crate::state::layout::Layout::new(".");
    let plan = build_plan_scoped_with_options(
        &packet,
        &rules,
        &[],
        &crate::config::model::VerifyConfig::default(),
        &crate::platform::repository::RepositoryProfile::default(),
        VerifyScope::Fast,
        Some(&conn),
        &layout,
        false,
        true, // allow_full_fallback
    );
    assert!(!plan.refused);
    assert_eq!(plan.steps.len(), 2);
    let reason = plan.fallback_reason.as_deref().unwrap_or("");
    assert!(
        reason.contains("running full"),
        "allow_full_fallback should announce running full, got {reason}"
    );
}

#[test]
fn test_build_plan_scoped_fast_allow_full_fallback_empty_mapping_rust_profile() {
    let packet = empty_packet();
    let rules = Rules::default();
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute(
        "CREATE TABLE test_mapping (test_symbol_id INTEGER, test_file_id INTEGER, \
             tested_symbol_id INTEGER, tested_file_id INTEGER)",
        [],
    )
    .unwrap();
    let layout = crate::state::layout::Layout::new(".");
    let plan = build_plan_scoped_with_options(
        &packet,
        &rules,
        &[],
        &crate::config::model::VerifyConfig::default(),
        &rust_profile(),
        VerifyScope::Fast,
        Some(&conn),
        &layout,
        false,
        true, // allow_full_fallback
    );
    assert!(!plan.refused);
    let reason = plan.fallback_reason.as_deref().unwrap_or("");
    assert!(reason.contains("running full"), "{reason}");
    assert!(reason.contains("test_mapping is empty"), "{reason}");
    assert!(
        plan.steps
            .iter()
            .any(|s| s.command == "cargo fmt --all -- --check"),
        "{:?}",
        plan.steps
    );
    assert!(
        plan.steps
            .iter()
            .any(|s| s.command.contains("cargo clippy")),
        "{:?}",
        plan.steps
    );
}

fn seeded_mapping_conn(source: &str, test: &str, head: &str) -> rusqlite::Connection {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE test_mapping (test_symbol_id INTEGER, test_file_id INTEGER,
             tested_symbol_id INTEGER, tested_file_id INTEGER);
         CREATE TABLE project_files (id INTEGER PRIMARY KEY, file_path TEXT);
         CREATE TABLE project_symbols (id INTEGER PRIMARY KEY, symbol_name TEXT, file_id INTEGER);
         CREATE TABLE index_metadata (key TEXT PRIMARY KEY, value TEXT);",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO index_metadata (key, value) VALUES ('head_hash', ?1)",
        [head],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_files (id, file_path) VALUES (1, ?1)",
        [source],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_files (id, file_path) VALUES (2, ?1)",
        [test],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO test_mapping (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id) \
             VALUES (10, 2, 20, 1)",
        [],
    )
    .unwrap();
    conn
}

#[test]
fn test_build_plan_scoped_fast_with_mappings_non_rust_refuses_without_cargo() {
    let (_tmp, root) = foreign_fixture(&[("package.json", "{\"name\":\"fx\"}\n")]);
    let packet = ImpactPacket {
        head_hash: Some("matched-head".to_string()),
        changes: vec![ChangedFile {
            path: PathBuf::from("src/invoice.ts"),
            ..Default::default()
        }],
        ..ImpactPacket::default()
    };
    let conn = seeded_mapping_conn("src/invoice.ts", "tests/invoice.test.ts", "matched-head");
    let plan = plan_at(
        &root,
        &packet,
        Some(&conn),
        &crate::platform::repository::RepositoryProfile::default(),
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    let reason = plan.fallback_reason.as_deref().unwrap_or("");
    assert!(reason.contains("no Rust project"), "{reason}");
    assert!(reason.contains("--scope full"), "{reason}");
    assert!(reason.contains("refusing full suite"), "{reason}");
    assert!(!reason.contains("test_mapping"), "{reason}");
}

#[test]
fn test_build_plan_scoped_fast_non_rust_allow_full_fallback_runs_profile_plan() {
    let (_tmp, root) = foreign_fixture(&[("package.json", "{\"name\":\"fx\"}\n")]);
    let packet = ImpactPacket {
        head_hash: Some("matched-head".to_string()),
        changes: vec![ChangedFile {
            path: PathBuf::from("src/invoice.ts"),
            ..Default::default()
        }],
        ..ImpactPacket::default()
    };
    let conn = seeded_mapping_conn("src/invoice.ts", "tests/invoice.test.ts", "matched-head");
    let profile = crate::platform::repository::RepositoryProfile {
        node: Some(crate::platform::repository::NodeProfile {
            package_manager: crate::platform::repository::NodePackageManager::Npm,
            scripts: ["lint", "test:ci", "build"]
                .into_iter()
                .map(String::from)
                .collect(),
            workspaces_declared: false,
        }),
        ..Default::default()
    };
    let layout = crate::state::layout::Layout::new(&root);
    let plan = build_plan_scoped_with_options(
        &packet,
        &Rules::default(),
        &[],
        &crate::config::model::VerifyConfig::default(),
        &profile,
        VerifyScope::Fast,
        Some(&conn),
        &layout,
        false,
        true, // allow_full_fallback
    );
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    let reason = plan.fallback_reason.as_deref().unwrap_or("");
    assert_eq!(
        plan.fallback_reason.as_deref(),
        Some(node_running_full(NODE_NO_RUNNER).as_str())
    );
    assert!(reason.contains("running full"), "{reason}");
    for expected in [
        "git diff --check",
        "npm run lint",
        "npm run test:ci",
        "npm run build",
    ] {
        assert!(
            plan.steps.iter().any(|s| s.command == expected),
            "missing {expected}: {:?}",
            plan.steps
        );
    }
    assert!(
        !plan.steps.iter().any(|s| s.command.contains("cargo")),
        "{:?}",
        plan.steps
    );
}

#[test]
fn test_build_plan_scoped_fast_nested_crates_present_keeps_scoped_cargo_plan() {
    let (_tmp, root) = foreign_fixture(&[
        (
            "backend/Cargo.toml",
            "[package]\nname = \"fx\"\nversion = \"0.1.0\"\n",
        ),
        ("backend/src/lib.rs", "pub fn a() -> u32 { 1 }\n"),
    ]);
    let packet = ImpactPacket {
        head_hash: Some("matched-head".to_string()),
        changes: vec![ChangedFile {
            path: PathBuf::from("backend/src/lib.rs"),
            ..Default::default()
        }],
        ..ImpactPacket::default()
    };
    let conn = seeded_mapping_conn(
        "backend/src/lib.rs",
        "backend/tests/lib_it.rs",
        "matched-head",
    );
    let plan = super::scoped::build_plan_scoped_with_rust_crates(
        &packet,
        &Rules::default(),
        &[],
        &crate::config::model::VerifyConfig::default(),
        &crate::platform::repository::RepositoryProfile::default(),
        VerifyScope::Fast,
        Some(&conn),
        &crate::state::layout::Layout::new(&root),
        false,
        false,
        Some(super::embedded::RustCrates::Present),
    );
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    assert_eq!(plan.steps.len(), 3, "{:?}", plan.steps);
    assert!(
        plan.steps
            .iter()
            .any(|s| s.command == "cargo fmt --all -- --check"),
        "{:?}",
        plan.steps
    );
    assert!(
        plan.steps
            .iter()
            .any(|s| s.command.contains("cargo clippy")),
        "{:?}",
        plan.steps
    );
    let nextest = nextest_step(&plan).expect("scoped nextest");
    assert!(
        nextest.command.contains("test(lib_it)"),
        "{}",
        nextest.command
    );
}

#[test]
fn test_build_plan_scoped_fast_nested_crates_unprobed_memo_refuses_without_cargo() {
    let (_tmp, root) = foreign_fixture(&[
        (
            "backend/Cargo.toml",
            "[package]\nname = \"fx\"\nversion = \"0.1.0\"\n",
        ),
        ("backend/src/lib.rs", "pub fn a() -> u32 { 1 }\n"),
    ]);
    let packet = ImpactPacket {
        head_hash: Some("matched-head".to_string()),
        changes: vec![ChangedFile {
            path: PathBuf::from("backend/src/lib.rs"),
            ..Default::default()
        }],
        ..ImpactPacket::default()
    };
    let conn = seeded_mapping_conn(
        "backend/src/lib.rs",
        "backend/tests/lib_it.rs",
        "matched-head",
    );
    let plan = plan_at(
        &root,
        &packet,
        Some(&conn),
        &crate::platform::repository::RepositoryProfile::default(),
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    let reason = plan.fallback_reason.as_deref().unwrap_or("");
    assert!(reason.contains("no Rust project"), "{reason}");
}

#[test]
fn test_classify_fast_plan_prefix_no_rust_guard_follows_refusal_only_and_allow() {
    let (_tmp, root) = foreign_fixture(&[("package.json", "{\"name\":\"fx\"}\n")]);
    let packet = packet_with_paths(&["src/invoice.ts"]);
    for (refusal_only, allow_full_fallback, expected) in [
        (false, false, "refused"),
        (false, true, "full"),
        (true, false, "refused"),
        (true, true, "deferred"),
    ] {
        let prefix = classify_fast_plan_prefix(
            &packet,
            &Rules::default(),
            &[],
            &crate::config::model::VerifyConfig::default(),
            &crate::platform::repository::RepositoryProfile::default(),
            root.as_std_path(),
            allow_full_fallback,
            refusal_only,
            None,
        );
        let actual = match &prefix {
            FastPlanPrefix::Terminal(plan) if plan.refused => {
                let reason = plan.fallback_reason.as_deref().unwrap_or("");
                assert!(reason.contains("no Rust project"), "{reason}");
                "refused"
            }
            FastPlanPrefix::Terminal(plan) => {
                let reason = plan.fallback_reason.as_deref().unwrap_or("");
                assert!(reason.contains("no Rust project"), "{reason}");
                "full"
            }
            FastPlanPrefix::Deferred => "deferred",
            FastPlanPrefix::Mapping(_) => "mapping",
        };
        assert_eq!(
            actual, expected,
            "refusal_only={refusal_only} allow_full_fallback={allow_full_fallback}"
        );
    }
}

#[test]
fn test_build_plan_scoped_fast_with_mappings_emits_scoped_command() {
    // Head match + non-empty mapping + stems → ScopedOk (3 steps).
    let packet = ImpactPacket {
        head_hash: Some("matched-head".to_string()),
        changes: vec![ChangedFile {
            path: PathBuf::from("src/commands/hotspots.rs"),
            ..Default::default()
        }],
        ..ImpactPacket::default()
    };
    let rules = Rules::default();
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute(
        "CREATE TABLE test_mapping (test_symbol_id INTEGER, test_file_id INTEGER, \
             tested_symbol_id INTEGER, tested_file_id INTEGER)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE project_files (id INTEGER PRIMARY KEY, file_path TEXT)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE project_symbols (id INTEGER PRIMARY KEY, symbol_name TEXT, file_id INTEGER)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE index_metadata (key TEXT PRIMARY KEY, value TEXT)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO index_metadata (key, value) VALUES ('head_hash', 'matched-head')",
        [],
    )
    .unwrap();
    // src/commands/hotspots.rs is file id 1.
    conn.execute(
        "INSERT INTO project_files (id, file_path) VALUES (1, 'src/commands/hotspots.rs')",
        [],
    )
    .unwrap();
    // tests/integration/cli_hotspots.rs is the test file, id 2.
    conn.execute(
        "INSERT INTO project_files (id, file_path) VALUES (2, 'tests/integration/cli_hotspots.rs')",
        [],
    )
    .unwrap();
    // Map: tested_file_id=1 (hotspots.rs) → test_file_id=2 (cli_hotspots.rs).
    conn.execute(
        "INSERT INTO test_mapping (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id) \
             VALUES (10, 2, 20, 1)",
        [],
    )
    .unwrap();

    let layout = crate::state::layout::Layout::new(".");
    let plan = build_plan_scoped(
        &packet,
        &rules,
        &[],
        &crate::config::model::VerifyConfig::default(),
        &rust_profile(),
        VerifyScope::Fast,
        Some(&conn),
        &layout,
    );
    // Should produce 3 steps: fmt, clippy, scoped test command.
    assert!(!plan.refused);
    assert_eq!(plan.steps.len(), 3);
    assert!(plan.steps.iter().any(|s| s.command.contains("fmt")));
    assert!(plan.steps.iter().any(|s| s.command.contains("clippy")));
    let scoped_step = plan
        .steps
        .iter()
        .find(|s| {
            s.command
                .contains("nextest run --workspace --all-features -E")
        })
        .expect("scoped nextest command");
    assert!(
        scoped_step.command.contains("test(cli_hotspots)"),
        "expected cli_hotspots in command, got: {}",
        scoped_step.command
    );
    assert!(
        scoped_step.command.contains("--all-features"),
        "scoped nextest must carry --all-features, got: {}",
        scoped_step.command
    );
}

#[test]
fn test_build_plan_scoped_head_mismatch_with_stems_refuses() {
    // 0145: HeadMismatch + stems + !auto_index still attempts one repair.
    // Hermetic in-memory conn stays HeadMismatch after repair (repair opens
    // real layout storage, not this conn) → still refuse with head-lag
    // message — never silent ScopedOk on stems alone.
    let packet = ImpactPacket {
        head_hash: Some("new-hash".to_string()),
        changes: vec![ChangedFile {
            path: PathBuf::from("src/commands/hotspots.rs"),
            ..Default::default()
        }],
        ..ImpactPacket::default()
    };
    let rules = Rules::default();
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute(
        "CREATE TABLE test_mapping (test_symbol_id INTEGER, test_file_id INTEGER, \
             tested_symbol_id INTEGER, tested_file_id INTEGER)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE project_files (id INTEGER PRIMARY KEY, file_path TEXT)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE index_metadata (key TEXT PRIMARY KEY, value TEXT)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO index_metadata (key, value) VALUES ('head_hash', 'old-hash')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_files (id, file_path) VALUES (1, 'src/commands/hotspots.rs')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_files (id, file_path) VALUES (2, 'tests/integration/cli_hotspots.rs')",
        [],
    )
    .unwrap();
    // Stems would exist if trusted — mapping non-empty for the changed file.
    conn.execute(
        "INSERT INTO test_mapping (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id) \
             VALUES (10, 2, 20, 1)",
        [],
    )
    .unwrap();

    // Temp layout so repair does not open the real engine .ledgerful.
    let tmp = tempfile::tempdir().unwrap();
    let root = camino::Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
    let layout = crate::state::layout::Layout::new(&root);
    let plan = build_plan_scoped_with_options(
        &packet,
        &rules,
        &[],
        &crate::config::model::VerifyConfig::default(),
        &rust_profile(),
        VerifyScope::Fast,
        Some(&conn),
        &layout,
        false, // !auto_index — HeadMismatch still attempts repair
        false, // !allow_full_fallback
    );
    assert!(
        plan.refused,
        "head mismatch after failed/ineffective repair must refuse, not ScopedOk; steps={:?}",
        plan.steps
    );
    assert!(
        plan.steps.is_empty(),
        "refused plan must have empty steps, got {:?}",
        plan.steps
    );
    let reason = plan.fallback_reason.as_deref().unwrap_or("");
    assert!(
        reason.contains("head_hash lags HEAD")
            || reason.contains("auto-index failed")
            || reason.contains("head_hash"),
        "expected head-lag remediation, got: {reason}"
    );
    assert!(
        reason.contains("refusing full suite"),
        "must refuse full, got: {reason}"
    );
}

#[test]
fn test_should_attempt_mapping_repair_behavior_table() {
    // Full 0145 gate matrix for pure repair decision.
    assert!(!should_attempt_mapping_repair(MappingFreshness::Ok, false));
    assert!(!should_attempt_mapping_repair(MappingFreshness::Ok, true));
    assert!(should_attempt_mapping_repair(
        MappingFreshness::HeadMismatch,
        false
    ));
    assert!(should_attempt_mapping_repair(
        MappingFreshness::HeadMismatch,
        true
    ));
    assert!(!should_attempt_mapping_repair(
        MappingFreshness::Empty,
        false
    ));
    assert!(should_attempt_mapping_repair(MappingFreshness::Empty, true));
    assert!(!should_attempt_mapping_repair(
        MappingFreshness::PacketHeadMissing,
        false
    ));
    assert!(should_attempt_mapping_repair(
        MappingFreshness::PacketHeadMissing,
        true
    ));
}

#[test]
fn test_build_plan_scoped_head_match_with_stems_scoped_ok_without_auto_index() {
    // 0145 F-001: packet head == index head, non-empty mapping + stems,
    // auto_index=false → ScopedOk (not refuse, nextest present).
    // Proves the post-repair success state under !auto_index when heads
    // already match (repair not needed; gate falls through to stems).
    let packet = ImpactPacket {
        head_hash: Some("matched-head".to_string()),
        changes: vec![ChangedFile {
            path: PathBuf::from("src/commands/hotspots.rs"),
            ..Default::default()
        }],
        ..ImpactPacket::default()
    };
    let rules = Rules::default();
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute(
        "CREATE TABLE test_mapping (test_symbol_id INTEGER, test_file_id INTEGER, \
             tested_symbol_id INTEGER, tested_file_id INTEGER)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE project_files (id INTEGER PRIMARY KEY, file_path TEXT)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE index_metadata (key TEXT PRIMARY KEY, value TEXT)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO index_metadata (key, value) VALUES ('head_hash', 'matched-head')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_files (id, file_path) VALUES (1, 'src/commands/hotspots.rs')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_files (id, file_path) VALUES (2, 'tests/integration/cli_hotspots.rs')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO test_mapping (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id) \
             VALUES (10, 2, 20, 1)",
        [],
    )
    .unwrap();

    let layout = crate::state::layout::Layout::new(".");
    let plan = build_plan_scoped_with_options(
        &packet,
        &rules,
        &[],
        &crate::config::model::VerifyConfig::default(),
        &rust_profile(),
        VerifyScope::Fast,
        Some(&conn),
        &layout,
        false, // !auto_index
        false,
    );
    assert!(
        !plan.refused,
        "head match + stems + !auto_index must ScopedOk, not refuse; reason={:?}",
        plan.fallback_reason
    );
    assert!(
        plan.steps.iter().any(|s| s.command.contains("nextest")),
        "ScopedOk must schedule nextest, got {:?}",
        plan.steps
    );
    assert!(plan.fallback_reason.is_none());
}

#[test]
fn test_build_plan_scoped_head_mismatch_repaired_file_backed_scoped_ok() {
    // 0145 F-001 preferred: file-backed sqlite shared by conn.
    // Populate HeadMismatch → manually set index head = packet head
    // (simulates successful store_index_metadata after repair) →
    // build_plan with !auto_index → ScopedOk.
    // Proves Ok path after lag is fixed without full incremental_index.
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("ledger.db");
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute(
        "CREATE TABLE test_mapping (test_symbol_id INTEGER, test_file_id INTEGER, \
             tested_symbol_id INTEGER, tested_file_id INTEGER)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE project_files (id INTEGER PRIMARY KEY, file_path TEXT)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE index_metadata (key TEXT PRIMARY KEY, value TEXT)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO index_metadata (key, value) VALUES ('head_hash', 'old-hash')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_files (id, file_path) VALUES (1, 'src/commands/hotspots.rs')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_files (id, file_path) VALUES (2, 'tests/integration/cli_hotspots.rs')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO test_mapping (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id) \
             VALUES (10, 2, 20, 1)",
        [],
    )
    .unwrap();

    let packet = ImpactPacket {
        head_hash: Some("new-hash".to_string()),
        changes: vec![ChangedFile {
            path: PathBuf::from("src/commands/hotspots.rs"),
            ..Default::default()
        }],
        ..ImpactPacket::default()
    };
    assert_eq!(
        classify_test_mapping_freshness(&conn, &packet),
        MappingFreshness::HeadMismatch,
        "precondition: lag must classify as HeadMismatch"
    );
    assert!(
        should_attempt_mapping_repair(MappingFreshness::HeadMismatch, false),
        "HeadMismatch must attempt repair under !auto_index"
    );

    // Simulate successful repair writing matching head (store_index_metadata).
    conn.execute(
        "UPDATE index_metadata SET value = 'new-hash' WHERE key = 'head_hash'",
        [],
    )
    .unwrap();
    assert_eq!(
        classify_test_mapping_freshness(&conn, &packet),
        MappingFreshness::Ok,
        "post-repair heads must match"
    );

    let rules = Rules::default();
    let root = camino::Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
    let layout = crate::state::layout::Layout::new(&root);
    let plan = build_plan_scoped_with_options(
        &packet,
        &rules,
        &[],
        &crate::config::model::VerifyConfig::default(),
        &rust_profile(),
        VerifyScope::Fast,
        Some(&conn),
        &layout,
        false, // !auto_index — lag already repaired; gate trusts stems
        false,
    );
    assert!(
        !plan.refused,
        "post-repair Ok + stems must ScopedOk under !auto_index; reason={:?}",
        plan.fallback_reason
    );
    assert!(
        plan.steps.iter().any(|s| s.command.contains("nextest")),
        "ScopedOk must schedule nextest, got {:?}",
        plan.steps
    );
    assert!(plan.fallback_reason.is_none());
}

#[test]
fn test_verify_scope_display() {
    assert_eq!(format!("{}", VerifyScope::Fast), "fast");
    assert_eq!(format!("{}", VerifyScope::Full), "full");
}

#[test]
fn test_verify_scope_default_is_full() {
    assert_eq!(VerifyScope::default(), VerifyScope::Full);
}

fn seed_mapping_row(conn: &rusqlite::Connection) {
    conn.execute(
        "CREATE TABLE test_mapping (test_symbol_id INTEGER, test_file_id INTEGER, \
             tested_symbol_id INTEGER, tested_file_id INTEGER)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO test_mapping (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id) \
             VALUES (1, 1, 1, 1)",
        [],
    )
    .unwrap();
}

fn seed_index_head(conn: &rusqlite::Connection, head: &str) {
    conn.execute(
        "CREATE TABLE index_metadata (key TEXT PRIMARY KEY, value TEXT)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO index_metadata (key, value) VALUES ('head_hash', ?1)",
        [head],
    )
    .unwrap();
}

#[test]
fn test_classify_test_mapping_freshness_empty() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute(
        "CREATE TABLE test_mapping (test_symbol_id INTEGER, test_file_id INTEGER, \
             tested_symbol_id INTEGER, tested_file_id INTEGER)",
        [],
    )
    .unwrap();
    let packet = ImpactPacket::default();
    assert_eq!(
        classify_test_mapping_freshness(&conn, &packet),
        MappingFreshness::Empty
    );
    assert!(is_test_mapping_stale(&conn, &packet));
}

#[test]
fn test_classify_test_mapping_freshness_ok_heads_match() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    seed_mapping_row(&conn);
    seed_index_head(&conn, "current-hash");
    let packet = ImpactPacket {
        head_hash: Some("current-hash".to_string()),
        ..ImpactPacket::default()
    };
    assert_eq!(
        classify_test_mapping_freshness(&conn, &packet),
        MappingFreshness::Ok
    );
    assert!(!is_test_mapping_stale(&conn, &packet));
}

#[test]
fn test_classify_test_mapping_freshness_head_mismatch() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    seed_mapping_row(&conn);
    seed_index_head(&conn, "old-hash");
    let packet = ImpactPacket {
        head_hash: Some("new-hash".to_string()),
        ..ImpactPacket::default()
    };
    assert_eq!(
        classify_test_mapping_freshness(&conn, &packet),
        MappingFreshness::HeadMismatch
    );
    assert!(is_test_mapping_stale(&conn, &packet));
}

#[test]
fn test_classify_test_mapping_freshness_packet_head_missing() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    seed_mapping_row(&conn);
    seed_index_head(&conn, "indexed");
    let packet = ImpactPacket {
        head_hash: None,
        ..ImpactPacket::default()
    };
    assert_eq!(
        classify_test_mapping_freshness(&conn, &packet),
        MappingFreshness::PacketHeadMissing
    );
    assert!(is_test_mapping_stale(&conn, &packet));
}

#[test]
fn test_classify_test_mapping_freshness_indexed_head_missing_ok() {
    // B2: indexed head missing + count>0 → Ok (allow stem query).
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    seed_mapping_row(&conn);
    // No index_metadata table / no head_hash row.
    let packet = ImpactPacket {
        head_hash: Some("any-hash".to_string()),
        ..ImpactPacket::default()
    };
    assert_eq!(
        classify_test_mapping_freshness(&conn, &packet),
        MappingFreshness::Ok
    );
    assert!(!is_test_mapping_stale(&conn, &packet));
}

#[test]
fn test_classify_test_mapping_freshness_both_heads_missing_ok() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    seed_mapping_row(&conn);
    let packet = ImpactPacket {
        head_hash: None,
        ..ImpactPacket::default()
    };
    assert_eq!(
        classify_test_mapping_freshness(&conn, &packet),
        MappingFreshness::Ok
    );
    assert!(!is_test_mapping_stale(&conn, &packet));
}

#[test]
fn test_classify_test_mapping_freshness_missing_table_empty() {
    // Query Err / missing tables → Empty (degrade, no panic).
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    let packet = ImpactPacket::default();
    assert_eq!(
        classify_test_mapping_freshness(&conn, &packet),
        MappingFreshness::Empty
    );
}

// Thin-wrapper regressions (same matrix as classify_*).
#[test]
fn test_is_test_mapping_stale_empty_mapping() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute(
        "CREATE TABLE test_mapping (test_symbol_id INTEGER, test_file_id INTEGER, \
             tested_symbol_id INTEGER, tested_file_id INTEGER)",
        [],
    )
    .unwrap();
    let packet = ImpactPacket::default();
    assert!(is_test_mapping_stale(&conn, &packet));
}

#[test]
fn test_is_test_mapping_stale_head_hash_mismatch() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    seed_mapping_row(&conn);
    seed_index_head(&conn, "old-hash");
    let packet = ImpactPacket {
        head_hash: Some("new-hash".to_string()),
        ..ImpactPacket::default()
    };
    assert!(is_test_mapping_stale(&conn, &packet));
}

#[test]
fn test_is_test_mapping_stale_head_hash_matches() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    seed_mapping_row(&conn);
    seed_index_head(&conn, "current-hash");
    let packet = ImpactPacket {
        head_hash: Some("current-hash".to_string()),
        ..ImpactPacket::default()
    };
    assert!(!is_test_mapping_stale(&conn, &packet));
}

#[test]
fn test_is_test_mapping_stale_missing_index_head_not_force_stale() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    seed_mapping_row(&conn);
    let packet = ImpactPacket {
        head_hash: Some("any-hash".to_string()),
        ..ImpactPacket::default()
    };
    assert!(!is_test_mapping_stale(&conn, &packet));
}

#[test]
fn test_is_test_mapping_stale_missing_packet_head_conservative() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    seed_mapping_row(&conn);
    seed_index_head(&conn, "indexed");
    let packet = ImpactPacket {
        head_hash: None,
        ..ImpactPacket::default()
    };
    assert!(is_test_mapping_stale(&conn, &packet));
}

#[test]
fn test_run_incremental_index_does_not_overwrite_head_with_packet() {
    // DoD-6 source guard: repair must not write packet.head_hash over
    // store_index_metadata's current git HEAD.
    let src = include_str!("scoped.rs");
    let fn_start = src
        .find("fn run_incremental_index_for_changed_files")
        .expect("repair helper present");
    let body = &src[fn_start..];
    let fn_end = body
        .find("\nfn ")
        .or_else(|| body.find("\n#[derive"))
        .unwrap_or(body.len().min(2500));
    let body = &body[..fn_end];
    assert!(
        !body.contains("INSERT OR REPLACE INTO index_metadata"),
        "run_incremental_index_for_changed_files must not overwrite head_hash from packet"
    );
    assert!(
        body.contains("_packet") || body.contains("store_index_metadata"),
        "repair helper should document trust of store_index_metadata / unused packet head"
    );
}

#[test]
fn test_build_plan_scoped_missing_index_head_with_stems_scoped_ok() {
    // Missing index head_hash + count>0 + stems → ScopedOk (not force-stale).
    let packet = ImpactPacket {
        head_hash: Some("packet-head".to_string()),
        changes: vec![ChangedFile {
            path: PathBuf::from("src/commands/hotspots.rs"),
            ..Default::default()
        }],
        ..ImpactPacket::default()
    };
    let rules = Rules::default();
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute(
        "CREATE TABLE test_mapping (test_symbol_id INTEGER, test_file_id INTEGER, \
             tested_symbol_id INTEGER, tested_file_id INTEGER)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE project_files (id INTEGER PRIMARY KEY, file_path TEXT)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_files (id, file_path) VALUES (1, 'src/commands/hotspots.rs')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_files (id, file_path) VALUES (2, 'tests/integration/cli_hotspots.rs')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO test_mapping (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id) \
             VALUES (10, 2, 20, 1)",
        [],
    )
    .unwrap();
    // No head_hash in index_metadata.
    let layout = crate::state::layout::Layout::new(".");
    let plan = build_plan_scoped(
        &packet,
        &rules,
        &[],
        &crate::config::model::VerifyConfig::default(),
        &rust_profile(),
        VerifyScope::Fast,
        Some(&conn),
        &layout,
    );
    assert!(!plan.refused);
    assert_eq!(plan.steps.len(), 3);
    assert!(plan.fallback_reason.is_none());
}

#[test]
fn test_build_plan_scoped_fast_auto_index_failure_refuses() {
    let packet = ImpactPacket {
        head_hash: Some("abc123".to_string()),
        changes: vec![ChangedFile {
            path: PathBuf::from("src/main.rs"),
            ..Default::default()
        }],
        ..ImpactPacket::default()
    };
    let rules = Rules::default();
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    // Create the tables so is_test_mapping_stale sees an empty mapping.
    conn.execute(
        "CREATE TABLE test_mapping (test_symbol_id INTEGER, test_file_id INTEGER, \
             tested_symbol_id INTEGER, tested_file_id INTEGER)",
        [],
    )
    .unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let root = camino::Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
    let layout = crate::state::layout::Layout::new(&root);
    let plan = build_plan_scoped_with_options(
        &packet,
        &rules,
        &[],
        &crate::config::model::VerifyConfig::default(),
        &rust_profile(),
        VerifyScope::Fast,
        Some(&conn),
        &layout,
        true,
        false, // no allow_full_fallback
    );
    assert!(plan.refused);
    assert!(plan.steps.is_empty());
    let reason = plan.fallback_reason.as_deref().unwrap_or("");
    assert!(
        reason.contains("auto-index failed"),
        "expected fallback reason to mention auto-index failure, got: {reason}"
    );
    assert!(
        reason.contains("refusing full suite"),
        "auto-index fail must refuse (not running full), got: {reason}"
    );
}

#[test]
fn test_build_plan_scoped_fast_auto_index_failure_with_allow_runs_full() {
    let packet = ImpactPacket {
        head_hash: Some("abc123".to_string()),
        changes: vec![ChangedFile {
            path: PathBuf::from("src/main.rs"),
            ..Default::default()
        }],
        ..ImpactPacket::default()
    };
    let rules = Rules::default();
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute(
        "CREATE TABLE test_mapping (test_symbol_id INTEGER, test_file_id INTEGER, \
             tested_symbol_id INTEGER, tested_file_id INTEGER)",
        [],
    )
    .unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let root = camino::Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
    let layout = crate::state::layout::Layout::new(&root);
    let plan = build_plan_scoped_with_options(
        &packet,
        &rules,
        &[],
        &crate::config::model::VerifyConfig::default(),
        &rust_profile(),
        VerifyScope::Fast,
        Some(&conn),
        &layout,
        true,
        true, // allow_full_fallback
    );
    assert!(!plan.refused);
    assert!(
        plan.steps.iter().any(|s| s.command == "git diff --check"),
        "{:?}",
        plan.steps
    );
    assert!(
        plan.steps
            .iter()
            .any(|s| s.command == "cargo fmt --all -- --check"),
        "{:?}",
        plan.steps
    );
    assert!(
        plan.steps
            .iter()
            .any(|s| s.command.contains("cargo clippy")),
        "{:?}",
        plan.steps
    );
    let reason = plan.fallback_reason.as_deref().unwrap_or("");
    assert!(reason.contains("auto-index failed"));
    assert!(reason.contains("running full"));
}

#[test]
fn test_build_plan_scoped_fast_auto_index_not_triggered_when_mapping_exists() {
    // When test_mapping already has entries and is not stale,
    // auto_index=true should NOT trigger a reindex — the scoped plan
    // is returned directly.
    let packet = ImpactPacket {
        changes: vec![ChangedFile {
            path: PathBuf::from("src/commands/hotspots.rs"),
            ..Default::default()
        }],
        ..ImpactPacket::default()
    };
    let rules = Rules::default();
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    // Set up tables with a mapping.
    conn.execute(
        "CREATE TABLE test_mapping (test_symbol_id INTEGER, test_file_id INTEGER, \
             tested_symbol_id INTEGER, tested_file_id INTEGER)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE project_files (id INTEGER PRIMARY KEY, file_path TEXT)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE project_symbols (id INTEGER PRIMARY KEY, symbol_name TEXT, file_id INTEGER)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE index_metadata (key TEXT PRIMARY KEY, value TEXT)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_files (id, file_path) VALUES (1, 'src/commands/hotspots.rs')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_files (id, file_path) VALUES (2, 'tests/integration/cli_hotspots.rs')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO test_mapping (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id) \
             VALUES (10, 2, 20, 1)",
        [],
    )
    .unwrap();

    let layout = crate::state::layout::Layout::new(".");
    let plan = build_plan_scoped_with_options(
        &packet,
        &rules,
        &[],
        &crate::config::model::VerifyConfig::default(),
        &rust_profile(),
        VerifyScope::Fast,
        Some(&conn),
        &layout,
        true,  // auto_index=true
        false, // allow_full_fallback
    );
    // Should return scoped plan (3 steps), not full plan.
    assert_eq!(
        plan.steps.len(),
        3,
        "expected scoped plan, got {} steps: {:?}",
        plan.steps.len(),
        plan.steps
    );
    assert!(!plan.refused);
    assert!(
        plan.fallback_reason.is_none(),
        "should not have fallback reason"
    );
    assert!(
        plan.steps
            .iter()
            .any(|s| s.command.contains("test(cli_hotspots)"))
    );
}

fn rust_profile() -> crate::platform::repository::RepositoryProfile {
    crate::platform::repository::RepositoryProfile {
        rust: Some(crate::platform::repository::RustProfile {
            is_virtual_workspace: false,
        }),
        ..Default::default()
    }
}

fn packet_with_paths(paths: &[&str]) -> ImpactPacket {
    ImpactPacket {
        changes: paths
            .iter()
            .map(|p| ChangedFile {
                path: PathBuf::from(p),
                ..Default::default()
            })
            .collect(),
        ..ImpactPacket::default()
    }
}

fn nextest_step(plan: &VerificationPlan) -> Option<&VerificationStep> {
    plan.steps.iter().find(|s| s.command.contains("nextest"))
}

fn assert_scoped_filterset_not_workspace_ci(command: &str) {
    assert!(
        command.contains("-E") && command.contains("test("),
        "scoped nextest must use a filterset, got: {command}"
    );
    if command.contains("--profile ci") {
        panic!("scoped nextest must not use workspace --profile ci, got: {command}");
    }
}

fn plan_at(
    root: &camino::Utf8Path,
    packet: &ImpactPacket,
    conn: Option<&rusqlite::Connection>,
    profile: &crate::platform::repository::RepositoryProfile,
) -> VerificationPlan {
    let rules = Rules::default();
    let layout = crate::state::layout::Layout::new(root);
    build_plan_scoped_with_options(
        packet,
        &rules,
        &[],
        &crate::config::model::VerifyConfig::default(),
        profile,
        VerifyScope::Fast,
        conn,
        &layout,
        false,
        false,
    )
}

fn plan_fast(
    packet: &ImpactPacket,
    conn: Option<&rusqlite::Connection>,
    profile: &crate::platform::repository::RepositoryProfile,
) -> VerificationPlan {
    plan_at(camino::Utf8Path::new("."), packet, conn, profile)
}

#[test]
fn test_non_code_changelog_docs_cheap_no_nextest() {
    let packet = packet_with_paths(&["CHANGELOG.md", "docs/architecture.md"]);
    let plan = plan_fast(&packet, None, &rust_profile());
    assert!(!plan.refused);
    assert!(plan.fallback_reason.is_none());
    assert!(
        plan.steps.iter().any(|s| s.command.contains("fmt")),
        "fmt must be present, got {:?}",
        plan.steps
    );
    assert!(
        plan.steps.iter().any(|s| s.command.contains("clippy")),
        "clippy must be present, got {:?}",
        plan.steps
    );
    assert!(
        !plan
            .steps
            .iter()
            .any(|s| s.command.contains("nextest") || s.command.contains("cargo test")),
        "unreferenced docs/CHANGELOG cheap path must not schedule tests, got {:?}",
        plan.steps
    );
    assert!(
        plan.steps
            .iter()
            .any(|s| s.description.contains("Non-code changes")),
        "descriptions must mention Non-code changes, got {:?}",
        plan.steps
    );
}

#[test]
fn test_packaging_injects_bump_manifests_stem() {
    let packet = packet_with_paths(&["packaging/homebrew/ledgerful.rb"]);
    let plan = plan_fast(&packet, None, &rust_profile());
    assert!(!plan.refused);
    assert!(plan.fallback_reason.is_none());
    let nextest = nextest_step(&plan).expect("packaging must inject nextest");
    assert!(
        nextest.command.contains("test(bump_manifests)"),
        "expected bump_manifests filterset, got {}",
        nextest.command
    );
    assert_scoped_filterset_not_workspace_ci(&nextest.command);
    assert!(
        !nextest.description.contains("via test_mapping"),
        "injected description must not claim test_mapping, got {}",
        nextest.description
    );
}

#[test]
fn test_scripts_bump_manifests_ps1_injects_stem() {
    let packet = packet_with_paths(&["scripts/bump-manifests.ps1"]);
    let plan = plan_fast(&packet, None, &rust_profile());
    assert!(!plan.refused);
    let nextest = nextest_step(&plan).expect("bump script must inject nextest");
    assert!(
        nextest.command.contains("test(bump_manifests)"),
        "expected bump_manifests filterset, got {}",
        nextest.command
    );
    assert_scoped_filterset_not_workspace_ci(&nextest.command);
    assert!(!nextest.description.contains("via test_mapping"));
}

#[test]
fn test_docs_only_does_not_inject_bump_manifests() {
    let unreferenced = packet_with_paths(&["docs/architecture.md"]);
    let unreferenced_plan = plan_fast(&unreferenced, None, &rust_profile());
    assert!(!unreferenced_plan.refused);
    assert!(
        nextest_step(&unreferenced_plan).is_none(),
        "unreferenced docs must not inject nextest, got {:?}",
        unreferenced_plan.steps
    );
    let packet = packet_with_paths(&["docs/installation.md"]);
    let plan = plan_fast(&packet, None, &rust_profile());
    assert!(!plan.refused);
    let nextest = nextest_step(&plan).expect("include_str docs must inject nextest");
    assert!(
        !nextest.command.contains("bump_manifests"),
        "installation.md must not inject bump_manifests, got {}",
        nextest.command
    );
    assert!(
        !nextest.command.contains("test(install_docs_truth)"),
        "vacuous install_docs_truth stem is forbidden, got {}",
        nextest.command
    );
    assert!(
        nextest
            .command
            .contains("test(installation_md_has_live_brew_and_scoop_commands)"),
        "expected installation stem, got {}",
        nextest.command
    );
    assert!(
        nextest
            .command
            .contains("test(no_stale_package_manager_availability_language)"),
        "expected no_stale stem, got {}",
        nextest.command
    );
}

#[test]
fn test_include_str_docs_inject_readme_and_keep_envelope() {
    let packet = packet_with_paths(&["README.md"]);
    let plan = plan_fast(&packet, None, &rust_profile());
    assert!(!plan.refused);
    assert!(plan.fallback_reason.is_none());
    let nextest = nextest_step(&plan).expect("README include_str must inject nextest");
    assert!(
        nextest
            .command
            .contains("test(readme_has_daily_5_front_door)"),
        "expected readme stem, got {}",
        nextest.command
    );
    assert!(
        nextest
            .command
            .contains("test(no_stale_package_manager_availability_language)"),
        "expected no_stale stem, got {}",
        nextest.command
    );
    assert!(
        nextest.description.contains("include_str"),
        "description must name include_str, got {}",
        nextest.description
    );
    assert!(
        !nextest.description.contains("via test_mapping"),
        "injected description must not claim test_mapping, got {}",
        nextest.description
    );
    assert!(
        !nextest.description.contains("packaging"),
        "docs-only must not claim packaging, got {}",
        nextest.description
    );
}

#[test]
fn test_foreign_root_readme_skips_include_str_nextest() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = camino::Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).expect("utf8 temp");
    let packet = packet_with_paths(&["README.md"]);
    let plan = plan_at(&root, &packet, None, &rust_profile());
    assert!(!plan.refused);
    assert!(plan.fallback_reason.is_none());
    assert!(
        plan.steps.iter().any(|s| s.command.contains("fmt")),
        "fmt must be present, got {:?}",
        plan.steps
    );
    assert!(
        plan.steps.iter().any(|s| s.command.contains("clippy")),
        "clippy must be present, got {:?}",
        plan.steps
    );
    assert!(
        nextest_step(&plan).is_none(),
        "foreign README must not schedule nextest, got {:?}",
        plan.steps
    );
}

#[test]
fn test_foreign_root_packaging_keeps_bump_manifests_without_doc_stems() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = camino::Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).expect("utf8 temp");
    let packet = packet_with_paths(&["packaging/winget/Ledgerful.yaml", "README.md"]);
    let plan = plan_at(&root, &packet, None, &rust_profile());
    assert!(!plan.refused);
    assert!(plan.fallback_reason.is_none());
    let nextest = nextest_step(&plan).expect("foreign packaging still injects bump_manifests");
    assert!(
        nextest.command.contains("test(bump_manifests)"),
        "expected bump_manifests, got {}",
        nextest.command
    );
    assert!(
        !nextest
            .command
            .contains("test(readme_has_daily_5_front_door)"),
        "foreign README stem must stay out, got {}",
        nextest.command
    );
}

#[test]
fn test_foreign_root_scoped_ok_keeps_mapping_stem_only() {
    let packet = ImpactPacket {
        head_hash: Some("matched-head".to_string()),
        changes: vec![
            ChangedFile {
                path: PathBuf::from("src/commands/hotspots.rs"),
                ..Default::default()
            },
            ChangedFile {
                path: PathBuf::from("README.md"),
                ..Default::default()
            },
        ],
        ..ImpactPacket::default()
    };
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute(
        "CREATE TABLE test_mapping (test_symbol_id INTEGER, test_file_id INTEGER, \
             tested_symbol_id INTEGER, tested_file_id INTEGER)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE project_files (id INTEGER PRIMARY KEY, file_path TEXT)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE index_metadata (key TEXT PRIMARY KEY, value TEXT)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO index_metadata (key, value) VALUES ('head_hash', 'matched-head')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_files (id, file_path) VALUES (1, 'src/commands/hotspots.rs')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_files (id, file_path) VALUES (2, 'tests/integration/cli_hotspots.rs')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO test_mapping (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id) \
             VALUES (10, 2, 20, 1)",
        [],
    )
    .unwrap();

    let tmp = tempfile::tempdir().expect("tempdir");
    let root = camino::Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).expect("utf8 temp");
    let plan = plan_at(&root, &packet, Some(&conn), &rust_profile());
    assert!(
        !plan.refused,
        "foreign mapped src + README must stay ScopedOk; reason={:?}",
        plan.fallback_reason
    );
    assert!(plan.fallback_reason.is_none());
    let nextest = nextest_step(&plan).expect("ScopedOk nextest");
    assert!(
        nextest.command.contains("test(cli_hotspots)"),
        "mapping stem must remain, got {}",
        nextest.command
    );
    assert!(
        !nextest
            .command
            .contains("test(readme_has_daily_5_front_door)"),
        "foreign README stem must stay out, got {}",
        nextest.command
    );
    assert!(
        nextest.description.contains("via test_mapping"),
        "description must stay on test_mapping, got {}",
        nextest.description
    );
    assert!(
        !nextest.description.contains("include_str"),
        "description must not name include_str, got {}",
        nextest.description
    );
}

#[test]
fn test_include_str_multi_referenced_docs_union_stems() {
    let packet = packet_with_paths(&["docs/Ledgerful/skill.md", "docs/Call-Resolution.md"]);
    let plan = plan_fast(&packet, None, &rust_profile());
    let nextest = nextest_step(&plan).expect("multi-ref docs must inject");
    for stem in [
        "call_resolution_docs_honesty_ceiling",
        "test_daily5_skill_sot_contains_five_argv_substrings",
        "test_daily5_skill_sot_is_ai_only_procedure",
    ] {
        assert!(
            nextest.command.contains(&format!("test({stem})")),
            "union missing {stem}: {}",
            nextest.command
        );
    }
    let command = &nextest.command;
    let first = command.find("test(call_resolution_docs_honesty_ceiling)");
    let second = command.find("test(test_daily5_skill_sot_contains_five_argv_substrings)");
    assert!(
        first.is_some() && second.is_some() && first < second,
        "stems must be sorted in -E, got {command}"
    );
}

#[test]
fn test_include_str_plus_packaging_is_one_nextest_step() {
    let packet = packet_with_paths(&["docs/installation.md", "packaging/homebrew/ledgerful.rb"]);
    let plan = plan_fast(&packet, None, &rust_profile());
    let nextest_steps: Vec<_> = plan
        .steps
        .iter()
        .filter(|s| s.command.contains("nextest"))
        .collect();
    assert_eq!(
        nextest_steps.len(),
        1,
        "packaging + include_str must be one nextest step, got {:?}",
        plan.steps
    );
    let nextest = nextest_steps[0];
    assert!(
        nextest.command.contains("test(bump_manifests)"),
        "{}",
        nextest.command
    );
    assert!(
        nextest
            .command
            .contains("test(installation_md_has_live_brew_and_scoop_commands)"),
        "{}",
        nextest.command
    );
    assert!(
        nextest.description.contains("bump_manifests")
            && nextest.description.contains("include_str"),
        "composite description, got {}",
        nextest.description
    );
}

#[test]
fn test_include_str_docs_no_rust_profile_skips_nextest() {
    let packet = packet_with_paths(&["docs/installation.md"]);
    let plan = plan_fast(
        &packet,
        None,
        &crate::platform::repository::RepositoryProfile::default(),
    );
    assert!(!plan.refused);
    assert!(
        nextest_step(&plan).is_none(),
        "non-Rust profile must not inject doc nextest, got {:?}",
        plan.steps
    );
}

#[test]
fn test_packaging_no_rust_profile_still_injects_bump_manifests() {
    let packet = packet_with_paths(&["packaging/homebrew/ledgerful.rb"]);
    let plan = plan_fast(
        &packet,
        None,
        &crate::platform::repository::RepositoryProfile::default(),
    );
    assert!(!plan.refused);
    let nextest = nextest_step(&plan).expect("packaging A2 injects without rust");
    assert!(
        nextest.command.contains("test(bump_manifests)"),
        "expected bump_manifests without rust, got {}",
        nextest.command
    );
}

#[test]
fn test_include_str_plus_unreferenced_doc_still_injects() {
    let packet = packet_with_paths(&["docs/installation.md", "docs/architecture.md"]);
    let plan = plan_fast(&packet, None, &rust_profile());
    assert!(!plan.refused);
    assert!(plan.fallback_reason.is_none());
    let nextest = nextest_step(&plan).expect("referenced + unreferenced still injects");
    assert!(
        nextest
            .command
            .contains("test(installation_md_has_live_brew_and_scoop_commands)"),
        "expected installation stem, got {}",
        nextest.command
    );
    assert!(
        !nextest.command.contains("bump_manifests"),
        "mixed docs must not inject bump_manifests, got {}",
        nextest.command
    );
}

#[test]
fn test_inject_description_not_via_test_mapping() {
    let packet = packet_with_paths(&["packaging/scoop/ledgerful.json"]);
    let plan = plan_fast(&packet, None, &rust_profile());
    let nextest = nextest_step(&plan).expect("packaging inject");
    assert!(!nextest.description.contains("via test_mapping"));
    assert!(
        nextest.description.contains("Non-code changes")
            || nextest.description.contains("packaging/scripts"),
        "inject description should name packaging/scripts, got {}",
        nextest.description
    );
}

#[test]
fn test_mixed_src_mapped_plus_packaging_unions_stem() {
    // Copy of test_build_plan_scoped_head_match_with_stems_scoped_ok_without_auto_index
    // plus a packaging path — P7 unions bump_manifests into ScopedOk.
    let packet = ImpactPacket {
        head_hash: Some("matched-head".to_string()),
        changes: vec![
            ChangedFile {
                path: PathBuf::from("src/commands/hotspots.rs"),
                ..Default::default()
            },
            ChangedFile {
                path: PathBuf::from("packaging/homebrew/ledgerful.rb"),
                ..Default::default()
            },
        ],
        ..ImpactPacket::default()
    };
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute(
        "CREATE TABLE test_mapping (test_symbol_id INTEGER, test_file_id INTEGER, \
             tested_symbol_id INTEGER, tested_file_id INTEGER)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE project_files (id INTEGER PRIMARY KEY, file_path TEXT)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE index_metadata (key TEXT PRIMARY KEY, value TEXT)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO index_metadata (key, value) VALUES ('head_hash', 'matched-head')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_files (id, file_path) VALUES (1, 'src/commands/hotspots.rs')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_files (id, file_path) VALUES (2, 'tests/integration/cli_hotspots.rs')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO test_mapping (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id) \
             VALUES (10, 2, 20, 1)",
        [],
    )
    .unwrap();

    let plan = plan_fast(&packet, Some(&conn), &rust_profile());
    assert!(
        !plan.refused,
        "mapped src + packaging must ScopedOk with union; reason={:?}",
        plan.fallback_reason
    );
    let nextest = nextest_step(&plan).expect("ScopedOk nextest");
    assert!(
        nextest.command.contains("test(cli_hotspots)"),
        "original mapping stem must remain, got {}",
        nextest.command
    );
    assert!(
        nextest.command.contains("test(bump_manifests)"),
        "P7 must union bump_manifests, got {}",
        nextest.command
    );
    assert_scoped_filterset_not_workspace_ci(&nextest.command);
    assert!(
        !nextest.description.contains("via test_mapping"),
        "unioned description must not claim test_mapping, got {}",
        nextest.description
    );
}

#[test]
fn test_mixed_src_mapped_plus_include_str_doc_unions_stems() {
    let packet = ImpactPacket {
        head_hash: Some("matched-head".to_string()),
        changes: vec![
            ChangedFile {
                path: PathBuf::from("src/commands/hotspots.rs"),
                ..Default::default()
            },
            ChangedFile {
                path: PathBuf::from("README.md"),
                ..Default::default()
            },
        ],
        ..ImpactPacket::default()
    };
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute(
        "CREATE TABLE test_mapping (test_symbol_id INTEGER, test_file_id INTEGER, \
             tested_symbol_id INTEGER, tested_file_id INTEGER)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE project_files (id INTEGER PRIMARY KEY, file_path TEXT)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE index_metadata (key TEXT PRIMARY KEY, value TEXT)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO index_metadata (key, value) VALUES ('head_hash', 'matched-head')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_files (id, file_path) VALUES (1, 'src/commands/hotspots.rs')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_files (id, file_path) VALUES (2, 'tests/integration/cli_hotspots.rs')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO test_mapping (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id) \
             VALUES (10, 2, 20, 1)",
        [],
    )
    .unwrap();

    let plan = plan_fast(&packet, Some(&conn), &rust_profile());
    assert!(
        !plan.refused,
        "mapped src + README must ScopedOk with union; reason={:?}",
        plan.fallback_reason
    );
    let nextest = nextest_step(&plan).expect("ScopedOk nextest");
    assert!(
        nextest.command.contains("test(cli_hotspots)"),
        "original mapping stem must remain, got {}",
        nextest.command
    );
    assert!(
        nextest
            .command
            .contains("test(readme_has_daily_5_front_door)"),
        "0480 must union README include_str stem, got {}",
        nextest.command
    );
    assert!(
        nextest.description.contains("include_str"),
        "unioned description must name include_str, got {}",
        nextest.description
    );
    assert!(
        !nextest.description.contains("via test_mapping"),
        "unioned description must not claim test_mapping, got {}",
        nextest.description
    );
}

#[test]
fn test_mixed_src_mapped_plus_include_str_doc_no_rust_skips_doc_stems() {
    let packet = ImpactPacket {
        head_hash: Some("matched-head".to_string()),
        changes: vec![
            ChangedFile {
                path: PathBuf::from("src/commands/hotspots.rs"),
                ..Default::default()
            },
            ChangedFile {
                path: PathBuf::from("README.md"),
                ..Default::default()
            },
        ],
        ..ImpactPacket::default()
    };
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute(
        "CREATE TABLE test_mapping (test_symbol_id INTEGER, test_file_id INTEGER, \
             tested_symbol_id INTEGER, tested_file_id INTEGER)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE project_files (id INTEGER PRIMARY KEY, file_path TEXT)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE index_metadata (key TEXT PRIMARY KEY, value TEXT)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO index_metadata (key, value) VALUES ('head_hash', 'matched-head')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_files (id, file_path) VALUES (1, 'src/commands/hotspots.rs')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_files (id, file_path) VALUES (2, 'tests/integration/cli_hotspots.rs')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO test_mapping (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id) \
             VALUES (10, 2, 20, 1)",
        [],
    )
    .unwrap();

    let plan = super::scoped::build_plan_scoped_with_rust_crates(
        &packet,
        &Rules::default(),
        &[],
        &crate::config::model::VerifyConfig::default(),
        &crate::platform::repository::RepositoryProfile::default(),
        VerifyScope::Fast,
        Some(&conn),
        &crate::state::layout::Layout::new("."),
        false,
        false,
        Some(super::embedded::RustCrates::Present),
    );
    assert!(
        !plan.refused,
        "mapped src + README without rust must still ScopedOk; reason={:?}",
        plan.fallback_reason
    );
    let nextest = nextest_step(&plan).expect("ScopedOk nextest from mapping");
    assert!(
        nextest.command.contains("test(cli_hotspots)"),
        "original mapping stem must remain, got {}",
        nextest.command
    );
    assert!(
        !nextest
            .command
            .contains("test(readme_has_daily_5_front_door)"),
        "no-rust ScopedOk must not inject include_str stems, got {}",
        nextest.command
    );
    assert!(
        !nextest.description.contains("include_str"),
        "no-rust description must not name include_str, got {}",
        nextest.description
    );
}

#[test]
fn test_mixed_src_unmapped_plus_packaging_still_mapping_refuse() {
    let packet = ImpactPacket {
        head_hash: Some("matched-head".to_string()),
        changes: vec![
            ChangedFile {
                path: PathBuf::from("src/foo.rs"),
                ..Default::default()
            },
            ChangedFile {
                path: PathBuf::from("packaging/homebrew/ledgerful.rb"),
                ..Default::default()
            },
        ],
        ..ImpactPacket::default()
    };
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute(
        "CREATE TABLE test_mapping (test_symbol_id INTEGER, test_file_id INTEGER, \
             tested_symbol_id INTEGER, tested_file_id INTEGER)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE project_files (id INTEGER PRIMARY KEY, file_path TEXT)",
        [],
    )
    .unwrap();
    conn.execute(
        "CREATE TABLE index_metadata (key TEXT PRIMARY KEY, value TEXT)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO index_metadata (key, value) VALUES ('head_hash', 'matched-head')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_files (id, file_path) VALUES (1, 'src/foo.rs')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_files (id, file_path) VALUES (2, 'tests/integration/cli_hotspots.rs')",
        [],
    )
    .unwrap();
    // Mapping exists (freshness Ok) but not for src/foo.rs — unmapped src.
    conn.execute(
        "INSERT INTO project_files (id, file_path) VALUES (3, 'src/other.rs')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO test_mapping (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id) \
             VALUES (10, 2, 20, 3)",
        [],
    )
    .unwrap();

    let plan = plan_fast(&packet, Some(&conn), &rust_profile());
    assert!(
        plan.refused,
        "unmapped src + packaging must MappingRefuse, not cheap; steps={:?} reason={:?}",
        plan.steps, plan.fallback_reason
    );
}

#[test]
fn test_non_code_cheap_no_fallback_reason() {
    let packet = packet_with_paths(&["CHANGELOG.md"]);
    let plan = plan_fast(&packet, None, &rust_profile());
    assert!(!plan.refused);
    assert!(
        plan.fallback_reason.is_none(),
        "NonCodeCheap must not set fallback_reason (dto maps it to scopeExecuted full), got {:?}",
        plan.fallback_reason
    );
}

#[test]
fn test_src_plus_changelog_is_not_non_code_cheap() {
    let packet = packet_with_paths(&["src/foo.rs", "CHANGELOG.md"]);
    let plan = plan_fast(&packet, None, &rust_profile());
    assert!(
        plan.refused,
        "mixed src + CHANGELOG must not take NonCodeCheap; steps={:?} reason={:?}",
        plan.steps, plan.fallback_reason
    );
}

#[test]
fn test_openapi_json_is_not_non_code_cheap() {
    let packet = packet_with_paths(&["docs/api/openapi.json"]);
    let plan = plan_fast(&packet, None, &rust_profile());
    assert!(
        plan.refused,
        "openapi.json must not be NonCodeCheap; steps={:?} reason={:?}",
        plan.steps, plan.fallback_reason
    );
}

fn include_str_literals(src: &str) -> Vec<String> {
    parse_include_str_args("foo.rs", src)
        .unwrap_or_else(|err| panic!("{err}"))
        .into_iter()
        .map(|arg| match arg {
            IncludeStrArg::Literal(path) | IncludeStrArg::CargoManifestConcat(path) => path,
        })
        .collect()
}

#[test]
fn test_include_str_comment_paren_resolves_installation() {
    let got = include_str_literals("include_str!(\n // )\n \"docs/installation.md\"\n)");
    assert_eq!(got, vec!["docs/installation.md".to_string()]);
}

#[test]
fn test_include_str_nested_block_comment_resolves_installation() {
    let got = include_str_literals("include_str!( /* ) /* */ */ \"docs/installation.md\" )");
    assert_eq!(got, vec!["docs/installation.md".to_string()]);
}

#[test]
fn test_include_str_line_comment_ignores_first_call() {
    let got = include_str_literals(
        "// include_str!(\"docs/installation.md\")\ninclude_str!(\"docs/golden-path.md\")",
    );
    assert_eq!(got, vec!["docs/golden-path.md".to_string()]);
}

#[test]
fn test_include_str_raw_string_resolves_installation() {
    let got = include_str_literals("include_str!(r\"docs/installation.md\")");
    assert_eq!(got, vec!["docs/installation.md".to_string()]);
}

#[test]
fn test_include_str_raw_string_hashes_resolves_installation() {
    let got = include_str_literals("include_str!(r#\"docs/installation.md\"#)");
    assert_eq!(got, vec!["docs/installation.md".to_string()]);
}

#[test]
fn test_include_str_char_quote_does_not_hide_call() {
    let got = include_str_literals("let c = '\"'; include_str!(\"docs/installation.md\");");
    assert_eq!(got, vec!["docs/installation.md".to_string()]);
}

#[test]
fn test_include_str_lifetime_static_does_not_hide_call() {
    let got =
        include_str_literals("let _: &'static str = \"\"; include_str!(\"docs/installation.md\");");
    assert_eq!(got, vec!["docs/installation.md".to_string()]);
}

#[test]
fn test_include_str_byte_string_is_not_a_call() {
    let got = include_str_literals("let _ = b\"include_str!(\\\"docs/installation.md\\\")\";");
    assert!(got.is_empty(), "{got:?}");
}

#[test]
fn test_include_str_raw_byte_string_is_not_a_call() {
    let got = include_str_literals(
        "let _ = br#\"include_str!(\\\"docs/installation.md\\\")\"#; include_str!(\"docs/golden-path.md\");",
    );
    assert_eq!(got, vec!["docs/golden-path.md".to_string()]);
}

#[test]
fn test_include_str_byte_char_quote_does_not_hide_call() {
    let got = include_str_literals("let _ = b'\"'; include_str!(\"docs/installation.md\");");
    assert_eq!(got, vec!["docs/installation.md".to_string()]);
}

#[test]
fn test_include_str_brace_form_resolves_installation() {
    let got = include_str_literals("include_str! { \"docs/installation.md\" }");
    assert_eq!(got, vec!["docs/installation.md".to_string()]);
}

#[test]
fn test_include_str_bracket_form_is_unresolved() {
    let err = parse_include_str_args("foo.rs", "include_str![\"docs/installation.md\"]")
        .expect_err("bracket form is unresolved");
    assert!(err.contains("unresolved"), "{err}");
    assert!(err.contains("foo.rs"), "{err}");
}

#[test]
fn test_include_str_concat_manifest_dir_resolves_installation() {
    let src = "include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/docs/installation.md\"))";
    let args = parse_include_str_args("src/foo.rs", src).expect("concat form");
    match args.as_slice() {
        [IncludeStrArg::CargoManifestConcat(rel)] => assert_eq!(rel, "docs/installation.md"),
        other => panic!("expected concat path, got {other:?}"),
    }
}

#[test]
fn test_include_str_material_stems_name_live_fns() {
    let crate_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut stems: Vec<&str> = INCLUDE_STR_MATERIAL
        .iter()
        .flat_map(|(_, names)| names.iter().copied())
        .collect();
    stems.sort_unstable();
    stems.dedup();
    assert_eq!(stems.len(), 11, "distinct stem count");
    let mut found = std::collections::BTreeSet::new();
    let mut failures = Vec::new();
    for dir in ["src", "tests", "crates"] {
        walk_rs_files(
            &crate_root.join(dir),
            &crate_root,
            &mut |rel, src| {
                for stem in &stems {
                    if code_has_fn_stem(src, stem, rel)? {
                        found.insert(*stem);
                    }
                }
                Ok(())
            },
            &mut failures,
        );
    }
    assert!(
        failures.is_empty(),
        "stem scan failures:\n  {}",
        failures.join("\n  ")
    );
    let missing: Vec<&&str> = stems.iter().filter(|stem| !found.contains(*stem)).collect();
    assert!(missing.is_empty(), "missing fn stems: {missing:?}");
}

#[test]
fn test_include_str_material_table_matches_live_cheap_sites() {
    let crate_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut live: Vec<String> = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    for dir in ["src", "tests", "crates"] {
        walk_rs_files(
            &crate_root.join(dir),
            &crate_root,
            &mut |rel, src| {
                live.extend(collect_cheap_include_str_paths(rel, src)?);
                Ok(())
            },
            &mut failures,
        );
    }
    assert!(
        failures.is_empty(),
        "unresolved include_str! forms:\n  {}",
        failures.join("\n  ")
    );
    live.sort();
    live.dedup();
    let table: Vec<String> = INCLUDE_STR_MATERIAL
        .iter()
        .map(|(p, _)| (*p).to_string())
        .collect();
    assert_eq!(
        live, table,
        "cheap include_str! paths drifted from INCLUDE_STR_MATERIAL"
    );
    for (path, stems) in INCLUDE_STR_MATERIAL {
        assert!(
            !stems.is_empty(),
            "INCLUDE_STR_MATERIAL[{path}] must have a non-empty stem list"
        );
    }
}

#[test]
fn test_include_str_concat_extra_args_is_unresolved() {
    let src =
        "include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/docs/installation.md\", \"x\"))";
    let err = collect_cheap_include_str_paths("src/foo.rs", src).unwrap_err();
    assert!(
        err.contains("unresolved concat"),
        "extra concat args must fail, got {err}"
    );
}

fn walk_rs_files(
    dir: &Path,
    crate_root: &Path,
    visit: &mut impl FnMut(&str, &str) -> Result<(), String>,
    failures: &mut Vec<String>,
) {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let entries = match fs::read_dir(&current) {
            Ok(e) => e,
            Err(e) => {
                failures.push(format!("{}: read_dir failed: {e}", current.display()));
                continue;
            }
        };
        let mut kids = Vec::new();
        for entry in entries {
            match entry {
                Ok(e) => kids.push(e),
                Err(e) => {
                    failures.push(format!("{}: read_dir entry failed: {e}", current.display()))
                }
            }
        }
        kids.sort_by_key(|e| e.file_name());
        for entry in kids {
            let path = entry.path();
            let name = entry.file_name();
            if name == ".git" || name == "target" || name == "node_modules" || name == "vendor" {
                continue;
            }
            let meta = match fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(e) => {
                    failures.push(format!("{}: symlink_metadata failed: {e}", path.display()));
                    continue;
                }
            };
            if meta.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let rel = path
                .strip_prefix(crate_root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let src = match fs::read_to_string(&path) {
                Ok(s) => s,
                Err(e) => {
                    failures.push(format!("{rel}: read_to_string failed: {e}"));
                    continue;
                }
            };
            if let Err(e) = visit(&rel, &src) {
                failures.push(e);
            }
        }
    }
}

fn collect_cheap_include_str_paths(source_rel: &str, src: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for arg in parse_include_str_args(source_rel, src)? {
        let resolved = match arg {
            IncludeStrArg::Literal(rel) => resolve_from_source(source_rel, &rel),
            IncludeStrArg::CargoManifestConcat(rel) => {
                join_repo(&cargo_manifest_prefix(source_rel), &rel)
            }
        };
        if is_non_code_cheap_path(Path::new(&resolved)) {
            out.push(resolved);
        }
    }
    Ok(out)
}

#[derive(Debug)]
enum IncludeStrArg {
    Literal(String),
    CargoManifestConcat(String),
}

fn parse_include_str_args(source_rel: &str, src: &str) -> Result<Vec<IncludeStrArg>, String> {
    let mut args = Vec::new();
    let mut i = 0;
    while let Some(start) = find_code_include_str(src, i, source_rel)? {
        let after_bang = start + "include_str!".len();
        let j = skip_trivia(src, after_bang, source_rel)?;
        if j >= src.len() {
            return Err(format!("{source_rel}: unresolved include_str! form"));
        }
        let opener = src.as_bytes()[j];
        if opener == b'[' || (opener != b'(' && opener != b'{') {
            return Err(format!("{source_rel}: unresolved include_str! form"));
        }
        let inner_end = find_matching_delimiter(src, j, source_rel)?
            .ok_or_else(|| format!("{source_rel}: unbalanced include_str invocation"))?;
        let inner = &src[j + 1..inner_end];
        args.push(parse_include_str_inner(source_rel, inner)?);
        i = inner_end + 1;
    }
    Ok(args)
}

/// Byte offset of the next `include_str!` that is not inside a comment or literal.
fn find_code_include_str(
    src: &str,
    from: usize,
    source_rel: &str,
) -> Result<Option<usize>, String> {
    let b = src.as_bytes();
    let mut i = from;
    while i < b.len() {
        if let Some(next) = consume_skipped(src, i, source_rel)? {
            if next <= i {
                return Err(format!("{source_rel}: scanner did not advance"));
            }
            i = next;
            continue;
        }
        if src[i..].starts_with("include_str!") {
            let prev_ok = i == 0 || !is_ident_byte(b[i - 1]);
            if prev_ok {
                return Ok(Some(i));
            }
        }
        let step = src[i..].chars().next().map(char::len_utf8).unwrap_or(1);
        i += step;
    }
    Ok(None)
}

fn parse_include_str_inner(source_rel: &str, inner: &str) -> Result<IncludeStrArg, String> {
    let start = skip_trivia(inner, 0, source_rel)?;
    if start >= inner.len() {
        return Err(format!(
            "{source_rel}: unresolved include_str! form: {}",
            inner.trim()
        ));
    }
    if let Some((lit, end)) = take_string_literal(inner, start, source_rel)? {
        let after = skip_trivia(inner, end, source_rel)?;
        if after != inner.len() {
            return Err(format!(
                "{source_rel}: unresolved include_str! form: {}",
                inner.trim()
            ));
        }
        return Ok(IncludeStrArg::Literal(lit));
    }
    if inner[start..].starts_with("concat!") {
        let after_bang = start + "concat!".len();
        let j = skip_trivia(inner, after_bang, source_rel)?;
        if j >= inner.len() || inner.as_bytes()[j] != b'(' {
            return Err(format!("{source_rel}: concat! missing '('"));
        }
        let inner_end = find_matching_delimiter(inner, j, source_rel)?
            .ok_or_else(|| format!("{source_rel}: unbalanced concat!("))?;
        let concat_inner = inner[j + 1..inner_end].trim();
        let arg = parse_cargo_manifest_concat(source_rel, concat_inner)?;
        let after = skip_trivia(inner, inner_end + 1, source_rel)?;
        if after != inner.len() {
            return Err(format!(
                "{source_rel}: unresolved include_str! form: {}",
                inner.trim()
            ));
        }
        return Ok(arg);
    }
    Err(format!(
        "{source_rel}: unresolved include_str! form: {}",
        inner.trim()
    ))
}

fn parse_cargo_manifest_concat(source_rel: &str, inner: &str) -> Result<IncludeStrArg, String> {
    let compact: String = inner.split_whitespace().collect();
    const PREFIX: &str = "env!(\"CARGO_MANIFEST_DIR\"),\"";
    if let Some(rest) = compact.strip_prefix(PREFIX)
        && let Some(rel) = rest.strip_suffix('"')
    {
        if rel.contains('"') {
            return Err(format!(
                "{source_rel}: unresolved concat! form (only env!(CARGO_MANIFEST_DIR)+string allowed): {inner}"
            ));
        }
        let stripped = rel.strip_prefix('/').unwrap_or(rel);
        return Ok(IncludeStrArg::CargoManifestConcat(
            stripped.replace('\\', "/"),
        ));
    }
    Err(format!(
        "{source_rel}: unresolved concat! form (only env!(CARGO_MANIFEST_DIR)+string allowed): {inner}"
    ))
}

fn code_has_fn_stem(src: &str, stem: &str, source_rel: &str) -> Result<bool, String> {
    let b = src.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if let Some(next) = consume_skipped(src, i, source_rel)? {
            if next <= i {
                return Err(format!("{source_rel}: scanner did not advance"));
            }
            i = next;
            continue;
        }
        if src[i..].starts_with("fn") {
            let prev_ok = i == 0 || !is_ident_byte(b[i - 1]);
            let after = i + 2;
            if prev_ok && after < b.len() && b[after].is_ascii_whitespace() {
                let mut k = after;
                while k < b.len() && b[k].is_ascii_whitespace() {
                    k += 1;
                }
                if src[k..].starts_with(stem) {
                    let end = k + stem.len();
                    match b.get(end).copied() {
                        Some(b'(') | Some(b'<') => return Ok(true),
                        _ => {}
                    }
                }
            }
        }
        let step = src[i..].chars().next().map(char::len_utf8).unwrap_or(1);
        i += step;
    }
    Ok(false)
}

fn cargo_manifest_prefix(source_rel: &str) -> String {
    let parts: Vec<&str> = source_rel.split('/').collect();
    if parts.len() >= 2 && parts[0] == "crates" {
        format!("{}/{}", parts[0], parts[1])
    } else {
        String::new()
    }
}

fn resolve_from_source(source_rel: &str, include_rel: &str) -> String {
    let parent = match source_rel.rsplit_once('/') {
        Some((dir, _)) => dir.to_string(),
        None => String::new(),
    };
    join_repo(&parent, include_rel)
}

fn join_repo(base: &str, rel: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !base.is_empty() {
        parts.extend(
            base.split('/')
                .filter(|p| !p.is_empty() && *p != ".")
                .map(str::to_string),
        );
    }
    let rel_norm = rel.replace('\\', "/");
    for p in rel_norm.split('/') {
        if p.is_empty() || p == "." {
            continue;
        }
        if p == ".." {
            parts.pop();
        } else {
            parts.push(p.to_string());
        }
    }
    parts.join("/")
}

fn step(cmd: &str) -> VerificationStep {
    VerificationStep {
        command: cmd.to_string(),
        timeout_secs: 60,
        description: cmd.to_string(),
        shell: false,
        budget_source: None,
    }
}

/// DoD-4: clippy P > fmt P still keeps fmt (band 0) before clippy (band 1).
#[test]
fn test_apply_probability_ordering_fmt_before_clippy_despite_higher_clippy_p() {
    let mut plan = VerificationPlan {
        source: None,
        steps: vec![
            step("cargo fmt --all -- --check"),
            step("cargo clippy --all-targets --all-features -- -D warnings"),
            step("cargo nextest run --workspace --all-features --profile ci"),
        ],
        fallback_reason: None,
        refused: false,
    };
    // Synthetic Laplace: clippy higher than fmt (live DB shape).
    let mut probs = std::collections::HashMap::new();
    probs.insert("cargo-fmt".to_string(), 0.0385);
    probs.insert("cargo-clippy".to_string(), 0.0388);
    probs.insert("nextest-ci".to_string(), 0.25);

    let matched = plan.apply_probability_ordering(&probs);
    assert_eq!(matched, 3);
    assert!(
        plan.steps[0].command.contains("cargo fmt"),
        "fmt must stay first (band 0): {:?}",
        plan.steps.iter().map(|s| &s.command).collect::<Vec<_>>()
    );
    assert!(
        plan.steps[1].command.contains("cargo clippy"),
        "clippy must stay second (band 1): {:?}",
        plan.steps.iter().map(|s| &s.command).collect::<Vec<_>>()
    );
}

/// High-P band-2 step reorders among other band-2 steps (fail-fast).
#[test]
fn test_apply_probability_ordering_high_p_band2_reorders() {
    let mut plan = VerificationPlan {
        source: None,
        steps: vec![
            step("cargo fmt --all -- --check"),
            step("cargo clippy --all-targets --all-features -- -D warnings"),
            step("git diff --check"),
            step("cargo nextest run --workspace --all-features --profile ci"),
        ],
        fallback_reason: None,
        refused: false,
    };
    let mut probs = std::collections::HashMap::new();
    probs.insert("cargo-fmt".to_string(), 0.03);
    probs.insert("cargo-clippy".to_string(), 0.04);
    probs.insert("git-diff-check".to_string(), 0.01);
    probs.insert("nextest-ci".to_string(), 0.90);

    let matched = plan.apply_probability_ordering(&probs);
    assert_eq!(matched, 4);
    // Band 0/1 first, then nextest-ci before git-diff (higher P).
    assert!(plan.steps[0].command.contains("cargo fmt"));
    assert!(plan.steps[1].command.contains("cargo clippy"));
    assert!(
        plan.steps[2].command.contains("nextest"),
        "high-P nextest should lead band-2: {:?}",
        plan.steps.iter().map(|s| &s.command).collect::<Vec<_>>()
    );
    assert!(plan.steps[3].command.contains("git diff"));
}

/// Two scoped argv strings share the nextest-scoped key / P.
#[test]
fn test_apply_probability_ordering_scoped_variants_share_key() {
    let scoped_a = "cargo nextest run --workspace --all-features -E 'test(cli_scan)'";
    let scoped_b = "cargo nextest run --workspace --all-features -E 'test(other_stem)'";
    let mut plan = VerificationPlan {
        source: None,
        steps: vec![step("cargo fmt --all -- --check"), step(scoped_a)],
        fallback_reason: None,
        refused: false,
    };
    // History only has the step key (as extract_dataset emits).
    let mut probs = std::collections::HashMap::new();
    probs.insert("cargo-fmt".to_string(), 0.05);
    probs.insert("nextest-scoped".to_string(), 0.80);

    let matched = plan.apply_probability_ordering(&probs);
    assert_eq!(
        matched, 2,
        "both steps must match via step key, not raw argv"
    );

    // A second plan with different -E still hits nextest-scoped.
    let mut plan_b = VerificationPlan {
        source: None,
        steps: vec![step(scoped_b)],
        fallback_reason: None,
        refused: false,
    };
    let matched_b = plan_b.apply_probability_ordering(&probs);
    assert_eq!(matched_b, 1);
    // Raw-command-only lookup cannot pass this regression:
    assert!(!probs.contains_key(scoped_a));
    assert!(!probs.contains_key(scoped_b));
}

/// Spec §2.3 #6: hypothetical step between fmt and clippy still keeps
/// fmt before clippy via multi-band (not pair-swap).
#[test]
fn test_apply_probability_ordering_middle_step_keeps_fmt_before_clippy() {
    let mut plan = VerificationPlan {
        source: None,
        steps: vec![
            step("cargo nextest run --workspace --all-features --profile ci"),
            step("cargo clippy --all-targets --all-features -- -D warnings"),
            step("hypothetical-middle-tool"),
            step("cargo fmt --all -- --check"),
        ],
        fallback_reason: None,
        refused: false,
    };
    let mut probs = std::collections::HashMap::new();
    // Clippy higher than fmt; middle tool highest band-2 P; order scrambled.
    probs.insert("cargo-fmt".to_string(), 0.0385);
    probs.insert("cargo-clippy".to_string(), 0.9);
    probs.insert("nextest-ci".to_string(), 0.5);
    probs.insert("hypothetical-middle-tool".to_string(), 0.99);

    let matched = plan.apply_probability_ordering(&probs);
    assert_eq!(matched, 4);
    assert!(
        plan.steps[0].command.contains("cargo fmt"),
        "fmt band 0 first: {:?}",
        plan.steps.iter().map(|s| &s.command).collect::<Vec<_>>()
    );
    assert!(
        plan.steps[1].command.contains("cargo clippy"),
        "clippy band 1 second even with P>fmt and middle step present: {:?}",
        plan.steps.iter().map(|s| &s.command).collect::<Vec<_>>()
    );
    // Band-2: highest P first among remaining.
    assert!(
        plan.steps[2].command.contains("hypothetical-middle-tool"),
        "highest-P band-2 next: {:?}",
        plan.steps.iter().map(|s| &s.command).collect::<Vec<_>>()
    );
    assert!(plan.steps[3].command.contains("nextest"));
}

/// matched_steps==0 preserves original order (no alphabetical-only sort).
#[test]
fn test_apply_probability_ordering_zero_matches_preserves_order() {
    let mut plan = VerificationPlan {
        source: None,
        // Deliberately reverse-alpha so alphabetical sort would reshuffle.
        steps: vec![step("zebra-tool"), step("alpha-tool"), step("middle-tool")],
        fallback_reason: None,
        refused: false,
    };
    let original: Vec<String> = plan.steps.iter().map(|s| s.command.clone()).collect();
    // Prob map has unrelated keys only.
    let mut probs = std::collections::HashMap::new();
    probs.insert("cargo-fmt".to_string(), 0.5);
    probs.insert("nextest-ci".to_string(), 0.9);

    let matched = plan.apply_probability_ordering(&probs);
    assert_eq!(matched, 0);
    let after: Vec<String> = plan.steps.iter().map(|s| s.command.clone()).collect();
    assert_eq!(
        after, original,
        "vacuous apply must not alphabetical-sort: was {original:?}, now {after:?}"
    );
}

#[test]
fn resolve_verify_scope_omitted_dry_run_is_fast() {
    assert_eq!(
        resolve_verify_scope(None, true),
        VerifyScope::Fast,
        "omitted --scope on --dry-run is pre-push fast"
    );
}

#[test]
fn resolve_verify_scope_omitted_live_is_full() {
    assert_eq!(
        resolve_verify_scope(None, false),
        VerifyScope::Full,
        "executed verify without --scope stays full"
    );
}

#[test]
fn resolve_verify_scope_explicit_full_dry_run_stays_full() {
    assert_eq!(
        resolve_verify_scope(Some(VerifyScope::Full), true),
        VerifyScope::Full,
        "explicit --scope full always wins"
    );
}

#[test]
fn resolve_verify_scope_explicit_fast_live_stays_fast() {
    assert_eq!(
        resolve_verify_scope(Some(VerifyScope::Fast), false),
        VerifyScope::Fast,
        "explicit --scope fast always wins"
    );
}

// ---- 0549: embedded documents / templates in a third-party repo ----

fn foreign_fixture(files: &[(&str, &str)]) -> (tempfile::TempDir, camino::Utf8PathBuf) {
    let tmp = tempfile::tempdir().expect("tempdir");
    for (rel, body) in files {
        let p = tmp.path().join(rel);
        fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        fs::write(p, body).expect("write");
    }
    let root = camino::Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).expect("utf8 temp");
    (tmp, root)
}

const EMBED_ACCESSOR: &str = r#"
pub fn contract() -> &'static str { include_str!("../docs/contract.md") }
pub fn message() -> &'static str { include_str!("../templates/message.txt") }
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn contracts_document() { assert!(contract().contains("v1")); }
    #[test]
    fn contracts_template() { assert!(message().contains("hi")); }
}
"#;

const DYNAMIC_READ_TEST: &str =
    "#[test]\nfn d() { let p = std::env::var(\"X\").unwrap(); let _ = std::fs::read(p); }\n";

#[test]
fn embedded_doc_in_foreign_repo_runs_includer_tests_not_fmt_clippy_only() {
    let (_tmp, root) = foreign_fixture(&[
        ("Cargo.toml", "[package]\nname=\"fx\"\n"),
        ("src/contracts.rs", EMBED_ACCESSOR),
    ]);
    let packet = packet_with_paths(&["docs/contract.md"]);
    let plan = plan_at(&root, &packet, None, &rust_profile());
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    assert!(plan.fallback_reason.is_none(), "fast scope stays fast");
    let nextest = nextest_step(&plan).expect("embedded doc must schedule nextest");
    assert_scoped_filterset_not_workspace_ci(&nextest.command);
    assert!(
        nextest.command.contains("test(contracts_document)"),
        "{}",
        nextest.command
    );
    assert!(
        nextest
            .description
            .contains("docs/contract.md -> src/contracts.rs"),
        "{}",
        nextest.description
    );
    for vacuous in ["test(tests)", "test(mod)", "test(lib)", "test(contracts)"] {
        assert!(!nextest.command.contains(vacuous), "{}", nextest.command);
    }
}

#[test]
fn embedded_template_in_foreign_repo_runs_includer_tests() {
    let (_tmp, root) = foreign_fixture(&[
        ("Cargo.toml", "[package]\nname=\"fx\"\n"),
        ("src/contracts.rs", EMBED_ACCESSOR),
    ]);
    let packet = packet_with_paths(&["templates/message.txt"]);
    let plan = plan_at(&root, &packet, None, &rust_profile());
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    let nextest = nextest_step(&plan).expect("embedded template must schedule nextest");
    assert!(
        nextest.command.contains("test(contracts_template)"),
        "{}",
        nextest.command
    );
}

#[test]
fn embedded_plan_is_deterministic_across_runs() {
    let (_tmp, root) = foreign_fixture(&[
        ("Cargo.toml", "[package]\nname=\"fx\"\n"),
        ("src/contracts.rs", EMBED_ACCESSOR),
    ]);
    let packet = packet_with_paths(&["templates/message.txt", "docs/contract.md"]);
    let a = plan_at(&root, &packet, None, &rust_profile());
    let b = plan_at(&root, &packet, None, &rust_profile());
    let cmds = |p: &VerificationPlan| {
        p.steps
            .iter()
            .map(|s| s.command.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(cmds(&a), cmds(&b));
    let nextest = nextest_step(&a).expect("nextest");
    assert!(
        nextest
            .command
            .contains("test(contracts_document) + test(contracts_template)"),
        "{}",
        nextest.command
    );
}

#[test]
fn unreferenced_doc_stays_cheap_even_with_dynamic_reads_elsewhere() {
    let (_tmp, root) = foreign_fixture(&[
        ("Cargo.toml", "[package]\nname=\"fx\"\n"),
        ("tests/dyn.rs", DYNAMIC_READ_TEST),
    ]);
    let packet = packet_with_paths(&["docs/guide.md"]);
    let plan = plan_at(&root, &packet, None, &rust_profile());
    assert!(!plan.refused);
    assert!(plan.fallback_reason.is_none());
    assert!(nextest_step(&plan).is_none(), "{:?}", plan.steps);
}

#[test]
fn unreferenced_asset_is_annotated_not_blocked_without_dynamic_reads() {
    let (_tmp, root) = foreign_fixture(&[
        ("Cargo.toml", "[package]\nname=\"fx\"\n"),
        ("src/lib.rs", "pub fn f() {}\n"),
    ]);
    let packet = packet_with_paths(&["assets/logo.png", "data/x.csv"]);
    let plan = plan_at(&root, &packet, None, &rust_profile());
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    assert!(nextest_step(&plan).is_none());
    assert!(plan.steps.iter().any(|s| s.command.contains("fmt")));
}

#[test]
fn unreferenced_asset_refuses_when_repo_has_dynamic_test_reads() {
    let (_tmp, root) = foreign_fixture(&[
        ("Cargo.toml", "[package]\nname=\"fx\"\n"),
        ("tests/dyn.rs", DYNAMIC_READ_TEST),
    ]);
    let packet = packet_with_paths(&["assets/logo.png"]);
    let plan = plan_at(&root, &packet, None, &rust_profile());
    assert!(plan.refused);
    assert!(plan.steps.is_empty());
    assert!(
        plan.fallback_reason
            .as_deref()
            .unwrap_or("")
            .contains("unresolved reads")
    );
}

#[test]
fn referenced_but_untestable_embed_refuses_or_falls_back_to_full() {
    let (_tmp, root) = foreign_fixture(&[
        ("Cargo.toml", "[package]\nname=\"fx\"\n"),
        (
            "tests/common/mod.rs",
            "pub fn d() -> &'static str { include_str!(\"../../docs/x.md\") }\n",
        ),
    ]);
    let packet = packet_with_paths(&["docs/x.md"]);
    let refused = plan_at(&root, &packet, None, &rust_profile());
    assert!(refused.refused);
    assert!(
        refused
            .fallback_reason
            .as_deref()
            .unwrap_or("")
            .contains("no #[test]")
    );

    let layout = crate::state::layout::Layout::new(&root);
    let full = build_plan_scoped_with_options(
        &packet,
        &Rules::default(),
        &[],
        &crate::config::model::VerifyConfig::default(),
        &rust_profile(),
        VerifyScope::Fast,
        None,
        &layout,
        false,
        true,
    );
    assert!(!full.refused);
    assert!(
        full.fallback_reason
            .as_deref()
            .unwrap_or("")
            .contains("fast scope unavailable")
    );
}

#[test]
fn production_includer_without_inline_tests_refuses_without_mapping() {
    let (_tmp, root) = foreign_fixture(&[
        ("Cargo.toml", "[package]\nname=\"fx\"\n"),
        (
            "src/a.rs",
            "pub fn t() -> &'static str { include_str!(\"../docs/t.md\") }\n",
        ),
    ]);
    let packet = packet_with_paths(&["docs/t.md"]);
    let plan = plan_at(&root, &packet, None, &rust_profile());
    assert!(plan.refused);
    assert!(
        plan.fallback_reason
            .as_deref()
            .unwrap_or("")
            .contains("test_mapping unavailable")
    );
}

#[test]
fn mapped_production_includer_cannot_rescue_unmapped_changed_source() {
    let (_tmp, root) = foreign_fixture(&[
        ("Cargo.toml", "[package]\nname=\"fx\"\n"),
        (
            "src/reader.rs",
            "pub fn text() -> &'static str { include_str!(\"../templates/x.txt\") }\n",
        ),
    ]);
    let conn = rusqlite::Connection::open(root.join("mapping.db")).unwrap();
    conn.execute_batch("CREATE TABLE project_files (id INTEGER PRIMARY KEY, file_path TEXT);
        CREATE TABLE project_symbols (id INTEGER PRIMARY KEY, symbol_name TEXT, file_id INTEGER);
        CREATE TABLE test_mapping (test_symbol_id INTEGER, test_file_id INTEGER, tested_symbol_id INTEGER, tested_file_id INTEGER);
        INSERT INTO project_files VALUES (1, 'src/reader.rs'), (2, 'src/check.rs');
        INSERT INTO project_symbols VALUES (1, 'reader_contract', 2);
        INSERT INTO test_mapping VALUES (1, 2, NULL, 1);").unwrap();
    let pure = plan_at(
        &root,
        &packet_with_paths(&["templates/x.txt"]),
        Some(&conn),
        &rust_profile(),
    );
    assert!(
        !pure.refused,
        "pure D3(d) must keep working: {:?}",
        pure.fallback_reason
    );
    assert!(
        nextest_step(&pure)
            .unwrap()
            .command
            .contains("test(reader_contract)")
    );
    let mixed = plan_at(
        &root,
        &packet_with_paths(&["src/unmapped.rs", "templates/x.txt"]),
        Some(&conn),
        &rust_profile(),
    );
    assert!(
        mixed.refused,
        "mapped includer must not rescue unmapped source: {:?}",
        mixed.steps
    );
    assert!(
        mixed
            .fallback_reason
            .as_deref()
            .unwrap()
            .contains("changed source")
    );
}

#[test]
fn packaging_plus_embedded_share_one_nextest_step() {
    let (_tmp, root) = foreign_fixture(&[
        ("Cargo.toml", "[package]\nname=\"fx\"\n"),
        ("src/contracts.rs", EMBED_ACCESSOR),
    ]);
    let packet = packet_with_paths(&["packaging/homebrew/x.rb", "docs/contract.md"]);
    let plan = plan_at(&root, &packet, None, &rust_profile());
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    let steps: Vec<_> = plan
        .steps
        .iter()
        .filter(|s| s.command.contains("nextest"))
        .collect();
    assert_eq!(steps.len(), 1, "{:?}", plan.steps);
    assert!(steps[0].command.contains("test(bump_manifests)"));
    assert!(steps[0].command.contains("test(contracts_document)"));
}

#[test]
fn non_rust_profile_keeps_cheap_docs_unchanged() {
    let (_tmp, root) = foreign_fixture(&[("src/contracts.rs", EMBED_ACCESSOR)]);
    let packet = packet_with_paths(&["docs/contract.md"]);
    let plan = plan_at(
        &root,
        &packet,
        None,
        &crate::platform::repository::RepositoryProfile::default(),
    );
    assert!(!plan.refused);
    assert!(nextest_step(&plan).is_none(), "non-Rust embedding is 0570");
}

// ---- 0549 address-findings: forms, dynamic reads, workspace, deleted ----

#[rstest::rstest]
#[case::include_bytes(
    "#[test]\nfn t_bytes() { let _ = include_bytes!(\"../data/a.bin\"); }\n",
    "data/a.bin",
    "t_bytes"
)]
#[case::include_macro(
    "#[test]\nfn t_incl() { let _ = include!(\"../data/gen.in\"); }\n",
    "data/gen.in",
    "t_incl"
)]
#[case::brace_form(
    "#[test]\nfn t_brace() { let _ = include_str! { \"../data/b.txt\" }; }\n",
    "data/b.txt",
    "t_brace"
)]
#[case::literal_runtime_read(
    "#[test]\nfn t_read() { let _ = std::fs::read_to_string(\"data/r.csv\"); }\n",
    "data/r.csv",
    "t_read"
)]
fn embedded_forms_select_function_names(
    #[case] source: &str,
    #[case] changed: &str,
    #[case] stem: &str,
) {
    let (_tmp, root) = foreign_fixture(&[
        ("Cargo.toml", "[package]\nname=\"fx\"\n"),
        ("tests/t.rs", source),
    ]);
    let plan = plan_at(&root, &packet_with_paths(&[changed]), None, &rust_profile());
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    let nextest = nextest_step(&plan).expect("nextest");
    assert!(
        nextest.command.contains(&format!("test({stem})")),
        "{}",
        nextest.command
    );
}

#[test]
fn two_member_workspace_resolves_manifest_dir_per_crate() {
    let (_tmp, root) = foreign_fixture(&[
        (
            "Cargo.toml",
            "[workspace]\nmembers=[\"packages/a\",\"services/b\"]\n",
        ),
        ("packages/a/Cargo.toml", "[package]\nname=\"a\"\n"),
        ("services/b/Cargo.toml", "[package]\nname=\"b\"\n"),
        (
            "services/b/src/lib.rs",
            "#[test]\nfn b_reads() { let _ = include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/fixtures/m.txt\")); }\n",
        ),
    ]);
    let plan = plan_at(
        &root,
        &packet_with_paths(&["services/b/fixtures/m.txt"]),
        None,
        &rust_profile(),
    );
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    assert!(
        nextest_step(&plan)
            .expect("nextest")
            .command
            .contains("test(b_reads)")
    );
}

#[test]
fn format_built_read_is_dynamic_so_unreferenced_fixture_refuses() {
    // P1-3: a `format!`-built path must not count as a literal read.
    let (_tmp, root) = foreign_fixture(&[
        ("Cargo.toml", "[package]\nname=\"fx\"\n"),
        (
            "tests/t.rs",
            "#[test]\nfn t() { let n = \"case1\"; let _ = std::fs::read_to_string(format!(\"tests/fixtures/{n}.json\")); }\n",
        ),
    ]);
    let plan = plan_at(
        &root,
        &packet_with_paths(&["tests/fixtures/case1.json"]),
        None,
        &rust_profile(),
    );
    assert!(plan.refused, "{:?}", plan.steps);
}

#[test]
fn unmodeled_file_macro_makes_unreferenced_fixture_refuse() {
    let (_tmp, root) = foreign_fixture(&[
        ("Cargo.toml", "[package]\nname=\"fx\"\n"),
        (
            "src/q.rs",
            "fn q() { sqlx::query_file!(\"queries/a.sql\"); }\n",
        ),
    ]);
    let plan = plan_at(
        &root,
        &packet_with_paths(&["queries/b.sql"]),
        None,
        &rust_profile(),
    );
    assert!(plan.refused);
}

#[test]
fn unreferenced_csv_control_is_annotated_in_plan() {
    let (_tmp, root) = foreign_fixture(&[
        ("Cargo.toml", "[package]\nname=\"fx\"\n"),
        ("src/lib.rs", "pub fn f() {}\n"),
    ]);
    let plan = plan_at(
        &root,
        &packet_with_paths(&["data/x.csv"]),
        None,
        &rust_profile(),
    );
    assert!(!plan.refused);
    assert!(
        plan.steps[0]
            .description
            .contains("no direct include/read found by the lexical lookup for: data/x.csv"),
        "{}",
        plan.steps[0].description
    );
}

#[test]
fn deleted_embedded_material_still_selects_includer_tests() {
    let (_tmp, root) = foreign_fixture(&[
        ("Cargo.toml", "[package]\nname=\"fx\"\n"),
        ("src/contracts.rs", EMBED_ACCESSOR),
    ]);
    let mut packet = packet_with_paths(&["templates/message.txt"]);
    packet.changes[0].status = "Deleted".to_string();
    let plan = plan_at(&root, &packet, None, &rust_profile());
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    assert!(
        nextest_step(&plan)
            .expect("nextest")
            .command
            .contains("test(contracts_template)")
    );
}

#[test]
fn renamed_embedded_material_selects_tests_via_old_path() {
    let (_tmp, root) = foreign_fixture(&[
        ("Cargo.toml", "[package]\nname=\"fx\"\n"),
        ("src/contracts.rs", EMBED_ACCESSOR),
    ]);
    let mut packet = packet_with_paths(&["templates/renamed.txt"]);
    packet.changes[0].status = "Renamed".to_string();
    packet.changes[0].old_path = Some(PathBuf::from("templates/message.txt"));
    let plan = plan_at(&root, &packet, None, &rust_profile());
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    assert!(
        nextest_step(&plan)
            .expect("nextest")
            .command
            .contains("test(contracts_template)")
    );
}

#[cfg(windows)]
#[test]
fn windows_case_difference_still_matches_embedded_path() {
    let (_tmp, root) = foreign_fixture(&[
        ("Cargo.toml", "[package]\nname=\"fx\"\n"),
        ("src/contracts.rs", EMBED_ACCESSOR),
    ]);
    let plan = plan_at(
        &root,
        &packet_with_paths(&["Templates/Message.TXT"]),
        None,
        &rust_profile(),
    );
    assert!(
        nextest_step(&plan)
            .expect("nextest")
            .command
            .contains("test(contracts_template)")
    );
}

#[test]
fn engine_tree_looks_up_non_cheap_fixture_but_keeps_table_for_cheap_docs() {
    // The engine's own cheap docs keep the hand-written table; a non-cheap
    // path is still checked by the lookup (it is unreferenced here, so the
    // pre-existing refuse-on-unmapped behavior is unchanged).
    let packet = packet_with_paths(&["README.md"]);
    let plan = plan_fast(&packet, None, &rust_profile());
    let nextest = nextest_step(&plan).expect("engine table inject");
    assert!(nextest.command.contains("readme_has_daily_5_front_door"));
}

// ---- 0549 gate2 P1-1: formerly-material unreferenced paths keep refusing ----

#[rstest::rstest]
#[case::nested_cargo_manifest("crates/core/Cargo.toml")]
#[case::cargo_config(".cargo/config.toml")]
#[case::yaml_fixture("tests/fixtures/a.yaml")]
#[case::sql_fixture("db/seed.sql")]
fn unreferenced_formerly_material_path_still_refuses(#[case] changed: &str) {
    // These paths are not the literal helper argument. The production dynamic read must not be what refuses them.
    let (_tmp, root) = foreign_fixture(&[
        ("Cargo.toml", "[package]\nname=\"fx\"\n"),
        (
            "src/loader.rs",
            "pub fn load(p: &std::path::Path) -> String { std::fs::read_to_string(p).unwrap_or_default() }\n",
        ),
        (
            "tests/it.rs",
            "#[test]\nfn it() { let _ = fx::loader::load(std::path::Path::new(\"tests/fixtures/a.json\")); }\n",
        ),
    ]);
    let plan = plan_at(&root, &packet_with_paths(&[changed]), None, &rust_profile());
    assert!(
        plan.refused,
        "{changed} must not become a fmt+clippy-only pass: {:?}",
        plan.steps
    );
}

#[test]
fn referenced_helper_json_selects_its_test() {
    let (_tmp, root) = foreign_fixture(&[
        ("Cargo.toml", "[package]\nname=\"fx\"\n"),
        (
            "src/loader.rs",
            "pub fn load(p: &std::path::Path) -> String { std::fs::read_to_string(p).unwrap_or_default() }\n",
        ),
        (
            "tests/it.rs",
            "#[test]\nfn it() { let _ = fx::loader::load(std::path::Path::new(\"tests/fixtures/a.json\")); }\n",
        ),
    ]);
    let plan = plan_at(
        &root,
        &packet_with_paths(&["tests/fixtures/a.json"]),
        None,
        &rust_profile(),
    );
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    assert!(
        nextest_step(&plan)
            .expect("nextest")
            .command
            .contains("test(it)")
    );
}

#[test]
fn literal_helper_path_is_attributed_and_runtime_built_path_stays_accepted() {
    let (_tmp, root) = foreign_fixture(&[
        ("Cargo.toml", "[package]\nname=\"fx\"\n"),
        (
            "src/lib.rs",
            "pub fn load(p: &std::path::Path) -> String { std::fs::read_to_string(p).unwrap_or_default() }\npub fn render() { let path = format!(\"data/case.csv\"); let _ = std::fs::read_to_string(path); }\n",
        ),
        (
            "tests/reader.rs",
            "#[test]\nfn helper_reader() { let _ = fx::load(std::path::Path::new(\"assets/logo.png\")); }\n",
        ),
    ]);
    let logo = plan_at(
        &root,
        &packet_with_paths(&["assets/logo.png"]),
        None,
        &rust_profile(),
    );
    assert!(!logo.refused, "{:?}", logo.fallback_reason);
    let nextest = nextest_step(&logo).expect("nextest");
    assert!(
        nextest.command.contains("test(helper_reader)"),
        "{}",
        nextest.command
    );
    assert!(
        !nextest
            .description
            .contains("no direct include/read found by the lexical lookup"),
        "{}",
        nextest.description
    );
    let other = plan_at(
        &root,
        &packet_with_paths(&["assets/other.png"]),
        None,
        &rust_profile(),
    );
    assert!(!other.refused, "{:?}", other.fallback_reason);
    assert!(nextest_step(&other).is_none(), "{:?}", other.steps);
    let built = plan_at(
        &root,
        &packet_with_paths(&["data/case.csv"]),
        None,
        &rust_profile(),
    );
    assert!(!built.refused, "{:?}", built.fallback_reason);
    assert!(nextest_step(&built).is_none(), "{:?}", built.steps);
}

#[test]
fn embedded_mixed_legacy_path_is_named_in_refusal() {
    let (_tmp, root) = foreign_fixture(&[
        ("Cargo.toml", "[package]\nname=\"fx\"\n"),
        ("src/lib.rs", "pub fn f() {}\n"),
    ]);
    let plan = plan_at(
        &root,
        &packet_with_paths(&["src/lib.rs", "data/x.sql"]),
        None,
        &rust_profile(),
    );
    assert!(plan.refused);
    assert!(
        plan.fallback_reason
            .as_deref()
            .unwrap_or("")
            .contains("data/x.sql")
    );
}

#[test]
fn embedded_mapping_includer_head_mismatch_refuses_after_repair() {
    let (_tmp, root) = foreign_fixture(&[
        ("Cargo.toml", "[package]\nname=\"fx\"\n"),
        (
            "src/render.rs",
            "pub fn render() -> &'static str { include_str!(\"../message.txt\") }\n",
        ),
    ]);
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    seed_mapping_row(&conn);
    seed_index_head(&conn, "old-hash");
    conn.execute_batch("CREATE TABLE project_files (id INTEGER PRIMARY KEY, file_path TEXT); INSERT INTO project_files VALUES (1, 'src/render.rs');").unwrap();
    let mut packet = packet_with_paths(&["message.txt"]);
    packet.head_hash = Some("new-hash".to_string());
    assert_eq!(
        classify_test_mapping_freshness(&conn, &packet),
        MappingFreshness::HeadMismatch
    );
    let plan = plan_at(&root, &packet, Some(&conn), &rust_profile());
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty());
    let reason = plan.fallback_reason.as_deref().unwrap_or("");
    assert!(
        reason.contains("head_hash") || reason.contains("auto-index failed"),
        "{reason}"
    );
}

#[test]
#[ignore = "0549 local qualification: engine edit refusal-rate cohort; owner track 0549"]
fn embedded_engine_edit_refusal_rate_qualification() {
    let root = camino::Utf8Path::new(env!("CARGO_MANIFEST_DIR"));
    let cohort = [
        "README.md",
        "SECURITY.md",
        "docs/Features.md",
        "docs/verify-performance.md",
        "docs/Engineering.md",
        "docs/agent-output-contract.md",
        "tests/fixtures/qualification.csv",
        "tests/fixtures/qualification.txt",
        "assets/qualification.png",
        "docs/api/openapi.json",
    ];
    let mut refused = 0;
    for path in cohort {
        let plan = plan_at(root, &packet_with_paths(&[path]), None, &rust_profile());
        refused += usize::from(plan.refused);
        eprintln!(
            "engine cohort {path}: refused={} reason={:?}",
            plan.refused, plan.fallback_reason
        );
    }
    eprintln!("0549 engine edit refusal rate: {refused}/{}", cohort.len());
}

#[rstest::rstest]
#[case("png")]
#[case("csv")]
#[case("json")]
fn helper_mediated_read_residual_is_explicit(#[case] extension: &str) {
    let helper_test = format!(
        "#[test] fn helper_reader() {{ let _ = fx::load(std::path::Path::new(\"tests/fixtures/value.{extension}\")); }}"
    );
    let (_tmp, root) = foreign_fixture(&[
        ("Cargo.toml", "[package]\nname='fx'\n"),
        (
            "src/lib.rs",
            "pub fn load(p: &std::path::Path) -> String { std::fs::read_to_string(p).unwrap_or_default() }",
        ),
        ("tests/reader.rs", &helper_test),
    ]);
    let plan = plan_at(
        &root,
        &packet_with_paths(&[&format!("tests/fixtures/value.{extension}")]),
        None,
        &rust_profile(),
    );
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    let nextest = nextest_step(&plan).expect("nextest");
    assert!(
        nextest.command.contains("test(helper_reader)"),
        "{}",
        nextest.command
    );
    assert!(
        !nextest
            .description
            .contains("no direct include/read found by the lexical lookup"),
        "{}",
        nextest.description
    );
}

#[test]
fn full_planning_retains_root_profile_without_nested_discovery() {
    let (_tmp, root) = foreign_fixture(&[("backend/Cargo.toml", "malformed [")]);
    let profile = crate::platform::repository::detect_repository(root.as_std_path());
    assert!(profile.rust.is_none());
    let plan = build_plan_scoped_with_options(
        &packet_with_paths(&["message.txt"]),
        &Rules::default(),
        &[],
        &crate::config::model::VerifyConfig::default(),
        &profile,
        VerifyScope::Full,
        None,
        &crate::state::layout::Layout::new(&root),
        false,
        false,
    );
    assert!(!plan.refused, "full must not perform nested discovery");
    assert!(plan.steps.iter().all(|s| !s.command.starts_with("cargo ")));
    assert!(profile.rust.is_none());
}

#[test]
fn embedded_nested_profile_and_documentation_contract_locks() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    fn collect_production_rust(dir: &Path, files: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_dir() {
                if entry.file_name() != "tests" {
                    collect_production_rust(&path, files);
                }
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs")
                && entry.file_name() != "tests.rs"
            {
                files.push(path);
            }
        }
    }
    let mut files = Vec::new();
    for dir in ["src/verify", "src/commands/verify"] {
        collect_production_rust(&root.join(dir), &mut files);
    }
    files.sort();
    assert!(files.iter().any(|p| p.ends_with("embedded.rs")));
    for path in files {
        let rel = path
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let text = fs::read_to_string(&path).unwrap();
        let bytes = text.as_bytes();
        let mut at = 0;
        while at < bytes.len() {
            // Ignore strings/comments, including inline unit-test assertion
            // strings. A forbidden production identifier still fails the lock.
            if let Some(end) = consume_skipped(&text, at, &rel).unwrap() {
                at = end;
                continue;
            }
            if is_ident_byte(bytes[at]) {
                let start = at;
                while at < bytes.len() && is_ident_byte(bytes[at]) {
                    at += 1;
                }
                let token = &text[start..at];
                for forbidden in [
                    "bind_nested_manifests",
                    "nested_rust_profile",
                    "ensure_rust_profile_for_manifests",
                    "shell_words",
                    "rust_manifest_paths",
                ] {
                    assert_ne!(
                        token, forbidden,
                        "{rel}: removed nested-profile/dependency identifier {forbidden}"
                    );
                }
            } else {
                at += text[at..].chars().next().map(char::len_utf8).unwrap_or(1);
            }
        }
    }
    for path in ["docs/Features.md", "docs/verify-performance.md"] {
        let text = std::fs::read_to_string(root.join(path)).unwrap();
        for forbidden in ["manifest paths", "bind manifest", "explicit manifest"] {
            assert!(
                !text.contains(forbidden),
                "{path}: obsolete nested-command claim {forbidden}"
            );
        }
    }
}

#[rstest::rstest]
#[case("no_database")]
#[case("empty_mapping")]
#[case("packet_head_missing")]
fn embedded_production_mapping_freshness_refuses_without_trust(#[case] state: &str) {
    let (_tmp, root) = foreign_fixture(&[
        ("Cargo.toml", "[package]\nname='fx'\n"),
        (
            "src/reader.rs",
            "pub fn text() -> &'static str { include_str!(\"../templates/message.txt\") }\n",
        ),
    ]);
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    let mut packet = packet_with_paths(&["templates/message.txt"]);
    if state == "empty_mapping" {
        conn.execute_batch("CREATE TABLE test_mapping (test_symbol_id INTEGER, test_file_id INTEGER, tested_symbol_id INTEGER, tested_file_id INTEGER);").unwrap();
        assert_eq!(
            classify_test_mapping_freshness(&conn, &packet),
            MappingFreshness::Empty
        );
    } else if state == "packet_head_missing" {
        seed_mapping_row(&conn);
        seed_index_head(&conn, "indexed-parent");
        packet.head_hash = None;
        assert_eq!(
            classify_test_mapping_freshness(&conn, &packet),
            MappingFreshness::PacketHeadMissing
        );
    }
    let database = (state != "no_database").then_some(&conn);
    let plan = plan_at(&root, &packet, database, &rust_profile());
    assert!(plan.refused, "{state}: {:?}", plan.steps);
    assert!(plan.steps.is_empty());
    let reason = plan.fallback_reason.as_deref().unwrap_or("");
    let expected = match state {
        "no_database" => "test_mapping unavailable",
        "empty_mapping" => "test_mapping is empty",
        _ => "test_mapping freshness unverifiable",
    };
    assert!(reason.contains(expected), "{state}: {reason}");
}

#[test]
fn embedded_external_test_mapping_cannot_rescue_unmapped_new_source() {
    let (_tmp, root) = foreign_fixture(&[
        ("Cargo.toml", "[package]\nname='fx'\n"),
        (
            "src/reader.rs",
            "pub fn text() -> &'static str { include_str!(\"../templates/message.txt\") }\n",
        ),
        ("src/new.rs", "pub fn new_source() {}\n"),
        (
            "tests/render_it.rs",
            "#[test] fn external_reader_contract() {}\n",
        ),
    ]);
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch("CREATE TABLE project_files (id INTEGER PRIMARY KEY, file_path TEXT);
        CREATE TABLE project_symbols (id INTEGER PRIMARY KEY, symbol_name TEXT, file_id INTEGER);
        CREATE TABLE test_mapping (test_symbol_id INTEGER, test_file_id INTEGER, tested_symbol_id INTEGER, tested_file_id INTEGER);
        INSERT INTO project_files VALUES (1, 'src/reader.rs'), (2, 'tests/render_it.rs');
        INSERT INTO project_symbols VALUES (1, 'external_reader_contract', 2);
        INSERT INTO test_mapping VALUES (1, 2, NULL, 1);").unwrap();
    let pure = plan_at(
        &root,
        &packet_with_paths(&["templates/message.txt"]),
        Some(&conn),
        &rust_profile(),
    );
    assert!(!pure.refused, "{:?}", pure.fallback_reason);
    // D3(d)'s existing file-level stem exception is deliberate (0549-P3-2).
    assert!(
        nextest_step(&pure)
            .unwrap()
            .command
            .contains("test(render_it)")
    );
    let mixed = plan_at(
        &root,
        &packet_with_paths(&["src/new.rs", "templates/message.txt"]),
        Some(&conn),
        &rust_profile(),
    );
    assert!(mixed.refused, "{:?}", mixed.steps);
    assert!(mixed.steps.is_empty());
    assert!(
        mixed
            .fallback_reason
            .as_deref()
            .unwrap_or("")
            .contains("changed source")
    );
}

#[test]
fn mixed_mapped_source_preserves_unreferenced_csv_and_scan_annotations() {
    let (_tmp, root) = foreign_fixture(&[
        ("Cargo.toml", "[package]\nname='fx'\n"),
        (
            "src/alpha.rs",
            "pub fn a() {}\n#[cfg(test)] mod tests { #[test] fn alpha_ok() {} }\n",
        ),
    ]);
    fs::write(
        root.join("src/generated.rs"),
        " ".repeat(super::embedded::MAX_FILE_BYTES as usize + 1),
    )
    .unwrap();
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch("CREATE TABLE project_files (id INTEGER PRIMARY KEY, file_path TEXT);
        CREATE TABLE project_symbols (id INTEGER PRIMARY KEY, symbol_name TEXT, file_id INTEGER);
        CREATE TABLE test_mapping (test_symbol_id INTEGER, test_file_id INTEGER, tested_symbol_id INTEGER, tested_file_id INTEGER);
        INSERT INTO project_files VALUES (1, 'src/alpha.rs');
        INSERT INTO project_symbols VALUES (1, 'alpha_ok', 1);
        INSERT INTO test_mapping VALUES (1, 1, NULL, 1);").unwrap();
    let plan = plan_at(
        &root,
        &packet_with_paths(&["src/alpha.rs", "data/x.csv"]),
        Some(&conn),
        &rust_profile(),
    );
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    let nextest = nextest_step(&plan).unwrap();
    assert!(nextest.command.contains("test(alpha_ok)"));
    assert!(
        nextest
            .description
            .contains("no direct include/read found by the lexical lookup for: data/x.csv"),
        "{}",
        nextest.description
    );
    assert!(
        nextest
            .description
            .contains("skipped token-free oversized source src/generated.rs"),
        "{}",
        nextest.description
    );
    assert!(
        !nextest.description.contains("plus embedded-material tests"),
        "unreferenced material must not claim embedded tests: {}",
        nextest.description
    );
}

#[rstest::rstest]
#[case("assets/logo.png", false)]
#[case("docs/guide.md", true)]
fn non_rust_zero_step_profile_has_no_annotation_step(#[case] changed: &str, #[case] bounded: bool) {
    let (_tmp, root) = foreign_fixture(&[("backend/Cargo.toml", "[package]\nname='fx'\n")]);
    if bounded {
        fs::create_dir(root.join("src")).unwrap();
        let file = fs::File::create(root.join("src/generated.rs")).unwrap();
        file.set_len(super::embedded::MAX_OVERSIZED_INSPECT_BYTES + 1)
            .unwrap();
    }
    let profile = crate::platform::repository::detect_repository(root.as_std_path());
    assert!(
        profile.rust.is_none(),
        "root-based profile must stay unchanged"
    );
    let plan = super::scoped::build_plan_scoped_with_rust_crates(
        &packet_with_paths(&[changed]),
        &Rules::default(),
        &[],
        &crate::config::model::VerifyConfig::default(),
        &profile,
        VerifyScope::Fast,
        None,
        &crate::state::layout::Layout::new(&root),
        false,
        false,
        Some(super::embedded::RustCrates::Present),
    );
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    assert_eq!(plan.fallback_reason, None);
    assert!(
        plan.steps.is_empty(),
        "zero-step profiles have nowhere to attach annotations: {:?}",
        plan.steps
    );
}

fn non_rust_plan(
    root: &camino::Utf8Path,
    paths: &[&str],
    profile: &crate::platform::repository::RepositoryProfile,
) -> VerificationPlan {
    plan_at(root, &packet_with_paths(paths), None, profile)
}

fn default_non_rust_plan(root: &camino::Utf8Path, paths: &[&str]) -> VerificationPlan {
    non_rust_plan(
        root,
        paths,
        &crate::platform::repository::RepositoryProfile::default(),
    )
}

fn assert_embed_reason(plan: &VerificationPlan, needle: &str) {
    assert!(plan.refused, "{:?}", plan.fallback_reason);
    let reason = plan.fallback_reason.as_deref().unwrap_or("");
    assert!(
        reason.contains("non-Rust embedded"),
        "missing non-Rust refusal in {reason}"
    );
    assert!(reason.contains(needle), "{reason}");
}

fn assert_not_embed_refused(plan: &VerificationPlan) {
    let reason = plan.fallback_reason.as_deref().unwrap_or("");
    assert!(
        !reason.contains("non-Rust embedded"),
        "unexpected non-Rust refusal: {reason}"
    );
}

const PY_LOAD: &str = "def load(p):\n    open(p).read()\n";

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn python_open_literal__changed_template__refuses() {
    let (_tmp, root) = foreign_fixture(&[("app.py", "open(\"templates/message.txt\").read()\n")]);
    let plan = default_non_rust_plan(&root, &["templates/message.txt"]);
    assert_embed_reason(
        &plan,
        "templates/message.txt: non-Rust embedded read (app.py: open)",
    );
    let decision = decide_non_rust(
        root.as_std_path(),
        &["templates/message.txt".to_string()],
        |_| false,
    );
    assert!(decision.stems.is_empty());
    assert!(decision.needs_mapping.is_empty());
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn python_importlib_resources__resource_path__refuses() {
    let src = "import importlib.resources\nimportlib.resources.read_text(\"app\", \"templates/message.txt\")\n";
    let (_tmp, root) = foreign_fixture(&[("app.py", src)]);
    let hit = default_non_rust_plan(&root, &["templates/message.txt"]);
    assert_embed_reason(
        &hit,
        "templates/message.txt: non-Rust embedded read (app.py: importlib.resources)",
    );
    let readme = default_non_rust_plan(&root, &["README.md"]);
    assert!(!readme.refused, "{:?}", readme.fallback_reason);
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn python_basename_helper__license__refuses() {
    let (_tmp, root) = foreign_fixture(&[
        ("app.py", PY_LOAD),
        (
            "test_app.py",
            "def load(p):\n    open(p).read()\nload(\"LICENSE\")\n",
        ),
    ]);
    let plan = default_non_rust_plan(&root, &["LICENSE"]);
    assert_embed_reason(&plan, "LICENSE: non-Rust embedded read (test_app.py: open)");
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn python_basename_helper__docs_license__stays_unreferenced() {
    let (_tmp, root) = foreign_fixture(&[(
        "app.py",
        "def load(p):\n    open(p).read()\nload(\"LICENSE\")\n",
    )]);
    let plan = default_non_rust_plan(&root, &["docs/LICENSE"]);
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn python_basename_helper__unreferenced_license__stays_zero_step() {
    let (_tmp, root) = foreign_fixture(&[("app.py", "x = 1\n")]);
    let plan = default_non_rust_plan(&root, &["LICENSE"]);
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn python_runtime_join__other_template__stays_accepted() {
    let src = "import os\ndef load(p):\n    open(p).read()\nload(os.path.join(base, \"templates/other.txt\"))\n";
    let (_tmp, root) = foreign_fixture(&[("app.py", src)]);
    let plan = default_non_rust_plan(&root, &["templates/other.txt"]);
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn python_render_forward__message_literal__stays_outside_one_hop() {
    let src = "import os\ndef load(p):\n    open(p).read()\ndef render(name):\n    return load(os.path.join(base, name))\nrender(\"templates/message.txt\")\n";
    let (_tmp, root) = foreign_fixture(&[("app.py", src)]);
    let plan = default_non_rust_plan(&root, &["templates/message.txt"]);
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn python_comment_open__is_not_a_consumer() {
    let (_tmp, root) = foreign_fixture(&[("app.py", "# open(\"templates/message.txt\")\nx = 1\n")]);
    let plan = default_non_rust_plan(&root, &["templates/message.txt"]);
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn python_open_literal__keyword_file__refuses() {
    let (_tmp, root) = foreign_fixture(&[("app.py", "open(file=\"templates/message.txt\")\n")]);
    let plan = default_non_rust_plan(&root, &["templates/message.txt"]);
    assert_embed_reason(
        &plan,
        "templates/message.txt: non-Rust embedded read (app.py: open)",
    );
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn python_importlib__joinpath_segments__refuses() {
    let src = "import importlib.resources\nimportlib.resources.files(\"app\").joinpath(\"templates\", \"message.txt\").read_text()\n";
    let (_tmp, root) = foreign_fixture(&[("app.py", src)]);
    let plan = default_non_rust_plan(&root, &["templates/message.txt"]);
    assert_embed_reason(
        &plan,
        "templates/message.txt: non-Rust embedded read (app.py: importlib.resources)",
    );
    let package = default_non_rust_plan(&root, &["app"]);
    assert_not_embed_refused(&package);
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn go_embed_file__changed_template__refuses() {
    let src = "package main\n//go:embed templates/message.txt\nvar b []byte\n";
    let (_tmp, root) = foreign_fixture(&[("embed.go", src), ("templates/message.txt", "hi\n")]);
    let plan = default_non_rust_plan(&root, &["templates/message.txt"]);
    assert_embed_reason(
        &plan,
        "templates/message.txt: non-Rust embedded read (embed.go: go:embed)",
    );
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn go_embed_dir__nested_file__refuses_and_other_tree_stays() {
    let src = "package main\n//go:embed templates\nvar fs embed.FS\n";
    let (_tmp, root) = foreign_fixture(&[
        ("embed.go", src),
        ("templates/message.txt", "hi\n"),
        ("other/note.txt", "x\n"),
    ]);
    let hit = default_non_rust_plan(&root, &["templates/message.txt"]);
    assert_embed_reason(
        &hit,
        "templates/message.txt: non-Rust embedded read (embed.go: go:embed)",
    );
    let miss = default_non_rust_plan(&root, &["other/note.txt"]);
    assert!(!miss.refused, "{:?}", miss.fallback_reason);
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn go_readfile_basename__license__refuses() {
    let src = "package main\nfunc load(p string) {\n\tos.ReadFile(p)\n}\nfunc main() { load(\"LICENSE\") }\n";
    let (_tmp, root) = foreign_fixture(&[("read.go", src)]);
    let plan = default_non_rust_plan(&root, &["LICENSE"]);
    assert_embed_reason(
        &plan,
        "LICENSE: non-Rust embedded read (read.go: os.ReadFile)",
    );
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn go_runtime_join__other_template__stays_accepted() {
    let src = "package other\nfunc load(p string) {\n\tos.ReadFile(p)\n}\nfunc main() { load(filepath.Join(base, \"templates/other.txt\")) }\n";
    let (_tmp, root) = foreign_fixture(&[("other/join.go", src)]);
    let plan = default_non_rust_plan(&root, &["templates/other.txt"]);
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn go_embed_star__package_file_only() {
    let src = "package main\n//go:embed *\nvar b embed.FS\n";
    let (_tmp, root) = foreign_fixture(&[
        ("embed.go", src),
        ("LICENSE", "mit\n"),
        ("templates/message.txt", "hi\n"),
    ]);
    let license = default_non_rust_plan(&root, &["LICENSE"]);
    assert_embed_reason(
        &license,
        "LICENSE: non-Rust embedded read (embed.go: go:embed)",
    );
    let nested = default_non_rust_plan(&root, &["templates/message.txt"]);
    assert!(!nested.refused, "{:?}", nested.fallback_reason);
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn go_readfile__os_open_fixture__refuses() {
    let src = "package main\nfunc main() {\n\tos.Open(\"fixtures/data.txt\")\n}\n";
    let (_tmp, root) = foreign_fixture(&[("read.go", src)]);
    let plan = default_non_rust_plan(&root, &["fixtures/data.txt"]);
    assert_embed_reason(
        &plan,
        "fixtures/data.txt: non-Rust embedded read (read.go: os.Open)",
    );
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn go_readfile__ioutil_and_openfile__stay_accepted() {
    let src = "package main\nfunc main() {\n\tioutil.ReadFile(\"fixtures/data.txt\")\n\tos.OpenFile(\"fixtures/data.txt\", os.O_RDONLY, 0)\n}\n";
    let (_tmp, root) = foreign_fixture(&[("read.go", src)]);
    let plan = default_non_rust_plan(&root, &["fixtures/data.txt"]);
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn js_readfilesync_literal__changed_template__refuses() {
    let (_tmp, root) =
        foreign_fixture(&[("read.js", "fs.readFileSync(\"templates/message.txt\")\n")]);
    let plan = default_non_rust_plan(&root, &["templates/message.txt"]);
    assert_embed_reason(
        &plan,
        "templates/message.txt: non-Rust embedded read (read.js: readFileSync)",
    );
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn js_asset_import__png__refuses() {
    let (_tmp, root) = foreign_fixture(&[("app.ts", "import logo from \"./assets/logo.png\"\n")]);
    let plan = default_non_rust_plan(&root, &["assets/logo.png"]);
    assert_embed_reason(
        &plan,
        "assets/logo.png: non-Rust embedded read (app.ts: import)",
    );
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn js_basename_helper__license__refuses() {
    let src = "function load(p) {\n  fs.readFileSync(p)\n}\nload(\"LICENSE\")\n";
    let (_tmp, root) = foreign_fixture(&[("read.js", src)]);
    let plan = default_non_rust_plan(&root, &["LICENSE"]);
    assert_embed_reason(
        &plan,
        "LICENSE: non-Rust embedded read (read.js: readFileSync)",
    );
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn js_template_literal__other_png__stays_accepted() {
    let (_tmp, root) = foreign_fixture(&[("read.js", "fs.readFileSync(`assets/${name}.png`)\n")]);
    let plan = default_non_rust_plan(&root, &["assets/other.png"]);
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn js_asset_import__extensionless_png__refuses() {
    let (_tmp, root) = foreign_fixture(&[("app.ts", "import logo from \"./assets/logo\"\n")]);
    let plan = default_non_rust_plan(&root, &["assets/logo.png"]);
    assert_embed_reason(
        &plan,
        "assets/logo.png: non-Rust embedded read (app.ts: import)",
    );
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn js_asset_import__extensionless_source__stays_source() {
    let (_tmp, root) = foreign_fixture(&[("app.ts", "import logo from \"./assets/logo\"\n")]);
    let decision = decide_non_rust(
        root.as_std_path(),
        &[
            "assets/logo.ts".to_string(),
            "assets/logo.mjs".to_string(),
            "assets/logo/extra.png".to_string(),
        ],
        |_| false,
    );
    assert!(decision.refuse.is_none(), "{:?}", decision.refuse);
    assert!(decision.stems.is_empty());
    assert!(decision.needs_mapping.is_empty());
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn js_asset_import__alias_specifier__stays_accepted() {
    let src = "import a from \"@/assets/logo.png\"\nimport b from \"~/assets/logo.png\"\n";
    let (_tmp, root) = foreign_fixture(&[("app.ts", src)]);
    let plan = default_non_rust_plan(&root, &["assets/logo.png"]);
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn non_rust_source_only__does_not_embed_refuse() {
    let (_tmp, root) = foreign_fixture(&[("app.py", "open(\"templates/message.txt\")\n")]);
    let plan = default_non_rust_plan(&root, &["app.py"]);
    assert_not_embed_refused(&plan);
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn non_rust_source_only__mjs_edit__does_not_embed_refuse() {
    let (_tmp, root) = foreign_fixture(&[("app.mjs", "import \"./assets/logo.png\"\n")]);
    let plan = default_non_rust_plan(&root, &["app.mjs"]);
    assert_not_embed_refused(&plan);
}

fn write_scan_sources(root: &std::path::Path, count: usize) {
    let dir = root.join("pkg");
    fs::create_dir_all(&dir).unwrap();
    for index in 0..count {
        fs::write(dir.join(format!("f{index:04}.py")), b"x = 1\n").unwrap();
    }
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn non_rust_bounded_scan__noncheap__refuses() {
    let tmp = tempfile::tempdir().unwrap();
    write_scan_sources(tmp.path(), 2501);
    fs::write(tmp.path().join("notes.txt"), b"n\n").unwrap();
    let root = camino::Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
    let plan = default_non_rust_plan(&root, &["notes.txt"]);
    assert_embed_reason(&plan, "notes.txt: non-Rust embedded scan bound exceeded:");
    assert!(
        plan.fallback_reason
            .as_deref()
            .unwrap_or("")
            .contains("source files (max 2500)"),
        "{:?}",
        plan.fallback_reason
    );
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn non_rust_bounded_scan__cheap_docs__stays_zero_step() {
    let tmp = tempfile::tempdir().unwrap();
    write_scan_sources(tmp.path(), 2501);
    fs::create_dir_all(tmp.path().join("docs")).unwrap();
    fs::write(tmp.path().join("docs/contract.md"), b"v1\n").unwrap();
    let root = camino::Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
    let plan = default_non_rust_plan(&root, &["docs/contract.md"]);
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    let decision = decide_non_rust(
        root.as_std_path(),
        &["docs/contract.md".to_string()],
        |path| path == "docs/contract.md",
    );
    assert!(decision.refuse.is_none(), "{:?}", decision.refuse);
    assert!(
        decision
            .annotations
            .iter()
            .any(|note| note.contains("embedded lookup bounded: not verified")),
        "{:?}",
        decision.annotations
    );
}

struct UnreadablePy {
    path: PathBuf,
    #[cfg(windows)]
    _guard: fs::File,
}

impl UnreadablePy {
    fn create(path: &Path) -> Self {
        fs::write(path, b"print('x')\n").unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let file = fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(path)
                .unwrap();
            Self {
                path: path.to_path_buf(),
                _guard: file,
            }
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(path).unwrap().permissions();
            perms.set_mode(0o000);
            fs::set_permissions(path, perms).unwrap();
            Self {
                path: path.to_path_buf(),
            }
        }
    }
}

impl Drop for UnreadablePy {
    fn drop(&mut self) {
        let _ = &self.path;
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(meta) = fs::metadata(&self.path) {
                let mut perms = meta.permissions();
                perms.set_mode(0o644);
                let _ = fs::set_permissions(&self.path, perms);
            }
        }
    }
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn non_rust_unreadable__cheap_only__stays_zero_step() {
    let tmp = tempfile::tempdir().unwrap();
    let _guard = UnreadablePy::create(&tmp.path().join("bad.py"));
    fs::create_dir_all(tmp.path().join("docs")).unwrap();
    fs::write(tmp.path().join("docs/contract.md"), b"v1\n").unwrap();
    let root = camino::Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
    let plan = default_non_rust_plan(&root, &["docs/contract.md"]);
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn non_rust_unreadable__noncheap__refuses_without_os_text() {
    let tmp = tempfile::tempdir().unwrap();
    let _guard = UnreadablePy::create(&tmp.path().join("bad.py"));
    fs::write(tmp.path().join("notes.txt"), b"n\n").unwrap();
    let root = camino::Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
    let plan = default_non_rust_plan(&root, &["notes.txt"]);
    assert_embed_reason(&plan, "bad.py: unreadable");
    let reason = plan.fallback_reason.as_deref().unwrap_or("");
    assert!(
        !reason.contains("os error") && !reason.contains("Access is denied"),
        "{reason}"
    );
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn non_rust_unreadable__unterminated_string__refuses() {
    let (_tmp, root) = foreign_fixture(&[("app.py", "open(\"templates/message.txt\n")]);
    let plan = default_non_rust_plan(&root, &["notes.txt"]);
    assert_embed_reason(&plan, "app.py: unlexable");
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn non_rust_unreadable__unclosed_comment__refuses() {
    let (_tmp, root) =
        foreign_fixture(&[("app.js", "/* never closed\nimport \"./assets/logo.png\"\n")]);
    let plan = default_non_rust_plan(&root, &["notes.txt"]);
    assert_embed_reason(&plan, "app.js: unlexable");
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn non_rust_bounded_scan__oversized_file_count__refuses() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("pkg");
    fs::create_dir_all(&dir).unwrap();
    let body = vec![b'x'; super::embedded::MAX_FILE_BYTES as usize + 1];
    for index in 0..65 {
        fs::write(dir.join(format!("f{index:02}.py")), &body).unwrap();
    }
    fs::write(tmp.path().join("notes.txt"), b"n\n").unwrap();
    let root = camino::Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
    let plan = default_non_rust_plan(&root, &["notes.txt"]);
    assert_embed_reason(&plan, "notes.txt: non-Rust embedded scan bound exceeded:");
    assert!(
        plan.fallback_reason
            .as_deref()
            .unwrap_or("")
            .contains("max 64 oversized files"),
        "{:?}",
        plan.fallback_reason
    );
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn polyglot_rust_stem__still_selects_nextest() {
    let src = "pub fn contract() -> &'static str { include_str!(\"../docs/contract.md\") }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t_doc() { let _ = contract(); }\n}\n";
    let (_tmp, root) = foreign_fixture(&[
        ("Cargo.toml", "[package]\nname=\"fx\"\n"),
        ("src/lib.rs", src),
        ("docs/contract.md", "v1\n"),
    ]);
    let plan = non_rust_plan(&root, &["docs/contract.md"], &rust_profile());
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    let nextest = nextest_step(&plan).expect("rust include still selects nextest");
    assert!(
        nextest.command.contains("test(t_doc)"),
        "{}",
        nextest.command
    );
}

#[test]
#[allow(non_snake_case)] // project test naming: feature__condition__expected
fn polyglot_python_read__no_rust_consumer__refuses() {
    let (_tmp, root) = foreign_fixture(&[
        ("src/lib.rs", "pub fn unused() {}\n"),
        ("app.py", "open(\"assets/logo.png\").read()\n"),
    ]);
    let hit = default_non_rust_plan(&root, &["assets/logo.png"]);
    assert_embed_reason(
        &hit,
        "assets/logo.png: non-Rust embedded read (app.py: open)",
    );
    let miss = default_non_rust_plan(&root, &["assets/other.png"]);
    assert!(!miss.refused, "{:?}", miss.fallback_reason);
    assert_not_embed_refused(&miss);
}

/// 0615 DoD-4: rules as `load_rules_with_warnings` returns them for a file text.
fn rules_from_text_0615(text: &str) -> Rules {
    let tmp = tempfile::tempdir().unwrap();
    let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
    let layout = crate::state::layout::Layout::new(root);
    layout.ensure_state_dir().unwrap();
    fs::write(layout.rules_file(), text).unwrap();
    crate::policy::load::load_rules_with_warnings(&layout)
        .unwrap()
        .0
}

fn lib_rs_plan_0615(rules: &Rules) -> VerificationPlan {
    let packet = ImpactPacket {
        changes: vec![ChangedFile {
            path: PathBuf::from("src/lib.rs"),
            status: "Modified".to_string(),
            ..Default::default()
        }],
        ..ImpactPacket::default()
    };
    let config = VerifyConfig {
        prefer_nextest: Some(false),
        ..Default::default()
    };
    let profile = crate::platform::repository::RepositoryProfile::default();
    build_plan(&packet, rules, &[], &config, &profile, Path::new("."))
}

#[test]
fn legacy_default_rules_plan_historical_without_override_commands() {
    let rules = rules_from_text_0615(crate::policy::defaults::LEGACY_DEFAULT_RULES);
    let plan = lib_rs_plan_0615(&rules);
    assert_eq!(plan.source, Some(PlanSource::HistoricalRulesFallback));
    for bare in ["build", "lint", "test"] {
        assert!(
            !plan.steps.iter().any(|s| s.command == bare),
            "{bare} must not be planned: {:?}",
            plan.steps
        );
    }
}

#[test]
fn customized_legacy_override_keeps_its_command() {
    let custom = format!(
        "{}\n[[overrides]]\npattern = \"src/**/*.rs\"\nrequired_verifications = [\"cargo check --workspace\"]\n",
        crate::policy::defaults::LEGACY_DEFAULT_RULES
    );
    let rules = rules_from_text_0615(&custom);
    let plan = lib_rs_plan_0615(&rules);
    assert_ne!(plan.source, Some(PlanSource::HistoricalRulesFallback));
    assert!(
        plan.steps
            .iter()
            .any(|s| s.command == "cargo check --workspace"),
        "custom override command must be planned: {:?}",
        plan.steps
    );
}

// ---- 0691: pin today's fast-scope behaviour before the ecosystem seam ----

const NO_PLANNER_REFUSED: &str = "fast scope unavailable \u{2014} no Rust project at the repository root, so fast scope has no Cargo plan; run `ledgerful verify --scope full` or set [[verify.steps]] in config; refusing full suite (~5-8 min)";

const NO_PLANNER_FULL: &str = "fast scope unavailable \u{2014} no Rust project at the repository root, so fast scope has no Cargo plan; run `ledgerful verify --scope full` or set [[verify.steps]] in config; running full (~5-8 min)";

fn deno_profile(tasks: &[&str], workspace: bool) -> crate::platform::repository::RepositoryProfile {
    crate::platform::repository::RepositoryProfile {
        deno: Some(crate::platform::repository::DenoProfile {
            config_path: "deno.json".to_string(),
            tasks: tasks.iter().copied().map(String::from).collect(),
            workspaces_declared: workspace,
        }),
        ..Default::default()
    }
}

fn node_profile() -> crate::platform::repository::RepositoryProfile {
    crate::platform::repository::RepositoryProfile {
        node: Some(crate::platform::repository::NodeProfile {
            package_manager: crate::platform::repository::NodePackageManager::Npm,
            scripts: ["lint", "test:ci", "build"]
                .into_iter()
                .map(String::from)
                .collect(),
            workspaces_declared: false,
        }),
        ..Default::default()
    }
}

/// A repository root with `deno.json` (`{}`) and every listed file (`export {};`).
fn deno_fixture(files: &[&str]) -> (tempfile::TempDir, camino::Utf8PathBuf) {
    let mut entries: Vec<(&str, &str)> = vec![("deno.json", "{}\n")];
    entries.extend(files.iter().map(|path| (*path, "export {};\n")));
    foreign_fixture(&entries)
}

/// Today's scoped Rust plan (spec U2: derived by reading, confirmed only by CI).
fn pinned_rust_plan(test_command: &str) -> VerificationPlan {
    VerificationPlan {
        source: Some(PlanSource::AutoPolicy),
        steps: vec![
            VerificationStep {
                command: "cargo fmt --all -- --check".to_string(),
                timeout_secs: 60,
                description: "Scoped: format check".to_string(),
                shell: false,
                budget_source: Some("format".to_string()),
            },
            VerificationStep {
                command: "cargo clippy --all-targets --all-features -- -D warnings".to_string(),
                timeout_secs: 400,
                description: "Scoped: lints".to_string(),
                shell: false,
                budget_source: Some("lint".to_string()),
            },
            VerificationStep {
                command: test_command.to_string(),
                timeout_secs: 400,
                description: "Scoped: tests covering 1 changed file(s) via test_mapping"
                    .to_string(),
                shell: false,
                budget_source: Some("suite".to_string()),
            },
        ],
        fallback_reason: None,
        refused: false,
    }
}

/// One mapped Rust source file, planned with `profile` on an explicit fixture.
fn rust_mapped_plan(profile: &crate::platform::repository::RepositoryProfile) -> VerificationPlan {
    let (_tmp, root) = foreign_fixture(&[
        (
            "Cargo.toml",
            "[package]\nname = \"fx\"\nversion = \"0.1.0\"\n",
        ),
        ("src/commands/hotspots.rs", "pub fn a() -> u32 { 1 }\n"),
        ("tests/integration/cli_hotspots.rs", "#[test]\nfn t() {}\n"),
    ]);
    let packet = ImpactPacket {
        head_hash: Some("matched-head".to_string()),
        changes: vec![ChangedFile {
            path: PathBuf::from("src/commands/hotspots.rs"),
            ..Default::default()
        }],
        ..ImpactPacket::default()
    };
    let conn = seeded_mapping_conn(
        "src/commands/hotspots.rs",
        "tests/integration/cli_hotspots.rs",
        "matched-head",
    );
    plan_at(&root, &packet, Some(&conn), profile)
}

/// The 0687 fixture (`package.json`, mapped `src/invoice.ts`) planned twice:
/// refusing, then with `allow_full_fallback`.
fn no_planner_plans(
    profile: &crate::platform::repository::RepositoryProfile,
) -> (VerificationPlan, VerificationPlan) {
    let (_tmp, root) = foreign_fixture(&[("package.json", "{\"name\":\"fx\"}\n")]);
    let packet = ImpactPacket {
        head_hash: Some("matched-head".to_string()),
        changes: vec![ChangedFile {
            path: PathBuf::from("src/invoice.ts"),
            ..Default::default()
        }],
        ..ImpactPacket::default()
    };
    let conn = seeded_mapping_conn("src/invoice.ts", "tests/invoice.test.ts", "matched-head");
    let layout = crate::state::layout::Layout::new(&root);
    let plan = |allow_full_fallback: bool| {
        build_plan_scoped_with_options(
            &packet,
            &Rules::default(),
            &[],
            &crate::config::model::VerifyConfig::default(),
            profile,
            VerifyScope::Fast,
            Some(&conn),
            &layout,
            false,
            allow_full_fallback,
        )
    };
    (plan(false), plan(true))
}

#[test]
fn test_fast_scoped_rust_plan_is_pinned_literally() {
    // (a) Rust profile at the root, one mapped source file.
    let plan = rust_mapped_plan(&rust_profile());
    assert_eq!(
        plan,
        pinned_rust_plan("cargo nextest run --workspace --all-features -E 'test(cli_hotspots)'")
    );

    // (b) nested crates, discovery memo `Present`, default profile.
    let (_tmp, root) = foreign_fixture(&[
        (
            "backend/Cargo.toml",
            "[package]\nname = \"fx\"\nversion = \"0.1.0\"\n",
        ),
        ("backend/src/lib.rs", "pub fn a() -> u32 { 1 }\n"),
    ]);
    let packet = ImpactPacket {
        head_hash: Some("matched-head".to_string()),
        changes: vec![ChangedFile {
            path: PathBuf::from("backend/src/lib.rs"),
            ..Default::default()
        }],
        ..ImpactPacket::default()
    };
    let conn = seeded_mapping_conn(
        "backend/src/lib.rs",
        "backend/tests/lib_it.rs",
        "matched-head",
    );
    let nested = super::scoped::build_plan_scoped_with_rust_crates(
        &packet,
        &Rules::default(),
        &[],
        &crate::config::model::VerifyConfig::default(),
        &crate::platform::repository::RepositoryProfile::default(),
        VerifyScope::Fast,
        Some(&conn),
        &crate::state::layout::Layout::new(&root),
        false,
        false,
        Some(super::embedded::RustCrates::Present),
    );
    assert_eq!(
        nested,
        pinned_rust_plan("cargo nextest run --workspace --all-features -E 'test(lib_it)'")
    );
}

#[test]
fn test_fast_no_planner_refusal_text_is_pinned_literally() {
    let (refused, _) = no_planner_plans(&crate::platform::repository::RepositoryProfile::default());
    assert!(refused.refused, "{:?}", refused.steps);
    assert!(refused.steps.is_empty(), "{:?}", refused.steps);
    assert_eq!(refused.source, Some(PlanSource::AutoPolicy));
    assert_eq!(refused.fallback_reason.as_deref(), Some(NO_PLANNER_REFUSED));

    let (_, allowed) = no_planner_plans(&node_profile());
    assert!(!allowed.refused, "{:?}", allowed.fallback_reason);
    assert_eq!(
        allowed.fallback_reason.as_deref(),
        Some(node_running_full(NODE_NO_RUNNER).as_str())
    );
}

#[test]
fn test_fast_rust_plus_deno_profile_keeps_scoped_cargo_plan() {
    let profile = crate::platform::repository::RepositoryProfile {
        deno: deno_profile(&[], false).deno,
        ..rust_profile()
    };
    let plan = rust_mapped_plan(&profile);
    assert_eq!(plan.steps.len(), 3, "{:?}", plan.steps);
    assert_eq!(plan.steps[0].command, "cargo fmt --all -- --check");
    assert!(plan.steps[1].command.starts_with("cargo clippy"));
    assert!(plan.steps[2].command.starts_with("cargo nextest run"));
    assert!(
        plan.steps.iter().all(|s| !s.command.starts_with("deno")),
        "{:?}",
        plan.steps
    );
    assert_eq!(
        plan,
        pinned_rust_plan("cargo nextest run --workspace --all-features -E 'test(cli_hotspots)'")
    );
}

#[test]
fn test_fast_node_plus_deno_profile_keeps_no_planner_refusal() {
    let profile = crate::platform::repository::RepositoryProfile {
        deno: deno_profile(&[], false).deno,
        ..node_profile()
    };
    let (refused, allowed) = no_planner_plans(&profile);
    assert!(refused.refused, "{:?}", refused.steps);
    assert!(refused.steps.is_empty(), "{:?}", refused.steps);
    assert_eq!(refused.fallback_reason.as_deref(), Some(NO_PLANNER_REFUSED));
    assert!(!allowed.refused, "{:?}", allowed.fallback_reason);
    assert_eq!(allowed.fallback_reason.as_deref(), Some(NO_PLANNER_FULL));
}

#[test]
fn test_fast_deno_beside_nested_rust_crate_refuses_changed_rust_source() {
    let (_tmp, root) = deno_fixture(&[
        "backend/Cargo.toml",
        "backend/src/lib.rs",
        "src/a.ts",
        "src/a_test.ts",
    ]);
    let packet = packet_with_paths(&["backend/src/lib.rs"]);
    let plan = plan_at(&root, &packet, None, &deno_profile(&[], false));
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    let reason = plan.fallback_reason.as_deref().unwrap_or("");
    assert!(reason.contains("--scope full"), "{reason}");
    assert!(reason.contains("refusing full suite"), "{reason}");
}

#[test]
fn test_fast_deno_empty_and_docs_only_plans_stay_zero_steps() {
    let (_tmp, root) = deno_fixture(&["src/a.ts", "src/a_test.ts"]);
    let profile = deno_profile(&[], false);
    for packet in [
        ImpactPacket::default(),
        packet_with_paths(&["README.md", "docs/guide.md"]),
    ] {
        let plan = plan_at(&root, &packet, None, &profile);
        assert!(!plan.refused, "{:?}", plan.fallback_reason);
        assert!(plan.steps.is_empty(), "{:?}", plan.steps);
        assert!(plan.fallback_reason.is_none(), "{:?}", plan.fallback_reason);
    }
}

#[test]
fn test_fast_ecosystem_selection_matches_the_0687_guard() {
    let cargo = Some(super::ecosystem::FastEcosystem::Cargo);
    let absent = super::embedded::RustCrates::Absent;
    let rust_and_node = crate::platform::repository::RepositoryProfile {
        node: node_profile().node,
        ..rust_profile()
    };
    let rust_and_deno = crate::platform::repository::RepositoryProfile {
        deno: deno_profile(&[], false).deno,
        ..rust_profile()
    };
    let cases = [
        (
            crate::platform::repository::RepositoryProfile::default(),
            absent,
            None,
        ),
        (node_profile(), absent, None),
        (
            crate::platform::repository::RepositoryProfile::default(),
            super::embedded::RustCrates::Present,
            cargo,
        ),
        (
            crate::platform::repository::RepositoryProfile::default(),
            super::embedded::RustCrates::Unknown("oversized"),
            cargo,
        ),
        (rust_profile(), absent, cargo),
        (rust_and_node, absent, cargo),
        (rust_and_deno, absent, cargo),
    ];
    for (index, (profile, detected, expected)) in cases.iter().enumerate() {
        assert_eq!(
            super::ecosystem::FastEcosystem::for_mapped_source(profile, *detected),
            *expected,
            "row {index}"
        );
    }
}

// ---- 0691: red probe for the Deno fast planner ----

const DENO_REMEDY: &str = "run `ledgerful verify --scope full` or set [[verify.steps]] in config";

fn with_remedy(trigger: &str) -> String {
    format!("{trigger}; {DENO_REMEDY}")
}

fn pinned_refusal(trigger: &str) -> String {
    format!("fast scope unavailable \u{2014} {trigger}; refusing full suite (~5-8 min)")
}

fn pinned_running_full(trigger: &str) -> String {
    format!("fast scope unavailable \u{2014} {trigger}; running full (~5-8 min)")
}

fn deno_changes(paths: &[&str]) -> Vec<ChangedFile> {
    packet_with_paths(paths).changes
}

fn deno_plan_with_config(
    root: &camino::Utf8Path,
    changes: Vec<ChangedFile>,
    profile: &crate::platform::repository::RepositoryProfile,
    config: &crate::config::model::VerifyConfig,
    allow_full_fallback: bool,
) -> VerificationPlan {
    let packet = ImpactPacket {
        changes,
        ..ImpactPacket::default()
    };
    let layout = crate::state::layout::Layout::new(root);
    build_plan_scoped_with_options(
        &packet,
        &Rules::default(),
        &[],
        config,
        profile,
        VerifyScope::Fast,
        None,
        &layout,
        false,
        allow_full_fallback,
    )
}

fn deno_plan(
    root: &camino::Utf8Path,
    changes: Vec<ChangedFile>,
    profile: &crate::platform::repository::RepositoryProfile,
    allow_full_fallback: bool,
) -> VerificationPlan {
    deno_plan_with_config(
        root,
        changes,
        profile,
        &crate::config::model::VerifyConfig::default(),
        allow_full_fallback,
    )
}

fn commands(plan: &VerificationPlan) -> Vec<&str> {
    plan.steps
        .iter()
        .map(|step| step.command.as_str())
        .collect()
}

fn deno_step(command: &str, timeout_secs: u64, description: &str) -> VerificationStep {
    VerificationStep {
        command: command.to_string(),
        timeout_secs,
        description: description.to_string(),
        shell: false,
        budget_source: Some("auto".to_string()),
    }
}

/// `src/invoice.ts` changed beside `src/invoice_test.ts` (tests 8, 22, 24).
fn deno_invoice_plan(config: &crate::config::model::VerifyConfig) -> VerificationPlan {
    let (_tmp, root) = deno_fixture(&["src/invoice.ts", "src/invoice_test.ts"]);
    deno_plan_with_config(
        &root,
        deno_changes(&["src/invoice.ts"]),
        &deno_profile(&[], false),
        config,
        false,
    )
}

fn deno_cap_files(count: usize) -> Vec<String> {
    (0..count)
        .map(|index| format!("tests/t_{index:03}_test.ts"))
        .collect()
}

fn prefix_label(prefix: &FastPlanPrefix) -> String {
    match prefix {
        FastPlanPrefix::Terminal(plan) if plan.refused => {
            format!("refused: {}", plan.fallback_reason.as_deref().unwrap_or(""))
        }
        FastPlanPrefix::Terminal(plan) if plan.fallback_reason.is_some() => {
            format!("full: {}", plan.fallback_reason.as_deref().unwrap_or(""))
        }
        FastPlanPrefix::Terminal(plan) => format!("planned: {} steps", plan.steps.len()),
        FastPlanPrefix::Deferred => "deferred".to_string(),
        FastPlanPrefix::Mapping(_) => "mapping".to_string(),
    }
}

fn deno_prefix_label(
    root: &camino::Utf8Path,
    paths: &[&str],
    refusal_only: bool,
    allow_full_fallback: bool,
) -> String {
    prefix_label(&classify_fast_plan_prefix(
        &packet_with_paths(paths),
        &Rules::default(),
        &[],
        &crate::config::model::VerifyConfig::default(),
        &deno_profile(&[], false),
        root.as_std_path(),
        allow_full_fallback,
        refusal_only,
        None,
    ))
}

#[test]
fn test_fast_deno_sibling_test_plan_is_pinned_literally() {
    let plan = deno_invoice_plan(&crate::config::model::VerifyConfig::default());
    assert_eq!(
        plan,
        VerificationPlan {
            source: Some(PlanSource::AutoPolicy),
            steps: vec![
                deno_step(
                    "deno fmt --check src/invoice.ts",
                    60,
                    "Scoped: deno format check (1 file(s))"
                ),
                deno_step(
                    "deno lint src/invoice.ts",
                    400,
                    "Scoped: deno lint (1 file(s))"
                ),
                deno_step(
                    "deno test --cached-only src/invoice_test.ts",
                    400,
                    "Scoped: deno tests by sibling name convention (1 test file(s))"
                ),
            ],
            fallback_reason: None,
            refused: false,
        }
    );
}

#[test]
fn test_fast_deno_changed_test_file_selects_itself() {
    let (_tmp, root) = deno_fixture(&["src/invoice.ts", "src/invoice_test.ts"]);
    let plan = deno_plan(
        &root,
        deno_changes(&["src/invoice_test.ts"]),
        &deno_profile(&[], false),
        false,
    );
    assert_eq!(
        commands(&plan),
        vec![
            "deno fmt --check src/invoice_test.ts",
            "deno lint src/invoice_test.ts",
            "deno test --cached-only src/invoice_test.ts",
        ]
    );
}

#[test]
fn test_fast_deno_both_name_conventions_are_selected_sorted_and_deduped() {
    let (_tmp, root) = deno_fixture(&["src/a.ts", "src/a_test.ts", "src/a.test.ts"]);
    let plan = deno_plan(
        &root,
        deno_changes(&["src/a.ts", "src/a_test.ts", "src/a.ts"]),
        &deno_profile(&[], false),
        false,
    );
    assert_eq!(
        commands(&plan),
        vec![
            "deno fmt --check src/a.ts src/a_test.ts",
            "deno lint src/a.ts src/a_test.ts",
            "deno test --cached-only src/a.test.ts src/a_test.ts",
        ]
    );
}

#[test]
fn test_fast_deno_refuses_when_a_changed_source_has_no_sibling_test() {
    let (_tmp, root) = deno_fixture(&["src/a.ts", "src/a_test.ts", "src/b.ts"]);
    let plan = deno_plan(
        &root,
        deno_changes(&["src/a.ts", "src/b.ts"]),
        &deno_profile(&[], false),
        false,
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_refusal(&with_remedy(
            "no Deno test found by sibling name convention (<name>_test.<ext> or <name>.test.<ext>) for: src/b.ts"
        )))
    );

    // A script under `docs/` is still a script: it is formatted, linted and
    // needs a sibling test (the cheap exemption is for non-script paths).
    let (_tmp, root) = deno_fixture(&["src/a.ts", "src/a_test.ts", "docs/examples/x.ts"]);
    let plan = deno_plan(
        &root,
        deno_changes(&["src/a.ts", "docs/examples/x.ts"]),
        &deno_profile(&[], false),
        false,
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_refusal(&with_remedy(
            "no Deno test found by sibling name convention (<name>_test.<ext> or <name>.test.<ext>) for: docs/examples/x.ts"
        )))
    );
}

#[test]
fn test_fast_deno_allow_full_fallback_runs_the_full_deno_plan() {
    let (_tmp, root) = deno_fixture(&["src/a.ts", "src/a_test.ts", "src/b.ts"]);
    let plan = deno_plan(
        &root,
        deno_changes(&["src/a.ts", "src/b.ts"]),
        &deno_profile(&[], false),
        true,
    );
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_running_full(&with_remedy(
            "no Deno test found by sibling name convention (<name>_test.<ext> or <name>.test.<ext>) for: src/b.ts"
        )))
    );
    // Full plans are sorted by command string (`full.rs:159-163`).
    assert_eq!(
        commands(&plan),
        vec![
            "deno fmt --check",
            "deno lint",
            "deno test --cached-only",
            "git diff --cached --check",
            "git diff --check",
        ]
    );
}

#[test]
fn test_fast_deno_deleted_source_runs_its_sibling_test_without_fmt_or_lint() {
    let (_tmp, root) = deno_fixture(&["src/gone_test.ts"]);
    let changes = vec![ChangedFile {
        path: PathBuf::from("src/gone.ts"),
        status: "Deleted".to_string(),
        ..Default::default()
    }];
    let plan = deno_plan(&root, changes, &deno_profile(&[], false), false);
    assert_eq!(
        commands(&plan),
        vec!["deno test --cached-only src/gone_test.ts"]
    );
}

#[test]
fn test_fast_deno_renamed_source_passes_new_path_and_runs_old_sibling_test() {
    let (_tmp, root) = deno_fixture(&["src/b.ts", "src/b_test.ts", "src/a_test.ts"]);
    let changes = vec![ChangedFile {
        path: PathBuf::from("src/b.ts"),
        status: "Renamed".to_string(),
        old_path: Some(PathBuf::from("src/a.ts")),
        ..Default::default()
    }];
    let plan = deno_plan(&root, changes, &deno_profile(&[], false), false);
    assert_eq!(
        commands(&plan),
        vec![
            "deno fmt --check src/b.ts",
            "deno lint src/b.ts",
            "deno test --cached-only src/a_test.ts src/b_test.ts",
        ]
    );
}

#[test]
fn test_fast_deno_arguments_use_forward_slashes_and_survive_prepare_rule_step() {
    let (_tmp, root) = deno_fixture(&[
        "src/invoice.ts",
        "src/invoice_test.ts",
        "src/my file.ts",
        "src/my file_test.ts",
        "-dash.ts",
        "-dash_test.ts",
    ]);
    let changes = vec![
        ChangedFile {
            path: PathBuf::from("src\\invoice.ts"),
            ..Default::default()
        },
        ChangedFile {
            path: PathBuf::from("src/my file.ts"),
            ..Default::default()
        },
        ChangedFile {
            path: PathBuf::from("-dash.ts"),
            ..Default::default()
        },
    ];
    let plan = deno_plan(&root, changes, &deno_profile(&[], false), false);
    assert_eq!(
        plan.steps.len(),
        3,
        "{:?} {:?}",
        plan.steps,
        plan.fallback_reason
    );
    let argv = |index: usize| {
        crate::verify::runner::split_command_string(&plan.steps[index].command)
            .expect("planned command tokenizes")
    };
    assert_eq!(
        argv(0),
        vec![
            "deno",
            "fmt",
            "--check",
            "./-dash.ts",
            "src/invoice.ts",
            "src/my file.ts"
        ]
    );
    assert_eq!(
        argv(1),
        vec![
            "deno",
            "lint",
            "./-dash.ts",
            "src/invoice.ts",
            "src/my file.ts"
        ]
    );
    assert_eq!(
        argv(2),
        vec![
            "deno",
            "test",
            "--cached-only",
            "./-dash_test.ts",
            "src/invoice_test.ts",
            "src/my file_test.ts"
        ]
    );
    let policy = crate::platform::process_policy::ProcessPolicy::default();
    for step in &plan.steps {
        let prepared = crate::verify::runner::prepare_rule_step(step, false, &policy)
            .expect("prepare_rule_step accepts the planned command");
        assert_eq!(prepared.executable, "deno");
        assert_eq!(
            prepared.execution_mode,
            crate::verify::runner::ExecutionMode::Direct
        );
        assert!(
            crate::platform::process_policy::check_policy(&prepared.executable, &policy).is_ok()
        );
        assert!(
            prepared.args.iter().all(|arg| arg != "--"),
            "{:?}",
            prepared.args
        );
    }
}

#[test]
fn test_fast_deno_refuses_glob_characters_in_a_changed_path() {
    let (_tmp, root) = deno_fixture(&["routes/[id].ts", "routes/[id]_test.ts"]);
    let plan = deno_plan(
        &root,
        deno_changes(&["routes/[id].ts"]),
        &deno_profile(&[], false),
        false,
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_refusal(&with_remedy(
            "changed path(s) contain glob characters that Deno may expand: routes/[id].ts"
        )))
    );
}

#[test]
fn test_fast_deno_refuses_changed_paths_it_does_not_own() {
    let (_tmp, root) = deno_fixture(&[
        "src/a.ts",
        "src/a_test.ts",
        "backend/Cargo.toml",
        "backend/src/lib.rs",
    ]);
    let profile = deno_profile(&[], false);
    for path in [
        "backend/src/lib.rs",
        "backend/Cargo.toml",
        "deno.json",
        "deno.jsonc",
        "deno.lock",
        "data/fixture.json",
        "scripts/x.sh",
        "notes.md",
        "assets/logo.png",
        "src/a.mts",
    ] {
        let plan = deno_plan(
            &root,
            deno_changes(&["src/a.ts", "src/a_test.ts", path]),
            &profile,
            false,
        );
        assert!(plan.refused, "{path}: {:?}", plan.steps);
        assert!(plan.steps.is_empty(), "{path}: {:?}", plan.steps);
        assert_eq!(
            plan.fallback_reason,
            Some(pinned_refusal(&with_remedy(&format!(
                "changed path(s) outside what fast scope covers on a Deno project: {path}"
            )))),
            "{path}"
        );
    }
}

#[test]
fn test_fast_deno_ignores_cheap_docs_next_to_scripts() {
    let (_tmp, root) = deno_fixture(&["src/a.ts", "src/a_test.ts"]);
    let plan = deno_plan(
        &root,
        deno_changes(&["src/a.ts", "README.md", "docs/guide.md"]),
        &deno_profile(&[], false),
        false,
    );
    assert_eq!(
        commands(&plan),
        vec![
            "deno fmt --check src/a.ts",
            "deno lint src/a.ts",
            "deno test --cached-only src/a_test.ts",
        ]
    );
}

#[test]
fn test_fast_deno_refuses_declared_tasks_and_workspaces() {
    let (_tmp, root) = deno_fixture(&["src/a.ts", "src/a_test.ts"]);
    let plan_for = |tasks: &[&str], workspace: bool| {
        deno_plan(
            &root,
            deno_changes(&["src/a.ts"]),
            &deno_profile(tasks, workspace),
            false,
        )
    };
    for (tasks, names) in [
        (&["fmt"][..], "fmt"),
        (&["lint"][..], "lint"),
        (&["test:ci"][..], "test:ci"),
        (&["fmt", "test:ci"][..], "fmt, test:ci"),
    ] {
        let plan = plan_for(tasks, false);
        assert!(plan.refused, "{names}: {:?}", plan.steps);
        assert_eq!(
            plan.fallback_reason,
            Some(pinned_refusal(&with_remedy(&format!(
                "Deno config declares task(s) {names}; fast scope cannot pass file arguments to a task"
            )))),
            "{names}"
        );
    }
    let plan = plan_for(&["fmt", "lint"], true);
    assert!(plan.refused, "{:?}", plan.steps);
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_refusal(&with_remedy(
            "Deno workspace declared; fast scope plans no built-in Deno commands for a workspace"
        )))
    );
    // Control rows: tasks that full scope ignores do not block.
    for tasks in [&["build", "test"][..], &[][..]] {
        let plan = plan_for(tasks, false);
        assert_eq!(
            commands(&plan),
            vec![
                "deno fmt --check src/a.ts",
                "deno lint src/a.ts",
                "deno test --cached-only src/a_test.ts",
            ],
            "{tasks:?}"
        );
    }
}

#[test]
fn test_fast_deno_refuses_a_changed_script_missing_on_disk() {
    let (_tmp, root) = deno_fixture(&["src/ghost_test.ts"]);
    let plan = deno_plan(
        &root,
        deno_changes(&["src/ghost.ts"]),
        &deno_profile(&[], false),
        false,
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_refusal(&with_remedy(
            "changed script file(s) not found on disk: src/ghost.ts"
        )))
    );
}

#[test]
fn test_fast_deno_refuses_when_arguments_exceed_the_cap() {
    let profile = deno_profile(&[], false);
    // Each argument is 19 bytes (`tests/t_000_test.ts`), so 400 files are
    // 400 * 19 + 399 separators = 7999 bytes (over 6000) and 300 files are
    // 300 * 19 + 299 = 5999 bytes (not over).
    let over = deno_cap_files(400);
    let over_refs: Vec<&str> = over.iter().map(String::as_str).collect();
    let (_tmp, root) = deno_fixture(&over_refs);
    let plan = deno_plan(&root, deno_changes(&over_refs), &profile, false);
    assert!(plan.refused, "{:?}", plan.fallback_reason);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_refusal(&with_remedy(
            "too many changed files to pass on one command line (400 files, 7999 bytes of arguments, limit 6000)"
        )))
    );

    let under = deno_cap_files(300);
    let under_refs: Vec<&str> = under.iter().map(String::as_str).collect();
    let (_tmp, root) = deno_fixture(&under_refs);
    let plan = deno_plan(&root, deno_changes(&under_refs), &profile, false);
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    assert_eq!(plan.steps.len(), 3, "{:?}", plan.steps);
}

#[test]
fn test_fast_deno_steps_keep_default_classification() {
    let plan = deno_invoice_plan(&crate::config::model::VerifyConfig::default());
    // A refused plan has no steps and the loop below would pass vacuously.
    assert_eq!(plan.steps.len(), 3, "{:?}", plan.fallback_reason);
    for step in &plan.steps {
        assert_eq!(
            crate::verify::assurance::classify_step_kind(step),
            crate::verify::assurance::CommandClass::Unknown,
            "{}",
            step.command
        );
        assert_eq!(
            crate::verify::runner::classify_step_command(&step.command),
            crate::verify::runner::StepClass::Other,
            "{}",
            step.command
        );
        assert_eq!(
            crate::verify::probability::verify_step_key(&step.command),
            step.command
        );
        assert_eq!(step.budget_source.as_deref(), Some("auto"));
    }
}

#[test]
fn test_fast_deno_prefix_follows_refusal_only_and_allow_matrix() {
    let (_selectable_tmp, selectable) = deno_fixture(&["src/a.ts", "src/a_test.ts"]);
    for (refusal_only, allow_full_fallback, expected) in [
        (false, false, "planned: 3 steps"),
        (false, true, "planned: 3 steps"),
        (true, false, "deferred"),
        (true, true, "deferred"),
    ] {
        assert_eq!(
            deno_prefix_label(
                &selectable,
                &["src/a.ts"],
                refusal_only,
                allow_full_fallback
            ),
            expected,
            "selectable refusal_only={refusal_only} allow_full_fallback={allow_full_fallback}"
        );
    }

    let (_bare_tmp, bare) = deno_fixture(&["src/a.ts", "src/a_test.ts", "src/b.ts"]);
    let trigger = with_remedy(
        "no Deno test found by sibling name convention (<name>_test.<ext> or <name>.test.<ext>) for: src/b.ts",
    );
    let refused = format!("refused: {}", pinned_refusal(&trigger));
    let full = format!("full: {}", pinned_running_full(&trigger));
    for (refusal_only, allow_full_fallback, expected) in [
        (false, false, refused.as_str()),
        (false, true, full.as_str()),
        (true, false, refused.as_str()),
        (true, true, "deferred"),
    ] {
        assert_eq!(
            deno_prefix_label(
                &bare,
                &["src/a.ts", "src/b.ts"],
                refusal_only,
                allow_full_fallback
            ),
            expected,
            "bare refusal_only={refusal_only} allow_full_fallback={allow_full_fallback}"
        );
    }
}

#[test]
fn test_fast_deno_test_step_ignores_suite_timeout_secs() {
    let config = crate::config::model::VerifyConfig {
        suite_timeout_secs: Some(123),
        ..Default::default()
    };
    let plan = deno_invoice_plan(&config);
    assert_eq!(
        plan.steps
            .iter()
            .map(|step| step.timeout_secs)
            .collect::<Vec<_>>(),
        vec![60, 400, 400],
        "{:?}",
        plan.fallback_reason
    );
}

#[test]
fn test_fast_ecosystem_selection_picks_deno_without_rust_or_node() {
    let cargo = Some(super::ecosystem::FastEcosystem::Cargo);
    let deno = Some(super::ecosystem::FastEcosystem::Deno);
    let absent = super::embedded::RustCrates::Absent;
    let deno_and_node = crate::platform::repository::RepositoryProfile {
        node: node_profile().node,
        ..deno_profile(&[], false)
    };
    let deno_with_package_json_evidence = crate::platform::repository::RepositoryProfile {
        evidence: vec![crate::platform::repository::DetectionEvidence::FoundPackageJson],
        ..deno_profile(&[], false)
    };
    let deno_with_ambiguous_config = crate::platform::repository::RepositoryProfile {
        warnings: vec![crate::platform::repository::DetectionWarning::AmbiguousDenoConfig],
        ..deno_profile(&[], false)
    };
    let deno_and_rust = crate::platform::repository::RepositoryProfile {
        rust: rust_profile().rust,
        ..deno_profile(&[], false)
    };
    let cases = [
        (deno_profile(&[], false), absent, deno),
        (deno_and_node, absent, None),
        (deno_with_package_json_evidence, absent, None),
        (deno_with_ambiguous_config, absent, None),
        (deno_and_rust, absent, cargo),
        (
            deno_profile(&[], false),
            super::embedded::RustCrates::Present,
            cargo,
        ),
        (
            deno_profile(&[], false),
            super::embedded::RustCrates::Unknown("oversized"),
            cargo,
        ),
    ];
    for (index, (profile, detected, expected)) in cases.iter().enumerate() {
        assert_eq!(
            super::ecosystem::FastEcosystem::for_mapped_source(profile, *detected),
            *expected,
            "row {index}"
        );
    }
}

#[test]
fn test_fast_deno_script_under_docs_alone_is_planned_not_skipped() {
    let (_tmp, root) = deno_fixture(&["docs/examples/x.ts", "docs/examples/x_test.ts"]);
    let plan = deno_plan(
        &root,
        deno_changes(&["docs/examples/x.ts"]),
        &deno_profile(&[], false),
        false,
    );
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    assert!(plan.fallback_reason.is_none(), "{:?}", plan.fallback_reason);
    assert_eq!(
        commands(&plan),
        vec![
            "deno fmt --check docs/examples/x.ts",
            "deno lint docs/examples/x.ts",
            "deno test --cached-only docs/examples/x_test.ts",
        ]
    );

    let (_tmp, root) = deno_fixture(&["docs/examples/x.ts"]);
    let plan = deno_plan(
        &root,
        deno_changes(&["docs/examples/x.ts"]),
        &deno_profile(&[], false),
        false,
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_refusal(&with_remedy(
            "no Deno test found by sibling name convention (<name>_test.<ext> or <name>.test.<ext>) for: docs/examples/x.ts"
        )))
    );
}

#[test]
fn test_fast_deno_unowned_file_changed_alone_is_refused() {
    let (_tmp, root) = deno_fixture(&[
        "deno.lock",
        "deno.jsonc",
        "src/a.mts",
        "assets/logo.png",
        ".gitignore",
        "packaging/install.sh",
        "scripts/bump-manifests.sh",
        "scripts/bump-manifests.ps1",
        "docs/examples/X.TS",
        "docs/examples/x.mts",
        "docs/deno.json",
        "docs/build.sh",
    ]);
    let profile = deno_profile(&[], false);
    for path in [
        "deno.lock",
        "deno.jsonc",
        "src/a.mts",
        "assets/logo.png",
        ".gitignore",
        "packaging/install.sh",
        "scripts/bump-manifests.sh",
        "scripts/bump-manifests.ps1",
        "docs/examples/X.TS",
        "docs/examples/x.mts",
        "docs/deno.json",
        "docs/build.sh",
    ] {
        let plan = deno_plan(&root, deno_changes(&[path]), &profile, false);
        assert!(plan.refused, "{path}: {:?}", plan.steps);
        assert!(plan.steps.is_empty(), "{path}: {:?}", plan.steps);
        assert_eq!(
            plan.fallback_reason,
            Some(pinned_refusal(&with_remedy(&format!(
                "changed path(s) outside what fast scope covers on a Deno project: {path}"
            )))),
            "{path}"
        );
    }
}

#[test]
fn test_fast_deno_rename_from_script_or_config_to_docs_reaches_planner() {
    let (_tmp, root) = deno_fixture(&["src/a_test.ts", "docs/archived.md"]);
    let changes = vec![ChangedFile {
        path: PathBuf::from("docs/archived.md"),
        status: "Renamed".to_string(),
        old_path: Some(PathBuf::from("src/a.ts")),
        ..Default::default()
    }];
    let plan = deno_plan(&root, changes, &deno_profile(&[], false), false);
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    assert!(plan.fallback_reason.is_none(), "{:?}", plan.fallback_reason);
    assert_eq!(
        commands(&plan),
        vec!["deno test --cached-only src/a_test.ts"]
    );

    let (_tmp, root) = deno_fixture(&["docs/x.md"]);
    let changes = vec![ChangedFile {
        path: PathBuf::from("docs/x.md"),
        status: "Renamed".to_string(),
        old_path: Some(PathBuf::from("deno.json")),
        ..Default::default()
    }];
    let plan = deno_plan(&root, changes, &deno_profile(&[], false), false);
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_refusal(&with_remedy(
            "changed path(s) outside what fast scope covers on a Deno project: deno.json"
        )))
    );
}

#[test]
fn test_fast_deno_docs_only_change_still_zero_steps_after_strict_rule() {
    let (_tmp, root) = deno_fixture(&["src/a.ts", "src/a_test.ts", "docs/guide.md"]);
    let plan = deno_plan(
        &root,
        deno_changes(&["docs/guide.md"]),
        &deno_profile(&[], false),
        false,
    );
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    assert!(plan.fallback_reason.is_none(), "{:?}", plan.fallback_reason);
}

#[test]
fn test_fast_deno_leading_bang_path_is_refused() {
    let (_tmp, root) = deno_fixture(&["!b.ts", "!b_test.ts", "src/!b.ts"]);
    let profile = deno_profile(&[], false);
    for path in ["!b.ts", "src/!b.ts"] {
        let plan = deno_plan(&root, deno_changes(&[path]), &profile, false);
        assert!(plan.refused, "{path}: {:?}", plan.steps);
        assert!(plan.steps.is_empty(), "{path}: {:?}", plan.steps);
        assert_eq!(
            plan.fallback_reason,
            Some(pinned_refusal(&with_remedy(&format!(
                "changed path(s) contain glob characters that Deno may expand: {path}"
            )))),
            "{path}"
        );
    }
}

#[test]
fn test_fast_deno_control_character_path_is_refused() {
    let (_tmp, root) = deno_fixture(&[]);
    let plan = deno_plan(
        &root,
        deno_changes(&["src/a\nb.ts"]),
        &deno_profile(&[], false),
        false,
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_refusal(&with_remedy(
            "changed path(s) cannot be shell-quoted: src/a\nb.ts"
        )))
    );
}

#[test]
fn test_fast_deno_uppercase_extension_is_refused_as_unowned() {
    let (_tmp, root) = deno_fixture(&["src/a.ts", "src/a_test.ts", "A.TS"]);
    let plan = deno_plan(
        &root,
        deno_changes(&["A.TS"]),
        &deno_profile(&[], false),
        false,
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_refusal(&with_remedy(
            "changed path(s) outside what fast scope covers on a Deno project: A.TS"
        )))
    );
}

#[test]
fn test_fast_deno_parent_and_absolute_paths_are_refused() {
    let (_tmp, root) = deno_fixture(&[]);
    let profile = deno_profile(&[], false);
    for path in ["../outside.ts", "/abs/outside.ts"] {
        let plan = deno_plan(&root, deno_changes(&[path]), &profile, false);
        assert!(plan.refused, "{path}: {:?}", plan.steps);
        assert!(plan.steps.is_empty(), "{path}: {:?}", plan.steps);
        assert_eq!(
            plan.fallback_reason,
            Some(pinned_refusal(&with_remedy(&format!(
                "changed path(s) outside what fast scope covers on a Deno project: {path}"
            )))),
            "{path}"
        );
    }
}

#[cfg(unix)]
#[test]
fn test_fast_deno_symlinked_sibling_test_is_not_selected() {
    let (_tmp, root) = deno_fixture(&["src/a.ts", "src/real_test.ts"]);
    std::os::unix::fs::symlink(
        root.as_std_path().join("src/real_test.ts"),
        root.as_std_path().join("src/a_test.ts"),
    )
    .unwrap();
    let plan = deno_plan(
        &root,
        deno_changes(&["src/a.ts"]),
        &deno_profile(&[], false),
        false,
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_refusal(&with_remedy(
            "no Deno test found by sibling name convention (<name>_test.<ext> or <name>.test.<ext>) for: src/a.ts"
        )))
    );

    let (_tmp, root) = deno_fixture(&["src/target.ts", "src/link_test.ts"]);
    std::os::unix::fs::symlink(
        root.as_std_path().join("src/target.ts"),
        root.as_std_path().join("src/link.ts"),
    )
    .unwrap();
    let plan = deno_plan(
        &root,
        deno_changes(&["src/link.ts"]),
        &deno_profile(&[], false),
        false,
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_refusal(&with_remedy(
            "changed script file(s) not found on disk: src/link.ts"
        )))
    );
}

#[test]
fn test_fast_rust_packaging_and_non_legacy_non_source_plans_are_unchanged() {
    let (_tmp, root) = foreign_fixture(&[
        (
            "Cargo.toml",
            "[package]\nname = \"fx\"\nversion = \"0.1.0\"\n",
        ),
        ("packaging/x.sh", "#!/bin/sh\n"),
        ("assets/logo.png", "not a png\n"),
    ]);
    let profile = rust_profile();
    let packaging = deno_plan(&root, deno_changes(&["packaging/x.sh"]), &profile, false);
    assert!(!packaging.refused, "{:?}", packaging.fallback_reason);
    assert!(
        packaging.fallback_reason.is_none(),
        "{:?}",
        packaging.fallback_reason
    );
    assert_eq!(
        commands(&packaging),
        vec![
            "cargo fmt --all -- --check",
            "cargo clippy --all-targets --all-features -- -D warnings",
            "cargo nextest run --workspace --all-features -E 'test(bump_manifests)'",
        ]
    );

    let logo = deno_plan(&root, deno_changes(&["assets/logo.png"]), &profile, false);
    assert!(!logo.refused, "{:?}", logo.fallback_reason);
    assert!(logo.fallback_reason.is_none(), "{:?}", logo.fallback_reason);
    assert_eq!(
        commands(&logo),
        vec![
            "cargo fmt --all -- --check",
            "cargo clippy --all-targets --all-features -- -D warnings",
        ]
    );
}

#[test]
fn test_fast_deno_non_document_under_docs_beside_script_is_refused() {
    let (_tmp, root) = deno_fixture(&["src/a.ts", "src/a_test.ts", "docs/build.sh"]);
    let plan = deno_plan(
        &root,
        deno_changes(&["src/a.ts", "docs/build.sh"]),
        &deno_profile(&[], false),
        false,
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_refusal(&with_remedy(
            "changed path(s) outside what fast scope covers on a Deno project: docs/build.sh"
        )))
    );
}

#[test]
fn test_fast_deno_document_and_image_under_docs_stay_cheap() {
    let (_tmp, root) = deno_fixture(&["docs/guide.md", "docs/img/logo.png"]);
    let plan = deno_plan(
        &root,
        deno_changes(&["docs/guide.md", "docs/img/logo.png"]),
        &deno_profile(&[], false),
        false,
    );
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    assert!(plan.fallback_reason.is_none(), "{:?}", plan.fallback_reason);
}

#[test]
fn test_fast_deno_dot_and_empty_segments_are_refused() {
    let (_tmp, root) = deno_fixture(&[]);
    let profile = deno_profile(&[], false);
    for path in ["docs/api/./openapi.json", "src//a.ts"] {
        let plan = deno_plan(&root, deno_changes(&[path]), &profile, false);
        assert!(plan.refused, "{path}: {:?}", plan.steps);
        assert!(plan.steps.is_empty(), "{path}: {:?}", plan.steps);
        assert_eq!(
            plan.fallback_reason,
            Some(pinned_refusal(&with_remedy(&format!(
                "changed path(s) outside what fast scope covers on a Deno project: {path}"
            )))),
            "{path}"
        );
    }
}

#[test]
fn test_fast_deno_rename_to_docs_without_sibling_test_names_the_old_script() {
    let (_tmp, root) = deno_fixture(&["docs/archived.md"]);
    let changes = vec![ChangedFile {
        path: PathBuf::from("docs/archived.md"),
        status: "Renamed".to_string(),
        old_path: Some(PathBuf::from("src/a.ts")),
        ..Default::default()
    }];
    let plan = deno_plan(&root, changes, &deno_profile(&[], false), false);
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    let reason = plan.fallback_reason.as_deref().unwrap_or("");
    assert!(reason.contains("src/a.ts"), "{reason}");
    assert!(!reason.contains("for: ;"), "{reason}");
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_refusal(&with_remedy(
            "no Deno test found by sibling name convention (<name>_test.<ext> or <name>.test.<ext>) for: src/a.ts"
        )))
    );
}

#[cfg(unix)]
#[test]
fn test_fast_deno_script_under_symlinked_directory_is_refused() {
    let outside = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(outside.path().join("ext")).unwrap();
    std::fs::write(outside.path().join("ext/a.ts"), "export {};\n").unwrap();
    std::fs::write(outside.path().join("ext/a_test.ts"), "export {};\n").unwrap();
    let (_tmp, root) = deno_fixture(&["src/keep.ts"]);
    std::os::unix::fs::symlink(
        outside.path().join("ext"),
        root.as_std_path().join("src/ext"),
    )
    .unwrap();
    let plan = deno_plan(
        &root,
        deno_changes(&["src/ext/a.ts"]),
        &deno_profile(&[], false),
        false,
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_refusal(&with_remedy(
            "changed script file(s) not found on disk: src/ext/a.ts"
        )))
    );
}

#[test]
fn test_fast_deno_rename_to_docs_beside_tested_script_still_needs_a_test_for_the_removed_source() {
    let changes = || {
        vec![
            ChangedFile {
                path: PathBuf::from("src/b.ts"),
                status: "Modified".to_string(),
                ..Default::default()
            },
            ChangedFile {
                path: PathBuf::from("docs/archived.md"),
                status: "Renamed".to_string(),
                old_path: Some(PathBuf::from("src/a.ts")),
                ..Default::default()
            },
        ]
    };
    let (_tmp, root) = deno_fixture(&["src/b.ts", "src/b_test.ts", "docs/archived.md"]);
    let plan = deno_plan(&root, changes(), &deno_profile(&[], false), false);
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    let reason = plan.fallback_reason.as_deref().unwrap_or("");
    assert!(reason.contains("src/a.ts"), "{reason}");
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_refusal(&with_remedy(
            "no Deno test found by sibling name convention (<name>_test.<ext> or <name>.test.<ext>) for: src/a.ts"
        )))
    );

    let (_tmp, root) = deno_fixture(&[
        "src/a_test.ts",
        "src/b.ts",
        "src/b_test.ts",
        "docs/archived.md",
    ]);
    let plan = deno_plan(&root, changes(), &deno_profile(&[], false), false);
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    assert!(plan.fallback_reason.is_none(), "{:?}", plan.fallback_reason);
    assert_eq!(
        commands(&plan),
        vec![
            "deno fmt --check src/b.ts",
            "deno lint src/b.ts",
            "deno test --cached-only src/a_test.ts src/b_test.ts",
        ]
    );
}

#[test]
fn test_fast_deno_script_to_script_rename_keeps_passing() {
    let (_tmp, root) = deno_fixture(&["src/b.ts", "src/b_test.ts"]);
    let changes = vec![ChangedFile {
        path: PathBuf::from("src/b.ts"),
        status: "Renamed".to_string(),
        old_path: Some(PathBuf::from("src/a.ts")),
        ..Default::default()
    }];
    let plan = deno_plan(&root, changes, &deno_profile(&[], false), false);
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    assert!(plan.fallback_reason.is_none(), "{:?}", plan.fallback_reason);
    assert_eq!(
        commands(&plan),
        vec![
            "deno fmt --check src/b.ts",
            "deno lint src/b.ts",
            "deno test --cached-only src/b_test.ts",
        ]
    );
}

// ---- 0692: pin today's fast-verify behaviour on Python-marked repositories ----

const PY_MARKER_BODY: &str = "[project]\nname = \"fx\"\n";

/// A Python-marked repository: `pyproject.toml` plus every listed file (`x = 1`).
fn python_fixture(files: &[&str]) -> (tempfile::TempDir, camino::Utf8PathBuf) {
    let mut entries: Vec<(&str, &str)> = vec![("pyproject.toml", PY_MARKER_BODY)];
    entries.extend(files.iter().map(|path| (*path, "x = 1\n")));
    foreign_fixture(&entries)
}

#[test]
fn python_fast_pin_rust_profile_with_python_markers_cargo_plan_unchanged() {
    let (_tmp_with, root_with) = foreign_fixture(&[
        (
            "Cargo.toml",
            "[package]\nname = \"fx\"\nversion = \"0.1.0\"\n",
        ),
        ("src/lib.rs", "pub fn a() {}\n"),
        ("pyproject.toml", PY_MARKER_BODY),
    ]);
    let (_tmp_without, root_without) = foreign_fixture(&[
        (
            "Cargo.toml",
            "[package]\nname = \"fx\"\nversion = \"0.1.0\"\n",
        ),
        ("src/lib.rs", "pub fn a() {}\n"),
    ]);
    let packet = packet_with_paths(&["src/lib.rs"]);
    let profile = rust_profile();
    assert_eq!(
        plan_at(&root_with, &packet, None, &profile),
        plan_at(&root_without, &packet, None, &profile)
    );
}

#[test]
fn python_fast_pin_node_profile_with_python_markers_no_planner_text() {
    let (_tmp, root) = foreign_fixture(&[
        ("package.json", "{\"name\":\"fx\"}\n"),
        ("pyproject.toml", PY_MARKER_BODY),
    ]);
    let profile = node_profile();
    let refused = deno_plan(&root, deno_changes(&["src/app.py"]), &profile, false);
    assert!(refused.refused, "{:?}", refused.steps);
    assert!(refused.steps.is_empty(), "{:?}", refused.steps);
    assert_eq!(refused.fallback_reason.as_deref(), Some(NO_PLANNER_REFUSED));
    let allowed = deno_plan(&root, deno_changes(&["src/app.py"]), &profile, true);
    assert!(!allowed.refused, "{:?}", allowed.fallback_reason);
    assert_eq!(allowed.fallback_reason.as_deref(), Some(NO_PLANNER_FULL));
}

#[test]
fn python_fast_pin_broken_package_json_with_python_markers_no_planner_text() {
    let (_tmp, root) =
        foreign_fixture(&[("package.json", "{\n"), ("pyproject.toml", PY_MARKER_BODY)]);
    let profile = crate::platform::repository::detect_repository(root.as_std_path());
    assert!(profile.node.is_none(), "{:?}", profile.node);
    assert!(
        profile
            .evidence
            .contains(&crate::platform::repository::DetectionEvidence::FoundPackageJson),
        "{:?}",
        profile.evidence
    );
    let refused = deno_plan(&root, deno_changes(&["src/app.py"]), &profile, false);
    assert!(refused.refused, "{:?}", refused.steps);
    assert!(refused.steps.is_empty(), "{:?}", refused.steps);
    assert_eq!(refused.fallback_reason.as_deref(), Some(NO_PLANNER_REFUSED));
    let allowed = deno_plan(&root, deno_changes(&["src/app.py"]), &profile, true);
    assert!(!allowed.refused, "{:?}", allowed.fallback_reason);
    assert_eq!(allowed.fallback_reason.as_deref(), Some(NO_PLANNER_FULL));
}

#[test]
fn python_fast_pin_deno_profile_with_python_markers_deno_planner_owns_it() {
    let (_tmp, root) =
        foreign_fixture(&[("deno.json", "{}\n"), ("pyproject.toml", PY_MARKER_BODY)]);
    let plan = deno_plan(
        &root,
        deno_changes(&["src/pkg/mod.py"]),
        &deno_profile(&[], false),
        false,
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_refusal(&with_remedy(
            "changed path(s) outside what fast scope covers on a Deno project: src/pkg/mod.py"
        )))
    );
}

/// 0697: does `fast_planner_owns_repository` say yes for a root holding exactly `files`?
fn planner_owns_fixture(files: &[(&str, &str)]) -> bool {
    let (_tmp, root) = foreign_fixture(files);
    let profile = crate::platform::repository::detect_repository(root.as_std_path());
    fast_planner_owns_repository(&profile, root.as_std_path())
}

#[test]
fn fast_planner_owns_repository_true_for_deno_python_go_only() {
    assert!(planner_owns_fixture(&[("deno.json", "{}\n")]), "deno");
    assert!(
        planner_owns_fixture(&[("pyproject.toml", PY_MARKER_BODY)]),
        "python"
    );
    assert!(planner_owns_fixture(&[("go.mod", GO_MOD_BODY)]), "go");
    assert!(
        planner_owns_fixture(&[("deno.json", "{}\n"), ("pyproject.toml", PY_MARKER_BODY)]),
        "deno config beside a python marker"
    );
    assert!(
        planner_owns_fixture(&[("deno.json", "{}\n"), ("go.mod", GO_MOD_BODY)]),
        "deno config beside go.mod"
    );
}

#[test]
fn fast_planner_owns_repository_true_for_a_node_only_root() {
    assert!(
        planner_owns_fixture(&[("package.json", "{\"name\":\"fx\",\"version\":\"1.0.0\"}\n")]),
        "a package.json-only root is planned by Node"
    );
}

#[test]
fn fast_planner_owns_repository_false_for_rust_mixed_and_unmarked() {
    let package_json = "{\"name\":\"fx\",\"version\":\"1.0.0\"}\n";
    assert!(
        !planner_owns_fixture(&[(
            "Cargo.toml",
            "[package]\nname = \"fx\"\nversion = \"0.1.0\"\n"
        )]),
        "rust root"
    );
    assert!(
        !planner_owns_fixture(&[("deno.json", "{}\n"), ("package.json", package_json)]),
        "deno config beside package.json"
    );
    assert!(
        !planner_owns_fixture(&[
            ("pyproject.toml", PY_MARKER_BODY),
            ("package.json", package_json)
        ]),
        "python marker beside package.json"
    );
    assert!(
        !planner_owns_fixture(&[("pyproject.toml", PY_MARKER_BODY), ("go.mod", GO_MOD_BODY)]),
        "python marker beside go.mod"
    );
    assert!(!planner_owns_fixture(&[]), "unmarked");
}

#[test]
fn python_fast_pin_ambiguous_or_broken_deno_with_python_markers_no_planner_text() {
    let (_ambiguous_tmp, ambiguous_root) = foreign_fixture(&[
        ("deno.json", "{}\n"),
        ("deno.jsonc", "{}\n"),
        ("pyproject.toml", PY_MARKER_BODY),
    ]);
    let ambiguous = crate::platform::repository::detect_repository(ambiguous_root.as_std_path());
    assert!(
        ambiguous
            .warnings
            .contains(&crate::platform::repository::DetectionWarning::AmbiguousDenoConfig),
        "{:?}",
        ambiguous.warnings
    );
    assert!(
        ambiguous
            .evidence
            .contains(&crate::platform::repository::DetectionEvidence::FoundDenoJson),
        "{:?}",
        ambiguous.evidence
    );
    let plan = deno_plan(
        &ambiguous_root,
        deno_changes(&["src/pkg/mod.py"]),
        &ambiguous,
        false,
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    assert_eq!(plan.fallback_reason.as_deref(), Some(NO_PLANNER_REFUSED));

    let (_broken_tmp, broken_root) =
        foreign_fixture(&[("deno.json", "{\n"), ("pyproject.toml", PY_MARKER_BODY)]);
    let broken = crate::platform::repository::detect_repository(broken_root.as_std_path());
    assert!(broken.deno.is_none(), "{:?}", broken.deno);
    assert!(
        broken
            .evidence
            .contains(&crate::platform::repository::DetectionEvidence::FoundDenoJson),
        "{:?}",
        broken.evidence
    );
    let plan = deno_plan(
        &broken_root,
        deno_changes(&["src/pkg/mod.py"]),
        &broken,
        false,
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    assert_eq!(plan.fallback_reason.as_deref(), Some(NO_PLANNER_REFUSED));
}

#[test]
fn python_fast_pin_unmarked_python_repo_no_planner_text() {
    let (_tmp, root) = foreign_fixture(&[
        ("src/pkg/mod.py", "x = 1\n"),
        ("src/pkg/test_mod.py", "x = 1\n"),
    ]);
    let plan = deno_plan(
        &root,
        deno_changes(&["src/pkg/mod.py"]),
        &crate::platform::repository::RepositoryProfile::default(),
        false,
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    assert_eq!(plan.fallback_reason.as_deref(), Some(NO_PLANNER_REFUSED));
}

fn python_prefix_label(
    root: &camino::Utf8Path,
    paths: &[&str],
    rust_crates: Option<super::embedded::RustCrates>,
    refusal_only: bool,
    allow_full_fallback: bool,
) -> String {
    prefix_label(&classify_fast_plan_prefix(
        &packet_with_paths(paths),
        &Rules::default(),
        &[],
        &crate::config::model::VerifyConfig::default(),
        &crate::platform::repository::RepositoryProfile::default(),
        root.as_std_path(),
        allow_full_fallback,
        refusal_only,
        rust_crates,
    ))
}

#[test]
fn python_fast_pin_marked_repo_empty_and_docs_only_zero_step() {
    let (_tmp, root) = python_fixture(&["README.md", "docs/guide.md"]);
    let profile = crate::platform::repository::RepositoryProfile::default();
    for packet in [
        ImpactPacket::default(),
        packet_with_paths(&["README.md", "docs/guide.md"]),
    ] {
        let plan = plan_at(&root, &packet, None, &profile);
        assert!(!plan.refused, "{:?}", plan.fallback_reason);
        assert!(plan.steps.is_empty(), "{:?}", plan.steps);
        assert!(plan.fallback_reason.is_none(), "{:?}", plan.fallback_reason);
    }
}

#[test]
fn python_fast_pin_marked_repo_shared_infra_full_plan_two_git_checks() {
    let (_tmp, root) = python_fixture(&["src/config/settings.py"]);
    let plan = deno_plan(
        &root,
        deno_changes(&["src/config/settings.py"]),
        &crate::platform::repository::RepositoryProfile::default(),
        false,
    );
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_running_full("shared infrastructure touched"))
    );
    assert_eq!(
        commands(&plan),
        vec!["git diff --cached --check", "git diff --check"]
    );
}

#[test]
fn python_fast_pin_marked_repo_embedded_read_refuses_before_planner() {
    let (_tmp, root) = foreign_fixture(&[
        ("pyproject.toml", PY_MARKER_BODY),
        ("app.py", "open(\"templates/message.txt\").read()\n"),
    ]);
    let plan = plan_at(
        &root,
        &packet_with_paths(&["templates/message.txt"]),
        None,
        &crate::platform::repository::RepositoryProfile::default(),
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    let reason = plan.fallback_reason.as_deref().unwrap_or("");
    assert!(
        reason.contains("templates/message.txt: non-Rust embedded read (app.py: open)"),
        "{reason}"
    );
}

#[test]
fn python_fast_pin_marked_repo_docs_rename_zero_step() {
    let (_tmp, root) = python_fixture(&["docs/b.md"]);
    let packet = ImpactPacket {
        changes: vec![ChangedFile {
            path: PathBuf::from("docs/b.md"),
            status: "Renamed".to_string(),
            old_path: Some(PathBuf::from("docs/a.md")),
            ..Default::default()
        }],
        ..ImpactPacket::default()
    };
    let plan = plan_at(
        &root,
        &packet,
        None,
        &crate::platform::repository::RepositoryProfile::default(),
    );
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    assert!(plan.fallback_reason.is_none(), "{:?}", plan.fallback_reason);
}

#[test]
fn python_fast_pin_foreign_marker_repo_is_not_python_go_source_and_lone_gitignore_unchanged() {
    let profile = crate::platform::repository::RepositoryProfile::default();
    let fixtures: [(&[(&str, &str)], &str); 3] = [
        (
            &[
                ("requirements.txt", "pytest\n"),
                ("go.mod", "module fx\n"),
                ("cmd/main.go", "package main\n"),
                (".gitignore", "target\n"),
            ],
            "cmd/main.go",
        ),
        (
            &[
                ("setup.cfg", "[metadata]\n"),
                ("pom.xml", "<project/>\n"),
                ("src/main/java/App.java", "class App {}\n"),
            ],
            "src/main/java/App.java",
        ),
        (
            &[
                ("tox.ini", "[tox]\n"),
                ("CMakeLists.txt", "project(fx)\n"),
                ("src/main.cpp", "int main() { return 0; }\n"),
            ],
            "src/main.cpp",
        ),
    ];
    for (index, entry) in fixtures.iter().enumerate() {
        let (files, source) = *entry;
        let (_tmp, root) = foreign_fixture(files);
        let refused = deno_plan(&root, deno_changes(&[source]), &profile, false);
        assert!(refused.refused, "row {index}: {:?}", refused.steps);
        assert!(refused.steps.is_empty(), "row {index}: {:?}", refused.steps);
        assert_eq!(
            refused.fallback_reason.as_deref(),
            Some(NO_PLANNER_REFUSED),
            "row {index}"
        );
        let allowed = deno_plan(&root, deno_changes(&[source]), &profile, true);
        assert!(
            !allowed.refused,
            "row {index}: {:?}",
            allowed.fallback_reason
        );
        assert_eq!(
            allowed.fallback_reason.as_deref(),
            Some(NO_PLANNER_FULL),
            "row {index}"
        );
        let gitignore = deno_plan(&root, deno_changes(&[".gitignore"]), &profile, false);
        assert!(
            !gitignore.refused,
            "row {index}: {:?}",
            gitignore.fallback_reason
        );
        assert!(
            gitignore.steps.is_empty(),
            "row {index}: {:?}",
            gitignore.steps
        );
        assert!(
            gitignore.fallback_reason.is_none(),
            "row {index}: {:?}",
            gitignore.fallback_reason
        );
    }

    let (_tmp, root) = foreign_fixture(&[
        ("requirements.txt", "pytest\n"),
        ("Package.swift", "// swift-tools-version:5.9\n"),
    ]);
    let gitignore = deno_plan(&root, deno_changes(&[".gitignore"]), &profile, false);
    assert!(!gitignore.refused, "{:?}", gitignore.fallback_reason);
    assert!(gitignore.steps.is_empty(), "{:?}", gitignore.steps);
    assert!(
        gitignore.fallback_reason.is_none(),
        "{:?}",
        gitignore.fallback_reason
    );
}

#[test]
fn python_fast_pin_marked_repo_root_rst_read_by_setup_py_embedded_read_refusal() {
    let (_tmp, root) = foreign_fixture(&[
        ("pyproject.toml", PY_MARKER_BODY),
        ("setup.py", "open(\"README.rst\").read()\n"),
    ]);
    let plan = plan_at(
        &root,
        &packet_with_paths(&["README.rst"]),
        None,
        &crate::platform::repository::RepositoryProfile::default(),
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    let reason = plan.fallback_reason.as_deref().unwrap_or("");
    assert!(
        reason.contains("README.rst: non-Rust embedded read (setup.py: open)"),
        "{reason}"
    );
}

#[test]
fn python_fast_pin_marked_repo_root_text_documents_zero_step() {
    let (_tmp, root) = python_fixture(&["README.rst", "CHANGELOG.rst", "HISTORY.txt", "AUTHORS"]);
    let profile = crate::platform::repository::RepositoryProfile::default();
    for path in ["README.rst", "CHANGELOG.rst", "HISTORY.txt", "AUTHORS"] {
        let plan = deno_plan(&root, deno_changes(&[path]), &profile, false);
        assert!(!plan.refused, "{path}: {:?}", plan.fallback_reason);
        assert!(plan.steps.is_empty(), "{path}: {:?}", plan.steps);
        assert!(
            plan.fallback_reason.is_none(),
            "{path}: {:?}",
            plan.fallback_reason
        );
    }
}

#[test]
fn python_fast_pin_nested_rust_memo_with_python_markers_cargo_selected_as_without_markers() {
    let (_with_tmp, with_markers) = python_fixture(&["src/pkg/mod.py", "src/pkg/test_mod.py"]);
    let (_without_tmp, without_markers) = foreign_fixture(&[
        ("src/pkg/mod.py", "x = 1\n"),
        ("src/pkg/test_mod.py", "x = 1\n"),
    ]);
    for memo in [
        super::embedded::RustCrates::Present,
        super::embedded::RustCrates::Unknown("oversized"),
    ] {
        let with =
            python_prefix_label(&with_markers, &["src/pkg/mod.py"], Some(memo), false, false);
        let without = python_prefix_label(
            &without_markers,
            &["src/pkg/mod.py"],
            Some(memo),
            false,
            false,
        );
        assert_eq!(with, without, "{memo:?}");
        assert!(
            !with.contains("no Rust project at the repository root"),
            "{with}"
        );
    }
}

// ---- 0692: red probe for the Python fast planner (briefs 2A and 2B) ----

const PY_REMEDY: &str = "run `ledgerful verify --scope full` (runs pytest only when test_*.py or *_test.py files exist) or set [[verify.steps]] in config";

const PY_CONVENTION: &str = "test_<name>.py or <name>_test.py beside the file, in a tests/ or test/ folder inside its folder, or at the same folder path under a root tests/ or test/ (a leading src/ is dropped)";

fn py_refusal(trigger: &str) -> String {
    pinned_refusal(&format!("{trigger}; {PY_REMEDY}"))
}

fn py_running_full(trigger: &str) -> String {
    pinned_running_full(&format!("{trigger}; {PY_REMEDY}"))
}

fn py_no_test_trigger(list: &str) -> String {
    format!("no Python test found by name convention ({PY_CONVENTION}) for: {list}")
}

fn py_change(path: &str, status: &str, old_path: Option<&str>) -> ChangedFile {
    ChangedFile {
        path: PathBuf::from(path),
        status: status.to_string(),
        old_path: old_path.map(PathBuf::from),
        ..Default::default()
    }
}

fn python_plan_with(
    files: &[&str],
    changes: Vec<ChangedFile>,
    config: &crate::config::model::VerifyConfig,
    allow_full_fallback: bool,
) -> VerificationPlan {
    let (_tmp, root) = python_fixture(files);
    deno_plan_with_config(
        &root,
        changes,
        &crate::platform::repository::RepositoryProfile::default(),
        config,
        allow_full_fallback,
    )
}

fn python_plan_files(files: &[&str], changes: Vec<ChangedFile>) -> VerificationPlan {
    python_plan_with(
        files,
        changes,
        &crate::config::model::VerifyConfig::default(),
        false,
    )
}

fn python_fs_is_case_sensitive() -> bool {
    let tmp = tempfile::tempdir().expect("tempdir");
    fs::write(tmp.path().join("a"), "x = 1\n").expect("write");
    !tmp.path().join("A").exists()
}

#[test]
fn python_fast_sibling_test_plans_one_pytest_step() {
    let plan = python_plan_files(
        &["src/pkg/mod.py", "src/pkg/test_mod.py"],
        vec![py_change("src/pkg/mod.py", "Modified", None)],
    );
    assert_eq!(plan.steps.len(), 1, "{:?}", plan.steps);
    let step = &plan.steps[0];
    assert_eq!(step.command, "python -m pytest src/pkg/test_mod.py");
    assert!(!step.shell, "{step:?}");
    assert_eq!(step.timeout_secs, 400);
    assert_eq!(
        step.description,
        "Scoped: pytest on 1 test file(s) by name convention"
    );
    assert_eq!(step.budget_source.as_deref(), Some("auto"));
    assert_eq!(plan.source, Some(PlanSource::AutoPolicy));
    assert!(plan.fallback_reason.is_none(), "{:?}", plan.fallback_reason);
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
}

#[test]
fn python_fast_changed_test_file_selects_itself() {
    let files = [
        "src/pkg/mod.py",
        "src/pkg/mod_test.py",
        "src/pkg/test_mod.py",
    ];
    let plan = python_plan_files(
        &files,
        vec![py_change("src/pkg/mod_test.py", "Modified", None)],
    );
    assert_eq!(plan.steps.len(), 1, "{:?}", plan.steps);
    assert_eq!(
        plan.steps[0].command,
        "python -m pytest src/pkg/mod_test.py"
    );
    let plan = python_plan_files(
        &files,
        vec![py_change("src/pkg/test_mod.py", "Modified", None)],
    );
    assert_eq!(plan.steps.len(), 1, "{:?}", plan.steps);
    assert_eq!(
        plan.steps[0].command,
        "python -m pytest src/pkg/test_mod.py"
    );
}

#[test]
fn python_fast_several_changes_sorted_deduplicated_args() {
    let mut staged_test = py_change("pkg/test_a.py", "Modified", None);
    staged_test.is_staged = true;
    let plan = python_plan_files(
        &[
            "pkg/a.py",
            "pkg/test_a.py",
            "pkg/a_test.py",
            "pkg/b.py",
            "tests/pkg/test_b.py",
        ],
        vec![
            py_change("pkg/b.py", "Modified", None),
            py_change("pkg/a.py", "Modified", None),
            py_change("pkg/test_a.py", "Modified", None),
            staged_test,
        ],
    );
    assert_eq!(plan.steps.len(), 1, "{:?}", plan.steps);
    assert_eq!(
        plan.steps[0].command,
        "python -m pytest pkg/a_test.py pkg/test_a.py tests/pkg/test_b.py"
    );
    assert_eq!(
        plan.steps[0].description,
        "Scoped: pytest on 3 test file(s) by name convention"
    );
}

#[test]
fn python_fast_accepted_layouts_table() {
    let cases = [
        ("pkg/mod.py", "tests/pkg/test_mod.py"),
        ("src/pkg/mod.py", "tests/pkg/mod_test.py"),
        ("pkg/mod.py", "pkg/tests/test_mod.py"),
        ("pkg/mod.py", "pkg/test/mod_test.py"),
        ("mod.py", "tests/test_mod.py"),
        ("src/mod.py", "test/test_mod.py"),
        ("mod.py", "test_mod.py"),
        ("src/pkg/mod.py", "src/pkg/mod_test.py"),
    ];
    for (index, &(source, test_path)) in cases.iter().enumerate() {
        let plan = python_plan_files(
            &[source, test_path],
            vec![py_change(source, "Modified", None)],
        );
        assert_eq!(plan.steps.len(), 1, "row {index}: {:?}", plan.steps);
        assert_eq!(
            plan.steps[0].command,
            format!("python -m pytest {test_path}"),
            "row {index}"
        );
        assert!(
            plan.fallback_reason.is_none(),
            "row {index}: {:?}",
            plan.fallback_reason
        );
        assert!(!plan.refused, "row {index}: {:?}", plan.fallback_reason);
    }
}

#[test]
fn python_fast_refusing_layouts_table() {
    let cases = [
        ("src/pkg/mod.py", "tests/test_mod.py"),
        ("src/pkg/mod.py", "tests/unit/pkg/test_mod.py"),
        ("mypkg/sub/mod.py", "tests/sub/test_mod.py"),
        ("app/models.py", "app/tests.py"),
        ("app/models.py", "app/tests/test_views.py"),
        ("pkg/mod.py", "pkg/test_other.py"),
        ("pkg/mod.py", "pkg/Test_Mod.py"),
    ];
    let case_sensitive = python_fs_is_case_sensitive();
    for (index, &(source, extra)) in cases.iter().enumerate() {
        if !case_sensitive && extra == "pkg/Test_Mod.py" {
            // On a case-insensitive file system (Windows, default macOS)
            // `pkg/Test_Mod.py` is found as the test of `pkg/mod.py`.
            continue;
        }
        let plan = python_plan_files(&[source, extra], vec![py_change(source, "Modified", None)]);
        assert_eq!(
            plan.fallback_reason,
            Some(py_refusal(&py_no_test_trigger(source))),
            "row {index}"
        );
        assert!(plan.refused, "row {index}: {:?}", plan.steps);
        assert!(plan.steps.is_empty(), "row {index}: {:?}", plan.steps);
    }
}

#[test]
fn python_fast_no_test_refusal_text_literal() {
    let plan = python_plan_files(
        &["src/pkg/mod.py"],
        vec![py_change("src/pkg/mod.py", "Modified", None)],
    );
    assert_eq!(
        plan.fallback_reason,
        Some(py_refusal(&py_no_test_trigger("src/pkg/mod.py")))
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
}

#[test]
fn python_fast_no_test_allow_full_fallback_runs_only_git_checks() {
    let plan = python_plan_with(
        &["src/pkg/mod.py"],
        vec![py_change("src/pkg/mod.py", "Modified", None)],
        &crate::config::model::VerifyConfig::default(),
        true,
    );
    assert_eq!(
        plan.fallback_reason,
        Some(py_running_full(&py_no_test_trigger("src/pkg/mod.py")))
    );
    assert!(!plan.refused, "{:?}", plan.steps);
    let plan_commands = commands(&plan);
    assert_eq!(
        plan_commands,
        vec!["git diff --cached --check", "git diff --check"]
    );
    for command in plan_commands {
        assert!(!command.contains("python"), "{command}");
        assert!(!command.contains("pytest"), "{command}");
    }
}

#[test]
fn python_fast_deleted_source_runs_sibling_test_only() {
    let plan = python_plan_files(
        &["src/pkg/test_mod.py"],
        vec![py_change("src/pkg/mod.py", "Deleted", None)],
    );
    assert_eq!(plan.steps.len(), 1, "{:?}", plan.steps);
    assert_eq!(
        plan.steps[0].command,
        "python -m pytest src/pkg/test_mod.py"
    );

    let plan = python_plan_files(&[], vec![py_change("src/pkg/mod.py", "Deleted", None)]);
    assert_eq!(
        plan.fallback_reason,
        Some(py_refusal(&py_no_test_trigger("src/pkg/mod.py")))
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);

    let plan = python_plan_files(&[], vec![py_change("src/pkg/test_mod.py", "Deleted", None)]);
    assert_eq!(
        plan.fallback_reason,
        Some(py_refusal(&py_no_test_trigger("src/pkg/test_mod.py")))
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
}

#[test]
fn python_fast_renames_cases() {
    // (a) script rename to a new script runs the tests of both names.
    let plan = python_plan_files(
        &[
            "src/pkg/new.py",
            "src/pkg/test_new.py",
            "src/pkg/test_old.py",
        ],
        vec![py_change(
            "src/pkg/new.py",
            "Renamed",
            Some("src/pkg/old.py"),
        )],
    );
    assert_eq!(plan.steps.len(), 1, "{:?}", plan.steps);
    assert_eq!(
        plan.steps[0].command,
        "python -m pytest src/pkg/test_new.py src/pkg/test_old.py"
    );

    // (b) script renamed to a document runs the old sibling test, or refuses
    // naming the old script when no test exists.
    let plan = python_plan_files(
        &["docs/old.md", "src/pkg/test_old.py"],
        vec![py_change("docs/old.md", "Renamed", Some("src/pkg/old.py"))],
    );
    assert_eq!(plan.steps.len(), 1, "{:?}", plan.steps);
    assert_eq!(
        plan.steps[0].command,
        "python -m pytest src/pkg/test_old.py"
    );
    let plan = python_plan_files(
        &["docs/old.md"],
        vec![py_change("docs/old.md", "Renamed", Some("src/pkg/old.py"))],
    );
    assert_eq!(
        plan.fallback_reason,
        Some(py_refusal(&py_no_test_trigger("src/pkg/old.py")))
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);

    // (c) staged rename onto a test name plus an unstaged delete refuses.
    let mut renamed = py_change("src/pkg/test_new.py", "Renamed", Some("src/pkg/old.py"));
    renamed.is_staged = true;
    let plan = python_plan_files(
        &[],
        vec![renamed, py_change("src/pkg/test_new.py", "Deleted", None)],
    );
    assert_eq!(
        plan.fallback_reason,
        Some(py_refusal(&py_no_test_trigger("src/pkg/old.py")))
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);

    // (d) script renamed onto a present test file runs that test.
    let plan = python_plan_files(
        &["src/pkg/test_old.py"],
        vec![py_change(
            "src/pkg/test_old.py",
            "Renamed",
            Some("src/pkg/old.py"),
        )],
    );
    assert_eq!(plan.steps.len(), 1, "{:?}", plan.steps);
    assert_eq!(
        plan.steps[0].command,
        "python -m pytest src/pkg/test_old.py"
    );

    // (e) test renamed to a document with nothing else refuses naming the
    // old test path.
    let plan = python_plan_files(
        &["docs/notes.md"],
        vec![py_change(
            "docs/notes.md",
            "Renamed",
            Some("tests/test_a.py"),
        )],
    );
    assert_eq!(
        plan.fallback_reason,
        Some(py_refusal(&py_no_test_trigger("tests/test_a.py")))
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);

    // (f) script renamed onto an unrelated present test still needs a test
    // for the removed script.
    let plan = python_plan_files(
        &["src/pkg/test_other.py"],
        vec![py_change(
            "src/pkg/test_other.py",
            "Renamed",
            Some("src/pkg/old.py"),
        )],
    );
    assert_eq!(
        plan.fallback_reason,
        Some(py_refusal(&py_no_test_trigger("src/pkg/old.py")))
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);

    // (g) two renames of one source refuse in either entry order when one
    // destination is not a kept non-test script.
    for changes in [
        vec![
            py_change("docs/old.md", "Renamed", Some("src/pkg/old.py")),
            py_change("src/pkg/new.py", "Renamed", Some("src/pkg/old.py")),
        ],
        vec![
            py_change("src/pkg/new.py", "Renamed", Some("src/pkg/old.py")),
            py_change("docs/old.md", "Renamed", Some("src/pkg/old.py")),
        ],
    ] {
        let plan = python_plan_files(
            &["src/pkg/new.py", "src/pkg/test_new.py", "docs/old.md"],
            changes,
        );
        assert_eq!(
            plan.fallback_reason,
            Some(py_refusal(&py_no_test_trigger("src/pkg/old.py")))
        );
        assert!(plan.refused, "{:?}", plan.steps);
        assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    }
}

#[test]
fn python_fast_backslash_paths_render_forward_slashes() {
    let plan = python_plan_files(
        &["src/pkg/mod.py", "src/pkg/test_mod.py"],
        vec![py_change("src\\pkg\\mod.py", "Modified", None)],
    );
    assert_eq!(plan.steps.len(), 1, "{:?}", plan.steps);
    assert_eq!(
        plan.steps[0].command,
        "python -m pytest src/pkg/test_mod.py"
    );
}

#[test]
fn python_fast_unowned_paths_refuse_alone_table() {
    let cases = [
        "setup.cfg",
        "tox.ini",
        "pytest.ini",
        "requirements-dev.txt",
        "requirements.txt",
        "docs/requirements.txt",
        "constraints.txt",
        "uv.lock",
        "Pipfile",
        "pyproject.toml",
        "stubs/mod.pyi",
        "ext/fast.pyx",
        "A.PY",
        ".gitignore",
        "notes.rst",
        "pkg/README.rst",
        "scripts/run.sh",
        "data/cases.json",
        "img/logo.png",
        "docs/build.sh",
        "docs/x.mts",
        "docs/Requirements.txt",
        "docs/dev-requirements.txt",
        "docs/build-constraints.txt",
        "docs/requirements/docs.txt",
        "docs/CMakeLists.txt",
        "docs/notes.txt",
        "notes.txt",
        "src/lib.rs",
        "cmd/main.go",
        "packaging/build.py",
        "scripts/bump-manifests.sh",
    ];
    for (index, &path) in cases.iter().enumerate() {
        let plan = python_plan_files(&[], vec![py_change(path, "Modified", None)]);
        assert_eq!(
            plan.fallback_reason,
            Some(py_refusal(&format!(
                "changed path(s) outside what fast scope covers on a Python project: {path}"
            ))),
            "row {index}"
        );
        assert!(plan.refused, "row {index}: {:?}", plan.steps);
        assert!(plan.steps.is_empty(), "row {index}: {:?}", plan.steps);
    }
}

#[test]
fn python_fast_unowned_paths_refuse_beside_tested_script() {
    let cases = [
        "setup.cfg",
        "tox.ini",
        "pytest.ini",
        "requirements-dev.txt",
        "requirements.txt",
        "docs/requirements.txt",
        "constraints.txt",
        "uv.lock",
        "Pipfile",
        "pyproject.toml",
        "stubs/mod.pyi",
        "ext/fast.pyx",
        "A.PY",
        ".gitignore",
        "notes.rst",
        "pkg/README.rst",
        "scripts/run.sh",
        "data/cases.json",
        "img/logo.png",
        "docs/build.sh",
        "docs/x.mts",
        "docs/Requirements.txt",
        "docs/dev-requirements.txt",
        "docs/build-constraints.txt",
        "docs/requirements/docs.txt",
        "docs/CMakeLists.txt",
        "docs/notes.txt",
        "notes.txt",
        "src/lib.rs",
        "cmd/main.go",
        "packaging/build.py",
        "scripts/bump-manifests.sh",
    ];
    for (index, &path) in cases.iter().enumerate() {
        let plan = python_plan_files(
            &["src/pkg/mod.py", "src/pkg/test_mod.py"],
            vec![
                py_change("src/pkg/mod.py", "Modified", None),
                py_change(path, "Modified", None),
            ],
        );
        assert_eq!(
            plan.fallback_reason,
            Some(py_refusal(&format!(
                "changed path(s) outside what fast scope covers on a Python project: {path}"
            ))),
            "row {index}"
        );
        assert!(plan.refused, "row {index}: {:?}", plan.steps);
        assert!(plan.steps.is_empty(), "row {index}: {:?}", plan.steps);
    }
}

#[test]
fn python_fast_shared_files_refuse_not_satisfied_by_name_lookalike() {
    let shared = [
        "conftest.py",
        "tests/conftest.py",
        "pkg/__init__.py",
        "setup.py",
    ];
    for (index, &path) in shared.iter().enumerate() {
        let files = [
            "tests/test_conftest.py",
            "pkg/test_init.py",
            "test_setup.py",
            path,
        ];
        let plan = python_plan_files(&files, vec![py_change(path, "Modified", None)]);
        assert_eq!(
            plan.fallback_reason,
            Some(py_refusal(&format!(
                "changed Python file(s) that can affect many tests, which fast scope cannot select: {path}"
            ))),
            "row {index}"
        );
        assert!(plan.refused, "row {index}: {:?}", plan.steps);
        assert!(plan.steps.is_empty(), "row {index}: {:?}", plan.steps);
    }

    let plan = python_plan_files(
        &["docs/conftest.md", "tests/test_conftest.py"],
        vec![py_change(
            "docs/conftest.md",
            "Renamed",
            Some("conftest.py"),
        )],
    );
    assert_eq!(
        plan.fallback_reason,
        Some(py_refusal(
            "changed Python file(s) that can affect many tests, which fast scope cannot select: conftest.py"
        ))
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
}

// ---- 0692: red probe for the Python fast planner (briefs 2C and 2D) ----

#[test]
fn python_fast_special_characters_refuse_table() {
    let cases = [
        "pkg/m[1].py",
        "pkg/m*.py",
        "pkg/m?.py",
        "pkg/m{a}.py",
        "pkg/m%x.py",
        "pkg/a^b.py",
        "pkg/mod::x.py",
        "pkg/!m.py",
        "!pkg/m.py",
    ];
    let (_tmp, root) = python_fixture(&["src/pkg/mod.py", "src/pkg/test_mod.py"]);
    let profile = crate::platform::repository::RepositoryProfile::default();
    for (index, &path) in cases.iter().enumerate() {
        let full = root.join(path);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent.as_std_path()).expect("mkdir");
        }
        let on_disk = fs::write(full.as_std_path(), "x = 1\n").is_ok();
        let disk_note = if on_disk {
            "written to disk"
        } else {
            "not creatable on this OS; R-G runs before R-M"
        };
        let plan = deno_plan(
            &root,
            vec![
                py_change("src/pkg/mod.py", "Modified", None),
                py_change(path, "Modified", None),
            ],
            &profile,
            false,
        );
        assert_eq!(
            plan.fallback_reason,
            Some(py_refusal(&format!(
                "changed path(s) contain characters that pytest or the command line may treat specially: {path}"
            ))),
            "row {index}: {path} ({disk_note})"
        );
        assert!(
            plan.refused,
            "row {index}: {path} ({disk_note}): {:?}",
            plan.steps
        );
        assert!(
            plan.steps.is_empty(),
            "row {index}: {path} ({disk_note}): {:?}",
            plan.steps
        );
    }
}

#[test]
fn python_fast_control_character_refuses() {
    let (_tmp, root) = python_fixture(&["src/pkg/mod.py", "src/pkg/test_mod.py"]);
    let profile = crate::platform::repository::RepositoryProfile::default();

    // (a) a script change with a bell and a rename source with a newline.
    let plan = deno_plan(
        &root,
        vec![
            py_change("pkg/m\u{7}.py", "Modified", None),
            py_change("docs/archive.md", "Renamed", Some("pkg/m\n.py")),
        ],
        &profile,
        false,
    );
    assert_eq!(
        plan.fallback_reason,
        Some(py_refusal(
            "changed path(s) cannot be shell-quoted: pkg/m\\u{7}.py, pkg/m\\n.py"
        ))
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    assert!(
        plan.fallback_reason
            .as_deref()
            .unwrap_or("")
            .chars()
            .all(|c| !c.is_control()),
        "{:?}",
        plan.fallback_reason
    );

    // (b) ESC plus `[` is R-Q, not R-G.
    let plan = deno_plan(
        &root,
        vec![py_change("pkg/\u{1b}[31m.py", "Modified", None)],
        &profile,
        false,
    );
    assert_eq!(
        plan.fallback_reason,
        Some(py_refusal(
            "changed path(s) cannot be shell-quoted: pkg/\\u{1b}[31m.py"
        ))
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    assert!(
        plan.fallback_reason
            .as_deref()
            .unwrap_or("")
            .chars()
            .all(|c| !c.is_control()),
        "{:?}",
        plan.fallback_reason
    );

    // (c) control characters in a document-looking path, beside an unowned
    // path, and as a rename destination all refuse under R-Q.
    let cases: [(&str, Vec<ChangedFile>, &str); 3] = [
        (
            "docs bell alone",
            vec![py_change("docs/\u{7}.md", "Modified", None)],
            "docs/\\u{7}.md",
        ),
        (
            "docs bell beside control json",
            vec![
                py_change("docs/\u{7}.md", "Modified", None),
                py_change("bad\u{1b}.json", "Modified", None),
            ],
            "bad\\u{1b}.json, docs/\\u{7}.md",
        ),
        (
            "rename into control docs",
            vec![py_change("docs/\u{7}.md", "Renamed", Some("docs/a.md"))],
            "docs/\\u{7}.md",
        ),
    ];
    for (index, (label, changes, list)) in cases.into_iter().enumerate() {
        let plan = deno_plan(&root, changes, &profile, false);
        assert_eq!(
            plan.fallback_reason,
            Some(py_refusal(&format!(
                "changed path(s) cannot be shell-quoted: {list}"
            ))),
            "row {index}: {label}"
        );
        assert!(plan.refused, "row {index}: {label}: {:?}", plan.steps);
        assert!(
            plan.steps.is_empty(),
            "row {index}: {label}: {:?}",
            plan.steps
        );
        assert!(
            plan.fallback_reason
                .as_deref()
                .unwrap_or("")
                .chars()
                .all(|c| !c.is_control()),
            "row {index}: {label}: {:?}",
            plan.fallback_reason
        );
    }
}

#[test]
fn python_fast_unusual_paths_refuse() {
    let (_tmp, root) = python_fixture(&["src/pkg/mod.py", "src/pkg/test_mod.py"]);
    let profile = crate::platform::repository::RepositoryProfile::default();
    for (index, path) in ["../x.py", "/abs/x.py", "pkg//x.py", "pkg/./x.py"]
        .into_iter()
        .enumerate()
    {
        let plan = deno_plan(
            &root,
            vec![py_change(path, "Modified", None)],
            &profile,
            false,
        );
        assert_eq!(
            plan.fallback_reason,
            Some(py_refusal(&format!(
                "changed path(s) outside what fast scope covers on a Python project: {path}"
            ))),
            "row {index}: {path}"
        );
        assert!(plan.refused, "row {index}: {:?}", plan.steps);
        assert!(plan.steps.is_empty(), "row {index}: {:?}", plan.steps);
    }

    // The drive-prefixed form is judged per OS: on Unix it is a relative
    // script path missing on disk; on Windows it is unowned. Only the
    // well-formed refusal is asserted for this row.
    let plan = deno_plan(
        &root,
        vec![py_change("C:/x/mod.py", "Modified", None)],
        &profile,
        false,
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    let reason = plan.fallback_reason.as_deref().unwrap_or("");
    assert!(
        reason.starts_with("fast scope unavailable \u{2014} "),
        "{reason}"
    );
    assert!(
        reason.ends_with("; refusing full suite (~5-8 min)"),
        "{reason}"
    );
}

#[test]
fn python_fast_missing_on_disk_refuses() {
    let plan = python_plan_files(
        &["src/pkg/test_mod.py"],
        vec![py_change("src/pkg/mod.py", "Modified", None)],
    );
    assert_eq!(
        plan.fallback_reason,
        Some(py_refusal(
            "changed Python file(s) not found on disk: src/pkg/mod.py"
        ))
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
}

#[test]
fn python_fast_argument_limit_boundaries() {
    // 315 four-digit test files: 315 * 18 + 314 = 5984 bytes, plans.
    let names_315: Vec<String> = (0..315)
        .map(|index| format!("tests/test_{index:04}.py"))
        .collect();
    let refs_315: Vec<&str> = names_315.iter().map(String::as_str).collect();
    let changes_315: Vec<ChangedFile> = refs_315
        .iter()
        .map(|&path| py_change(path, "Modified", None))
        .collect();
    let plan = python_plan_files(&refs_315, changes_315);
    assert_eq!(plan.steps.len(), 1, "{:?}", plan.fallback_reason);
    assert_eq!(
        plan.steps[0].command,
        format!("python -m pytest {}", refs_315.join(" "))
    );

    // 299 four-digit plus 16 five-digit test files: 6000 bytes exactly, plans.
    let mut names_6000: Vec<String> = (0..299)
        .map(|index| format!("tests/test_{index:04}.py"))
        .collect();
    names_6000.extend((10000..10016).map(|index| format!("tests/test_{index}.py")));
    let refs_6000: Vec<&str> = names_6000.iter().map(String::as_str).collect();
    let changes_6000: Vec<ChangedFile> = refs_6000
        .iter()
        .map(|&path| py_change(path, "Modified", None))
        .collect();
    let plan = python_plan_files(&refs_6000, changes_6000);
    assert_eq!(plan.steps.len(), 1, "{:?}", plan.fallback_reason);
    assert_eq!(
        plan.steps[0].command,
        format!("python -m pytest {}", refs_6000.join(" "))
    );

    // 298 four-digit plus 17 five-digit test files: 6001 bytes, refuses.
    let mut names_6001: Vec<String> = (0..298)
        .map(|index| format!("tests/test_{index:04}.py"))
        .collect();
    names_6001.extend((10000..10017).map(|index| format!("tests/test_{index}.py")));
    let refs_6001: Vec<&str> = names_6001.iter().map(String::as_str).collect();
    let changes_6001: Vec<ChangedFile> = refs_6001
        .iter()
        .map(|&path| py_change(path, "Modified", None))
        .collect();
    let plan = python_plan_files(&refs_6001, changes_6001);
    assert_eq!(
        plan.fallback_reason,
        Some(py_refusal(
            "too many changed files to pass on one command line (315 files, 6001 bytes of arguments, limit 6000)"
        ))
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);

    // 316 four-digit test files: 6003 bytes, refuses.
    let names_316: Vec<String> = (0..316)
        .map(|index| format!("tests/test_{index:04}.py"))
        .collect();
    let refs_316: Vec<&str> = names_316.iter().map(String::as_str).collect();
    let changes_316: Vec<ChangedFile> = refs_316
        .iter()
        .map(|&path| py_change(path, "Modified", None))
        .collect();
    let plan = python_plan_files(&refs_316, changes_316);
    assert_eq!(
        plan.fallback_reason,
        Some(py_refusal(
            "too many changed files to pass on one command line (316 files, 6003 bytes of arguments, limit 6000)"
        ))
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
}

#[test]
fn python_fast_leading_dash_and_at_neutralised() {
    let plan = python_plan_files(
        &["-x/test_a.py", "@y/test_b.py", "z/test_c.py"],
        vec![
            py_change("-x/test_a.py", "Modified", None),
            py_change("@y/test_b.py", "Modified", None),
            py_change("z/test_c.py", "Modified", None),
        ],
    );
    assert_eq!(plan.steps.len(), 1, "{:?}", plan.fallback_reason);
    let argv = crate::verify::runner::split_command_string(&plan.steps[0].command)
        .expect("planned pytest command tokenizes");
    assert_eq!(
        argv,
        vec![
            "python",
            "-m",
            "pytest",
            "./-x/test_a.py",
            "./@y/test_b.py",
            "z/test_c.py",
        ]
    );

    let plan = python_plan_files(
        &["my dir/test_d.py"],
        vec![py_change("my dir/test_d.py", "Modified", None)],
    );
    assert_eq!(plan.steps.len(), 1, "{:?}", plan.fallback_reason);
    let argv = crate::verify::runner::split_command_string(&plan.steps[0].command)
        .expect("planned pytest command with a space tokenizes");
    assert_eq!(argv, vec!["python", "-m", "pytest", "my dir/test_d.py"]);
}

#[test]
fn python_fast_command_round_trips_and_passes_policy() {
    let mut staged_test = py_change("pkg/test_a.py", "Modified", None);
    staged_test.is_staged = true;
    let plan = python_plan_files(
        &[
            "pkg/a.py",
            "pkg/test_a.py",
            "pkg/a_test.py",
            "pkg/b.py",
            "tests/pkg/test_b.py",
        ],
        vec![
            py_change("pkg/b.py", "Modified", None),
            py_change("pkg/a.py", "Modified", None),
            py_change("pkg/test_a.py", "Modified", None),
            staged_test,
        ],
    );
    assert_eq!(plan.steps.len(), 1, "{:?}", plan.fallback_reason);
    let policy = crate::platform::process_policy::ProcessPolicy::default();
    let prepared = crate::verify::runner::prepare_rule_step(&plan.steps[0], false, &policy)
        .expect("planned python command prepares as a direct argv step");
    assert_eq!(prepared.executable, "python");
    assert_eq!(
        prepared.args,
        vec![
            "-m",
            "pytest",
            "pkg/a_test.py",
            "pkg/test_a.py",
            "tests/pkg/test_b.py",
        ]
    );
    assert_eq!(
        prepared.execution_mode,
        crate::verify::runner::ExecutionMode::Direct
    );
    assert!(crate::platform::process_policy::check_policy(&prepared.executable, &policy).is_ok());
}

#[cfg(unix)]
#[test]
fn python_fast_symlinked_sibling_test_does_not_count() {
    let (_tmp, root) = python_fixture(&["src/pkg/mod.py", "other/test_mod.py"]);
    std::os::unix::fs::symlink(
        root.as_std_path().join("other/test_mod.py"),
        root.as_std_path().join("src/pkg/test_mod.py"),
    )
    .expect("symlink");
    let plan = deno_plan(
        &root,
        vec![py_change("src/pkg/mod.py", "Modified", None)],
        &crate::platform::repository::RepositoryProfile::default(),
        false,
    );
    assert_eq!(
        plan.fallback_reason,
        Some(py_refusal(&py_no_test_trigger("src/pkg/mod.py")))
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
}

#[cfg(unix)]
#[test]
fn python_fast_script_under_symlinked_directory_is_missing() {
    let (_tmp, root) = python_fixture(&["real/mod.py", "real/test_mod.py"]);
    std::os::unix::fs::symlink(
        root.as_std_path().join("real"),
        root.as_std_path().join("src"),
    )
    .expect("symlink");
    let plan = deno_plan(
        &root,
        vec![py_change("src/mod.py", "Modified", None)],
        &crate::platform::repository::RepositoryProfile::default(),
        false,
    );
    assert_eq!(
        plan.fallback_reason,
        Some(py_refusal(
            "changed Python file(s) not found on disk: src/mod.py"
        ))
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
}

#[test]
fn python_fast_script_under_docs_is_planned_alone() {
    let plan = python_plan_files(
        &["docs/conf.py", "docs/test_conf.py"],
        vec![py_change("docs/conf.py", "Modified", None)],
    );
    assert_eq!(plan.steps.len(), 1, "{:?}", plan.fallback_reason);
    assert_eq!(plan.steps[0].command, "python -m pytest docs/test_conf.py");
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    assert!(plan.fallback_reason.is_none(), "{:?}", plan.fallback_reason);

    let plan = python_plan_files(
        &["docs/conf.py"],
        vec![py_change("docs/conf.py", "Modified", None)],
    );
    assert_eq!(
        plan.fallback_reason,
        Some(py_refusal(&py_no_test_trigger("docs/conf.py")))
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
}

#[test]
fn python_fast_strict_zero_step_lone_unowned_now_refuses() {
    let profile = crate::platform::repository::RepositoryProfile::default();
    let (_tmp, root) = python_fixture(&[]);
    let lone_paths = [
        "setup.cfg",
        "tox.ini",
        "notes.rst",
        ".gitignore",
        "docs/Makefile",
        "docs/make.bat",
        "docs/_static/theme.css",
        "docs/index.html",
        "packaging/x.yaml",
        "scripts/bump-manifests.ps1",
        "docs/notes.txt",
    ];
    for (index, &path) in lone_paths.iter().enumerate() {
        let plan = deno_plan(
            &root,
            vec![py_change(path, "Modified", None)],
            &profile,
            false,
        );
        assert_eq!(
            plan.fallback_reason,
            Some(py_refusal(&format!(
                "changed path(s) outside what fast scope covers on a Python project: {path}"
            ))),
            "row {index}: {path}"
        );
        assert!(plan.refused, "row {index}: {path}: {:?}", plan.steps);
        assert!(
            plan.steps.is_empty(),
            "row {index}: {path}: {:?}",
            plan.steps
        );
    }

    let (_control_tmp, control_root) =
        python_fixture(&["README.md", "docs/guide.md", "docs/img/logo.png"]);
    let plan = deno_plan(
        &control_root,
        vec![
            py_change("README.md", "Modified", None),
            py_change("docs/guide.md", "Modified", None),
            py_change("docs/img/logo.png", "Modified", None),
        ],
        &profile,
        false,
    );
    assert!(!plan.refused, "{:?}", plan.fallback_reason);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
    assert!(plan.fallback_reason.is_none(), "{:?}", plan.fallback_reason);
}

#[test]
fn python_fast_default_classification_pinned() {
    let plan = python_plan_files(
        &["src/pkg/mod.py", "src/pkg/test_mod.py"],
        vec![py_change("src/pkg/mod.py", "Modified", None)],
    );
    assert_eq!(plan.steps.len(), 1, "{:?}", plan.fallback_reason);
    let step = &plan.steps[0];
    assert_eq!(step.command, "python -m pytest src/pkg/test_mod.py");
    assert_eq!(
        crate::verify::runner::classify_step_command(&step.command),
        crate::verify::runner::StepClass::Other
    );
    assert_eq!(
        crate::verify::assurance::classify_step_kind(step),
        crate::verify::assurance::CommandClass::Unknown
    );
    assert_eq!(
        crate::verify::probability::verify_step_key(&step.command),
        "python -m pytest src/pkg/test_mod.py"
    );
    assert_eq!(step.budget_source.as_deref(), Some("auto"));
}

#[test]
fn python_fast_suite_timeout_not_applied_to_pytest() {
    let config = crate::config::model::VerifyConfig {
        suite_timeout_secs: Some(900),
        ..Default::default()
    };
    let plan = python_plan_with(
        &["src/pkg/mod.py", "src/pkg/test_mod.py"],
        vec![py_change("src/pkg/mod.py", "Modified", None)],
        &config,
        false,
    );
    assert_eq!(plan.steps.len(), 1, "{:?}", plan.fallback_reason);
    assert_eq!(plan.steps[0].timeout_secs, 400);
    assert_eq!(
        plan.steps[0].command,
        "python -m pytest src/pkg/test_mod.py"
    );
}

#[test]
fn python_fast_prefix_matrix_refusal_only_and_allow_full() {
    let (_selectable_tmp, selectable) = python_fixture(&["src/pkg/mod.py", "src/pkg/test_mod.py"]);
    for (refusal_only, allow_full_fallback, expected) in [
        (false, false, "planned: 1 steps"),
        (false, true, "planned: 1 steps"),
        (true, false, "deferred"),
        (true, true, "deferred"),
    ] {
        assert_eq!(
            python_prefix_label(
                &selectable,
                &["src/pkg/mod.py"],
                None,
                refusal_only,
                allow_full_fallback
            ),
            expected,
            "selectable refusal_only={refusal_only} allow_full_fallback={allow_full_fallback}"
        );
    }

    let (_bare_tmp, bare) = python_fixture(&["src/pkg/mod.py"]);
    let trigger = format!("{}; {PY_REMEDY}", py_no_test_trigger("src/pkg/mod.py"));
    let refused = format!("refused: {}", pinned_refusal(&trigger));
    let full = format!("full: {}", pinned_running_full(&trigger));
    for (refusal_only, allow_full_fallback, expected) in [
        (false, false, refused.as_str()),
        (false, true, full.as_str()),
        (true, false, refused.as_str()),
        (true, true, "deferred"),
    ] {
        assert_eq!(
            python_prefix_label(
                &bare,
                &["src/pkg/mod.py"],
                None,
                refusal_only,
                allow_full_fallback
            ),
            expected,
            "bare refusal_only={refusal_only} allow_full_fallback={allow_full_fallback}"
        );
    }
}

#[test]
fn python_fast_mixed_repo_rust_and_go_sources_refused_by_python_rule() {
    let plan = python_plan_files(
        &[
            "src/pkg/mod.py",
            "src/pkg/test_mod.py",
            "src/lib.rs",
            "cmd/main.go",
        ],
        vec![
            py_change("src/pkg/mod.py", "Modified", None),
            py_change("src/lib.rs", "Modified", None),
        ],
    );
    assert_eq!(
        plan.fallback_reason,
        Some(py_refusal(
            "changed path(s) outside what fast scope covers on a Python project: src/lib.rs"
        ))
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);

    let plan = python_plan_files(
        &[
            "src/pkg/mod.py",
            "src/pkg/test_mod.py",
            "src/lib.rs",
            "cmd/main.go",
        ],
        vec![py_change("cmd/main.go", "Modified", None)],
    );
    assert_eq!(
        plan.fallback_reason,
        Some(py_refusal(
            "changed path(s) outside what fast scope covers on a Python project: cmd/main.go"
        ))
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
}

// ---- 0692: red probe for the Python fast planner (briefs 2E and 2F) ----

#[test]
fn python_fast_root_text_documents_rule_and_lookalikes() {
    let planned = python_plan_files(
        &["src/pkg/mod.py", "src/pkg/test_mod.py", "README.rst"],
        vec![
            py_change("src/pkg/mod.py", "Modified", None),
            py_change("src/pkg/test_mod.py", "Modified", None),
            py_change("README.rst", "Modified", None),
        ],
    );
    assert_eq!(planned.steps.len(), 1, "{:?}", planned.fallback_reason);
    assert_eq!(
        planned.steps[0].command,
        "python -m pytest src/pkg/test_mod.py"
    );

    for path in [
        "README.rst",
        "CHANGELOG.rst",
        "HISTORY.txt",
        "AUTHORS",
        "COPYING",
        "readme.txt",
        "CONTRIBUTING.md",
        "NEWS.md",
    ] {
        let plan = python_plan_files(&[path], vec![py_change(path, "Modified", None)]);
        assert!(!plan.refused, "{path}: {:?}", plan.fallback_reason);
        assert!(plan.steps.is_empty(), "{path}: {:?}", plan.steps);
        assert!(
            plan.fallback_reason.is_none(),
            "{path}: {:?}",
            plan.fallback_reason
        );
    }

    for path in [
        "notes.rst",
        "pkg/README.rst",
        "README.RST",
        "README.rst.in",
        "requirements.txt",
    ] {
        let plan = python_plan_files(&[path], vec![py_change(path, "Modified", None)]);
        assert_eq!(
            plan.fallback_reason,
            Some(py_refusal(&format!(
                "changed path(s) outside what fast scope covers on a Python project: {path}"
            ))),
            "{path}"
        );
        assert!(plan.refused, "{path}: {:?}", plan.steps);
        assert!(plan.steps.is_empty(), "{path}: {:?}", plan.steps);
    }

    let script = python_plan_files(
        &["CHANGELOG.py"],
        vec![py_change("CHANGELOG.py", "Modified", None)],
    );
    assert_eq!(
        script.fallback_reason,
        Some(py_refusal(&py_no_test_trigger("CHANGELOG.py")))
    );
    assert!(script.refused, "{:?}", script.steps);
    assert!(script.steps.is_empty(), "{:?}", script.steps);
}

#[test]
fn python_fast_non_test_python_under_tests_folders_refuse_as_shared() {
    let all_files = [
        "src/pkg/helpers.py",
        "tests/pkg/test_helpers.py",
        "tests/pkg/helpers.py",
        "tests/helpers.py",
        "pkg/tests/helpers.py",
        "test/util.py",
    ];
    let planned = python_plan_files(
        &all_files,
        vec![py_change("src/pkg/helpers.py", "Modified", None)],
    );
    assert_eq!(planned.steps.len(), 1, "{:?}", planned.fallback_reason);
    assert_eq!(
        planned.steps[0].command,
        "python -m pytest tests/pkg/test_helpers.py"
    );

    let changed_test = python_plan_files(
        &all_files,
        vec![py_change("tests/pkg/test_helpers.py", "Modified", None)],
    );
    assert_eq!(
        changed_test.steps.len(),
        1,
        "{:?}",
        changed_test.fallback_reason
    );
    assert_eq!(
        changed_test.steps[0].command,
        "python -m pytest tests/pkg/test_helpers.py"
    );

    for path in [
        "tests/pkg/helpers.py",
        "tests/helpers.py",
        "pkg/tests/helpers.py",
        "test/util.py",
    ] {
        let plan = python_plan_files(&all_files, vec![py_change(path, "Modified", None)]);
        assert_eq!(
            plan.fallback_reason,
            Some(py_refusal(&format!(
                "changed Python file(s) that can affect many tests, which fast scope cannot select: {path}"
            ))),
            "{path}"
        );
        assert!(plan.refused, "{path}: {:?}", plan.steps);
        assert!(plan.steps.is_empty(), "{path}: {:?}", plan.steps);
    }
}

#[test]
fn python_fast_root_and_src_twins_root_tests_candidate_ignored() {
    let planned = python_plan_files(
        &["src/cli.py", "tests/test_cli.py"],
        vec![py_change("src/cli.py", "Modified", None)],
    );
    assert_eq!(planned.steps.len(), 1, "{:?}", planned.fallback_reason);
    assert_eq!(
        planned.steps[0].command,
        "python -m pytest tests/test_cli.py"
    );

    for changed in ["cli.py", "src/cli.py"] {
        let plan = python_plan_files(
            &["cli.py", "src/cli.py", "tests/test_cli.py"],
            vec![py_change(changed, "Modified", None)],
        );
        assert_eq!(
            plan.fallback_reason,
            Some(py_refusal(&py_no_test_trigger(changed))),
            "{changed}"
        );
        assert!(plan.refused, "{changed}: {:?}", plan.steps);
        assert!(plan.steps.is_empty(), "{changed}: {:?}", plan.steps);
    }

    let third = python_plan_files(
        &[
            "cli.py",
            "src/cli.py",
            "tests/test_cli.py",
            "src/test_cli.py",
        ],
        vec![py_change("src/cli.py", "Modified", None)],
    );
    assert_eq!(third.steps.len(), 1, "{:?}", third.fallback_reason);
    assert_eq!(third.steps[0].command, "python -m pytest src/test_cli.py");

    for changed in ["pkg/mod.py", "src/pkg/mod.py"] {
        let plan = python_plan_files(
            &["pkg/mod.py", "src/pkg/mod.py", "tests/pkg/test_mod.py"],
            vec![py_change(changed, "Modified", None)],
        );
        assert_eq!(
            plan.fallback_reason,
            Some(py_refusal(&py_no_test_trigger(changed))),
            "{changed}"
        );
        assert!(plan.refused, "{changed}: {:?}", plan.steps);
        assert!(plan.steps.is_empty(), "{changed}: {:?}", plan.steps);
    }

    let deleted_twin = python_plan_files(
        &["src/cli.py", "tests/test_cli.py"],
        vec![py_change("cli.py", "Deleted", None)],
    );
    assert_eq!(
        deleted_twin.fallback_reason,
        Some(py_refusal(&py_no_test_trigger("cli.py")))
    );
    assert!(deleted_twin.refused, "{:?}", deleted_twin.steps);
    assert!(deleted_twin.steps.is_empty(), "{:?}", deleted_twin.steps);

    #[cfg(unix)]
    python_twin_symlink_rows();
}

#[cfg(unix)]
fn python_twin_symlink_rows() {
    let (_tmp_one, root_one) = python_fixture(&["cli.py", "real/cli.py", "tests/test_cli.py"]);
    std::os::unix::fs::symlink(
        root_one.as_std_path().join("real"),
        root_one.as_std_path().join("src"),
    )
    .expect("symlink src");
    let plan_one = deno_plan(
        &root_one,
        vec![py_change("cli.py", "Modified", None)],
        &crate::platform::repository::RepositoryProfile::default(),
        false,
    );
    assert_eq!(
        plan_one.fallback_reason,
        Some(py_refusal(&py_no_test_trigger("cli.py")))
    );
    assert!(plan_one.refused, "{:?}", plan_one.steps);
    assert!(plan_one.steps.is_empty(), "{:?}", plan_one.steps);

    let (_tmp_two, root_two) = python_fixture(&["cli.py", "real/cli.py", "tests/test_cli.py"]);
    fs::create_dir_all(root_two.as_std_path().join("src")).expect("src dir");
    std::os::unix::fs::symlink("../real/cli.py", root_two.as_std_path().join("src/cli.py"))
        .expect("symlink src cli");
    let plan_two = deno_plan(
        &root_two,
        vec![py_change("cli.py", "Modified", None)],
        &crate::platform::repository::RepositoryProfile::default(),
        false,
    );
    assert_eq!(
        plan_two.fallback_reason,
        Some(py_refusal(&py_no_test_trigger("cli.py")))
    );
    assert!(plan_two.refused, "{:?}", plan_two.steps);
    assert!(plan_two.steps.is_empty(), "{:?}", plan_two.steps);
}

#[test]
fn python_fast_production_module_named_like_a_test_runs_its_convention_tests() {
    let present = python_plan_files(
        &[
            "src/pkg/test_client.py",
            "tests/pkg/test_test_client.py",
            "tests/pkg/test_other.py",
        ],
        vec![py_change("src/pkg/test_client.py", "Modified", None)],
    );
    assert_eq!(present.steps.len(), 1, "{:?}", present.fallback_reason);
    assert_eq!(
        present.steps[0].command,
        "python -m pytest src/pkg/test_client.py tests/pkg/test_test_client.py"
    );

    let deleted = python_plan_files(
        &["tests/pkg/test_test_client.py", "tests/pkg/test_other.py"],
        vec![
            py_change("src/pkg/test_client.py", "Deleted", None),
            py_change("tests/pkg/test_other.py", "Modified", None),
        ],
    );
    assert_eq!(deleted.steps.len(), 1, "{:?}", deleted.fallback_reason);
    assert_eq!(
        deleted.steps[0].command,
        "python -m pytest tests/pkg/test_other.py tests/pkg/test_test_client.py"
    );
}

#[test]
fn python_fast_deleted_entry_with_existing_file_treated_as_present() {
    let existing = python_plan_files(
        &["tests/test_a.py", "tests/test_b.py"],
        vec![
            py_change("tests/test_a.py", "Deleted", None),
            py_change("tests/test_b.py", "Modified", None),
        ],
    );
    assert_eq!(existing.steps.len(), 1, "{:?}", existing.fallback_reason);
    assert_eq!(
        existing.steps[0].command,
        "python -m pytest tests/test_a.py tests/test_b.py"
    );

    let absent = python_plan_files(
        &["tests/test_b.py"],
        vec![
            py_change("tests/test_a.py", "Deleted", None),
            py_change("tests/test_b.py", "Modified", None),
        ],
    );
    assert_eq!(absent.steps.len(), 1, "{:?}", absent.fallback_reason);
    assert_eq!(absent.steps[0].command, "python -m pytest tests/test_b.py");
}

#[cfg(unix)]
#[test]
fn python_fast_staged_delete_plus_worktree_symlink_refuses_missing() {
    let (_tmp, root) = python_fixture(&["tests/test_b.py", "real/test_a.py"]);
    std::os::unix::fs::symlink(
        root.as_std_path().join("real/test_a.py"),
        root.as_std_path().join("tests/test_a.py"),
    )
    .expect("symlink");
    let plan = deno_plan(
        &root,
        vec![
            ChangedFile {
                path: PathBuf::from("tests/test_a.py"),
                status: "Deleted".to_string(),
                is_staged: true,
                ..Default::default()
            },
            ChangedFile {
                path: PathBuf::from("tests/test_a.py"),
                status: "Added".to_string(),
                is_staged: false,
                ..Default::default()
            },
            py_change("tests/test_b.py", "Modified", None),
        ],
        &crate::platform::repository::RepositoryProfile::default(),
        false,
    );
    assert_eq!(
        plan.fallback_reason,
        Some(py_refusal(
            "changed Python file(s) not found on disk: tests/test_a.py"
        ))
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
}

#[test]
fn python_fast_shared_names_case_insensitive() {
    let conftest = python_plan_files(
        &["Conftest.py", "tests/test_conftest.py"],
        vec![py_change("Conftest.py", "Modified", None)],
    );
    assert_eq!(
        conftest.fallback_reason,
        Some(py_refusal(
            "changed Python file(s) that can affect many tests, which fast scope cannot select: Conftest.py"
        ))
    );
    assert!(conftest.refused, "{:?}", conftest.steps);
    assert!(conftest.steps.is_empty(), "{:?}", conftest.steps);

    for path in ["tests/CONFTEST.py", "pkg/__Init__.py", "Setup.py"] {
        let plan = python_plan_files(
            &[path, "tests/test_conftest.py"],
            vec![py_change(path, "Modified", None)],
        );
        assert_eq!(
            plan.fallback_reason,
            Some(py_refusal(&format!(
                "changed Python file(s) that can affect many tests, which fast scope cannot select: {path}"
            ))),
            "{path}"
        );
        assert!(plan.refused, "{path}: {:?}", plan.steps);
        assert!(plan.steps.is_empty(), "{path}: {:?}", plan.steps);
    }
}

#[test]
fn python_fast_case_only_rename_duplicate_spelling_refused() {
    let mut files = vec!["src/pkg/mod.py", "src/pkg/test_mod.py"];
    if python_fs_is_case_sensitive() {
        files.push("src/pkg/test_Mod.py");
    }
    let plan = python_plan_files(
        &files,
        vec![py_change(
            "src/pkg/mod.py",
            "Renamed",
            Some("src/pkg/Mod.py"),
        )],
    );
    assert_eq!(
        plan.fallback_reason,
        Some(py_refusal(
            "selected test files differ only in letter case: src/pkg/test_Mod.py, src/pkg/test_mod.py"
        ))
    );
    assert!(plan.refused, "{:?}", plan.steps);
    assert!(plan.steps.is_empty(), "{:?}", plan.steps);
}

#[test]
fn python_fast_ecosystem_selector_python_table() {
    let python = Some(super::ecosystem::FastEcosystem::Python);
    let cargo = Some(super::ecosystem::FastEcosystem::Cargo);
    let deno = Some(super::ecosystem::FastEcosystem::Deno);
    let absent = super::embedded::RustCrates::Absent;
    let default_profile = crate::platform::repository::RepositoryProfile::default();

    for marker in [
        "pyproject.toml",
        "setup.py",
        "setup.cfg",
        "requirements.txt",
        "pytest.ini",
        "tox.ini",
    ] {
        let (_tmp, root) = foreign_fixture(&[(marker, "x = 1\n")]);
        assert_eq!(
            super::ecosystem::FastEcosystem::for_repository(
                &default_profile,
                absent,
                root.as_std_path()
            ),
            python,
            "marker {marker}"
        );
        assert_eq!(
            super::ecosystem::FastEcosystem::for_mapped_source(&default_profile, absent),
            None,
            "for_mapped_source marker {marker}"
        );
    }

    let (_tmp, no_marker_root) = foreign_fixture(&[("src/pkg/mod.py", "x = 1\n")]);
    assert_eq!(
        super::ecosystem::FastEcosystem::for_repository(
            &default_profile,
            absent,
            no_marker_root.as_std_path()
        ),
        None,
        "no marker"
    );
    assert_eq!(
        super::ecosystem::FastEcosystem::for_mapped_source(&default_profile, absent),
        None,
        "for_mapped_source no marker"
    );

    let (_marker_dir_tmp, marker_dir_root) = foreign_fixture(&[]);
    fs::create_dir_all(marker_dir_root.as_std_path().join("pyproject.toml")).expect("mkdir marker");
    assert_eq!(
        super::ecosystem::FastEcosystem::for_repository(
            &default_profile,
            absent,
            marker_dir_root.as_std_path()
        ),
        None,
        "marker directory"
    );

    let (_marker_tmp, marker_root) = python_fixture(&[]);
    assert_eq!(
        super::ecosystem::FastEcosystem::for_repository(
            &rust_profile(),
            absent,
            marker_root.as_std_path()
        ),
        cargo,
        "rust profile"
    );
    assert_eq!(
        super::ecosystem::FastEcosystem::for_mapped_source(&rust_profile(), absent),
        cargo,
        "for_mapped_source rust profile"
    );
    for detected in [
        super::embedded::RustCrates::Present,
        super::embedded::RustCrates::Unknown("oversized"),
    ] {
        assert_eq!(
            super::ecosystem::FastEcosystem::for_repository(
                &default_profile,
                detected,
                marker_root.as_std_path()
            ),
            cargo,
            "memo {detected:?}"
        );
        assert_eq!(
            super::ecosystem::FastEcosystem::for_mapped_source(&default_profile, detected),
            cargo,
            "for_mapped_source memo {detected:?}"
        );
    }

    assert_eq!(
        super::ecosystem::FastEcosystem::for_repository(
            &node_profile(),
            absent,
            marker_root.as_std_path()
        ),
        None,
        "node profile"
    );
    assert_eq!(
        super::ecosystem::FastEcosystem::for_mapped_source(&node_profile(), absent),
        None,
        "for_mapped_source node profile"
    );

    let (_pkg_tmp, pkg_root) =
        foreign_fixture(&[("package.json", "{\n"), ("pyproject.toml", PY_MARKER_BODY)]);
    let pkg_profile = crate::platform::repository::detect_repository(pkg_root.as_std_path());
    assert!(pkg_profile.node.is_none(), "{:?}", pkg_profile.node);
    assert!(
        pkg_profile
            .evidence
            .contains(&crate::platform::repository::DetectionEvidence::FoundPackageJson),
        "{:?}",
        pkg_profile.evidence
    );
    assert_eq!(
        super::ecosystem::FastEcosystem::for_repository(
            &pkg_profile,
            absent,
            pkg_root.as_std_path()
        ),
        None,
        "broken package.json evidence"
    );

    let deno_profile_value = deno_profile(&[], false);
    assert_eq!(
        super::ecosystem::FastEcosystem::for_repository(
            &deno_profile_value,
            absent,
            marker_root.as_std_path()
        ),
        deno,
        "deno profile"
    );
    assert_eq!(
        super::ecosystem::FastEcosystem::for_mapped_source(&deno_profile_value, absent),
        deno,
        "for_mapped_source deno profile"
    );
    let ambiguous_deno = crate::platform::repository::RepositoryProfile {
        warnings: vec![crate::platform::repository::DetectionWarning::AmbiguousDenoConfig],
        ..deno_profile(&[], false)
    };
    assert_eq!(
        super::ecosystem::FastEcosystem::for_repository(
            &ambiguous_deno,
            absent,
            marker_root.as_std_path()
        ),
        None,
        "ambiguous deno config"
    );
    assert_eq!(
        super::ecosystem::FastEcosystem::for_mapped_source(&ambiguous_deno, absent),
        None,
        "for_mapped_source ambiguous deno config"
    );

    for foreign in [
        "go.mod",
        "go.work",
        "pom.xml",
        "build.gradle",
        "build.gradle.kts",
        "settings.gradle",
        "settings.gradle.kts",
        "build.sbt",
        "CMakeLists.txt",
        "Gemfile",
        "composer.json",
        "Package.swift",
        "mix.exs",
        "pubspec.yaml",
        "build.zig",
        "meson.build",
        "MODULE.bazel",
        "WORKSPACE",
        "WORKSPACE.bazel",
        "global.json",
        "Directory.Build.props",
    ] {
        let (_tmp, root) = foreign_fixture(&[("requirements.txt", "pytest\n"), (foreign, "x\n")]);
        assert_eq!(
            super::ecosystem::FastEcosystem::for_repository(
                &default_profile,
                absent,
                root.as_std_path()
            ),
            None,
            "foreign marker {foreign}"
        );
        assert_eq!(
            super::ecosystem::FastEcosystem::for_mapped_source(&default_profile, absent),
            None,
            "for_mapped_source foreign marker {foreign}"
        );
    }

    let (_foreign_dir_tmp, foreign_dir_root) = foreign_fixture(&[("requirements.txt", "pytest\n")]);
    fs::create_dir_all(foreign_dir_root.as_std_path().join("go.mod")).expect("mkdir foreign");
    assert_eq!(
        super::ecosystem::FastEcosystem::for_repository(
            &default_profile,
            absent,
            foreign_dir_root.as_std_path()
        ),
        python,
        "foreign marker directory"
    );

    let (_make_tmp, make_root) =
        foreign_fixture(&[("requirements.txt", "pytest\n"), ("Makefile", "all:\n")]);
    assert_eq!(
        super::ecosystem::FastEcosystem::for_repository(
            &default_profile,
            absent,
            make_root.as_std_path()
        ),
        python,
        "Makefile beside requirements"
    );

    let (_deno_tmp, broken_deno_root) =
        foreign_fixture(&[("deno.jsonc", "{\n"), ("pyproject.toml", PY_MARKER_BODY)]);
    let broken_deno =
        crate::platform::repository::detect_repository(broken_deno_root.as_std_path());
    assert!(broken_deno.deno.is_none(), "{:?}", broken_deno.deno);
    assert!(
        broken_deno
            .evidence
            .contains(&crate::platform::repository::DetectionEvidence::FoundDenoJsonc),
        "{:?}",
        broken_deno.evidence
    );
    assert_eq!(
        super::ecosystem::FastEcosystem::for_repository(
            &broken_deno,
            absent,
            broken_deno_root.as_std_path()
        ),
        None,
        "broken deno.jsonc evidence"
    );

    #[cfg(unix)]
    python_selector_symlink_rows();
}

#[cfg(unix)]
fn python_selector_symlink_rows() {
    let absent = super::embedded::RustCrates::Absent;
    let default_profile = crate::platform::repository::RepositoryProfile::default();

    let (_tmp, root) = foreign_fixture(&[
        ("requirements.txt", "pytest\n"),
        ("real/go.mod", "module fx\n"),
    ]);
    std::os::unix::fs::symlink("real/go.mod", root.as_std_path().join("go.mod"))
        .expect("symlink foreign marker");
    assert_eq!(
        super::ecosystem::FastEcosystem::for_repository(
            &default_profile,
            absent,
            root.as_std_path()
        ),
        None,
        "symlinked foreign marker"
    );

    let (_tmp, marker_root) = foreign_fixture(&[("real/pyproject.toml", PY_MARKER_BODY)]);
    std::os::unix::fs::symlink(
        "real/pyproject.toml",
        marker_root.as_std_path().join("pyproject.toml"),
    )
    .expect("symlink python marker");
    assert_eq!(
        super::ecosystem::FastEcosystem::for_repository(
            &default_profile,
            absent,
            marker_root.as_std_path()
        ),
        None,
        "symlinked python marker"
    );

    for name in ["Cargo.toml", "package.json", "deno.json", "deno.jsonc"] {
        let (_tmp, manifest_root) = foreign_fixture(&[("requirements.txt", "pytest\n")]);
        std::os::unix::fs::symlink("missing-manifest", manifest_root.as_std_path().join(name))
            .expect("symlink dangling manifest");
        assert_eq!(
            super::ecosystem::FastEcosystem::for_repository(
                &default_profile,
                absent,
                manifest_root.as_std_path()
            ),
            None,
            "dangling symlink {name}"
        );
    }
}

#[test]
fn python_fast_python_planner_no_marker_fails_closed() {
    let (_tmp, root) = foreign_fixture(&[
        ("src/pkg/mod.py", "x = 1\n"),
        ("src/pkg/test_mod.py", "x = 1\n"),
    ]);
    let packet = packet_with_paths(&["src/pkg/mod.py"]);
    assert_eq!(
        super::python::plan_fast_steps(&packet, root.as_std_path()),
        Err(super::ecosystem::NO_PLANNER_TRIGGER.to_string())
    );
}

// ---- 0693: pin today's full-scope behaviour on Python-marked repositories ----

const PY_FULL_G2: &[&str] = &["git diff --cached --check", "git diff --check"];

fn py_full_plan(
    root: &camino::Utf8Path,
    profile: &crate::platform::repository::RepositoryProfile,
    rules: &Rules,
    config: &crate::config::model::VerifyConfig,
    paths: &[&str],
) -> VerificationPlan {
    let layout = crate::state::layout::Layout::new(root);
    build_plan_scoped_with_options(
        &packet_with_paths(paths),
        rules,
        &[],
        config,
        profile,
        VerifyScope::Full,
        None,
        &layout,
        false,
        false,
    )
}

#[test]
fn python_full_pin_other_ecosystems_with_python_files_plan_unchanged() {
    let check = |index: usize,
                 with_root: &camino::Utf8Path,
                 without_root: &camino::Utf8Path,
                 with_profile: &crate::platform::repository::RepositoryProfile,
                 without_profile: &crate::platform::repository::RepositoryProfile| {
        let rules = Rules::default();
        let config = crate::config::model::VerifyConfig::default();
        let with_plan = py_full_plan(with_root, with_profile, &rules, &config, &[]);
        let without_plan = py_full_plan(without_root, without_profile, &rules, &config, &[]);
        assert_eq!(with_plan, without_plan, "row {index}");
        for command in commands(&with_plan) {
            assert!(!command.contains("pytest"), "row {index}: {command}");
        }
    };

    let (_tmp_with_a, root_with_a) = foreign_fixture(&[
        (
            "Cargo.toml",
            "[package]\nname = \"fx\"\nversion = \"0.1.0\"\n",
        ),
        ("src/lib.rs", "pub fn a() {}\n"),
        ("pyproject.toml", PY_MARKER_BODY),
        ("tests/test_a.py", "x = 1\n"),
    ]);
    let (_tmp_without_a, root_without_a) = foreign_fixture(&[
        (
            "Cargo.toml",
            "[package]\nname = \"fx\"\nversion = \"0.1.0\"\n",
        ),
        ("src/lib.rs", "pub fn a() {}\n"),
    ]);
    let rust = rust_profile();
    check(0, &root_with_a, &root_without_a, &rust, &rust);

    let (_tmp_with_b, root_with_b) = foreign_fixture(&[
        ("package.json", "{\"name\":\"fx\"}\n"),
        ("pyproject.toml", PY_MARKER_BODY),
        ("tests/test_a.py", "x = 1\n"),
    ]);
    let (_tmp_without_b, root_without_b) =
        foreign_fixture(&[("package.json", "{\"name\":\"fx\"}\n")]);
    let node = node_profile();
    check(1, &root_with_b, &root_without_b, &node, &node);

    let (_tmp_with_c, root_with_c) = foreign_fixture(&[
        ("deno.json", "{}\n"),
        ("pyproject.toml", PY_MARKER_BODY),
        ("tests/test_a.py", "x = 1\n"),
    ]);
    let (_tmp_without_c, root_without_c) = foreign_fixture(&[("deno.json", "{}\n")]);
    let deno = deno_profile(&[], false);
    check(2, &root_with_c, &root_without_c, &deno, &deno);

    let (_tmp_with_d, root_with_d) = foreign_fixture(&[
        ("package.json", "{\n"),
        ("pyproject.toml", PY_MARKER_BODY),
        ("tests/test_a.py", "x = 1\n"),
    ]);
    let (_tmp_without_d, root_without_d) = foreign_fixture(&[("package.json", "{\n")]);
    let with_profile = crate::platform::repository::detect_repository(root_with_d.as_std_path());
    assert!(
        with_profile.node.is_none() && !with_profile.evidence.is_empty(),
        "row 3: {with_profile:?}"
    );
    let without_profile =
        crate::platform::repository::detect_repository(root_without_d.as_std_path());
    check(
        3,
        &root_with_d,
        &root_without_d,
        &with_profile,
        &without_profile,
    );
}

#[test]
fn python_full_pin_no_marker_with_test_file_two_git_checks() {
    let (_tmp, root) = foreign_fixture(&[
        ("src/pkg/mod.py", "x = 1\n"),
        ("tests/test_a.py", "x = 1\n"),
    ]);
    let plan = py_full_plan(
        &root,
        &crate::platform::repository::RepositoryProfile::default(),
        &Rules::default(),
        &crate::config::model::VerifyConfig::default(),
        &[],
    );
    assert_eq!(commands(&plan), PY_FULL_G2.to_vec(), "{plan:?}");
}

#[test]
fn python_full_pin_foreign_marker_repos_two_git_checks() {
    let markers = [
        "go.mod",
        "go.work",
        "pom.xml",
        "build.gradle",
        "build.gradle.kts",
        "settings.gradle",
        "settings.gradle.kts",
        "build.sbt",
        "CMakeLists.txt",
        "Gemfile",
        "composer.json",
        "Package.swift",
        "mix.exs",
        "pubspec.yaml",
        "build.zig",
        "meson.build",
        "MODULE.bazel",
        "WORKSPACE",
        "WORKSPACE.bazel",
        "global.json",
        "Directory.Build.props",
    ];
    let rules = Rules::default();
    let config = crate::config::model::VerifyConfig::default();
    let profile = crate::platform::repository::RepositoryProfile::default();
    for (index, &marker) in markers.iter().enumerate() {
        let (_tmp, root) = foreign_fixture(&[
            ("requirements.txt", "x\n"),
            (marker, "x\n"),
            ("tests/test_a.py", "x = 1\n"),
        ]);
        let plan = py_full_plan(&root, &profile, &rules, &config, &[]);
        assert_eq!(commands(&plan), PY_FULL_G2.to_vec(), "row {index} {marker}");
    }
}

#[test]
fn python_full_pin_marked_repo_without_test_named_files_two_git_checks() {
    let (_tmp, root) = python_fixture(&[
        "src/pkg/mod.py",
        "tests/helpers.py",
        "tests.py",
        "conftest.py",
        "tests/test_a.pyi",
        "docs/test_notes.txt",
        "xtest.py",
    ]);
    let plan = py_full_plan(
        &root,
        &crate::platform::repository::RepositoryProfile::default(),
        &Rules::default(),
        &crate::config::model::VerifyConfig::default(),
        &[],
    );
    assert_eq!(commands(&plan), PY_FULL_G2.to_vec(), "{plan:?}");
}

#[test]
fn python_full_pin_explicit_rules_replace_auto_policy() {
    let (_tmp, root) = python_fixture(&["tests/test_a.py"]);
    let rules = Rules {
        was_legacy_default: false,
        global: GlobalRules {
            mode: Mode::Analyze,
            required_verifications: vec!["git --version".to_string()],
        },
        overrides: Vec::new(),
        protected_paths: Vec::new(),
    };
    let plan = py_full_plan(
        &root,
        &crate::platform::repository::RepositoryProfile::default(),
        &rules,
        &crate::config::model::VerifyConfig::default(),
        &[],
    );
    assert_eq!(commands(&plan), vec!["git --version"], "{plan:?}");
    for command in commands(&plan) {
        assert!(!command.contains("python"), "{command}");
    }
}

// ---- 0693: red probe for the full-scope pytest step (briefs 2A and 2B) ----

const PY_FULL_G3: &[&str] = &[
    "git diff --cached --check",
    "git diff --check",
    "python -m pytest",
];

#[test]
fn python_full_marked_repo_full_scope_plans_pytest_last() {
    let (_tmp, root) = python_fixture(&["src/pkg/mod.py", "src/pkg/test_mod.py"]);
    let profile = crate::platform::repository::RepositoryProfile::default();
    let rules = Rules::default();
    let config = crate::config::model::VerifyConfig::default();
    let paths = ["src/pkg/mod.py", "src/pkg/test_mod.py"];

    let plan = py_full_plan(&root, &profile, &rules, &config, &paths);
    assert_eq!(commands(&plan), PY_FULL_G3.to_vec(), "{plan:?}");
    assert_eq!(
        plan.steps[2],
        VerificationStep {
            command: "python -m pytest".to_string(),
            timeout_secs: 400,
            description: "Test (pytest)".to_string(),
            shell: false,
            budget_source: Some("auto".to_string()),
        },
        "{plan:?}"
    );
    assert_eq!(plan.source, Some(PlanSource::AutoPolicy), "{plan:?}");
    assert_eq!(plan.fallback_reason, None, "{plan:?}");
    assert!(!plan.refused, "{plan:?}");

    let suite_config = crate::config::model::VerifyConfig {
        suite_timeout_secs: Some(900),
        ..Default::default()
    };
    let plan = py_full_plan(&root, &profile, &rules, &suite_config, &paths);
    assert_eq!(commands(&plan), PY_FULL_G3.to_vec(), "{plan:?}");
    assert_eq!(plan.steps[2].timeout_secs, 400, "{plan:?}");

    let plan = py_full_plan(&root, &profile, &rules, &config, &[]);
    assert_eq!(commands(&plan), PY_FULL_G3.to_vec(), "{plan:?}");
}

#[test]
fn python_full_gate_names_and_skipped_directories_table() {
    let rows: [(&[&str], bool); 18] = [
        (&["tests/test_a.py"], true),
        (&["pkg/a_test.py"], true),
        (&["src/deep/er/sub/test_x.py"], true),
        (&["test_root.py"], true),
        (&["Test_Case.py"], true),
        (&["env/test_z.py"], true),
        (&["site-packages/test_s.py"], true),
        (&["target/test_t.py"], true),
        (&["app/pyvenv.cfg", "tests/test_a.py"], true),
        (&[".hidden/test_h.py"], false),
        (&[".venv/test_v.py"], false),
        (&["venv/test_v.py"], false),
        (&["node_modules/x/test_n.py"], false),
        (&["build/test_b.py"], false),
        (&["dist/test_d.py"], false),
        (&["pkg/build/test_x.py"], false),
        (
            &[
                "env2/pyvenv.cfg",
                "env2/lib/python3.13/site-packages/pkg/test_in_env.py",
            ],
            false,
        ),
        (
            &[
                "tools/venv3/pyvenv.cfg",
                "tools/venv3/Lib/site-packages/x_test.py",
            ],
            false,
        ),
    ];
    let profile = crate::platform::repository::RepositoryProfile::default();
    let rules = Rules::default();
    let config = crate::config::model::VerifyConfig::default();
    for (index, &(files, expects_pytest)) in rows.iter().enumerate() {
        let (_tmp, root) = python_fixture(files);
        let plan = py_full_plan(&root, &profile, &rules, &config, &["src/pkg/mod.py"]);
        let expected = if expects_pytest {
            PY_FULL_G3.to_vec()
        } else {
            PY_FULL_G2.to_vec()
        };
        assert_eq!(
            commands(&plan),
            expected,
            "row {index}: {files:?}: {plan:?}"
        );
    }
}

const PY_NEW_REMEDY: &str = "run `ledgerful verify --scope full` (runs pytest only when test_*.py or *_test.py files exist) or set [[verify.steps]] in config";

#[test]
fn python_full_allow_full_fallback_runs_whole_pytest() {
    let files = ["src/pkg/mod.py", "tests/test_other.py"];
    let change = py_change("src/pkg/mod.py", "Modified", None);
    let trigger = py_no_test_trigger("src/pkg/mod.py");

    let plan = python_plan_with(&files, vec![change.clone()], &VerifyConfig::default(), true);
    assert_eq!(commands(&plan), PY_FULL_G3.to_vec(), "{plan:?}");
    assert!(!plan.refused, "{plan:?}");
    assert_eq!(
        plan.fallback_reason,
        Some(py_running_full(&trigger)),
        "{plan:?}"
    );

    let plan = python_plan_with(&files, vec![change], &VerifyConfig::default(), false);
    assert!(plan.refused, "{plan:?}");
    assert!(plan.steps.is_empty(), "{plan:?}");
    assert_eq!(plan.fallback_reason, Some(py_refusal(&trigger)), "{plan:?}");
}

#[test]
fn python_full_shared_infra_runs_whole_pytest() {
    let plan = python_plan_files(
        &["src/config/settings.py", "tests/test_settings.py"],
        vec![py_change("src/config/settings.py", "Modified", None)],
    );
    assert_eq!(commands(&plan), PY_FULL_G3.to_vec(), "{plan:?}");
    assert!(!plan.refused, "{plan:?}");
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_running_full("shared infrastructure touched")),
        "{plan:?}"
    );
}

#[test]
fn python_full_refusal_remedy_names_full_scope() {
    let plan = python_plan_files(
        &["src/pkg/mod.py"],
        vec![py_change("src/pkg/mod.py", "Modified", None)],
    );
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_refusal(&format!(
            "{}; {PY_NEW_REMEDY}",
            py_no_test_trigger("src/pkg/mod.py")
        ))),
        "{plan:?}"
    );

    let plan = python_plan_files(&[], vec![py_change("setup.cfg", "Modified", None)]);
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_refusal(&format!(
            "changed path(s) outside what fast scope covers on a Python project: setup.cfg; {PY_NEW_REMEDY}"
        ))),
        "{plan:?}"
    );

    let plan = python_plan_files(
        &["conftest.py", "tests/test_conftest.py"],
        vec![py_change("conftest.py", "Modified", None)],
    );
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_refusal(&format!(
            "changed Python file(s) that can affect many tests, which fast scope cannot select: conftest.py; {PY_NEW_REMEDY}"
        ))),
        "{plan:?}"
    );
}

#[test]
fn python_full_build_plan_and_auto_policy_list_pytest() {
    let (_tmp, root) = python_fixture(&["tests/test_a.py"]);
    let profile = crate::platform::repository::RepositoryProfile::default();
    let config = crate::config::model::VerifyConfig::default();

    let plan = build_plan(
        &ImpactPacket::default(),
        &Rules::default(),
        &[],
        &config,
        &profile,
        root.as_std_path(),
    );
    assert_eq!(commands(&plan), PY_FULL_G3.to_vec(), "{plan:?}");

    for scope in [VerifyScope::Full, VerifyScope::Fast] {
        let steps = crate::verify::auto_policy::build_auto_policy(
            &profile,
            &config,
            root.as_std_path(),
            scope,
        );
        assert_eq!(steps.len(), 3, "{scope:?}: {steps:?}");
        assert_eq!(steps[2].command, "python -m pytest", "{scope:?}: {steps:?}");
        assert_eq!(
            steps[2].description, "Test (pytest)",
            "{scope:?}: {steps:?}"
        );
        assert_eq!(steps[2].timeout_secs, None, "{scope:?}: {steps:?}");
        assert!(!steps[2].shell, "{scope:?}: {steps:?}");
    }

    let (_tmp_without, root_without) = python_fixture(&["src/pkg/mod.py"]);
    let steps = crate::verify::auto_policy::build_auto_policy(
        &profile,
        &config,
        root_without.as_std_path(),
        VerifyScope::Full,
    );
    assert_eq!(steps.len(), 2, "{steps:?}");
}

#[test]
fn python_full_gate_walk_bound_plans_pytest() {
    let files = [
        "m/a1.py", "m/a2.py", "m/a3.py", "m/a4.py", "m/a5.py", "m/a6.py", "m/a7.py", "m/a8.py",
        "m/a9.py", "m/a10.py",
    ];
    let (_tmp, root) = python_fixture(&files);
    assert!(super::python::has_python_tests_within(
        root.as_std_path(),
        5
    ));
    assert!(!super::python::has_python_tests_within(
        root.as_std_path(),
        1000
    ));
    assert!(!super::python::has_python_tests(root.as_std_path()));
    std::fs::create_dir_all(root.join("a/b")).expect("create dir");
    std::fs::write(root.join("a/b/test_x.py"), "x = 1\n").expect("write test");
    assert!(super::python::has_python_tests_within(
        root.as_std_path(),
        1000
    ));
    assert!(super::python::has_python_tests(root.as_std_path()));

    let env_files = [
        "env/m1.py",
        "env/m2.py",
        "env/m3.py",
        "env/m4.py",
        "env/m5.py",
        "env/m6.py",
        "env/m7.py",
        "env/m8.py",
        "env/m9.py",
        "env/m10.py",
    ];
    let (_tmp_env, env_root) = python_fixture(&env_files);
    assert!(super::python::has_python_tests_within(
        env_root.as_std_path(),
        5
    ));
    assert!(!super::python::has_python_tests_within(
        env_root.as_std_path(),
        1000
    ));
    assert!(!super::python::has_python_tests(env_root.as_std_path()));
}

#[cfg(unix)]
#[test]
fn python_full_gate_ignores_symlinks() {
    let (_tmp, root) = python_fixture(&["data.txt", "tests/keep.txt", "venv/tests/test_a.py"]);
    std::os::unix::fs::symlink("../data.txt", root.join("tests/test_link.py"))
        .expect("symlink file");
    std::os::unix::fs::symlink("venv/tests", root.join("linked")).expect("symlink dir");
    let plan = py_full_plan(
        &root,
        &crate::platform::repository::RepositoryProfile::default(),
        &Rules::default(),
        &crate::config::model::VerifyConfig::default(),
        &[],
    );
    assert_eq!(commands(&plan), PY_FULL_G2.to_vec(), "{plan:?}");
}

// ---- 0694: pin today's fast and full verify behaviour on Go-marked repositories ----

const GO_MOD_BODY: &str = "module fx\n\ngo 1.22\n";

/// A Go-marked repository: `go.mod`, every `extra` (path, body) entry, and every
/// listed file with the body `package x`.
fn go_fixture_plus(
    extra: &[(&str, &str)],
    files: &[&str],
) -> (tempfile::TempDir, camino::Utf8PathBuf) {
    let mut entries: Vec<(&str, &str)> = vec![("go.mod", GO_MOD_BODY)];
    entries.extend(extra.iter().copied());
    entries.extend(files.iter().map(|path| (*path, "package x\n")));
    foreign_fixture(&entries)
}

fn go_fixture(files: &[&str]) -> (tempfile::TempDir, camino::Utf8PathBuf) {
    go_fixture_plus(&[], files)
}

#[test]
fn go_fast_pin_other_ecosystems_with_go_files_plan_unchanged() {
    let rust = rust_profile();
    let (_tmp_with_a, root_with_a) = go_fixture_plus(
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"fx\"\nversion = \"0.1.0\"\n",
            ),
            ("src/lib.rs", "pub fn a() {}\n"),
        ],
        &["a/a.go", "a/a_test.go"],
    );
    let (_tmp_without_a, root_without_a) = foreign_fixture(&[
        (
            "Cargo.toml",
            "[package]\nname = \"fx\"\nversion = \"0.1.0\"\n",
        ),
        ("src/lib.rs", "pub fn a() {}\n"),
    ]);
    let packet = packet_with_paths(&["src/lib.rs"]);
    let with_plan = plan_at(&root_with_a, &packet, None, &rust);
    let without_plan = plan_at(&root_without_a, &packet, None, &rust);
    assert_eq!(with_plan, without_plan, "row a: {with_plan:?}");

    let node = node_profile();
    let (_tmp_b, root_b) = go_fixture_plus(
        &[("package.json", "{\"name\":\"fx\"}\n")],
        &["a/a.go", "a/a_test.go"],
    );
    let refused = deno_plan(&root_b, deno_changes(&["a/a.go"]), &node, false);
    assert!(refused.refused, "row b: {refused:?}");
    assert!(refused.steps.is_empty(), "row b: {refused:?}");
    assert_eq!(
        refused.fallback_reason.as_deref(),
        Some(NO_PLANNER_REFUSED),
        "row b"
    );
    let allowed = deno_plan(&root_b, deno_changes(&["a/a.go"]), &node, true);
    assert!(!allowed.refused, "row b: {allowed:?}");
    assert_eq!(
        allowed.fallback_reason.as_deref(),
        Some(NO_PLANNER_FULL),
        "row b"
    );

    let deno = deno_profile(&[], false);
    let (_tmp_c, root_c) = go_fixture_plus(&[("deno.json", "{}\n")], &["a/a.go", "a/a_test.go"]);
    let plan = deno_plan(&root_c, deno_changes(&["a/a.go"]), &deno, false);
    assert!(plan.refused, "row c: {plan:?}");
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_refusal(&with_remedy(
            "changed path(s) outside what fast scope covers on a Deno project: a/a.go"
        ))),
        "row c: {plan:?}"
    );

    let (_tmp_d, root_d) = go_fixture_plus(&[("package.json", "{\n")], &["a/a.go", "a/a_test.go"]);
    let detected = crate::platform::repository::detect_repository(root_d.as_std_path());
    assert!(
        detected.node.is_none() && !detected.evidence.is_empty(),
        "row d: {detected:?}"
    );
    let refused = deno_plan(&root_d, deno_changes(&["a/a.go"]), &detected, false);
    assert!(refused.refused, "row d: {refused:?}");
    assert_eq!(
        refused.fallback_reason.as_deref(),
        Some(NO_PLANNER_REFUSED),
        "row d"
    );
    let allowed = deno_plan(&root_d, deno_changes(&["a/a.go"]), &detected, true);
    assert!(!allowed.refused, "row d: {allowed:?}");
    assert_eq!(
        allowed.fallback_reason.as_deref(),
        Some(NO_PLANNER_FULL),
        "row d"
    );
}

#[test]
fn go_full_pin_other_ecosystems_with_go_files_plan_unchanged() {
    let check = |index: usize,
                 with_root: &camino::Utf8Path,
                 without_root: &camino::Utf8Path,
                 with_profile: &crate::platform::repository::RepositoryProfile,
                 without_profile: &crate::platform::repository::RepositoryProfile| {
        let rules = Rules::default();
        let config = crate::config::model::VerifyConfig::default();
        let with_plan = py_full_plan(with_root, with_profile, &rules, &config, &[]);
        let without_plan = py_full_plan(without_root, without_profile, &rules, &config, &[]);
        assert_eq!(with_plan, without_plan, "row {index}");
        for command in commands(&with_plan) {
            assert!(!command.starts_with("go "), "row {index}: {command}");
        }
    };

    let (_tmp_with_a, root_with_a) = go_fixture_plus(
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"fx\"\nversion = \"0.1.0\"\n",
            ),
            ("src/lib.rs", "pub fn a() {}\n"),
        ],
        &["a/a.go", "a/a_test.go"],
    );
    let (_tmp_without_a, root_without_a) = foreign_fixture(&[
        (
            "Cargo.toml",
            "[package]\nname = \"fx\"\nversion = \"0.1.0\"\n",
        ),
        ("src/lib.rs", "pub fn a() {}\n"),
    ]);
    let rust = rust_profile();
    check(0, &root_with_a, &root_without_a, &rust, &rust);

    let (_tmp_with_b, root_with_b) = go_fixture_plus(
        &[("package.json", "{\"name\":\"fx\"}\n")],
        &["a/a.go", "a/a_test.go"],
    );
    let (_tmp_without_b, root_without_b) =
        foreign_fixture(&[("package.json", "{\"name\":\"fx\"}\n")]);
    let node = node_profile();
    check(1, &root_with_b, &root_without_b, &node, &node);

    let (_tmp_with_c, root_with_c) =
        go_fixture_plus(&[("deno.json", "{}\n")], &["a/a.go", "a/a_test.go"]);
    let (_tmp_without_c, root_without_c) = foreign_fixture(&[("deno.json", "{}\n")]);
    let deno = deno_profile(&[], false);
    check(2, &root_with_c, &root_without_c, &deno, &deno);

    let (_tmp_with_d, root_with_d) =
        go_fixture_plus(&[("package.json", "{\n")], &["a/a.go", "a/a_test.go"]);
    let (_tmp_without_d, root_without_d) = foreign_fixture(&[("package.json", "{\n")]);
    let with_profile = crate::platform::repository::detect_repository(root_with_d.as_std_path());
    assert!(
        with_profile.node.is_none() && !with_profile.evidence.is_empty(),
        "row 3: {with_profile:?}"
    );
    let without_profile =
        crate::platform::repository::detect_repository(root_without_d.as_std_path());
    check(
        3,
        &root_with_d,
        &root_without_d,
        &with_profile,
        &without_profile,
    );
}

#[test]
fn go_pin_python_and_foreign_markers_keep_go_repo_unselected() {
    let markers = [
        "pyproject.toml",
        "setup.py",
        "setup.cfg",
        "requirements.txt",
        "pytest.ini",
        "tox.ini",
        "pom.xml",
        "build.gradle",
        "build.gradle.kts",
        "settings.gradle",
        "settings.gradle.kts",
        "build.sbt",
        "CMakeLists.txt",
        "Gemfile",
        "composer.json",
        "Package.swift",
        "mix.exs",
        "pubspec.yaml",
        "build.zig",
        "meson.build",
        "MODULE.bazel",
        "WORKSPACE",
        "WORKSPACE.bazel",
        "global.json",
        "Directory.Build.props",
    ];
    let rules = Rules::default();
    let config = crate::config::model::VerifyConfig::default();
    let profile = crate::platform::repository::RepositoryProfile::default();
    for (index, &marker) in markers.iter().enumerate() {
        let (_tmp, root) = go_fixture_plus(&[(marker, "x\n")], &["a/a.go", "a/a_test.go"]);
        let refused = deno_plan(&root, deno_changes(&["a/a.go"]), &profile, false);
        assert!(refused.refused, "row {index} {marker}: {refused:?}");
        assert!(
            refused.steps.is_empty(),
            "row {index} {marker}: {refused:?}"
        );
        assert_eq!(
            refused.fallback_reason.as_deref(),
            Some(NO_PLANNER_REFUSED),
            "row {index} {marker}"
        );
        let allowed = deno_plan(&root, deno_changes(&["a/a.go"]), &profile, true);
        assert!(!allowed.refused, "row {index} {marker}: {allowed:?}");
        assert_eq!(
            allowed.fallback_reason.as_deref(),
            Some(NO_PLANNER_FULL),
            "row {index} {marker}"
        );
        let full = py_full_plan(&root, &profile, &rules, &config, &[]);
        assert_eq!(
            commands(&full),
            PY_FULL_G2.to_vec(),
            "row {index} {marker}: {full:?}"
        );
    }
}

#[test]
fn go_pin_go_work_without_go_mod_and_no_go_mod_keep_no_planner_text() {
    let profile = crate::platform::repository::RepositoryProfile::default();
    let rules = Rules::default();
    let config = crate::config::model::VerifyConfig::default();
    let (_tmp_a, root_a) = foreign_fixture(&[
        ("go.work", "go 1.22\n"),
        ("a/a.go", "package x\n"),
        ("a/a_test.go", "package x\n"),
    ]);
    let (_tmp_b, root_b) =
        foreign_fixture(&[("a/a.go", "package x\n"), ("a/a_test.go", "package x\n")]);
    for (label, root) in [("a", &root_a), ("b", &root_b)] {
        let plan = deno_plan(root, deno_changes(&["a/a.go"]), &profile, false);
        assert!(plan.refused, "{label}: {plan:?}");
        assert!(plan.steps.is_empty(), "{label}: {plan:?}");
        assert_eq!(
            plan.fallback_reason.as_deref(),
            Some(NO_PLANNER_REFUSED),
            "{label}"
        );
        let full = py_full_plan(root, &profile, &rules, &config, &[]);
        assert_eq!(commands(&full), PY_FULL_G2.to_vec(), "{label}: {full:?}");
    }
}

#[test]
fn go_full_pin_explicit_rules_replace_auto_policy() {
    let (_tmp, root) = go_fixture(&["main.go"]);
    let rules = Rules {
        was_legacy_default: false,
        global: GlobalRules {
            mode: Mode::Analyze,
            required_verifications: vec!["git --version".to_string()],
        },
        overrides: Vec::new(),
        protected_paths: Vec::new(),
    };
    let plan = py_full_plan(
        &root,
        &crate::platform::repository::RepositoryProfile::default(),
        &rules,
        &crate::config::model::VerifyConfig::default(),
        &[],
    );
    assert_eq!(commands(&plan), vec!["git --version"], "{plan:?}");
    for command in commands(&plan) {
        assert!(!command.contains("go"), "{command}");
    }
}

#[test]
fn go_fast_pin_cheap_docs_zero_step_in_go_repo() {
    let (_tmp, root) = go_fixture(&[
        "a/a.go",
        "a/a_test.go",
        "README.md",
        "CHANGELOG.md",
        "LICENSE",
        "docs/guide.md",
        "docs/img/x.png",
    ]);
    let profile = crate::platform::repository::RepositoryProfile::default();
    for path in [
        "README.md",
        "CHANGELOG.md",
        "LICENSE",
        "docs/guide.md",
        "docs/img/x.png",
    ] {
        let plan = deno_plan(&root, deno_changes(&[path]), &profile, false);
        assert!(!plan.refused, "{path}: {plan:?}");
        assert!(plan.steps.is_empty(), "{path}: {plan:?}");
        assert!(plan.fallback_reason.is_none(), "{path}: {plan:?}");
    }
}

#[test]
fn go_fast_pin_embedded_read_refuses_before_planner() {
    let (_tmp, root) = foreign_fixture(&[
        ("go.mod", GO_MOD_BODY),
        (
            "embed.go",
            "package main\n//go:embed templates/message.txt\nvar b []byte\n",
        ),
        ("templates/message.txt", "hi\n"),
    ]);
    let profile = crate::platform::repository::RepositoryProfile::default();
    let trigger = "templates/message.txt: non-Rust embedded read (embed.go: go:embed)";
    let refused = deno_plan(
        &root,
        deno_changes(&["templates/message.txt"]),
        &profile,
        false,
    );
    assert!(refused.refused, "{refused:?}");
    assert!(refused.steps.is_empty(), "{refused:?}");
    assert_eq!(
        refused.fallback_reason,
        Some(pinned_refusal(trigger)),
        "{refused:?}"
    );
    let allowed = deno_plan(
        &root,
        deno_changes(&["templates/message.txt"]),
        &profile,
        true,
    );
    assert!(!allowed.refused, "{allowed:?}");
    assert_eq!(
        allowed.fallback_reason,
        Some(pinned_running_full(trigger)),
        "{allowed:?}"
    );
    assert_eq!(commands(&allowed), GO_FULL_G3.to_vec(), "{allowed:?}");
}

// ---- 0694: red probe for the Go fast planner ----

const GO_REMEDY: &str = "run `ledgerful verify --scope full` (plans `go test ./...` only if it finds a qualifying .go file in the root module) or set [[verify.steps]] in config";

fn go_refusal(trigger: &str) -> String {
    pinned_refusal(&format!("{trigger}; {GO_REMEDY}"))
}

fn go_running_full(trigger: &str) -> String {
    pinned_running_full(&format!("{trigger}; {GO_REMEDY}"))
}

fn go_no_test_trigger(list: &str) -> String {
    format!(
        "no Go test file found in package directory(ies) (a package needs a file named *_test.go): {list}"
    )
}

fn go_change(path: &str) -> ChangedFile {
    py_change(path, "Modified", None)
}

fn go_plan_with(
    files: &[&str],
    changes: Vec<ChangedFile>,
    config: &crate::config::model::VerifyConfig,
    allow_full_fallback: bool,
) -> VerificationPlan {
    let (_tmp, root) = go_fixture(files);
    deno_plan_with_config(
        &root,
        changes,
        &crate::platform::repository::RepositoryProfile::default(),
        config,
        allow_full_fallback,
    )
}

fn go_plan_files(files: &[&str], changes: Vec<ChangedFile>) -> VerificationPlan {
    go_plan_with(
        files,
        changes,
        &crate::config::model::VerifyConfig::default(),
        false,
    )
}

#[test]
fn go_fast_sibling_test_plans_one_go_test_step() {
    let profile = crate::platform::repository::RepositoryProfile::default();
    let expected = VerificationStep {
        command: "go test ./a".to_string(),
        timeout_secs: 400,
        description: "Scoped: go test on 1 package(s)".to_string(),
        shell: false,
        budget_source: Some("auto".to_string()),
    };

    let (_tmp, root) = go_fixture(&["a/a.go", "a/a_test.go"]);
    let plan = deno_plan(&root, vec![go_change("a/a.go")], &profile, false);
    assert_eq!(plan.steps, vec![expected.clone()], "(a): {plan:?}");
    assert_eq!(plan.source, Some(PlanSource::AutoPolicy), "(a): {plan:?}");
    assert_eq!(plan.fallback_reason, None, "(a): {plan:?}");
    assert!(!plan.refused, "(a): {plan:?}");

    for changes in [
        vec![go_change("a/a.go"), go_change("a/a_test.go")],
        vec![go_change("a/a_test.go")],
        vec![go_change("a/a_windows.go")],
        vec![go_change("a\\a.go")],
    ] {
        let plan = deno_plan(&root, changes, &profile, false);
        assert_eq!(plan.steps, vec![expected.clone()], "(b): {plan:?}");
    }

    let config = crate::config::model::VerifyConfig {
        suite_timeout_secs: Some(900),
        ..Default::default()
    };
    let plan = go_plan_with(
        &["a/a.go", "a/a_test.go"],
        vec![go_change("a/a.go")],
        &config,
        false,
    );
    assert_eq!(plan.steps, vec![expected.clone()], "(c): {plan:?}");

    let plan = go_plan_files(&["a/a.go", "a/a_test.go"], vec![go_change("a/a.go")]);
    assert_eq!(plan.steps, vec![expected], "(d): {plan:?}");
    assert_eq!(plan.steps.len(), 1, "(d): {plan:?}");
    let prepared = crate::verify::runner::prepare_rule_step(
        &plan.steps[0],
        false,
        &crate::platform::process_policy::ProcessPolicy::default(),
    )
    .expect("go test prepares Direct");
    assert_eq!(
        prepared.execution_mode,
        crate::verify::runner::ExecutionMode::Direct,
        "{prepared:?}"
    );
    assert_eq!(prepared.executable, "go", "{prepared:?}");
    assert_eq!(
        prepared.args,
        vec!["test".to_string(), "./a".to_string()],
        "{prepared:?}"
    );
}

#[test]
fn go_fast_packages_sorted_deduped_root_first() {
    let plan = go_plan_files(
        &[
            "b/b.go",
            "b/b_test.go",
            "a/a.go",
            "a/a_test.go",
            "main.go",
            "main_test.go",
            "a/sub/s.go",
            "a/sub/s_test.go",
        ],
        vec![
            go_change("b/b.go"),
            go_change("a/a.go"),
            go_change("a/a_test.go"),
            go_change("a/a.go"),
            go_change("main.go"),
            go_change("a/sub/s.go"),
        ],
    );
    assert_eq!(
        plan.steps,
        vec![VerificationStep {
            command: "go test . ./a ./a/sub ./b".to_string(),
            timeout_secs: 400,
            description: "Scoped: go test on 4 package(s)".to_string(),
            shell: false,
            budget_source: Some("auto".to_string()),
        }],
        "{plan:?}"
    );
}

#[test]
fn go_fast_deleted_and_renamed_files_select_directories() {
    let profile = crate::platform::repository::RepositoryProfile::default();

    let (_tmp_a, root_a) = go_fixture(&["a/a.go", "a/a_test.go"]);
    let plan = deno_plan(
        &root_a,
        vec![py_change("a/old.go", "Deleted", None)],
        &profile,
        false,
    );
    assert_eq!(commands(&plan), vec!["go test ./a"], "(a): {plan:?}");

    let (_tmp_b, root_b) = go_fixture(&["a/a_test.go", "b/b.go", "b/b_test.go"]);
    let plan = deno_plan(
        &root_b,
        vec![py_change("b/x.go", "Renamed", Some("a/x.go"))],
        &profile,
        false,
    );
    assert_eq!(commands(&plan), vec!["go test ./a ./b"], "(b): {plan:?}");

    let (_tmp_c, root_c) = go_fixture(&["a/a.go", "a/a_test.go"]);
    let plan = deno_plan(
        &root_c,
        vec![py_change("c/c.go", "Deleted", None)],
        &profile,
        false,
    );
    assert_eq!(
        plan.fallback_reason,
        Some(go_refusal(
            "changed Go package directory(ies) not found or not readable on disk: ./c"
        )),
        "(c): {plan:?}"
    );
    assert!(plan.refused, "(c): {plan:?}");
    assert!(plan.steps.is_empty(), "(c): {plan:?}");

    let (_tmp_d, root_d) = go_fixture(&["b/b.go", "b/b_test.go"]);
    let plan = deno_plan(
        &root_d,
        vec![py_change("b/x.go", "Renamed", Some("a/x.go"))],
        &profile,
        false,
    );
    assert_eq!(
        plan.fallback_reason,
        Some(go_refusal(
            "changed Go package directory(ies) not found or not readable on disk: ./a"
        )),
        "(d): {plan:?}"
    );
    assert!(plan.refused, "(d): {plan:?}");
    assert!(plan.steps.is_empty(), "(d): {plan:?}");

    let (_tmp_e, root_e) = go_fixture(&["a/a_test.go"]);
    let plan = deno_plan(
        &root_e,
        vec![py_change("docs/x.md", "Renamed", Some("a/x.go"))],
        &profile,
        false,
    );
    assert_eq!(commands(&plan), vec!["go test ./a"], "(e): {plan:?}");

    let (_tmp_f, root_f) = go_fixture(&["a/a.go"]);
    let plan = deno_plan(
        &root_f,
        vec![py_change("a/a_test.go", "Deleted", None)],
        &profile,
        false,
    );
    assert_eq!(
        plan.fallback_reason,
        Some(go_refusal(&go_no_test_trigger("./a"))),
        "(f): {plan:?}"
    );
    assert!(plan.refused, "(f): {plan:?}");
    assert!(plan.steps.is_empty(), "(f): {plan:?}");
}

#[test]
fn go_fast_package_without_test_file_refuses() {
    let files = [
        "a/a.go",
        "a/a_test.go",
        "b/b.go",
        "d/d.go",
        "d/_x_test.go",
        "d/.y_test.go",
        "d/d_test.go.txt",
        "d/D_TEST.GO",
    ];
    let plan = go_plan_files(&files, vec![go_change("b/b.go")]);
    assert_eq!(
        plan.fallback_reason,
        Some(go_refusal(&go_no_test_trigger("./b"))),
        "(a): {plan:?}"
    );
    assert!(plan.refused, "(a): {plan:?}");
    assert!(plan.steps.is_empty(), "(a): {plan:?}");

    let plan = go_plan_files(&files, vec![go_change("a/a.go"), go_change("b/b.go")]);
    assert_eq!(
        plan.fallback_reason,
        Some(go_refusal(&go_no_test_trigger("./b"))),
        "(b): {plan:?}"
    );
    assert!(plan.refused, "(b): {plan:?}");
    assert!(plan.steps.is_empty(), "(b): {plan:?}");

    let plan = go_plan_files(&files, vec![go_change("d/d.go")]);
    assert_eq!(
        plan.fallback_reason,
        Some(go_refusal(&go_no_test_trigger("./d"))),
        "(c): {plan:?}"
    );
    assert!(plan.refused, "(c): {plan:?}");
    assert!(plan.steps.is_empty(), "(c): {plan:?}");

    let plan = go_plan_files(&["main.go"], vec![go_change("main.go")]);
    assert_eq!(
        plan.fallback_reason,
        Some(go_refusal(&go_no_test_trigger("."))),
        "(d): {plan:?}"
    );
    assert!(plan.refused, "(d): {plan:?}");
    assert!(plan.steps.is_empty(), "(d): {plan:?}");
}

#[test]
fn go_fast_refusal_classes_table() {
    let profile = crate::platform::repository::RepositoryProfile::default();
    let (_tmp, root) = go_fixture(&[
        "a/a.go",
        "a/a_test.go",
        "go.sum",
        "Makefile",
        ".gitignore",
        "a/testdata/x.json",
        "a/testdata/y/y.go",
        "_x/x.go",
        ".hid/h.go",
        "a/_ign.go",
        "vendor/modules.txt",
        "vendor/v/v.go",
        "sub/go.mod",
        "cmd/README.md",
        "a/data.txt",
        "docs/Makefile",
    ]);

    for path in [
        "go.mod",
        "go.sum",
        "go.work",
        "go.work.sum",
        "sub/go.mod",
        "vendor/modules.txt",
        "vendor/v/v.go",
    ] {
        let plan = deno_plan(&root, vec![go_change(path)], &profile, false);
        assert_eq!(
            plan.fallback_reason,
            Some(go_refusal(&format!(
                "changed Go module or vendor file(s) that can affect many packages, which fast scope cannot select: {path}"
            ))),
            "{path}: {plan:?}"
        );
        assert!(plan.refused, "{path}: {plan:?}");
        assert!(plan.steps.is_empty(), "{path}: {plan:?}");
    }

    for path in [
        "Makefile",
        ".gitignore",
        "a/testdata/x.json",
        "a/testdata/y/y.go",
        "_x/x.go",
        ".hid/h.go",
        "a/_ign.go",
        "cmd/README.md",
        "a/data.txt",
        "docs/Makefile",
        "A.GO",
        "scripts/bump-manifests.sh",
        "packaging/x.yaml",
    ] {
        let plan = deno_plan(&root, vec![go_change(path)], &profile, false);
        assert_eq!(
            plan.fallback_reason,
            Some(go_refusal(&format!(
                "changed path(s) outside what fast scope covers on a Go project: {path}"
            ))),
            "{path}: {plan:?}"
        );
        assert!(plan.refused, "{path}: {plan:?}");
        assert!(plan.steps.is_empty(), "{path}: {plan:?}");
    }

    let plan = deno_plan(
        &root,
        vec![go_change("go.mod"), go_change("Makefile")],
        &profile,
        false,
    );
    assert_eq!(
        plan.fallback_reason,
        Some(go_refusal(
            "changed path(s) outside what fast scope covers on a Go project: Makefile"
        )),
        "precedence: {plan:?}"
    );
    assert!(plan.refused, "precedence: {plan:?}");
    assert!(plan.steps.is_empty(), "precedence: {plan:?}");

    let plan = deno_plan(
        &root,
        vec![
            go_change("a/data.txt"),
            go_change("b.txt"),
            go_change("c.txt"),
            go_change("d.txt"),
            go_change("e.txt"),
            go_change("f.txt"),
            go_change("g.txt"),
        ],
        &profile,
        false,
    );
    assert_eq!(
        plan.fallback_reason,
        Some(go_refusal(
            "changed path(s) outside what fast scope covers on a Go project: a/data.txt, b.txt, c.txt, d.txt, e.txt, and 2 more"
        )),
        "list: {plan:?}"
    );
    assert!(plan.refused, "list: {plan:?}");
    assert!(plan.steps.is_empty(), "list: {plan:?}");

    let plan = deno_plan(
        &root,
        vec![py_change("a/a.go", "Renamed", Some("Makefile"))],
        &profile,
        false,
    );
    assert_eq!(
        plan.fallback_reason,
        Some(go_refusal(
            "changed path(s) outside what fast scope covers on a Go project: Makefile"
        )),
        "rename: {plan:?}"
    );
    assert!(plan.refused, "rename: {plan:?}");
    assert!(plan.steps.is_empty(), "rename: {plan:?}");
}

#[test]
fn go_fast_special_path_characters_refused_table() {
    let profile = crate::platform::repository::RepositoryProfile::default();
    let (_tmp, root) = go_fixture(&[]);
    for dir in [
        "x...y", "a/b...c", "a/a..b", "-d", "a/-d", "sp ace", "a'b", "a$b", "a;b", "a[1]", "a{b}",
        "a*b", "a%b", "a#b", "a+b", "a,b", "a=b", "a@b", "a!b", "a~b", "é",
    ] {
        let change = format!("{dir}/x.go");
        let plan = deno_plan(&root, vec![go_change(&change)], &profile, false);
        assert_eq!(
            plan.fallback_reason,
            Some(go_refusal(&format!(
                "changed Go package path(s) contain characters that the go command or the command line may treat specially: {dir}/x.go"
            ))),
            "{change}: {plan:?}"
        );
        assert!(plan.refused, "{change}: {plan:?}");
        assert!(plan.steps.is_empty(), "{change}: {plan:?}");
    }

    let plan = deno_plan(&root, vec![go_change("a/\u{1}x.go")], &profile, false);
    assert_eq!(
        plan.fallback_reason,
        Some(go_refusal(
            "changed path(s) contain control characters: a/\\u{1}x.go"
        )),
        "control: {plan:?}"
    );
    assert!(plan.refused, "control: {plan:?}");
    assert!(plan.steps.is_empty(), "control: {plan:?}");

    let (_tmp_ok, root_ok) = go_fixture(&[
        "a.b/m_test.go",
        "a_b/m_test.go",
        "a-b/m_test.go",
        "A1/m_test.go",
        "m_test.go",
    ]);
    for (path, expected) in [
        ("a.b/x.go", "go test ./a.b"),
        ("a_b/x.go", "go test ./a_b"),
        ("a-b/x.go", "go test ./a-b"),
        ("A1/x.go", "go test ./A1"),
        ("we ird.go", "go test ."),
    ] {
        let plan = deno_plan(&root_ok, vec![go_change(path)], &profile, false);
        assert_eq!(commands(&plan), vec![expected], "{path}: {plan:?}");
    }
}

#[test]
fn go_fast_nested_module_paths_refused() {
    let profile = crate::platform::repository::RepositoryProfile::default();
    let files = [
        "a/a.go",
        "a/a_test.go",
        "tools/go.mod",
        "tools/x.go",
        "tools/x_test.go",
        "tools/t/t.go",
        "tools/t/t_test.go",
    ];

    let (_tmp, root) = go_fixture(&files);
    let plan = deno_plan(&root, vec![go_change("tools/t/t.go")], &profile, false);
    assert_eq!(
        plan.fallback_reason,
        Some(go_refusal(
            "changed Go file(s) in a nested module, which fast scope does not plan (it plans only the root module): tools/t/t.go"
        )),
        "(a): {plan:?}"
    );
    assert!(plan.refused, "(a): {plan:?}");
    assert!(plan.steps.is_empty(), "(a): {plan:?}");

    let plan = deno_plan(&root, vec![go_change("tools/x.go")], &profile, false);
    assert_eq!(
        plan.fallback_reason,
        Some(go_refusal(
            "changed Go file(s) in a nested module, which fast scope does not plan (it plans only the root module): tools/x.go"
        )),
        "(b): {plan:?}"
    );
    assert!(plan.refused, "(b): {plan:?}");
    assert!(plan.steps.is_empty(), "(b): {plan:?}");

    let plan = deno_plan(
        &root,
        vec![go_change("a/a.go"), go_change("tools/t/t.go")],
        &profile,
        false,
    );
    assert_eq!(
        plan.fallback_reason,
        Some(go_refusal(
            "changed Go file(s) in a nested module, which fast scope does not plan (it plans only the root module): tools/t/t.go"
        )),
        "(c): {plan:?}"
    );
    assert!(plan.refused, "(c): {plan:?}");
    assert!(plan.steps.is_empty(), "(c): {plan:?}");

    let plan = deno_plan(&root, vec![go_change("tools/go.mod")], &profile, false);
    assert_eq!(
        plan.fallback_reason,
        Some(go_refusal(
            "changed Go module or vendor file(s) that can affect many packages, which fast scope cannot select: tools/go.mod"
        )),
        "(d): {plan:?}"
    );
    assert!(plan.refused, "(d): {plan:?}");
    assert!(plan.steps.is_empty(), "(d): {plan:?}");

    let (_tmp_work, root_work) = go_fixture_plus(&[("go.work", "go 1.22\n")], &files);
    let plan = deno_plan(&root_work, vec![go_change("tools/t/t.go")], &profile, false);
    assert_eq!(
        plan.fallback_reason,
        Some(go_refusal(
            "changed Go file(s) in a nested module, which fast scope does not plan (it plans only the root module): tools/t/t.go"
        )),
        "(e): {plan:?}"
    );
    assert!(plan.refused, "(e): {plan:?}");
    assert!(plan.steps.is_empty(), "(e): {plan:?}");
}

#[test]
fn go_fast_documents_and_lone_config_table() {
    let profile = crate::platform::repository::RepositoryProfile::default();
    let (_tmp, root) = go_fixture(&["a/a.go", "a/a_test.go"]);

    for path in [
        "CONTRIBUTING.md",
        "NOTICE",
        "LICENSE.txt",
        "README.rst",
        "docs/guide.md",
        "docs/img/x.png",
    ] {
        let plan = deno_plan(&root, vec![go_change(path)], &profile, false);
        assert!(!plan.refused, "{path}: {plan:?}");
        assert!(plan.steps.is_empty(), "{path}: {plan:?}");
        assert_eq!(plan.fallback_reason, None, "{path}: {plan:?}");
    }

    let plan = deno_plan(
        &root,
        vec![py_change("docs/new.md", "Renamed", Some("docs/old.md"))],
        &profile,
        false,
    );
    assert!(!plan.refused, "rename: {plan:?}");
    assert!(plan.steps.is_empty(), "rename: {plan:?}");
    assert_eq!(plan.fallback_reason, None, "rename: {plan:?}");

    for path in [
        ".gitignore",
        "docs/Makefile",
        "docs/notes.txt",
        "notes.rst",
        "cmd/README.md",
    ] {
        let plan = deno_plan(&root, vec![go_change(path)], &profile, false);
        assert_eq!(
            plan.fallback_reason,
            Some(go_refusal(&format!(
                "changed path(s) outside what fast scope covers on a Go project: {path}"
            ))),
            "{path}: {plan:?}"
        );
        assert!(plan.refused, "{path}: {plan:?}");
        assert!(plan.steps.is_empty(), "{path}: {plan:?}");
    }

    let plan = deno_plan(
        &root,
        vec![go_change("README.md"), go_change("a/a.go")],
        &profile,
        false,
    );
    assert_eq!(commands(&plan), vec!["go test ./a"], "mixed: {plan:?}");
}

#[test]
fn go_fast_argument_cap_boundary() {
    let profile = crate::platform::repository::RepositoryProfile::default();
    let pad = "x".repeat(97);
    for count in [58usize, 59usize] {
        let names: Vec<String> = (0..count)
            .map(|index| format!("p{index:02}{pad}"))
            .collect();
        let mut owned: Vec<(String, String)> =
            vec![("go.mod".to_string(), GO_MOD_BODY.to_string())];
        for name in &names {
            owned.push((format!("{name}/m.go"), "package x\n".to_string()));
            owned.push((format!("{name}/m_test.go"), "package x\n".to_string()));
        }
        let entries: Vec<(&str, &str)> = owned
            .iter()
            .map(|(path, body)| (path.as_str(), body.as_str()))
            .collect();
        let (_tmp, root) = foreign_fixture(&entries);
        let changes: Vec<ChangedFile> = names
            .iter()
            .map(|name| {
                let path = format!("{name}/m.go");
                go_change(&path)
            })
            .collect();
        let plan = deno_plan(&root, changes, &profile, false);
        if count == 58 {
            let args: Vec<String> = names.iter().map(|name| format!("./{name}")).collect();
            let joined = args.join(" ");
            assert_eq!(
                plan.steps,
                vec![VerificationStep {
                    command: format!("go test {joined}"),
                    timeout_secs: 400,
                    description: "Scoped: go test on 58 package(s)".to_string(),
                    shell: false,
                    budget_source: Some("auto".to_string()),
                }],
                "{plan:?}"
            );
        } else {
            assert_eq!(
                plan.fallback_reason,
                Some(go_refusal(
                    "too many changed packages to pass on one command line (59 packages, 6076 bytes of arguments, limit 6000)"
                )),
                "{plan:?}"
            );
            assert!(plan.refused, "{plan:?}");
            assert!(plan.steps.is_empty(), "{plan:?}");
        }
    }
}

#[cfg(unix)]
#[test]
fn go_fast_symlinked_test_file_and_directory_not_trusted() {
    use std::os::unix::fs::PermissionsExt;
    let (_tmp, root) = go_fixture(&[
        "a/a.go",
        "tgt/t_test.go",
        "real/r.go",
        "real/r_test.go",
        "locked/x.go",
        "locked/x_test.go",
    ]);
    let base = root.as_std_path();
    std::os::unix::fs::symlink("../tgt/t_test.go", base.join("a/a_test.go")).expect("symlink file");
    std::os::unix::fs::symlink("real", base.join("linked")).expect("symlink dir");
    let profile = crate::platform::repository::RepositoryProfile::default();

    let plan = deno_plan(&root, vec![go_change("a/a.go")], &profile, false);
    assert_eq!(
        plan.fallback_reason,
        Some(go_refusal(&go_no_test_trigger("./a"))),
        "a: {plan:?}"
    );
    let plan = deno_plan(&root, vec![go_change("linked/r.go")], &profile, false);
    assert_eq!(
        plan.fallback_reason,
        Some(go_refusal(
            "changed Go package directory(ies) not found or not readable on disk: ./linked"
        )),
        "b: {plan:?}"
    );
    let plan = deno_plan(&root, vec![go_change("real/r.go")], &profile, false);
    assert_eq!(commands(&plan), vec!["go test ./real"], "c: {plan:?}");

    let locked = base.join("locked");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).expect("chmod 000");
    let still_readable = std::fs::read_dir(&locked).is_ok();
    let plan = deno_plan(&root, vec![go_change("locked/x.go")], &profile, false);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755))
        .expect("restore mode");
    if !still_readable {
        assert_eq!(
            plan.fallback_reason,
            Some(go_refusal(
                "changed Go package directory(ies) not found or not readable on disk: ./locked"
            )),
            "d: {plan:?}"
        );
    }
}

#[test]
fn go_fast_ecosystem_selector_go_table() {
    let go = Some(super::ecosystem::FastEcosystem::Go);
    let cargo = Some(super::ecosystem::FastEcosystem::Cargo);
    let deno = Some(super::ecosystem::FastEcosystem::Deno);
    let python = Some(super::ecosystem::FastEcosystem::Python);
    let absent = super::embedded::RustCrates::Absent;
    let default_profile = crate::platform::repository::RepositoryProfile::default();

    for body in ["module fx\n", ""] {
        let (_tmp, root) = foreign_fixture(&[("go.mod", body)]);
        assert_eq!(
            super::ecosystem::FastEcosystem::for_repository(
                &default_profile,
                absent,
                root.as_std_path()
            ),
            go,
            "go.mod body {body:?}"
        );
        assert_eq!(
            super::ecosystem::FastEcosystem::for_mapped_source(&default_profile, absent),
            None,
            "for_mapped_source go.mod body {body:?}"
        );
    }

    let (_tmp, root) = foreign_fixture(&[("go.mod", "module fx\n"), ("go.work", "go 1.22\n")]);
    assert_eq!(
        super::ecosystem::FastEcosystem::for_repository(
            &default_profile,
            absent,
            root.as_std_path()
        ),
        go,
        "go.mod and go.work"
    );
    assert_eq!(
        super::ecosystem::FastEcosystem::for_mapped_source(&default_profile, absent),
        None,
        "for_mapped_source go.mod and go.work"
    );

    let (_tmp, root) = foreign_fixture(&[
        ("go.mod", "module fx\n"),
        ("go.sum", ""),
        ("Makefile", "all:\n"),
        ("main.go", "package main\n"),
    ]);
    assert_eq!(
        super::ecosystem::FastEcosystem::for_repository(
            &default_profile,
            absent,
            root.as_std_path()
        ),
        go,
        "go.mod with go.sum, Makefile and main.go"
    );
    assert_eq!(
        super::ecosystem::FastEcosystem::for_mapped_source(&default_profile, absent),
        None,
        "for_mapped_source go.mod with go.sum, Makefile and main.go"
    );

    let (_tmp, root) = foreign_fixture(&[("main.go", "package main\n")]);
    assert_eq!(
        super::ecosystem::FastEcosystem::for_repository(
            &default_profile,
            absent,
            root.as_std_path()
        ),
        None,
        "main.go only"
    );
    assert_eq!(
        super::ecosystem::FastEcosystem::for_mapped_source(&default_profile, absent),
        None,
        "for_mapped_source main.go only"
    );

    let (_tmp, root) = foreign_fixture(&[("go.work", "go 1.22\n")]);
    assert_eq!(
        super::ecosystem::FastEcosystem::for_repository(
            &default_profile,
            absent,
            root.as_std_path()
        ),
        None,
        "go.work only"
    );
    assert_eq!(
        super::ecosystem::FastEcosystem::for_mapped_source(&default_profile, absent),
        None,
        "for_mapped_source go.work only"
    );

    let (_tmp, root) = foreign_fixture(&[]);
    fs::create_dir_all(root.as_std_path().join("go.mod")).expect("mkdir go.mod");
    assert_eq!(
        super::ecosystem::FastEcosystem::for_repository(
            &default_profile,
            absent,
            root.as_std_path()
        ),
        None,
        "go.mod directory"
    );
    assert_eq!(
        super::ecosystem::FastEcosystem::for_mapped_source(&default_profile, absent),
        None,
        "for_mapped_source go.mod directory"
    );

    let (_tmp, root) = foreign_fixture(&[("go.mod", "module fx\n")]);
    assert_eq!(
        super::ecosystem::FastEcosystem::for_repository(
            &rust_profile(),
            absent,
            root.as_std_path()
        ),
        cargo,
        "rust profile"
    );
    assert_eq!(
        super::ecosystem::FastEcosystem::for_repository(
            &default_profile,
            super::embedded::RustCrates::Present,
            root.as_std_path()
        ),
        cargo,
        "RustCrates::Present"
    );
    assert_eq!(
        super::ecosystem::FastEcosystem::for_repository(
            &deno_profile(&[], false),
            absent,
            root.as_std_path()
        ),
        deno,
        "deno profile"
    );
    assert_eq!(
        super::ecosystem::FastEcosystem::for_repository(
            &node_profile(),
            absent,
            root.as_std_path()
        ),
        None,
        "node profile"
    );
    assert_eq!(
        super::ecosystem::FastEcosystem::for_mapped_source(&node_profile(), absent),
        None,
        "for_mapped_source node profile"
    );

    let (_tmp, root) = foreign_fixture(&[("go.mod", "module fx\n"), ("package.json", "{")]);
    let broken_node = crate::platform::repository::detect_repository(root.as_std_path());
    assert!(broken_node.node.is_none(), "{:?}", broken_node.node);
    assert!(
        broken_node
            .evidence
            .contains(&crate::platform::repository::DetectionEvidence::FoundPackageJson),
        "{:?}",
        broken_node.evidence
    );
    assert_eq!(
        super::ecosystem::FastEcosystem::for_repository(&broken_node, absent, root.as_std_path()),
        None,
        "broken package.json"
    );
    assert_eq!(
        super::ecosystem::FastEcosystem::for_mapped_source(&broken_node, absent),
        None,
        "for_mapped_source broken package.json"
    );

    let (_tmp, root) = foreign_fixture(&[("go.mod", "module fx\n"), ("deno.jsonc", "{")]);
    let broken_deno = crate::platform::repository::detect_repository(root.as_std_path());
    assert!(broken_deno.deno.is_none(), "{:?}", broken_deno.deno);
    assert!(
        broken_deno
            .evidence
            .contains(&crate::platform::repository::DetectionEvidence::FoundDenoJsonc),
        "{:?}",
        broken_deno.evidence
    );
    assert_eq!(
        super::ecosystem::FastEcosystem::for_repository(&broken_deno, absent, root.as_std_path()),
        None,
        "broken deno.jsonc"
    );
    assert_eq!(
        super::ecosystem::FastEcosystem::for_mapped_source(&broken_deno, absent),
        None,
        "for_mapped_source broken deno.jsonc"
    );

    for marker in [
        "pyproject.toml",
        "setup.py",
        "setup.cfg",
        "requirements.txt",
        "pytest.ini",
        "tox.ini",
        "pom.xml",
        "build.gradle",
        "build.gradle.kts",
        "settings.gradle",
        "settings.gradle.kts",
        "build.sbt",
        "CMakeLists.txt",
        "Gemfile",
        "composer.json",
        "Package.swift",
        "mix.exs",
        "pubspec.yaml",
        "build.zig",
        "meson.build",
        "MODULE.bazel",
        "WORKSPACE",
        "WORKSPACE.bazel",
        "global.json",
        "Directory.Build.props",
    ] {
        let (_tmp, root) = foreign_fixture(&[("go.mod", "module fx\n"), (marker, "x\n")]);
        assert_eq!(
            super::ecosystem::FastEcosystem::for_repository(
                &default_profile,
                absent,
                root.as_std_path()
            ),
            None,
            "blocking marker {marker}"
        );
        assert_eq!(
            super::ecosystem::FastEcosystem::for_mapped_source(&default_profile, absent),
            None,
            "for_mapped_source blocking marker {marker}"
        );
    }

    let (_tmp, root) = foreign_fixture(&[("requirements.txt", "pytest\n")]);
    assert_eq!(
        super::ecosystem::FastEcosystem::for_repository(
            &default_profile,
            absent,
            root.as_std_path()
        ),
        python,
        "control requirements.txt"
    );
    assert_eq!(
        super::ecosystem::FastEcosystem::for_mapped_source(&default_profile, absent),
        None,
        "for_mapped_source control requirements.txt"
    );

    #[cfg(unix)]
    go_selector_symlink_rows();
}

#[cfg(unix)]
fn go_selector_symlink_rows() {
    let absent = super::embedded::RustCrates::Absent;
    let default_profile = crate::platform::repository::RepositoryProfile::default();

    let (_tmp, root) = foreign_fixture(&[("real/go.mod", "module fx\n")]);
    std::os::unix::fs::symlink("real/go.mod", root.as_std_path().join("go.mod"))
        .expect("symlink go.mod");
    assert_eq!(
        super::ecosystem::FastEcosystem::for_repository(
            &default_profile,
            absent,
            root.as_std_path()
        ),
        None,
        "symlinked go.mod"
    );
    assert_eq!(
        super::ecosystem::FastEcosystem::for_mapped_source(&default_profile, absent),
        None,
        "for_mapped_source symlinked go.mod"
    );

    let (_tmp, root) = foreign_fixture(&[
        ("go.mod", "module fx\n"),
        ("real/requirements.txt", "pytest\n"),
    ]);
    std::os::unix::fs::symlink(
        "real/requirements.txt",
        root.as_std_path().join("requirements.txt"),
    )
    .expect("symlink requirements.txt");
    assert_eq!(
        super::ecosystem::FastEcosystem::for_repository(
            &default_profile,
            absent,
            root.as_std_path()
        ),
        None,
        "go.mod with symlinked requirements.txt"
    );
    assert_eq!(
        super::ecosystem::FastEcosystem::for_mapped_source(&default_profile, absent),
        None,
        "for_mapped_source go.mod with symlinked requirements.txt"
    );

    for name in ["Cargo.toml", "package.json", "deno.json", "deno.jsonc"] {
        let (_tmp, root) = foreign_fixture(&[("go.mod", "module fx\n")]);
        std::os::unix::fs::symlink("missing-manifest", root.as_std_path().join(name))
            .expect("symlink dangling manifest");
        assert_eq!(
            super::ecosystem::FastEcosystem::for_repository(
                &default_profile,
                absent,
                root.as_std_path()
            ),
            None,
            "dangling symlink {name}"
        );
        assert_eq!(
            super::ecosystem::FastEcosystem::for_mapped_source(&default_profile, absent),
            None,
            "for_mapped_source dangling symlink {name}"
        );
    }
}

#[test]
fn go_fast_planner_fails_closed_without_go_mod_or_packages() {
    let (_tmp, root) =
        foreign_fixture(&[("a/a.go", "package x\n"), ("a/a_test.go", "package x\n")]);
    let packet = packet_with_paths(&["a/a.go"]);
    assert_eq!(
        super::go::plan_fast_steps(&packet, root.as_std_path()),
        Err(super::ecosystem::NO_PLANNER_TRIGGER.to_string())
    );
    let (_tmp, root) = go_fixture(&["a/a.go", "a/a_test.go"]);
    assert_eq!(
        super::go::plan_fast_steps(&ImpactPacket::default(), root.as_std_path()),
        Err(format!(
            "no Go package selected from the changed paths; {GO_REMEDY}"
        ))
    );
}

// ---- 0695: pin today's full-scope behaviour on Go-marked repositories ----

#[test]
fn go_full_pin_module_without_visible_go_files_two_git_checks() {
    let profile = crate::platform::repository::RepositoryProfile::default();
    let rules = Rules::default();
    let config = crate::config::model::VerifyConfig::default();
    let check = |label: &str, extra: &[(&str, &str)], files: &[&str]| {
        let (_tmp, root) = go_fixture_plus(extra, files);
        let plan = py_full_plan(&root, &profile, &rules, &config, &[]);
        assert_eq!(commands(&plan), PY_FULL_G2.to_vec(), "{label}: {plan:?}");
    };

    let rows: [&[&str]; 16] = [
        &[],
        &["README.md", "docs/guide.md"],
        &["a/x.gox"],
        &["README.go.md"],
        &["go.sum"],
        &[".x.go"],
        &["_x.go"],
        &["Main.GO"],
        &["testdata/x.go"],
        &["a/testdata/x.go"],
        &["_x/x.go"],
        &[".hid/x.go"],
        &["a/_y/x.go"],
        &["a/.z/x.go"],
        &["vendor/v/v.go"],
        &["a/vendor/v.go"],
    ];
    for (index, files) in rows.iter().enumerate() {
        check(&format!("row {index} {files:?}"), &[], files);
    }

    let nested_body = "module fx/tools\n\ngo 1.22\n";
    check(
        "nested module tools",
        &[("tools/go.mod", nested_body)],
        &["tools/t.go", "tools/t_test.go"],
    );
    check(
        "nested module a/b",
        &[("a/b/go.mod", nested_body)],
        &["a/b/c/x.go"],
    );
}

#[test]
fn go_full_pin_go_files_the_search_prunes_two_git_checks() {
    let profile = crate::platform::repository::RepositoryProfile::default();
    let rules = Rules::default();
    let config = crate::config::model::VerifyConfig::default();
    let rows: [&[&str]; 6] = [
        &["node_modules/n/n.go"],
        &["venv/w/w.go"],
        &[".venv/w/w.go"],
        &["a/node_modules/n/n.go"],
        &["third_party/t/t.go"],
        &["deps_src/d/d.go"],
    ];
    for (index, files) in rows.iter().enumerate() {
        let (_tmp, root) = go_fixture(files);
        let plan = py_full_plan(&root, &profile, &rules, &config, &[]);
        assert_eq!(
            commands(&plan),
            PY_FULL_G2.to_vec(),
            "row {index} {files:?}: {plan:?}"
        );
    }

    let (_tmp, root) = go_fixture_plus(
        &[(
            "a/Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\n",
        )],
        &["a/target/g/g.go"],
    );
    let plan = py_full_plan(&root, &profile, &rules, &config, &[]);
    assert_eq!(
        commands(&plan),
        PY_FULL_G2.to_vec(),
        "target beside a nested Cargo.toml: {plan:?}"
    );
}

// ---- 0695: red probe for the Go full-scope step ----

const GO_FULL_G3: &[&str] = &[
    "git diff --cached --check",
    "git diff --check",
    "go test ./...",
];

#[test]
fn go_full_module_with_go_files_plans_go_test_last() {
    let (_tmp, root) = go_fixture(&["main.go"]);
    let profile = crate::platform::repository::RepositoryProfile::default();
    let rules = Rules::default();
    let config = crate::config::model::VerifyConfig::default();

    let plan = py_full_plan(&root, &profile, &rules, &config, &["main.go"]);
    assert_eq!(commands(&plan), GO_FULL_G3.to_vec(), "(a): {plan:?}");
    assert_eq!(plan.steps.len(), 3, "(a): {plan:?}");
    assert_eq!(
        plan.steps[2],
        VerificationStep {
            command: "go test ./...".to_string(),
            timeout_secs: 400,
            description: "Test (go)".to_string(),
            shell: false,
            budget_source: Some("auto".to_string()),
        },
        "(a): {plan:?}"
    );
    assert_eq!(plan.source, Some(PlanSource::AutoPolicy), "(a): {plan:?}");
    assert_eq!(plan.fallback_reason, None, "(a): {plan:?}");
    assert!(!plan.refused, "(a): {plan:?}");

    let suite_config = crate::config::model::VerifyConfig {
        suite_timeout_secs: Some(900),
        ..Default::default()
    };
    let plan = py_full_plan(&root, &profile, &rules, &suite_config, &["main.go"]);
    assert_eq!(commands(&plan), GO_FULL_G3.to_vec(), "(b): {plan:?}");
    assert_eq!(plan.steps[2].timeout_secs, 400, "(b): {plan:?}");

    let plan = py_full_plan(&root, &profile, &rules, &config, &[]);
    assert_eq!(commands(&plan), GO_FULL_G3.to_vec(), "(c): {plan:?}");

    let prepared = crate::verify::runner::prepare_rule_step(
        &plan.steps[2],
        false,
        &crate::platform::process_policy::ProcessPolicy::default(),
    )
    .expect("go test prepares Direct");
    assert_eq!(
        prepared.execution_mode,
        crate::verify::runner::ExecutionMode::Direct,
        "(d): {prepared:?}"
    );
    assert_eq!(prepared.executable, "go", "(d): {prepared:?}");
    assert_eq!(
        prepared.args,
        vec!["test".to_string(), "./...".to_string()],
        "(d): {prepared:?}"
    );
    assert!(
        crate::platform::process_policy::check_policy(
            "go",
            &crate::platform::process_policy::ProcessPolicy::default()
        )
        .is_ok()
    );
}

#[test]
fn go_full_gate_names_and_skipped_directories_table() {
    let profile = crate::platform::repository::RepositoryProfile::default();
    let rules = Rules::default();
    let config = crate::config::model::VerifyConfig::default();
    let rows: [&[&str]; 10] = [
        &["main.go"],
        &["a/b/c.go"],
        &["internal/x.go"],
        &["cmd/x/main.go"],
        &["a/x_test.go"],
        &["x_test.go"],
        &["Testdata/x.go"],
        &["a/Vendor/x.go"],
        &["a/third_party/x.go"],
        &["target/x.go"],
    ];
    for (index, files) in rows.iter().enumerate() {
        let (_tmp, root) = go_fixture(files);
        let plan = py_full_plan(&root, &profile, &rules, &config, &[]);
        assert_eq!(
            commands(&plan),
            GO_FULL_G3.to_vec(),
            "row {index} {files:?}: {plan:?}"
        );
    }

    let (_tmp, root) = go_fixture_plus(
        &[("tools/go.mod", "module fx/tools\n\ngo 1.22\n")],
        &["main.go", "tools/t.go"],
    );
    let plan = py_full_plan(&root, &profile, &rules, &config, &[]);
    assert_eq!(
        commands(&plan),
        GO_FULL_G3.to_vec(),
        "nested module beside a root file: {plan:?}"
    );
}

const GO_NEW_REMEDY: &str = "run `ledgerful verify --scope full` (plans `go test ./...` only if it finds a qualifying .go file in the root module) or set [[verify.steps]] in config";

#[test]
fn go_full_allow_full_fallback_and_shared_infra_run_go_test() {
    let files = ["a/a.go", "other/o.go", "other/o_test.go"];
    let plan = go_plan_with(
        &files,
        vec![go_change("a/a.go")],
        &crate::config::model::VerifyConfig::default(),
        true,
    );
    assert_eq!(
        commands(&plan),
        GO_FULL_G3.to_vec(),
        "(a) fallback: {plan:?}"
    );
    assert!(!plan.refused, "(a) fallback: {plan:?}");
    assert_eq!(
        plan.fallback_reason,
        Some(go_running_full(&go_no_test_trigger("./a"))),
        "(a) fallback: {plan:?}"
    );

    let plan = go_plan_files(&files, vec![go_change("a/a.go")]);
    assert!(plan.refused, "(a) refusal: {plan:?}");
    assert!(plan.steps.is_empty(), "(a) refusal: {plan:?}");
    assert_eq!(
        plan.fallback_reason,
        Some(go_refusal(&go_no_test_trigger("./a"))),
        "(a) refusal: {plan:?}"
    );

    let profile = crate::platform::repository::RepositoryProfile::default();
    let (_tmp, root) = go_fixture(&[".github/workflows/ci.yml", "main.go", "main_test.go"]);
    let plan = deno_plan(
        &root,
        vec![go_change(".github/workflows/ci.yml")],
        &profile,
        false,
    );
    assert_eq!(commands(&plan), GO_FULL_G3.to_vec(), "(b): {plan:?}");
    assert!(!plan.refused, "(b): {plan:?}");
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_running_full("shared infrastructure touched")),
        "(b): {plan:?}"
    );
}

#[test]
fn go_full_refusal_remedy_names_full_scope() {
    let plan = go_plan_files(&["a/a.go"], vec![go_change("a/a.go")]);
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_refusal(&format!(
            "{}; {GO_NEW_REMEDY}",
            go_no_test_trigger("./a")
        ))),
        "(a): {plan:?}"
    );
    assert!(plan.refused, "(a): {plan:?}");
    assert!(plan.steps.is_empty(), "(a): {plan:?}");

    let plan = go_plan_files(
        &["a/a.go", "a/a_test.go", ".gitignore"],
        vec![go_change(".gitignore")],
    );
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_refusal(&format!(
            "changed path(s) outside what fast scope covers on a Go project: .gitignore; {GO_NEW_REMEDY}"
        ))),
        "(b): {plan:?}"
    );
    assert!(plan.refused, "(b): {plan:?}");
    assert!(plan.steps.is_empty(), "(b): {plan:?}");

    let plan = go_plan_files(&["a/a.go", "a/a_test.go"], vec![go_change("go.mod")]);
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_refusal(&format!(
            "changed Go module or vendor file(s) that can affect many packages, which fast scope cannot select: go.mod; {GO_NEW_REMEDY}"
        ))),
        "(c): {plan:?}"
    );
    assert!(plan.refused, "(c): {plan:?}");
    assert!(plan.steps.is_empty(), "(c): {plan:?}");
}

#[test]
fn go_full_build_plan_and_auto_policy_list_go_test() {
    let (_tmp, root) = go_fixture(&["main.go"]);
    let profile = crate::platform::repository::RepositoryProfile::default();
    let config = crate::config::model::VerifyConfig::default();

    let plan = build_plan(
        &ImpactPacket::default(),
        &Rules::default(),
        &[],
        &config,
        &profile,
        root.as_std_path(),
    );
    assert_eq!(commands(&plan), GO_FULL_G3.to_vec(), "(a): {plan:?}");

    for scope in [VerifyScope::Full, VerifyScope::Fast] {
        let steps = crate::verify::auto_policy::build_auto_policy(
            &profile,
            &config,
            root.as_std_path(),
            scope,
        );
        assert_eq!(steps.len(), 3, "(b) {scope:?}: {steps:?}");
        assert_eq!(
            steps[2].command, "go test ./...",
            "(b) {scope:?}: {steps:?}"
        );
        assert_eq!(
            steps[2].description, "Test (go)",
            "(b) {scope:?}: {steps:?}"
        );
        assert_eq!(steps[2].timeout_secs, None, "(b) {scope:?}: {steps:?}");
        assert!(!steps[2].shell, "(b) {scope:?}: {steps:?}");
    }

    let (_tmp_mod_only, root_mod_only) = foreign_fixture(&[("go.mod", GO_MOD_BODY)]);
    let steps = crate::verify::auto_policy::build_auto_policy(
        &profile,
        &config,
        root_mod_only.as_std_path(),
        VerifyScope::Full,
    );
    assert_eq!(steps.len(), 2, "(c): {steps:?}");
}

// ---- 0695: the full-scope step's file search ----

#[test]
fn go_full_gate_walk_bound_plans_go_test() {
    let (_tmp, root) = go_fixture(&[
        "a/f0.txt", "a/f1.txt", "a/f2.txt", "a/f3.txt", "a/f4.txt", "a/f5.txt", "a/f6.txt",
        "a/f7.txt", "a/f8.txt", "a/f9.txt",
    ]);
    let path = root.as_std_path();
    assert!(
        super::go::has_go_files_within(path, 5),
        "a reached cap plans"
    );
    assert!(
        !super::go::has_go_files_within(path, 1000),
        "no .go file below the cap"
    );
    assert!(!super::go::has_go_files(path), "no .go file");

    fs::create_dir_all(path.join("a/b")).expect("mkdir");
    fs::write(path.join("a/b/x.go"), "package x\n").expect("write");
    assert!(
        super::go::has_go_files_within(path, 1000),
        "a .go file below the cap"
    );
    assert!(super::go::has_go_files(path), "a .go file");

    let (_tmp_docs, root_docs) = go_fixture(&[
        "docs/f0.txt",
        "docs/f1.txt",
        "docs/f2.txt",
        "docs/f3.txt",
        "docs/f4.txt",
        "docs/f5.txt",
        "docs/f6.txt",
        "docs/f7.txt",
        "docs/f8.txt",
        "docs/f9.txt",
    ]);
    let path_docs = root_docs.as_std_path();
    assert!(
        super::go::has_go_files_within(path_docs, 5),
        "entries in an unpruned folder count toward the bound"
    );
    assert!(
        !super::go::has_go_files_within(path_docs, 1000),
        "no .go file in docs"
    );
}

#[cfg(unix)]
#[test]
fn go_full_gate_ignores_symlinks() {
    let (_tmp, root) = go_fixture_plus(
        &[("data.txt", "x\n"), ("venv/real/x.go", "package x\n")],
        &[],
    );
    std::os::unix::fs::symlink("data.txt", root.as_std_path().join("link.go"))
        .expect("symlink file");
    std::os::unix::fs::symlink("venv", root.as_std_path().join("linked")).expect("symlink dir");
    let plan = py_full_plan(
        &root,
        &crate::platform::repository::RepositoryProfile::default(),
        &Rules::default(),
        &crate::config::model::VerifyConfig::default(),
        &[],
    );
    assert_eq!(commands(&plan), PY_FULL_G2.to_vec(), "{plan:?}");
}

#[test]
fn go_full_gate_case_variants_of_pruned_names() {
    let expected = if cfg!(windows) {
        PY_FULL_G2
    } else {
        GO_FULL_G3
    };
    let profile = crate::platform::repository::RepositoryProfile::default();
    let rules = Rules::default();
    let config = crate::config::model::VerifyConfig::default();
    for (index, &file) in [
        "Node_Modules/n/n.go",
        "a/Venv/v.go",
        "Third_Party/t/t.go",
        "Deps_Src/d/d.go",
        "Vendor/v/v.go",
    ]
    .iter()
    .enumerate()
    {
        let (_tmp, root) = go_fixture(&[file]);
        let plan = py_full_plan(&root, &profile, &rules, &config, &[]);
        assert_eq!(
            commands(&plan),
            expected.to_vec(),
            "row {index} {file}: {plan:?}"
        );
    }
}

// ---- 0696: pin today's behaviour on Node-only repositories ----

const NODE_PKG_TEST: &str = "{\"name\":\"fx\",\"scripts\":{\"test\":\"node --test\"}}\n";

/// The 27 root markers (6 Python, 21 foreign) that keep a repository off the
/// Node planner, spelled out so a change to a constant is caught.
const NODE_MARKERS: &[&str] = &[
    "pyproject.toml",
    "setup.py",
    "setup.cfg",
    "requirements.txt",
    "pytest.ini",
    "tox.ini",
    "go.mod",
    "go.work",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "settings.gradle",
    "settings.gradle.kts",
    "build.sbt",
    "CMakeLists.txt",
    "Gemfile",
    "composer.json",
    "Package.swift",
    "mix.exs",
    "pubspec.yaml",
    "build.zig",
    "meson.build",
    "MODULE.bazel",
    "WORKSPACE",
    "WORKSPACE.bazel",
    "global.json",
    "Directory.Build.props",
];

/// A repository root with the given `package.json` body and every listed file
/// (body `// x`).
fn node_fixture_with(
    package_json: &str,
    files: &[&str],
) -> (tempfile::TempDir, camino::Utf8PathBuf) {
    let mut entries: Vec<(&str, &str)> = vec![("package.json", package_json)];
    entries.extend(files.iter().map(|path| (*path, "// x\n")));
    foreign_fixture(&entries)
}

fn node_fixture(files: &[&str]) -> (tempfile::TempDir, camino::Utf8PathBuf) {
    node_fixture_with(NODE_PKG_TEST, files)
}

/// A Node profile with only a `test` script (so its full plan is the two
/// whitespace checks), empty evidence like `node_profile`.
fn node_script_profile() -> crate::platform::repository::RepositoryProfile {
    crate::platform::repository::RepositoryProfile {
        node: Some(crate::platform::repository::NodeProfile {
            package_manager: crate::platform::repository::NodePackageManager::Npm,
            scripts: ["test"].into_iter().map(String::from).collect(),
            workspaces_declared: false,
        }),
        ..Default::default()
    }
}

#[test]
fn node_fast_pin_rust_beside_package_json_keeps_cargo_plan() {
    let profile = crate::platform::repository::RepositoryProfile {
        node: node_profile().node,
        ..rust_profile()
    };
    let cargo = "[package]\nname = \"fx\"\nversion = \"0.1.0\"\n";
    let (_tmp_with, root_with) = foreign_fixture(&[
        ("Cargo.toml", cargo),
        ("src/lib.rs", "pub fn a() {}\n"),
        ("package.json", NODE_PKG_TEST),
        ("src/a.js", "// x\n"),
        ("src/a.test.js", "// x\n"),
    ]);
    let (_tmp_without, root_without) =
        foreign_fixture(&[("Cargo.toml", cargo), ("src/lib.rs", "pub fn a() {}\n")]);
    let packet = packet_with_paths(&["src/lib.rs"]);
    let with_plan = plan_at(&root_with, &packet, None, &profile);
    let without_plan = plan_at(&root_without, &packet, None, &profile);
    assert_eq!(with_plan, without_plan, "{with_plan:?}");
}

#[test]
fn node_fast_pin_markers_deno_and_malformed_cargo_keep_0687_text() {
    let mut rows: Vec<(&str, &str)> = NODE_MARKERS.iter().map(|name| (*name, "x\n")).collect();
    rows.push(("deno.json", "{}\n"));
    rows.push(("deno.jsonc", "{}\n"));
    assert_eq!(rows.len(), 29);
    for (name, body) in rows {
        let (_tmp, root) = foreign_fixture(&[
            ("package.json", NODE_PKG_TEST),
            ("src/a.js", "// x\n"),
            ("src/a.test.js", "// x\n"),
            (name, body),
        ]);
        let profile = crate::platform::repository::detect_repository(root.as_std_path());
        let refused = deno_plan(&root, deno_changes(&["src/a.js"]), &profile, false);
        assert!(refused.refused, "{name}: {refused:?}");
        assert!(refused.steps.is_empty(), "{name}: {refused:?}");
        assert_eq!(
            refused.fallback_reason.as_deref(),
            Some(NO_PLANNER_REFUSED),
            "{name}"
        );
        let allowed = deno_plan(&root, deno_changes(&["src/a.js"]), &profile, true);
        assert!(!allowed.refused, "{name}: {allowed:?}");
        assert_eq!(
            allowed.fallback_reason.as_deref(),
            Some(NO_PLANNER_FULL),
            "{name}"
        );
    }

    // A malformed root Cargo.toml refuses before any planner, with its own
    // text, and `refuse_plan` ignores `allow_full_fallback`.
    let (_tmp, root) = foreign_fixture(&[
        ("package.json", NODE_PKG_TEST),
        ("src/a.js", "// x\n"),
        ("src/a.test.js", "// x\n"),
        ("Cargo.toml", "[package\n"),
    ]);
    let profile = crate::platform::repository::detect_repository(root.as_std_path());
    for allow_full_fallback in [false, true] {
        let plan = deno_plan(
            &root,
            deno_changes(&["src/a.js"]),
            &profile,
            allow_full_fallback,
        );
        assert!(plan.refused, "allow={allow_full_fallback}: {plan:?}");
        assert!(
            plan.steps.is_empty(),
            "allow={allow_full_fallback}: {plan:?}"
        );
        assert_eq!(
            plan.fallback_reason,
            Some(pinned_refusal(
                "Rust detection inconclusive: malformed Cargo.toml"
            )),
            "allow={allow_full_fallback}"
        );
    }
}

fn node_sorted_commands(plan: &VerificationPlan) -> Vec<String> {
    let mut sorted: Vec<String> = plan.steps.iter().map(|step| step.command.clone()).collect();
    sorted.sort();
    sorted
}

#[test]
fn node_full_pin_declared_manager_conflicting_lockfiles_and_broken_manifest() {
    let g2: Vec<String> = PY_FULL_G2
        .iter()
        .map(|command| command.to_string())
        .collect();
    let rules = Rules::default();
    let config = crate::config::model::VerifyConfig::default();
    let full = |root: &camino::Utf8Path,
                profile: &crate::platform::repository::RepositoryProfile|
     -> Vec<String> {
        node_sorted_commands(&py_full_plan(root, profile, &rules, &config, &[]))
    };

    // (a) A recognised declaration beats the conflicting lockfiles.
    let declared = "{\"packageManager\":\"npm@10.0.0\",\"scripts\":{\"lint\":\"x\",\"build\":\"x\",\"test\":\"x\"}}\n";
    let (_tmp_a, root_a) = foreign_fixture(&[
        ("package.json", declared),
        ("package-lock.json", "{}\n"),
        ("yarn.lock", "\n"),
    ]);
    let profile_a = crate::platform::repository::detect_repository(root_a.as_std_path());
    assert_eq!(
        profile_a.node.as_ref().map(|node| &node.package_manager),
        Some(&crate::platform::repository::NodePackageManager::Npm),
        "(a): {profile_a:?}"
    );
    let mut want_a = g2.clone();
    want_a.push("npm run build".to_string());
    want_a.push("npm run lint".to_string());
    assert_eq!(full(&root_a, &profile_a), want_a, "(a)");

    // (b) An unrecognised declaration with the same lockfiles is ambiguous.
    let unrecognised = "{\"packageManager\":\"foo@1\",\"scripts\":{\"lint\":\"x\",\"build\":\"x\",\"test\":\"x\"}}\n";
    let (_tmp_b, root_b) = foreign_fixture(&[
        ("package.json", unrecognised),
        ("package-lock.json", "{}\n"),
        ("yarn.lock", "\n"),
    ]);
    let profile_b = crate::platform::repository::detect_repository(root_b.as_std_path());
    assert_eq!(
        profile_b.node.as_ref().map(|node| &node.package_manager),
        Some(&crate::platform::repository::NodePackageManager::Ambiguous),
        "(b): {profile_b:?}"
    );
    assert_eq!(full(&root_b, &profile_b), g2, "(b)");

    // (c) A broken package.json alone has no Node profile.
    let (_tmp_c, root_c) = foreign_fixture(&[("package.json", "{\n")]);
    let profile_c = crate::platform::repository::detect_repository(root_c.as_std_path());
    assert!(profile_c.node.is_none(), "(c): {profile_c:?}");
    assert_eq!(full(&root_c, &profile_c), g2, "(c)");
}

#[test]
fn node_full_pin_node_project_full_plan_unchanged() {
    use crate::platform::repository::NodePackageManager;
    let g2: Vec<String> = PY_FULL_G2
        .iter()
        .map(|command| command.to_string())
        .collect();
    let (_tmp, root) = node_fixture(&[]);
    let config = crate::config::model::VerifyConfig::default();
    let profile_with =
        |manager: NodePackageManager| crate::platform::repository::RepositoryProfile {
            node: Some(crate::platform::repository::NodeProfile {
                package_manager: manager,
                scripts: ["lint", "test", "test:ci", "build"]
                    .into_iter()
                    .map(String::from)
                    .collect(),
                workspaces_declared: false,
            }),
            ..Default::default()
        };

    // (a) Four spellings, both scopes: the two checks plus lint, test:ci and
    // build; never `test`.
    for (manager, runner) in [
        (NodePackageManager::Npm, "npm"),
        (NodePackageManager::Pnpm, "pnpm"),
        (NodePackageManager::Yarn, "yarn"),
        (NodePackageManager::Bun, "bun"),
    ] {
        let profile = profile_with(manager);
        let mut want = g2.clone();
        for script in ["build", "lint", "test:ci"] {
            want.push(format!("{runner} run {script}"));
        }
        want.sort();
        for (index, scope) in [VerifyScope::Full, VerifyScope::Fast]
            .into_iter()
            .enumerate()
        {
            let mut got: Vec<String> = crate::verify::auto_policy::build_auto_policy(
                &profile,
                &config,
                root.as_std_path(),
                scope,
            )
            .iter()
            .map(|step| step.command.clone())
            .collect();
            got.sort();
            assert_eq!(got, want, "{runner} scope#{index}");
            assert!(
                !got.contains(&format!("{runner} run test")),
                "{runner} scope#{index}: {got:?}"
            );
        }
    }

    // (b) Ambiguous manager: only the two neutral checks.
    let mut got: Vec<String> = crate::verify::auto_policy::build_auto_policy(
        &profile_with(NodePackageManager::Ambiguous),
        &config,
        root.as_std_path(),
        VerifyScope::Full,
    )
    .iter()
    .map(|step| step.command.clone())
    .collect();
    got.sort();
    assert_eq!(got, g2, "ambiguous");

    // (c) A `node --test` project's full plan holds no node command.
    let plan = py_full_plan(
        &root,
        &node_script_profile(),
        &Rules::default(),
        &config,
        &[],
    );
    assert_eq!(node_sorted_commands(&plan), g2, "(c): {plan:?}");
    for command in commands(&plan) {
        assert!(!command.starts_with("node "), "(c): {command}");
    }
}

#[test]
fn node_fast_zero_step_passes_for_documents_only() {
    let lone = [
        "README.md",
        "CHANGELOG.md",
        "LICENSE",
        "LICENSE.txt",
        "docs/guide.md",
    ];
    let mut files = vec!["src/a.js", "src/a.test.js"];
    files.extend(lone);
    let (_tmp, root) = node_fixture(&files);
    let profile = node_script_profile();
    for path in lone {
        let plan = deno_plan(&root, deno_changes(&[path]), &profile, false);
        assert!(!plan.refused, "{path}: {plan:?}");
        assert!(plan.steps.is_empty(), "{path}: {plan:?}");
        assert_eq!(plan.fallback_reason, None, "{path}: {plan:?}");
    }
}

#[test]
fn node_fast_lone_non_documents_are_refused_with_the_planner_reason() {
    let (_tmp, root) = node_fixture(&["src/a.js", "src/a.test.js"]);
    for path in [
        ".gitignore",
        ".npmrc",
        ".nvmrc",
        "src/a.mts",
        "src/a.cts",
        "docs/notes.txt",
        "docs/Makefile",
        "docs/x.mts",
        "notes.txt",
        ".DS_Store",
        ".editorconfig",
        ".env",
        ".idea/workspace.xml",
        "packaging/install.sh",
        "scripts/bump-manifests.sh",
    ] {
        let plan = node_plan(&root, vec![node_change(path)]);
        assert_node_refused(&plan, &node_unowned(path), path);
    }
    for path in [
        "bun.lock",
        "bun.lockb",
        "pnpm-lock.yaml",
        "yarn.lock",
        "package-lock.json",
    ] {
        let plan = node_plan(&root, vec![node_change(path)]);
        assert_node_refused(&plan, &node_manifest(path), path);
    }
}

#[test]
fn node_fast_lone_documents_are_not_refused_and_plan_no_step() {
    let (_tmp, root) = node_fixture(&["src/a.js", "src/a.test.js"]);
    for path in [
        "README.md",
        "CHANGELOG.md",
        "LICENSE",
        "LICENSE.txt",
        "docs/guide.md",
        "docs/img/x.png",
        "CONTRIBUTING.md",
        "NOTICE",
        "AUTHORS.md",
        "CODE_OF_CONDUCT.md",
    ] {
        let plan = node_plan(&root, vec![node_change(path)]);
        assert!(!plan.refused, "{path}: {plan:?}");
        assert!(plan.steps.is_empty(), "{path}: {plan:?}");
        assert_eq!(plan.fallback_reason, None, "{path}: {plan:?}");
    }
}

#[test]
fn node_fast_rename_of_a_source_to_a_document_is_refused_and_document_renames_are_zero_step() {
    let (_tmp, root) = node_fixture(&["src/a.js", "src/a.test.js"]);
    let plan = node_plan(
        &root,
        vec![py_change("docs/a.md", "Renamed", Some("src/a.js"))],
    );
    assert_node_refused(&plan, NODE_NO_SOURCE, "source renamed to document");
    let plan = node_plan(
        &root,
        vec![py_change("docs/b.md", "Renamed", Some("docs/a.md"))],
    );
    assert!(!plan.refused, "{plan:?}");
    assert!(plan.steps.is_empty(), "{plan:?}");
    assert_eq!(plan.fallback_reason, None, "{plan:?}");
}

#[test]
fn node_fast_pin_shared_infrastructure_path_runs_full_plan() {
    let (_tmp, root) = node_fixture(&["src/config/settings.js", "src/config/settings.test.js"]);
    let profile = node_script_profile();
    let plan = deno_plan(
        &root,
        deno_changes(&["src/config/settings.js"]),
        &profile,
        false,
    );
    assert!(!plan.refused, "{plan:?}");
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_running_full("shared infrastructure touched")),
        "{plan:?}"
    );
    let full = py_full_plan(
        &root,
        &profile,
        &Rules::default(),
        &crate::config::model::VerifyConfig::default(),
        &[],
    );
    assert_eq!(commands(&plan), commands(&full), "{plan:?}");
    assert_eq!(node_sorted_commands(&plan), PY_FULL_G2.to_vec(), "{plan:?}");
}

// ---- 0696: red probe for the Node fast planner ----

const NODE_REMEDY: &str = "set [[verify.steps]] in config (the automatic plan of `ledgerful verify --scope full` runs at most the package.json scripts lint, test:ci and build, none if package.json cannot be parsed or the package manager is ambiguous, and never the test script)";

const NODE_NO_RUNNER: &str = "package.json has no `test` script, or it is the npm placeholder or anything other than exactly `node --test`, `vitest run`, `vitest` or `mocha`, so fast scope cannot tell which test files cover a change";

const NODE_LIFECYCLE: &str = "package.json has a `pretest` or `posttest` script, which npm runs around `test` and a direct `node --test`, `vitest run`, `vitest` or `mocha` run would skip";

const NODE_BAD_MANIFEST: &str = "package.json could not be read as a JSON object of at most 1 MiB, so fast scope cannot tell which test files cover a change";

const NODE_NO_SOURCE: &str = "no Node source or test file to run among the changed paths";

const NODE_NESTED: &str = "changed Node file(s) in or below a folder that has its own package.json entry (a nested package; a symbolic link or an entry that cannot be inspected counts too), which fast scope does not plan";

fn node_refusal(trigger: &str) -> String {
    pinned_refusal(&format!("{trigger}; {NODE_REMEDY}"))
}

fn node_running_full(trigger: &str) -> String {
    pinned_running_full(&format!("{trigger}; {NODE_REMEDY}"))
}

fn node_no_test_trigger(list: &str) -> String {
    format!(
        "no test file found beside changed Node source file(s) (a test file is named <name>.test.js, <name>-test.js, <name>_test.js or test-<name>.js, or the same with .cjs or .mjs, in the same folder): {list}"
    )
}

fn node_unowned(list: &str) -> String {
    format!("changed path(s) outside what fast scope covers on a Node project: {list}")
}

fn node_manifest(list: &str) -> String {
    format!(
        "changed package manifest or lockfile(s) that can change which tests run or what they load, which fast scope cannot judge: {list}"
    )
}

fn node_special(list: &str) -> String {
    format!(
        "changed Node path(s) contain characters that node or the command line may treat specially: {list}"
    )
}

fn node_missing_folder(list: &str) -> String {
    format!("changed Node folder(s) not found or not readable on disk: {list}")
}

fn node_change(path: &str) -> ChangedFile {
    py_change(path, "Modified", None)
}

fn node_plan(root: &camino::Utf8Path, changes: Vec<ChangedFile>) -> VerificationPlan {
    deno_plan_with_config(
        root,
        changes,
        &node_script_profile(),
        &crate::config::model::VerifyConfig::default(),
        false,
    )
}

fn node_step(command: &str, files: usize) -> VerificationStep {
    VerificationStep {
        command: command.to_string(),
        timeout_secs: 400,
        description: format!("Scoped: node --test on {files} file(s)"),
        shell: false,
        budget_source: Some("auto".to_string()),
    }
}

/// The plan is exactly one `node --test` step, planned and not refused.
fn assert_node_planned(plan: &VerificationPlan, command: &str, files: usize, label: &str) {
    assert!(!plan.refused, "{label}: {plan:?}");
    assert_eq!(
        plan.source,
        Some(PlanSource::AutoPolicy),
        "{label}: {plan:?}"
    );
    assert_eq!(plan.fallback_reason, None, "{label}: {plan:?}");
    assert_eq!(
        plan.steps,
        vec![node_step(command, files)],
        "{label}: {plan:?}"
    );
}

/// The plan is refused with the Node text for `trigger` and the one remedy.
fn assert_node_refused(plan: &VerificationPlan, trigger: &str, label: &str) {
    assert!(plan.refused, "{label}: {plan:?}");
    assert!(plan.steps.is_empty(), "{label}: {plan:?}");
    assert_eq!(
        plan.fallback_reason,
        Some(node_refusal(trigger)),
        "{label}: {plan:?}"
    );
}

/// A valid `package.json` object of exactly `total` bytes (one padded string).
fn node_padded_manifest(total: usize) -> String {
    let prefix = "{\"scripts\":{\"test\":\"node --test\"},\"pad\":\"";
    let suffix = "\"}\n";
    format!(
        "{prefix}{}{suffix}",
        "a".repeat(total - prefix.len() - suffix.len())
    )
}

#[test]
fn node_fast_sibling_test_plans_one_node_test_step() {
    let profile = node_script_profile();
    let expected = VerificationStep {
        command: "node --test src/a.test.js".to_string(),
        timeout_secs: 400,
        description: "Scoped: node --test on 1 file(s)".to_string(),
        shell: false,
        budget_source: Some("auto".to_string()),
    };
    let (_tmp, root) = node_fixture(&["src/a.js", "src/a.test.js"]);

    let plan = deno_plan(&root, vec![node_change("src/a.js")], &profile, false);
    assert_eq!(plan.steps, vec![expected.clone()], "(a): {plan:?}");
    assert_eq!(plan.source, Some(PlanSource::AutoPolicy), "(a): {plan:?}");
    assert_eq!(plan.fallback_reason, None, "(a): {plan:?}");
    assert!(!plan.refused, "(a): {plan:?}");

    let detected = crate::platform::repository::detect_repository(root.as_std_path());
    let plan = deno_plan(&root, vec![node_change("src/a.js")], &detected, false);
    assert_eq!(plan.steps, vec![expected.clone()], "(b): {plan:?}");

    for (label, changes) in [
        ("(c) test alone", vec![node_change("src/a.test.js")]),
        (
            "(c) both",
            vec![node_change("src/a.js"), node_change("src/a.test.js")],
        ),
        ("(c) backslash", vec![node_change("src\\a.js")]),
    ] {
        let plan = deno_plan(&root, changes, &profile, false);
        assert_eq!(plan.steps, vec![expected.clone()], "{label}: {plan:?}");
        assert!(!plan.refused, "{label}: {plan:?}");
    }

    let config = crate::config::model::VerifyConfig {
        suite_timeout_secs: Some(900),
        ..Default::default()
    };
    let plan = deno_plan_with_config(
        &root,
        vec![node_change("src/a.js")],
        &profile,
        &config,
        false,
    );
    assert_eq!(plan.steps, vec![expected.clone()], "(d): {plan:?}");

    let prepared = crate::verify::runner::prepare_rule_step(
        &plan.steps[0],
        false,
        &crate::platform::process_policy::ProcessPolicy::default(),
    )
    .expect("node --test must prepare Direct");
    assert_eq!(
        prepared.execution_mode,
        crate::verify::runner::ExecutionMode::Direct
    );
    assert_eq!(prepared.executable, "node");
    assert_eq!(
        prepared.args,
        vec!["--test".to_string(), "src/a.test.js".to_string()]
    );
}

#[test]
fn node_fast_test_file_named_like_vitest_stays_a_node_test_step() {
    let file = "test/fixture_node_modules/vitest/vitest.mjs";
    let (_tmp, root) = node_fixture(&[file]);
    let plan = deno_plan(
        &root,
        vec![node_change(file)],
        &node_script_profile(),
        false,
    );
    assert_eq!(plan.steps.len(), 1, "{plan:?}");
    assert_eq!(plan.steps[0].command, format!("node --test {file}"));
    let prepared = crate::verify::runner::prepare_rule_step(
        &plan.steps[0],
        false,
        &crate::platform::process_policy::ProcessPolicy::default(),
    )
    .expect("node --test must prepare Direct");
    let steps = [(
        plan.steps[0].command.as_str(),
        prepared.executable.as_str(),
        prepared.args.as_slice(),
    )];
    let kept = crate::verify::runner_evidence::preflight_runner_steps(&steps).unwrap();
    assert!(kept[0].is_none());
}

#[test]
fn node_fast_naming_forms_and_negative_names_table() {
    for sibling in [
        "a.test.js",
        "a-test.js",
        "a_test.js",
        "test-a.js",
        "a.test.mjs",
        "a.test.cjs",
        "a-test.mjs",
        "test-a.cjs",
    ] {
        let sibling_path = format!("src/{sibling}");
        let (_tmp, root) = node_fixture(&["src/a.js", sibling_path.as_str()]);
        let plan = node_plan(&root, vec![node_change("src/a.js")]);
        assert_node_planned(&plan, &format!("node --test {sibling_path}"), 1, sibling);
    }

    let (_tmp, root) = node_fixture(&["src/a.mjs", "src/a.test.js"]);
    let plan = node_plan(&root, vec![node_change("src/a.mjs")]);
    assert_node_planned(&plan, "node --test src/a.test.js", 1, "source a.mjs");

    for sibling in [
        "src/a.spec.js",
        "src/a.tests.js",
        "src/A.test.js",
        "src/a.test.jsx",
        "src/a.test.ts",
        "src/a.js.test.js",
        "test/a.test.js",
    ] {
        let (_tmp, root) = node_fixture(&["src/a.js", sibling]);
        let plan = node_plan(&root, vec![node_change("src/a.js")]);
        assert_node_refused(&plan, &node_no_test_trigger("src/a.js"), sibling);
    }

    let (_tmp, root) = node_fixture(&["src/a.js", "src/a.test.js", "src/a.test.mjs"]);
    let plan = node_plan(&root, vec![node_change("src/a.js")]);
    assert_node_planned(
        &plan,
        "node --test src/a.test.js src/a.test.mjs",
        2,
        "two siblings",
    );
}

#[test]
fn node_fast_changed_test_files_run_themselves_and_deleted_ones_do_not() {
    let (_tmp, root) = node_fixture(&["src/a.test.js", "test/helper.js", "tests/t.js"]);
    let plan = node_plan(&root, vec![node_change("src/a.test.js")]);
    assert_node_planned(&plan, "node --test src/a.test.js", 1, "(a)");
    let plan = node_plan(&root, vec![node_change("test/helper.js")]);
    assert_node_planned(&plan, "node --test test/helper.js", 1, "(b)");
    let plan = node_plan(&root, vec![node_change("tests/t.js")]);
    assert_node_refused(&plan, &node_no_test_trigger("tests/t.js"), "(c)");

    let (_tmp, root) = node_fixture(&["src/keep.txt"]);
    let plan = node_plan(&root, vec![py_change("src/a.test.js", "Deleted", None)]);
    assert_node_refused(&plan, NODE_NO_SOURCE, "(d)");

    let (_tmp, root) = node_fixture(&["src/b.test.js"]);
    let plan = node_plan(
        &root,
        vec![py_change("src/b.js", "Renamed", Some("src/a.js"))],
    );
    assert_node_planned(&plan, "node --test src/b.test.js", 1, "(e)");

    let (_tmp, root) = node_fixture(&["src/a.test.js"]);
    let plan = node_plan(&root, vec![py_change("src/a.js", "Deleted", None)]);
    assert_node_planned(&plan, "node --test src/a.test.js", 1, "(f)");

    let (_tmp, root) = node_fixture(&["src/keep.txt"]);
    let plan = node_plan(&root, vec![py_change("src/a.js", "Deleted", None)]);
    assert_node_refused(&plan, &node_no_test_trigger("src/a.js"), "(g)");
}

#[test]
fn node_fast_files_sorted_deduped_across_folders() {
    let (_tmp, root) = node_fixture(&[
        "b/b.js",
        "b/b.test.js",
        "a/a.js",
        "a/a.test.js",
        "main.js",
        "main.test.js",
        "a/sub/s.js",
        "a/sub/s.test.js",
    ]);
    let changes = vec![
        node_change("b/b.js"),
        node_change("a/a.js"),
        node_change("a/a.test.js"),
        node_change("a/a.js"),
        node_change("main.js"),
        node_change("a/sub/s.js"),
    ];
    let plan = node_plan(&root, changes);
    assert_node_planned(
        &plan,
        "node --test a/a.test.js a/sub/s.test.js b/b.test.js main.test.js",
        4,
        "sorted",
    );
}

#[test]
fn node_fast_project_level_refusals_table() {
    let files = ["src/a.js", "src/a.test.js"];
    let profile = node_script_profile();
    let run = |package_json: &str| {
        let (_tmp, root) = node_fixture_with(package_json, &files);
        deno_plan(&root, vec![node_change("src/a.js")], &profile, false)
    };

    for (index, package_json) in [
        "{\"name\":\"fx\"}\n",
        "{\"scripts\":{\"lint\":\"x\"}}\n",
        r#"{"scripts":{"test":"echo \"Error: no test specified\" && exit 1"}}"#,
        r#"{"scripts":{"test":"jest"}}"#,
        r#"{"scripts":{"test":"vitest run --coverage"}}"#,
        r#"{"scripts":{"test":"mocha --recursive"}}"#,
        r#"{"scripts":{"test":"node --test test/"}}"#,
        r#"{"scripts":{"test":"node --test --experimental-test-coverage"}}"#,
        r#"{"scripts":{"test":"node  --test"}}"#,
        r#"{"scripts":{"test":"npm run unit"}}"#,
        r#"{"scripts":{"test":123}}"#,
        r#"{"scripts":"x"}"#,
    ]
    .into_iter()
    .enumerate()
    {
        let plan = run(package_json);
        assert_node_refused(&plan, NODE_NO_RUNNER, &format!("runner row {index}"));
    }

    for (index, package_json) in [
        r#"{"scripts":{"test":"node --test","pretest":"x"}}"#,
        r#"{"scripts":{"test":"node --test","posttest":"x"}}"#,
        r#"{"scripts":{"test":"node --test","pretest":"x","posttest":"x"}}"#,
        r#"{"scripts":{"test":"node --test","pretest":""}}"#,
    ]
    .into_iter()
    .enumerate()
    {
        let plan = run(package_json);
        assert_node_refused(&plan, NODE_LIFECYCLE, &format!("lifecycle row {index}"));
    }

    for (index, package_json) in [
        r#"{"scripts":{"test":"node --test"}}"#,
        r#"{"scripts":{"test":"  node --test  "}}"#,
        r#"{"scripts":{"test":"node --test","lint":"x","build":"x","prepare":"x","postinstall":"x"}}"#,
    ]
    .into_iter()
    .enumerate()
    {
        let plan = run(package_json);
        assert_node_planned(
            &plan,
            "node --test src/a.test.js",
            1,
            &format!("plan row {index}"),
        );
    }

    // Refusal 0, with the profile the real detector builds.
    let oversize = node_padded_manifest(1_048_577);
    for (index, package_json) in ["{\n", "[]\n", "\"x\"\n", oversize.as_str()]
        .into_iter()
        .enumerate()
    {
        let (_tmp, root) = node_fixture_with(package_json, &files);
        let detected = crate::platform::repository::detect_repository(root.as_std_path());
        let plan = deno_plan(&root, vec![node_change("src/a.js")], &detected, false);
        assert_node_refused(&plan, NODE_BAD_MANIFEST, &format!("manifest row {index}"));
    }

    let (_tmp, root) = foreign_fixture(&[("package.json", "{\n"), ("src/a.js", "// x\n")]);
    let detected = crate::platform::repository::detect_repository(root.as_std_path());
    let plan = deno_plan(&root, vec![node_change("src/a.js")], &detected, true);
    assert!(!plan.refused, "fallback: {plan:?}");
    assert_eq!(
        plan.fallback_reason,
        Some(node_running_full(NODE_BAD_MANIFEST)),
        "fallback: {plan:?}"
    );
    assert_eq!(node_sorted_commands(&plan), PY_FULL_G2.to_vec(), "{plan:?}");
}

#[test]
fn node_fast_refusal_classes_table() {
    let (_tmp, root) = node_fixture(&[
        "src/a.js",
        "src/a.test.js",
        "src/a.ts",
        "src/a.test.ts",
        "src/c.jsx",
        ".gitignore",
        ".eslintrc.js",
        ".github/x.js",
        "node_modules/m/m.js",
        "node_modules/m/m.test.js",
        "docs/Makefile",
        "scripts/run.sh",
        "packaging/x.yaml",
        "cmd/README.md",
        "data/x.json",
        "sub/package.json",
        "sub/x.js",
    ]);
    for path in [
        "src/a.ts",
        "src/c.jsx",
        "src/a.test.ts",
        "src/a.mts",
        "src/a.tsx",
        ".gitignore",
        ".eslintrc.js",
        ".github/x.js",
        "node_modules/m/m.js",
        "node_modules/m/m.test.js",
        "docs/Makefile",
        "scripts/run.sh",
        "scripts/bump-manifests.sh",
        "packaging/x.yaml",
        "cmd/README.md",
        "data/x.json",
        "src/A.JS",
        "docs/notes.txt",
    ] {
        let plan = node_plan(&root, vec![node_change(path), node_change("src/a.js")]);
        assert_node_refused(&plan, &node_unowned(path), path);
    }
    for path in [
        "package.json",
        "package-lock.json",
        "npm-shrinkwrap.json",
        "pnpm-lock.yaml",
        "pnpm-workspace.yaml",
        "yarn.lock",
        "bun.lock",
        "bun.lockb",
        "sub/package.json",
    ] {
        let plan = node_plan(&root, vec![node_change(path), node_change("src/a.js")]);
        assert_node_refused(&plan, &node_manifest(path), path);
    }

    let plan = node_plan(
        &root,
        vec![
            node_change("package.json"),
            node_change(".gitignore"),
            node_change("src/a.js"),
        ],
    );
    assert_node_refused(&plan, &node_unowned(".gitignore"), "precedence");

    let mut seven: Vec<ChangedFile> = ["a", "b", "c", "d", "e", "f", "g"]
        .into_iter()
        .map(|stem| node_change(&format!("{stem}.txt")))
        .collect();
    seven.push(node_change("src/a.js"));
    let plan = node_plan(&root, seven);
    assert_node_refused(
        &plan,
        &node_unowned("a.txt, b.txt, c.txt, d.txt, e.txt, and 2 more"),
        "seven",
    );

    let plan = node_plan(
        &root,
        vec![py_change("src/a.js", "Renamed", Some("data/x.json"))],
    );
    assert_node_refused(&plan, &node_unowned("data/x.json"), "rename from json");
    let plan = node_plan(
        &root,
        vec![py_change("src/a.js", "Renamed", Some("package.json"))],
    );
    assert_node_refused(
        &plan,
        &node_manifest("package.json"),
        "rename from manifest",
    );
}

#[test]
fn node_fast_special_path_characters_refused_table() {
    let (_tmp, root) = node_fixture(&[]);
    for folder in [
        "a[1]", "a]", "a*b", "a?b", "a{b}", "a(b)", "a!b", "a+b", "a@b", "a,b", "a=b", "a'b",
        "a$b", "a;b", "a%b", "a#b", "a~b", "sp ace", "a..b", "-d", "a/-d", "\u{e9}",
    ] {
        let path = format!("{folder}/x.test.js");
        let plan = node_plan(&root, vec![node_change(&path)]);
        assert_node_refused(&plan, &node_special(&path), &path);
    }
    for file in [
        "-d.test.js",
        "a[1].test.js",
        "we ird.test.js",
        "x..y.test.js",
    ] {
        let plan = node_plan(&root, vec![node_change(file)]);
        assert_node_refused(&plan, &node_special(file), file);
    }

    let plan = node_plan(&root, vec![node_change("a/\u{1}x.js")]);
    assert_node_refused(
        &plan,
        "changed path(s) contain control characters: a/\\u{1}x.js",
        "control",
    );

    for (folder, command) in [
        ("a.b", "node --test a.b/x.test.js"),
        ("a_b", "node --test a_b/x.test.js"),
        ("a-b", "node --test a-b/x.test.js"),
        ("A1", "node --test A1/x.test.js"),
        ("_u", "node --test _u/x.test.js"),
    ] {
        let path = format!("{folder}/x.test.js");
        let (_tmp, root) = node_fixture(&[path.as_str()]);
        let plan = node_plan(&root, vec![node_change(&path)]);
        assert_node_planned(&plan, command, 1, &path);
    }
    let (_tmp, root) = node_fixture(&["m.test.js"]);
    let plan = node_plan(&root, vec![node_change("m.test.js")]);
    assert_node_planned(&plan, "node --test m.test.js", 1, "root file");
}

#[test]
fn node_fast_nested_package_paths_refused() {
    let files = [
        "src/a.js",
        "src/a.test.js",
        "packages/b/package.json",
        "packages/b/x.js",
        "packages/b/x.test.js",
        "packages/b/sub/y.js",
        "packages/b/sub/y.test.js",
        "docs/package.json.md",
        "lib/z.js",
        "lib/z.test.js",
    ];
    let nested = |list: &str| node_refusal(&format!("{NODE_NESTED}: {list}"));
    let (_tmp, root) = node_fixture(&files);

    let plan = node_plan(&root, vec![node_change("packages/b/x.js")]);
    assert_eq!(
        plan.fallback_reason,
        Some(nested("packages/b/x.js")),
        "(a): {plan:?}"
    );
    assert!(plan.refused, "(a): {plan:?}");
    let plan = node_plan(&root, vec![node_change("packages/b/sub/y.js")]);
    assert_eq!(
        plan.fallback_reason,
        Some(nested("packages/b/sub/y.js")),
        "(b): {plan:?}"
    );
    let plan = node_plan(
        &root,
        vec![node_change("src/a.js"), node_change("packages/b/x.js")],
    );
    assert_eq!(
        plan.fallback_reason,
        Some(nested("packages/b/x.js")),
        "(c): {plan:?}"
    );
    assert!(plan.steps.is_empty(), "(c): {plan:?}");
    let plan = node_plan(&root, vec![node_change("packages/b/package.json")]);
    assert_node_refused(&plan, &node_manifest("packages/b/package.json"), "(d)");
    let plan = node_plan(&root, vec![node_change("lib/z.js")]);
    assert_node_planned(&plan, "node --test lib/z.test.js", 1, "(e)");

    let workspaces = "{\"scripts\":{\"test\":\"node --test\"},\"workspaces\":[\"packages/*\"]}\n";
    let (_tmp, root) = node_fixture_with(workspaces, &files);
    let plan = node_plan(&root, vec![node_change("packages/b/x.js")]);
    assert_eq!(
        plan.fallback_reason,
        Some(nested("packages/b/x.js")),
        "(f) nested: {plan:?}"
    );
    let plan = node_plan(&root, vec![node_change("lib/z.js")]);
    assert_node_planned(&plan, "node --test lib/z.test.js", 1, "(f) lib");

    let (_tmp, root) = node_fixture(&["pj/package.json/x.js", "pj/package.json/x.test.js"]);
    let plan = node_plan(&root, vec![node_change("pj/package.json/x.js")]);
    assert_eq!(
        plan.fallback_reason,
        Some(nested("pj/package.json/x.js")),
        "(g): {plan:?}"
    );

    let (_tmp, root) = node_fixture(&["lib2/package.json", "lib2/z.js", "lib2/z.test.js"]);
    let plan = node_plan(&root, vec![node_change("lib2/z.js")]);
    assert_eq!(
        plan.fallback_reason,
        Some(nested("lib2/z.js")),
        "(h): {plan:?}"
    );
}

#[test]
fn node_fast_missing_test_and_unreadable_folder_refusals() {
    let (_tmp, root) = node_fixture(&["src/a.js"]);
    let plan = node_plan(&root, vec![node_change("src/a.js")]);
    assert_node_refused(&plan, &node_no_test_trigger("src/a.js"), "(a)");

    let (_tmp, root) = node_fixture(&["src/a.js", "src/a.test.js", "lib/b.js"]);
    let plan = node_plan(
        &root,
        vec![node_change("src/a.js"), node_change("lib/b.js")],
    );
    assert_node_refused(&plan, &node_no_test_trigger("lib/b.js"), "(b)");

    let plan = node_plan(&root, vec![node_change("gone/c.js")]);
    assert_node_refused(&plan, &node_missing_folder("./gone"), "(c)");

    let (_tmp, root) = node_fixture(&["src/a.js"]);
    let plan = node_plan(
        &root,
        vec![
            node_change("gone2/d.js"),
            node_change("src/a.js"),
            node_change("gone1/c.js"),
        ],
    );
    assert_node_refused(&plan, &node_missing_folder("./gone1, ./gone2"), "(d)");

    let (_tmp, root) = node_fixture(&[]);
    let plan = node_plan(&root, vec![node_change("main.js")]);
    assert_node_refused(&plan, &node_no_test_trigger("main.js"), "(e)");

    let sources = ["a.js", "b.js", "c.js", "d.js", "e.js", "f.js", "g.js"];
    let (_tmp, root) = node_fixture(&sources);
    let plan = node_plan(
        &root,
        sources.iter().map(|path| node_change(path)).collect(),
    );
    assert_node_refused(
        &plan,
        &node_no_test_trigger("a.js, b.js, c.js, d.js, e.js, and 2 more"),
        "(f)",
    );
}

#[test]
fn node_fast_argument_cap_boundary() {
    let folder = |index: usize| format!("p{index:02}{}", "x".repeat(97));
    let build = |count: usize| {
        let mut files: Vec<String> = Vec::new();
        for index in 0..count {
            files.push(format!("{}/m.js", folder(index)));
            files.push(format!("{}/m.test.js", folder(index)));
        }
        let refs: Vec<&str> = files.iter().map(String::as_str).collect();
        let (tmp, root) = node_fixture(&refs);
        let changes: Vec<ChangedFile> = (0..count)
            .map(|index| node_change(&format!("{}/m.js", folder(index))))
            .collect();
        let plan = node_plan(&root, changes);
        (tmp, plan)
    };

    let (_tmp, plan) = build(54);
    let args: Vec<String> = (0..54)
        .map(|index| format!("{}/m.test.js", folder(index)))
        .collect();
    assert_eq!(args.join(" ").len(), 5993);
    assert_node_planned(&plan, &format!("node --test {}", args.join(" ")), 54, "54");

    let (_tmp, plan) = build(55);
    assert_node_refused(
        &plan,
        "too many test files to pass on one command line (55 files, 6104 bytes of arguments, limit 6000)",
        "55",
    );
}

#[cfg(unix)]
#[test]
fn node_fast_symlinked_test_file_and_folder_not_trusted() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let (_tmp, root) = node_fixture(&[
        "a/a.js",
        "tgt/t.test.js",
        "real/r.js",
        "real/r.test.js",
        "sub/x.js",
        "sub/x.test.js",
        "sub2/y.js",
        "sub2/y.test.js",
        "locked/x.js",
        "locked/x.test.js",
    ]);
    let base = root.as_std_path();
    fs::write(base.join("tgt/package.json"), "{}\n").expect("tgt package.json");
    symlink("../tgt/t.test.js", base.join("a/a.test.js")).expect("symlink test file");
    symlink("real", base.join("linked")).expect("symlink folder");
    symlink("../tgt/package.json", base.join("sub/package.json")).expect("symlink manifest");
    symlink("missing-target.json", base.join("sub2/package.json")).expect("dangling manifest");

    let plan = node_plan(&root, vec![node_change("a/a.js")]);
    assert_node_refused(&plan, &node_no_test_trigger("a/a.js"), "(a)");
    let plan = node_plan(&root, vec![node_change("linked/r.js")]);
    assert_node_refused(&plan, &node_missing_folder("./linked"), "(b)");
    let plan = node_plan(&root, vec![node_change("real/r.js")]);
    assert_node_planned(&plan, "node --test real/r.test.js", 1, "(c)");
    let plan = node_plan(&root, vec![node_change("a/a.test.js")]);
    assert_node_refused(&plan, NODE_NO_SOURCE, "(d)");

    for path in ["sub/x.js", "sub2/y.js"] {
        let plan = node_plan(&root, vec![node_change(path)]);
        assert_node_refused(&plan, &format!("{NODE_NESTED}: {path}"), path);
    }

    // (e) `read_dir` fails on a folder without read permission. The mode keeps
    // the search bit, so the nested-package probe still sees `NotFound`.
    let locked = base.join("locked");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o111)).expect("chmod locked");
    if fs::read_dir(&locked).is_err() {
        let plan = node_plan(&root, vec![node_change("locked/x.js")]);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("restore mode");
        assert_node_refused(&plan, &node_missing_folder("./locked"), "(e)");
    } else {
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("restore mode");
    }
}

#[test]
fn node_fast_fallback_runs_automatic_full_plan_never_node() {
    let jest =
        "{\"scripts\":{\"test\":\"jest\",\"lint\":\"x\",\"test:ci\":\"x\",\"build\":\"x\"}}\n";
    let (_tmp, root) = node_fixture_with(jest, &["src/a.js"]);
    let profile = node_profile();

    let plan = deno_plan(&root, vec![node_change("src/a.js")], &profile, true);
    assert!(!plan.refused, "{plan:?}");
    assert_eq!(
        plan.fallback_reason,
        Some(node_running_full(NODE_NO_RUNNER)),
        "{plan:?}"
    );
    let want = [
        "git diff --cached --check",
        "git diff --check",
        "npm run build",
        "npm run lint",
        "npm run test:ci",
    ];
    assert_eq!(node_sorted_commands(&plan), want, "{plan:?}");
    for command in commands(&plan) {
        assert!(!command.starts_with("node "), "{command}");
        assert_ne!(command, "npm run test", "{plan:?}");
    }

    let plan = deno_plan(&root, vec![node_change("src/a.js")], &profile, false);
    assert_node_refused(&plan, NODE_NO_RUNNER, "refuse");

    let ambiguous = crate::platform::repository::RepositoryProfile {
        node: Some(crate::platform::repository::NodeProfile {
            package_manager: crate::platform::repository::NodePackageManager::Ambiguous,
            ..node_profile().node.expect("node profile")
        }),
        ..Default::default()
    };
    let plan = deno_plan(&root, vec![node_change("src/a.js")], &ambiguous, true);
    assert_eq!(
        plan.fallback_reason,
        Some(node_running_full(NODE_NO_RUNNER)),
        "ambiguous: {plan:?}"
    );
    assert_eq!(
        node_sorted_commands(&plan),
        PY_FULL_G2.to_vec(),
        "ambiguous: {plan:?}"
    );
}

#[test]
fn node_fast_documents_beside_sources_and_lone_unplanned_docs() {
    let (_tmp, root) = node_fixture(&["src/a.js", "src/a.test.js"]);

    let plan = node_plan(&root, vec![node_change("CONTRIBUTING.md")]);
    assert!(!plan.refused, "(c): {plan:?}");
    assert!(plan.steps.is_empty(), "(c): {plan:?}");
    assert_eq!(plan.fallback_reason, None, "(c): {plan:?}");

    for document in [
        "README.md",
        "CONTRIBUTING.md",
        "NOTICE",
        "docs/guide.md",
        "docs/img/x.png",
    ] {
        let plan = node_plan(&root, vec![node_change(document), node_change("src/a.js")]);
        assert_node_planned(&plan, "node --test src/a.test.js", 1, document);
    }

    let plan = node_plan(
        &root,
        vec![node_change("docs/Makefile"), node_change("src/a.js")],
    );
    assert_node_refused(&plan, &node_unowned("docs/Makefile"), "(d)");
    let plan = node_plan(
        &root,
        vec![node_change("docs/notes.txt"), node_change("src/a.js")],
    );
    assert_node_refused(&plan, &node_unowned("docs/notes.txt"), "(e)");
    let plan = node_plan(
        &root,
        vec![node_change("README.md"), node_change("CONTRIBUTING.md")],
    );
    assert!(!plan.refused, "(f): {plan:?}");
    assert!(plan.steps.is_empty(), "(f): {plan:?}");
    assert_eq!(plan.fallback_reason, None, "(f): {plan:?}");
}

#[test]
fn node_fast_ecosystem_selector_node_table() {
    use super::ecosystem::FastEcosystem;
    use super::embedded::RustCrates;

    let detected_row = |label: &str,
                        files: &[(&str, &str)],
                        crates: RustCrates,
                        expected: Option<FastEcosystem>| {
        let (_tmp, root) = foreign_fixture(files);
        let profile = crate::platform::repository::detect_repository(root.as_std_path());
        assert_eq!(
            FastEcosystem::for_repository(&profile, crates, root.as_std_path()),
            expected,
            "{label}: {profile:?}"
        );
        if expected == Some(FastEcosystem::Node) || expected.is_none() {
            assert_eq!(
                FastEcosystem::for_mapped_source(&profile, RustCrates::Absent),
                None,
                "{label}: for_mapped_source"
            );
        }
    };
    let node = Some(FastEcosystem::Node);
    let absent = RustCrates::Absent;

    detected_row("package.json {}", &[("package.json", "{}\n")], absent, node);
    for lock in [
        "package-lock.json",
        "yarn.lock",
        "pnpm-lock.yaml",
        "bun.lock",
    ] {
        detected_row(
            lock,
            &[("package.json", "{}\n"), (lock, "\n")],
            absent,
            node,
        );
    }
    detected_row(
        "two lockfiles",
        &[
            ("package.json", "{}\n"),
            ("package-lock.json", "{}\n"),
            ("yarn.lock", "\n"),
        ],
        absent,
        node,
    );
    detected_row(
        "tooling files",
        &[
            ("package.json", "{}\n"),
            ("Makefile", "all:\n"),
            ("tsconfig.json", "{}\n"),
            (".nvmrc", "18\n"),
            ("README.md", "# fx\n"),
        ],
        absent,
        node,
    );
    detected_row(
        "broken package.json",
        &[("package.json", "{\n")],
        absent,
        node,
    );
    for marker in ["pyproject.toml", "go.mod"] {
        detected_row(
            marker,
            &[("package.json", "{\n"), (marker, "x\n")],
            absent,
            None,
        );
    }
    detected_row(
        "broken package.json with deno.json",
        &[("package.json", "{\n"), ("deno.json", "{}\n")],
        absent,
        None,
    );
    for &marker in NODE_MARKERS {
        detected_row(
            marker,
            &[("package.json", "{}\n"), (marker, "x\n")],
            absent,
            None,
        );
    }
    detected_row(
        "valid Cargo.toml",
        &[
            ("package.json", "{}\n"),
            (
                "Cargo.toml",
                "[package]\nname = \"fx\"\nversion = \"0.1.0\"\n",
            ),
        ],
        absent,
        Some(FastEcosystem::Cargo),
    );
    detected_row(
        "malformed Cargo.toml",
        &[("package.json", "{}\n"), ("Cargo.toml", "[package\n")],
        absent,
        None,
    );
    detected_row(
        "deno.json",
        &[("package.json", "{}\n"), ("deno.json", "{}\n")],
        absent,
        None,
    );
    detected_row(
        "broken deno.jsonc",
        &[("package.json", "{}\n"), ("deno.jsonc", "{\n")],
        absent,
        None,
    );
    detected_row(
        "nested Rust crates",
        &[("package.json", "{}\n")],
        RustCrates::Present,
        Some(FastEcosystem::Cargo),
    );
    detected_row(
        "pyproject.toml only",
        &[("pyproject.toml", "[project]\nname = \"fx\"\n")],
        absent,
        Some(FastEcosystem::Python),
    );
    detected_row(
        "go.mod only",
        &[("go.mod", "module fx\n\ngo 1.22\n")],
        absent,
        Some(FastEcosystem::Go),
    );

    // A package.json that is not UTF-8 is unreadable: evidence only.
    let (_tmp, root) = foreign_fixture(&[("README.md", "# fx\n")]);
    fs::write(
        root.as_std_path().join("package.json"),
        [0xffu8, 0xfe, 0x00],
    )
    .expect("write binary package.json");
    let profile = crate::platform::repository::detect_repository(root.as_std_path());
    assert_eq!(
        FastEcosystem::for_repository(&profile, absent, root.as_std_path()),
        node,
        "non-UTF-8 package.json: {profile:?}"
    );

    // Profiles built by hand: the disk decides.
    let (_tmp, root) = foreign_fixture(&[("package.json", "{}\n")]);
    assert_eq!(
        FastEcosystem::for_repository(&node_profile(), absent, root.as_std_path()),
        node,
        "node_profile with package.json"
    );
    assert_eq!(
        FastEcosystem::for_mapped_source(&node_profile(), absent),
        None
    );
    let (_tmp, root) = foreign_fixture(&[("README.md", "# fx\n")]);
    assert_eq!(
        FastEcosystem::for_repository(&node_profile(), absent, root.as_std_path()),
        None,
        "node_profile without package.json"
    );
    let (_tmp, root) = foreign_fixture(&[("package.json/x", "x\n")]);
    assert_eq!(
        FastEcosystem::for_repository(&node_profile(), absent, root.as_std_path()),
        None,
        "node_profile with a package.json folder"
    );

    #[cfg(unix)]
    node_selector_symlink_rows();
}

#[cfg(unix)]
fn node_selector_symlink_rows() {
    use super::ecosystem::FastEcosystem;
    use super::embedded::RustCrates;
    let absent = RustCrates::Absent;

    let (_tmp, root) = foreign_fixture(&[("real/package.json", "{}\n")]);
    std::os::unix::fs::symlink("real/package.json", root.as_std_path().join("package.json"))
        .expect("symlink package.json");
    let profile = crate::platform::repository::detect_repository(root.as_std_path());
    assert_eq!(
        FastEcosystem::for_repository(&profile, absent, root.as_std_path()),
        None,
        "symlinked package.json: {profile:?}"
    );

    for name in [
        "Cargo.toml",
        "deno.json",
        "deno.jsonc",
        "pyproject.toml",
        "go.mod",
    ] {
        let (_tmp, root) = foreign_fixture(&[("package.json", "{}\n")]);
        std::os::unix::fs::symlink("missing-target", root.as_std_path().join(name))
            .expect("dangling symlink");
        let profile = crate::platform::repository::detect_repository(root.as_std_path());
        assert_eq!(
            FastEcosystem::for_repository(&profile, absent, root.as_std_path()),
            None,
            "dangling {name}: {profile:?}"
        );
    }
}

#[test]
fn node_fast_planner_fails_closed_without_package_json_and_selection() {
    let bad = format!("{NODE_BAD_MANIFEST}; {NODE_REMEDY}");
    let packet = packet_with_paths(&["src/a.js"]);
    let oversize = node_padded_manifest(1_048_577);

    let (_tmp, root) = foreign_fixture(&[("src/a.js", "// x\n")]);
    assert_eq!(
        super::node::plan_fast_steps(&packet, root.as_std_path()),
        Err(bad.clone()),
        "no package.json"
    );
    let (_tmp, root) = foreign_fixture(&[("package.json/x", "x\n")]);
    assert_eq!(
        super::node::plan_fast_steps(&packet, root.as_std_path()),
        Err(bad.clone()),
        "package.json folder"
    );
    for (label, body) in [
        ("malformed", "{\n"),
        ("array", "[]\n"),
        ("over 1 MiB", oversize.as_str()),
    ] {
        let (_tmp, root) = foreign_fixture(&[("package.json", body)]);
        assert_eq!(
            super::node::plan_fast_steps(&packet, root.as_std_path()),
            Err(bad.clone()),
            "{label}"
        );
    }

    let no_source = format!("{NODE_NO_SOURCE}; {NODE_REMEDY}");
    let boundary = node_padded_manifest(1_048_576);
    for (label, body) in [
        ("valid", NODE_PKG_TEST),
        ("exactly 1 MiB", boundary.as_str()),
    ] {
        let (_tmp, root) = foreign_fixture(&[("package.json", body)]);
        assert_eq!(
            super::node::plan_fast_steps(&ImpactPacket::default(), root.as_std_path()),
            Err(no_source.clone()),
            "{label}"
        );
    }
}

// ---- 0701: Vitest fast planner ----
// Push 1: pins. Each passes on the base and must pass unchanged after the change.

const VITEST_PKG_RUN: &str = "{\"name\":\"fx\",\"scripts\":{\"test\":\"vitest run\"}}\n";

fn vitest_fixture(
    package_json: &str,
    version: &str,
    files: &[&str],
) -> (tempfile::TempDir, camino::Utf8PathBuf) {
    let mut entries: Vec<(String, String)> = vec![
        ("package.json".to_string(), package_json.to_string()),
        (
            "node_modules/vitest/package.json".to_string(),
            format!("{{\"name\":\"vitest\",\"version\":\"{version}\"}}\n"),
        ),
        (
            "node_modules/vitest/vitest.mjs".to_string(),
            "// x\n".to_string(),
        ),
    ];
    entries.extend(
        files
            .iter()
            .map(|path| ((*path).to_string(), "// x\n".to_string())),
    );
    const SETTINGS_NAMES: [&str; 12] = [
        "vitest.config.ts",
        "vitest.config.mts",
        "vitest.config.cts",
        "vitest.config.js",
        "vitest.config.mjs",
        "vitest.config.cjs",
        "vite.config.ts",
        "vite.config.mts",
        "vite.config.cts",
        "vite.config.js",
        "vite.config.mjs",
        "vite.config.cjs",
    ];
    if version == "4.1.12" && !files.iter().any(|path| SETTINGS_NAMES.contains(path)) {
        entries.push((
            "vitest.config.ts".to_string(),
            "export default {};\n".to_string(),
        ));
    }
    let pairs: Vec<(&str, &str)> = entries
        .iter()
        .map(|(path, body)| (path.as_str(), body.as_str()))
        .collect();
    foreign_fixture(&pairs)
}

#[test]
fn vitest_pin_other_test_scripts_stay_refused() {
    for script in [
        "vitest run --coverage",
        "vitest --watch",
        "npx vitest",
        "cross-env CI=1 vitest run",
        "vitest run --reporter=dot",
        "vitest run --config ci.config.ts",
        "vitest --config=ci.config.ts",
        "vitest related",
        "vitest  run",
        "jest",
        "mocha --recursive",
        "ava",
    ] {
        let package = format!("{{\"scripts\":{{\"test\":\"{script}\"}}}}");
        let (_tmp, root) = vitest_fixture(&package, "5.1.2", &["src/a.js", "src/a.test.js"]);
        let plan = deno_plan(
            &root,
            vec![node_change("src/a.js")],
            &node_script_profile(),
            false,
        );
        assert_node_refused(&plan, NODE_NO_RUNNER, script);
    }
}

#[test]
fn vitest_pin_node_builtin_classification_not_widened() {
    let (_tmp, root) = node_fixture(&["src/a.js", "src/a.test.js", "vite.config.js"]);
    for path in [
        "src/b.ts",
        "src/b.mts",
        "src/b.cts",
        "src/b.tsx",
        "src/b.jsx",
        "src/b.d.ts",
        "src/b.vue",
    ] {
        let plan = node_plan(&root, vec![node_change("src/a.js"), node_change(path)]);
        assert_node_refused(&plan, &node_unowned(path), path);
    }
    let plan = node_plan(&root, vec![node_change("vite.config.js")]);
    assert_node_refused(
        &plan,
        &node_no_test_trigger("vite.config.js"),
        "vite.config.js",
    );
    for path in ["README.md", "docs/guide.md", "docs/logo.png"] {
        assert!(super::node::is_cheap_document(Path::new(path)), "{path}");
    }
    for path in [
        "src/a.js",
        "src/a.ts",
        "vite.config.ts",
        "package.json",
        "docs/notes.txt",
        ".gitignore",
    ] {
        assert!(!super::node::is_cheap_document(Path::new(path)), "{path}");
    }
}

#[test]
fn vitest_full_pin_project_full_plan_unchanged() {
    let package = "{\"scripts\":{\"test\":\"vitest run\",\"lint\":\"x\",\"test:ci\":\"x\",\"build\":\"x\"}}\n";
    let (_tmp, root) = vitest_fixture(package, "5.1.2", &["src/a.js"]);
    let profile = node_profile();

    let plan = deno_plan(&root, vec![node_change("src/a.js")], &profile, true);
    assert!(!plan.refused, "{plan:?}");
    let want = [
        "git diff --cached --check",
        "git diff --check",
        "npm run build",
        "npm run lint",
        "npm run test:ci",
    ];
    assert_eq!(node_sorted_commands(&plan), want, "{plan:?}");
    for command in commands(&plan) {
        assert!(!command.starts_with("node "), "{command}");
        assert!(!command.contains("vitest"), "{command}");
        assert_ne!(command, "npm run test", "{plan:?}");
    }

    let plan = deno_plan(&root, vec![node_change("src/a.js")], &profile, false);
    assert!(plan.refused, "{plan:?}");
    assert!(plan.steps.is_empty(), "{plan:?}");
}

#[test]
fn vitest_fast_pin_shared_infrastructure_runs_full_plan() {
    let (_tmp, root) = vitest_fixture(
        VITEST_PKG_RUN,
        "5.1.2",
        &["src/config/settings.js", "src/config/settings.test.js"],
    );
    let profile = node_script_profile();
    let plan = deno_plan(
        &root,
        deno_changes(&["src/config/settings.js"]),
        &profile,
        false,
    );
    assert!(!plan.refused, "{plan:?}");
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_running_full("shared infrastructure touched")),
        "{plan:?}"
    );
    let full = py_full_plan(
        &root,
        &profile,
        &Rules::default(),
        &crate::config::model::VerifyConfig::default(),
        &[],
    );
    assert_eq!(commands(&plan), commands(&full), "{plan:?}");
    for command in commands(&plan) {
        assert!(!command.contains("vitest"), "{command}");
    }
}

#[test]
fn vitest_fast_pin_documents_only_packet_plans_no_step() {
    let (_tmp, root) = vitest_fixture(
        VITEST_PKG_RUN,
        "5.1.2",
        &["README.md", "docs/guide.md", "src/a.js"],
    );
    let profile = node_script_profile();
    for path in ["README.md", "docs/guide.md"] {
        let plan = deno_plan(&root, deno_changes(&[path]), &profile, false);
        assert!(!plan.refused, "{path}: {plan:?}");
        assert!(plan.steps.is_empty(), "{path}: {plan:?}");
        assert_eq!(plan.fallback_reason, None, "{path}: {plan:?}");
    }
    let (_tmp_plain, root_plain) =
        foreign_fixture(&[("package.json", VITEST_PKG_RUN), ("README.md", "# fx\n")]);
    let plan = deno_plan(&root_plain, deno_changes(&["README.md"]), &profile, false);
    assert!(!plan.refused, "{plan:?}");
    assert!(plan.steps.is_empty(), "{plan:?}");
    assert_eq!(plan.fallback_reason, None, "{plan:?}");
}

// ---- 0701: Vitest fast planner probes (push 2; red on purpose) ----

fn vitest_steps(
    root: &camino::Utf8Path,
    changes: Vec<ChangedFile>,
    host_windows: bool,
) -> Result<Vec<VerificationStep>, String> {
    vitest_steps_from(root, root.as_std_path(), changes, host_windows)
}

fn vitest_steps_from(
    root: &camino::Utf8Path,
    cwd: &Path,
    changes: Vec<ChangedFile>,
    host_windows: bool,
) -> Result<Vec<VerificationStep>, String> {
    let packet = ImpactPacket {
        changes,
        ..ImpactPacket::default()
    };
    let host = if host_windows {
        super::node::Host::Windows
    } else {
        super::node::Host::Linux
    };
    super::node::plan_fast_steps_for_host(&packet, root.as_std_path(), host, cwd, None)
}

fn vitest_fixture_under(
    sub: &str,
    package_json: &str,
    version: &str,
    files: &[&str],
) -> (tempfile::TempDir, camino::Utf8PathBuf) {
    let mut entries: Vec<(String, String)> = vec![
        (format!("{sub}/package.json"), package_json.to_string()),
        (
            format!("{sub}/node_modules/vitest/package.json"),
            format!("{{\"name\":\"vitest\",\"version\":\"{version}\"}}\n"),
        ),
        (
            format!("{sub}/node_modules/vitest/vitest.mjs"),
            "// x\n".to_string(),
        ),
    ];
    entries.extend(
        files
            .iter()
            .map(|path| (format!("{sub}/{path}"), "// x\n".to_string())),
    );
    let pairs: Vec<(&str, &str)> = entries
        .iter()
        .map(|(path, body)| (path.as_str(), body.as_str()))
        .collect();
    let (tmp, _root) = foreign_fixture(&pairs);
    let root = camino::Utf8PathBuf::from_path_buf(tmp.path().join(sub)).expect("utf8 temp");
    (tmp, root)
}

const VT_NO_RUNNER: &str = "package.json has no `test` script, or it is the npm placeholder or anything other than exactly `node --test`, `vitest run`, `vitest` or `mocha`, so fast scope cannot tell which test files cover a change";

const VT_LIFECYCLE: &str = "package.json has a `pretest` or `posttest` script, which npm runs around `test` and a direct `node --test`, `vitest run`, `vitest` or `mocha` run would skip";

fn vt1() -> String {
    format!(
        "Vitest is not installed in node_modules at the repository root (node_modules/vitest/package.json must name vitest and give a version written MAJOR.MINOR.PATCH such as 5.1.2, and node_modules/vitest/vitest.mjs must exist), so fast scope cannot start it (install the project's dependencies); {NODE_REMEDY}"
    )
}

fn vt2(version: &str) -> String {
    format!(
        "the installed Vitest is {version}; fast scope plans only these Vitest releases: 4.1.12, 5.1.2; {NODE_REMEDY}"
    )
}

fn vt3() -> String {
    format!(
        "the installed Vitest (node_modules/vitest) resolves to a place outside the repository, which fast scope does not start; {NODE_REMEDY}"
    )
}

fn vt4(list: &str) -> String {
    format!(
        "changed Vitest or Vite configuration file(s) that change how every test runs, which fast scope cannot judge: {list}; {NODE_REMEDY}"
    )
}

fn vt5(list: &str) -> String {
    format!(
        "changed Node file(s) that are deleted, renamed away or not regular files, so Vitest cannot find the tests that import them: {list}; {NODE_REMEDY}"
    )
}

fn vt6(count: usize) -> String {
    format!(
        "too many changed files for one Vitest run each ({count} files, limit 4); {NODE_REMEDY}"
    )
}

fn vt7() -> String {
    format!(
        "fast scope plans Vitest only on a Windows host, the only host where it was observed; {NODE_REMEDY}"
    )
}

fn vt8(root: &Path, cwd: &Path) -> String {
    let root_text = dunce::canonicalize(root)
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| root.display().to_string());
    let cwd_text = if cwd.as_os_str().is_empty() {
        "<unknown folder>".to_string()
    } else {
        dunce::canonicalize(cwd)
            .map(|path| path.display().to_string())
            .unwrap_or_else(|_| cwd.display().to_string())
    };
    format!(
        "ledgerful verify is running from {cwd_text}, not from the repository root {root_text}; fast scope starts Vitest in the folder it was launched from, so it plans Vitest only when launched from the repository root (run it from {root_text}); {NODE_REMEDY}"
    )
}

fn vt9(file: &str) -> String {
    format!(
        "the Vitest settings file {file} mentions `mergeReports`, a setting that makes Vitest replay saved results instead of running tests, so fast scope cannot show that any test ran; use the full check with your own [[verify.steps]] instead; {NODE_REMEDY}"
    )
}

fn vt10(file: &str) -> String {
    format!(
        "the Vitest settings file {file} could not be read as UTF-8 text of at most 1 MiB, so fast scope cannot tell whether it makes Vitest replay saved results instead of running tests; use the full check with your own [[verify.steps]] instead; {NODE_REMEDY}"
    )
}

struct FixtureCwdGuard {
    previous: PathBuf,
}

impl FixtureCwdGuard {
    fn set(path: &Path) -> FixtureCwdGuard {
        let previous = std::env::current_dir().expect("current dir");
        std::env::set_current_dir(path).expect("set current dir");
        FixtureCwdGuard { previous }
    }
}

impl Drop for FixtureCwdGuard {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.previous);
    }
}

#[test]
fn vitest_fast_one_step_per_changed_file_exact_command() {
    for version in ["5.1.2", "4.1.12"] {
        let (_tmp, root) = vitest_fixture(
            VITEST_PKG_RUN,
            version,
            &["src/a.js", "src/b.ts", "src/a.test.js"],
        );
        let steps = vitest_steps(
            &root,
            vec![
                node_change("src/b.ts"),
                node_change("src/a.js"),
                node_change("src/a.js"),
            ],
            true,
        )
        .unwrap_or_else(|error| panic!("{version}: {error}"));
        assert_eq!(steps.len(), 2, "{version}: {steps:?}");
        let cache_flag = if version == "5.1.2" {
            " --fsModuleCache=false"
        } else {
            ""
        };
        let literal = |file: &str, ordinal: usize| {
            format!(
                "node node_modules/vitest/vitest.mjs related {file} --run --passWithNoTests=false --update=none --testNamePattern=. --clearCache=false --no-listTags --standalone=false --dangerouslyIgnoreUnhandledErrors=false --allowOnly=false{cache_flag} --reporter=default --reporter=json --outputFile=.ledgerful/tmp/runner-reports/vitest-{ordinal}.json --reporter=./.ledgerful/tmp/runner-reports/reporter-{ordinal}.mjs"
            )
        };
        for (index, (file, ordinal)) in [("src/a.js", 1), ("src/b.ts", 2)].into_iter().enumerate() {
            let step = &steps[index];
            assert_eq!(step.command, literal(file, ordinal), "{version} {file}");
            assert_eq!(step.timeout_secs, 100, "{version} {file}");
            assert_eq!(
                step.description,
                format!("vitest related {file}"),
                "{version} {file}"
            );
            assert!(!step.shell, "{version} {file}");
            assert_eq!(
                step.budget_source.as_deref(),
                Some("auto"),
                "{version} {file}"
            );
            let policy = crate::platform::process_policy::ProcessPolicy::default();
            let prepared = crate::verify::runner::prepare_rule_step(step, false, &policy)
                .expect("prepare_rule_step accepts the planned command");
            assert_eq!(
                prepared.execution_mode,
                crate::verify::runner::ExecutionMode::Direct,
                "{version} {file}"
            );
            assert_eq!(prepared.executable, "node", "{version} {file}");
            assert_eq!(
                prepared.args[0], "node_modules/vitest/vitest.mjs",
                "{version} {file}"
            );
            assert_eq!(prepared.args[1], "related", "{version} {file}");
            assert_eq!(prepared.args[2], file, "{version} {file}");
            assert!(
                prepared.args.iter().all(|arg| !arg.is_empty()),
                "{version} {file}: {:?}",
                prepared.args
            );
            let last = format!("--reporter=./.ledgerful/tmp/runner-reports/reporter-{ordinal}.mjs");
            assert_eq!(
                prepared.args.last().map(String::as_str),
                Some(last.as_str()),
                "{version} {file}"
            );
        }
    }
}

#[test]
fn vitest_fast_install_check_and_version_table() {
    for version in ["5.1.2", "4.1.12"] {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, version, &["src/a.js"]);
        let steps = vitest_steps(&root, vec![node_change("src/a.js")], true)
            .unwrap_or_else(|error| panic!("{version}: {error}"));
        assert_eq!(steps.len(), 1, "{version}: {steps:?}");
        assert!(
            steps[0]
                .command
                .starts_with("node node_modules/vitest/vitest.mjs related src/a.js "),
            "{version}: {}",
            steps[0].command
        );
    }
    for version in [
        "5.1.1", "5.1.3", "5.2.0", "5.0.0", "4.1.11", "4.1.13", "4.0.0", "3.2.7", "6.0.0", "1.0.0",
    ] {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, version, &["src/a.js"]);
        let error = vitest_steps(&root, vec![node_change("src/a.js")], true)
            .expect_err("unsupported release must be refused");
        assert_eq!(error, vt2(version), "{version}");
    }
    let expect_vt1 = |label: &str, root: &camino::Utf8Path| {
        let error = vitest_steps(root, vec![node_change("src/a.js")], true)
            .expect_err("expected VT1 refusal");
        assert_eq!(error, vt1(), "{label}");
    };
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::remove_dir_all(root.join("node_modules/vitest")).unwrap();
        expect_vt1("no node_modules/vitest", &root);
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::remove_file(root.join("node_modules/vitest/package.json")).unwrap();
        expect_vt1("no package.json inside vitest", &root);
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::write(root.join("node_modules/vitest/package.json"), "{ not json").unwrap();
        expect_vt1("non-JSON body", &root);
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::write(root.join("node_modules/vitest/package.json"), "[]\n").unwrap();
        expect_vt1("JSON array", &root);
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        let prefix = "{\"name\":\"vitest\",\"version\":\"5.1.2\",\"pad\":\"";
        let suffix = "\"}";
        let padded = format!(
            "{prefix}{}{suffix}",
            "a".repeat(1_048_577 - prefix.len() - suffix.len())
        );
        assert_eq!(padded.len(), 1_048_577);
        fs::write(root.join("node_modules/vitest/package.json"), &padded).unwrap();
        expect_vt1("over 1 MiB", &root);
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::write(
            root.join("node_modules/vitest/package.json"),
            "{\"name\":\"vite\",\"version\":\"5.1.2\"}\n",
        )
        .unwrap();
        expect_vt1("name vite", &root);
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::write(
            root.join("node_modules/vitest/package.json"),
            "{\"name\":\"vitest\"}\n",
        )
        .unwrap();
        expect_vt1("no version", &root);
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::write(
            root.join("node_modules/vitest/package.json"),
            "{\"name\":\"vitest\",\"version\":5}\n",
        )
        .unwrap();
        expect_vt1("version not a string", &root);
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::remove_file(root.join("node_modules/vitest/vitest.mjs")).unwrap();
        expect_vt1("vitest.mjs absent", &root);
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::remove_file(root.join("node_modules/vitest/vitest.mjs")).unwrap();
        fs::create_dir(root.join("node_modules/vitest/vitest.mjs")).unwrap();
        expect_vt1("vitest.mjs a folder", &root);
    }
    for version in [
        "5.1",
        "5.1.2.1",
        "05.1.2",
        "5.01.2",
        "5.1.02",
        " 5.1.2",
        "5.1.2 ",
        "v5.1.2",
        "5.1.2-rc.1",
        "5.1.2+build",
        "99999999999999999999.0.0",
        "1000000000.0.0",
        "",
    ] {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, version, &["src/a.js"]);
        expect_vt1(version, &root);
    }
}

#[test]
fn vitest_fast_script_recognition_table() {
    let files = ["src/a.js", "src/a.test.js"];
    for package_json in [
        "{\"scripts\":{\"test\":\"vitest run\"}}\n",
        "{\"scripts\":{\"test\":\"  vitest run  \"}}\n",
        "{\"scripts\":{\"test\":\"vitest\"}}\n",
        "{\"scripts\":{\"test\":\"\\tvitest\\n\"}}\n",
    ] {
        let (_tmp, root) = vitest_fixture(package_json, "5.1.2", &files);
        let steps = vitest_steps(&root, vec![node_change("src/a.js")], true)
            .unwrap_or_else(|error| panic!("{package_json:?}: {error}"));
        assert_eq!(steps.len(), 1, "{package_json:?}: {steps:?}");
        assert!(
            steps[0]
                .command
                .starts_with("node node_modules/vitest/vitest.mjs related src/a.js "),
            "{package_json:?}: {}",
            steps[0].command
        );
    }
    let no_runner = format!("{VT_NO_RUNNER}; {NODE_REMEDY}");
    for package_json in [
        "{\"scripts\":{\"test\":\"vitest run --coverage\"}}\n",
        "{\"scripts\":{\"test\":\"vitest run --config ci.config.ts\"}}\n",
        "{\"scripts\":{\"test\":\"vitest --config=ci.config.ts\"}}\n",
        "{\"scripts\":{\"test\":\"vitest  run\"}}\n",
        "{\"scripts\":{\"test\":\"vitest run;\"}}\n",
        "{\"scripts\":{\"test\":\"npx vitest run\"}}\n",
        "{\"scripts\":{\"test\":\"vitest watch\"}}\n",
        "{\"scripts\":{\"test\":\"vitest related\"}}\n",
        "{\"scripts\":{\"test\":\"jest\"}}\n",
        "{\"scripts\":{\"test\":\"mocha --recursive\"}}\n",
        "{\"scripts\":{\"test\":\"ava\"}}\n",
        "{\"scripts\":{}}\n",
        "{\"scripts\":{\"test\":123}}\n",
    ] {
        let (_tmp, root) = vitest_fixture(package_json, "5.1.2", &files);
        let error = vitest_steps(&root, vec![node_change("src/a.js")], true)
            .expect_err("script must be refused");
        assert_eq!(error, no_runner, "{package_json}");
    }
    let lifecycle = format!("{VT_LIFECYCLE}; {NODE_REMEDY}");
    for package_json in [
        "{\"scripts\":{\"test\":\"vitest run\",\"pretest\":\"x\"}}\n",
        "{\"scripts\":{\"test\":\"vitest run\",\"posttest\":\"x\"}}\n",
        "{\"scripts\":{\"test\":\"vitest\",\"pretest\":\"x\"}}\n",
        "{\"scripts\":{\"test\":\"vitest\",\"posttest\":\"x\"}}\n",
    ] {
        let (_tmp, root) = vitest_fixture(package_json, "5.1.2", &files);
        let error = vitest_steps(&root, vec![node_change("src/a.js")], true)
            .expect_err("lifecycle script must be refused");
        assert_eq!(error, lifecycle, "{package_json}");
    }
    let (_tmp, root) = vitest_fixture(NODE_PKG_TEST, "5.1.2", &files);
    let steps = vitest_steps(&root, vec![node_change("src/a.js")], true)
        .expect("node --test still plans with Vitest installed");
    assert_eq!(steps.len(), 1, "{steps:?}");
    assert_eq!(steps[0].command, "node --test src/a.test.js");
}

#[test]
fn vitest_fast_path_classification_table() {
    let literal = |file: &str| {
        format!(
            "node node_modules/vitest/vitest.mjs related {file} --run --passWithNoTests=false --update=none --testNamePattern=. --clearCache=false --no-listTags --standalone=false --dangerouslyIgnoreUnhandledErrors=false --allowOnly=false --fsModuleCache=false --reporter=default --reporter=json --outputFile=.ledgerful/tmp/runner-reports/vitest-1.json --reporter=./.ledgerful/tmp/runner-reports/reporter-1.mjs"
        )
    };
    for path in [
        "src/a.js",
        "src/a.mjs",
        "src/a.cjs",
        "src/a.jsx",
        "src/a.ts",
        "src/a.mts",
        "src/a.cts",
        "src/a.tsx",
        "src/a.test.ts",
        "tests/c.test.js",
    ] {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &[path]);
        let steps = vitest_steps(&root, vec![node_change(path)], true)
            .unwrap_or_else(|error| panic!("{path}: {error}"));
        assert_eq!(steps.len(), 1, "{path}: {steps:?}");
        assert_eq!(steps[0].command, literal(path), "{path}");
    }
    for path in [
        "src/a.d.ts",
        "src/a.d.mts",
        "src/a.d.cts",
        "src/a.D.ts",
        "Node_Modules/x/y.js",
        "Node_Modules/x/y.ts",
        "src/a.vue",
        "src/a.svelte",
        "src/a.json",
        "src/a.snap",
        "src/a.css",
        ".env",
        ".hidden/x.ts",
        "node_modules/x/y.js",
        "src/A.JS",
    ] {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        let error = vitest_steps(&root, vec![node_change(path)], true)
            .expect_err("unowned path must be refused");
        assert_eq!(
            error,
            format!("{}; {NODE_REMEDY}", node_unowned(path)),
            "{path}"
        );
    }
    for path in [
        "vite.config.ts",
        "vite.config.js",
        "vitest.config.mts",
        "vitest.workspace.ts",
        "vitest.projects.ts",
        "vitest.setup.ts",
        "vite.custom.config.ts",
        "vitest.unit.config.js",
        "sub/vitest.config.js",
        "Vitest.config.ts",
        "Vite.Config.js",
        "VITEST.setup.ts",
        "Vitest.Workspace.ts",
        "vitest.Projects.ts",
        "vitest.unit.e2e.config.ts",
    ] {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &[path]);
        let error = vitest_steps(&root, vec![node_change(path)], true)
            .expect_err("config path must be refused");
        assert_eq!(error, vt4(path), "{path}");
    }
    let (_tmp, root) = vitest_fixture(
        VITEST_PKG_RUN,
        "5.1.2",
        &["src/a.js", "README.md", "docs/guide.md"],
    );
    let steps = vitest_steps(
        &root,
        vec![
            node_change("src/a.js"),
            node_change("README.md"),
            node_change("docs/guide.md"),
        ],
        true,
    )
    .unwrap_or_else(|error| panic!("documents beside a source: {error}"));
    assert_eq!(steps.len(), 1, "{steps:?}");
    assert_eq!(steps[0].command, literal("src/a.js"));
    for path in ["README.md", "docs/guide.md", "docs/logo.png"] {
        assert!(super::node::is_cheap_document(Path::new(path)), "{path}");
    }
    for path in [
        "src/a.ts",
        "vite.config.ts",
        "package.json",
        "docs/notes.txt",
        ".gitignore",
    ] {
        assert!(!super::node::is_cheap_document(Path::new(path)), "{path}");
    }
}

#[test]
fn vitest_fast_deleted_renamed_and_non_regular_files_table() {
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        let error = vitest_steps(&root, vec![node_change("src/gone.js")], true)
            .expect_err("missing source must be refused");
        assert_eq!(error, vt5("src/gone.js"));
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        let steps = vitest_steps(
            &root,
            vec![
                node_change("src/gone.test.js"),
                node_change("src/x.spec.ts"),
                node_change("src/a.js"),
            ],
            true,
        )
        .unwrap_or_else(|error| panic!("deleted tests beside source: {error}"));
        assert_eq!(steps.len(), 1, "{steps:?}");
        assert!(steps[0].command.contains(" related src/a.js "), "{steps:?}");
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &[]);
        let error = vitest_steps(&root, vec![node_change("src/gone.test.js")], true)
            .expect_err("lone deleted test must be refused");
        assert_eq!(error, format!("{NODE_NO_SOURCE}; {NODE_REMEDY}"));
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/new.js"]);
        let error = vitest_steps(
            &root,
            vec![py_change("src/new.js", "Renamed", Some("src/old.js"))],
            true,
        )
        .expect_err("rename from a source must be refused");
        assert_eq!(error, vt5("src/old.js"));
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/new.js"]);
        let steps = vitest_steps(
            &root,
            vec![py_change("src/new.js", "Renamed", Some("src/old.test.js"))],
            true,
        )
        .unwrap_or_else(|error| panic!("rename from a test: {error}"));
        assert_eq!(steps.len(), 1, "{steps:?}");
        assert!(
            steps[0].command.contains(" related src/new.js "),
            "{steps:?}"
        );
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &[]);
        fs::create_dir_all(root.join("src/dir.js")).unwrap();
        let error = vitest_steps(&root, vec![node_change("src/dir.js")], true)
            .expect_err("a folder at a code path must be refused");
        assert_eq!(error, vt5("src/dir.js"));
    }
}

#[test]
fn vitest_fast_file_count_cap_boundary() {
    let four = ["src/a.js", "src/b.js", "src/c.js", "src/d.js"];
    let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &four);
    let changes: Vec<ChangedFile> = four.iter().map(|path| node_change(path)).collect();
    let steps = vitest_steps(&root, changes, true).unwrap_or_else(|error| panic!("four: {error}"));
    assert_eq!(steps.len(), 4, "{steps:?}");
    let five = ["src/a.js", "src/b.js", "src/c.js", "src/d.js", "src/e.js"];
    let (_tmp_five, root_five) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &five);
    let changes: Vec<ChangedFile> = five.iter().map(|path| node_change(path)).collect();
    let error = vitest_steps(&root_five, changes, true).expect_err("five files must be refused");
    assert_eq!(error, vt6(5));
    let steps = vitest_steps(
        &root,
        vec![
            node_change("src/a.js"),
            node_change("src/a.js"),
            node_change("src/b.js"),
            node_change("src/c.js"),
            node_change("src/d.js"),
        ],
        true,
    )
    .unwrap_or_else(|error| panic!("duplicate path counts once: {error}"));
    assert_eq!(steps.len(), 4, "{steps:?}");
    let steps = vitest_steps(
        &root,
        vec![
            node_change("src/a.js"),
            py_change("src/a.js", "Renamed", Some("src/old.test.js")),
            node_change("src/b.js"),
            node_change("src/c.js"),
            node_change("src/d.js"),
        ],
        true,
    )
    .unwrap_or_else(|error| panic!("rename to a changed path counts once: {error}"));
    assert_eq!(steps.len(), 4, "{steps:?}");
    let steps = vitest_steps(
        &root,
        vec![
            node_change("src/a.js"),
            node_change("src/b.js"),
            node_change("src/c.js"),
            node_change("src/d.js"),
            node_change("src/gone.test.js"),
            node_change("src/x.spec.ts"),
            node_change("README.md"),
            node_change("docs/guide.md"),
            py_change("docs/new.md", "Renamed", Some("docs/old.md")),
        ],
        true,
    )
    .unwrap_or_else(|error| {
        panic!("deleted tests, documents and document renames do not count: {error}")
    });
    assert_eq!(steps.len(), 4, "{steps:?}");
    let steps = vitest_steps(
        &root_five,
        vec![
            node_change("src/a.js"),
            node_change("src/b.js"),
            node_change("src/c.js"),
            node_change("src/d.js"),
            node_change("src/e.js"),
            node_change("src/gone.js"),
        ],
        true,
    )
    .expect_err("VT5 beats VT6");
    assert_eq!(steps, vt5("src/gone.js"));
    let (_tmp_empty, root_empty) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &[]);
    let error = vitest_steps(
        &root_empty,
        vec![
            node_change("src/a.test.js"),
            node_change("src/b.test.js"),
            node_change("src/c.test.js"),
            node_change("src/d.test.js"),
            node_change("src/e.test.js"),
        ],
        true,
    )
    .expect_err("five deleted test files leave nothing to run");
    assert_eq!(error, format!("{NODE_NO_SOURCE}; {NODE_REMEDY}"));
}

#[test]
fn vitest_fast_shared_refusals_apply_table() {
    let refusal = |trigger: &str| format!("{trigger}; {NODE_REMEDY}");
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::write(root.join("package.json"), "{\n").unwrap();
        let error = vitest_steps(&root, vec![node_change("src/a.js")], true)
            .expect_err("unreadable manifest must be refused");
        assert_eq!(error, refusal(NODE_BAD_MANIFEST));
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        let error = vitest_steps(&root, vec![node_change("a/\u{1}x.js")], true)
            .expect_err("control character must be refused");
        let expected = format!(
            "changed path(s) contain control characters: {}; {NODE_REMEDY}",
            "a/\\u{1}x.js"
        );
        assert_eq!(error, expected);
    }
    for lock in ["package-lock.json", "yarn.lock", "bun.lock"] {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js", lock]);
        let error = vitest_steps(
            &root,
            vec![node_change("src/a.js"), node_change(lock)],
            true,
        )
        .expect_err("manifest/lockfile must be refused");
        assert_eq!(error, refusal(&node_manifest(lock)), "{lock}");
    }
    for path in [".gitignore", ".nvmrc"] {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js", path]);
        let error = vitest_steps(
            &root,
            vec![node_change("src/a.js"), node_change(path)],
            true,
        )
        .expect_err("unowned path must be refused");
        assert_eq!(error, refusal(&node_unowned(path)), "{path}");
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js", "src/a b.js"]);
        let error = vitest_steps(&root, vec![node_change("src/a b.js")], true)
            .expect_err("special character path must be refused");
        assert_eq!(error, refusal(&node_special("src/a b.js")));
    }
    {
        let (_tmp, root) =
            vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["pkg/a.js", "pkg/package.json"]);
        let error = vitest_steps(&root, vec![node_change("pkg/a.js")], true)
            .expect_err("nested package must be refused");
        assert_eq!(error, format!("{NODE_NESTED}: pkg/a.js; {NODE_REMEDY}"));
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["vite.config.ts"]);
        fs::remove_dir_all(root.join("node_modules/vitest")).unwrap();
        let error = vitest_steps(&root, vec![node_change("vite.config.ts")], true)
            .expect_err("install check comes before path facts");
        assert_eq!(error, vt1());
    }
    {
        let (_tmp, root) =
            vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["vite.config.ts", "src/a.vue"]);
        let error = vitest_steps(
            &root,
            vec![node_change("src/a.vue"), node_change("vite.config.ts")],
            true,
        )
        .expect_err("unowned path beats config");
        assert_eq!(error, refusal(&node_unowned("src/a.vue")));
    }
    {
        let (_tmp, root) =
            vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["vite.config.ts", "src/a b.js"]);
        let error = vitest_steps(
            &root,
            vec![node_change("vite.config.ts"), node_change("src/a b.js")],
            true,
        )
        .expect_err("config beats special characters");
        assert_eq!(error, vt4("vite.config.ts"));
    }
    {
        let five = ["src/a.js", "src/b.js", "src/c.js", "src/d.js", "src/e.js"];
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &five);
        let mut changes: Vec<ChangedFile> = five.iter().map(|path| node_change(path)).collect();
        changes.push(node_change("src/gone.js"));
        let error = vitest_steps(&root, changes, true).expect_err("VT5 beats VT6");
        assert_eq!(error, vt5("src/gone.js"));
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js", "src/a.vue"]);
        fs::write(
            root.join("vitest.config.ts"),
            "export default { test: { mergeReports: \"blobs\" } };\n",
        )
        .unwrap();
        let error = vitest_steps(&root, vec![node_change("src/a.vue")], true)
            .expect_err("settings mention beats unowned path");
        assert_eq!(error, vt9("vitest.config.ts"));
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js", "vite.config.ts"]);
        fs::write(
            root.join("vitest.config.ts"),
            "export default { test: { mergeReports: \"blobs\" } };\n",
        )
        .unwrap();
        let error = vitest_steps(&root, vec![node_change("vite.config.ts")], true)
            .expect_err("settings mention beats changed config");
        assert_eq!(error, vt9("vitest.config.ts"));
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js", "src/a b.js"]);
        fs::write(
            root.join("vitest.config.ts"),
            "export default { test: { mergeReports: \"blobs\" } };\n",
        )
        .unwrap();
        let error = vitest_steps(&root, vec![node_change("src/a b.js")], true)
            .expect_err("settings mention beats special path");
        assert_eq!(error, vt9("vitest.config.ts"));
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::remove_dir_all(root.join("node_modules/vitest")).unwrap();
        fs::write(
            root.join("vitest.config.ts"),
            "export default { test: { mergeReports: \"blobs\" } };\n",
        )
        .unwrap();
        let error = vitest_steps(&root, vec![node_change("src/a.js")], true)
            .expect_err("install check beats settings mention");
        assert_eq!(error, vt1());
    }
}

#[test]
fn vitest_fast_fallback_runs_automatic_full_plan_never_vitest() {
    let package = "{\"scripts\":{\"test\":\"vitest run\",\"lint\":\"x\",\"test:ci\":\"x\",\"build\":\"x\"}}\n";
    let (_tmp, root) = vitest_fixture(package, "5.1.2", &["src/a.js", "vite.config.ts"]);
    let _cwd = FixtureCwdGuard::set(root.as_std_path());
    let plan = deno_plan(
        &root,
        vec![node_change("src/a.js"), node_change("vite.config.ts")],
        &node_profile(),
        true,
    );
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_running_full(&vt4("vite.config.ts"))),
        "{plan:?}"
    );
    assert!(!plan.refused, "{plan:?}");
    let want = [
        "git diff --cached --check",
        "git diff --check",
        "npm run build",
        "npm run lint",
        "npm run test:ci",
    ];
    assert_eq!(node_sorted_commands(&plan), want, "{plan:?}");
    for command in commands(&plan) {
        assert!(!command.starts_with("node "), "{command}");
        assert!(!command.contains("vitest"), "{command}");
    }
}

#[cfg(unix)]
#[test]
fn vitest_fast_symlinked_install_and_changed_file() {
    let literal = |file: &str| {
        format!(
            "node node_modules/vitest/vitest.mjs related {file} --run --passWithNoTests=false --update=none --testNamePattern=. --clearCache=false --no-listTags --standalone=false --dangerouslyIgnoreUnhandledErrors=false --allowOnly=false --fsModuleCache=false --reporter=default --reporter=json --outputFile=.ledgerful/tmp/runner-reports/vitest-1.json --reporter=./.ledgerful/tmp/runner-reports/reporter-1.mjs"
        )
    };
    {
        let (_tmp, root) = vitest_fixture_under("repo", VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        let store = root.join("node_modules/.pnpm/vitest@5.1.2/node_modules/vitest");
        fs::create_dir_all(store.parent().unwrap()).unwrap();
        fs::rename(root.join("node_modules/vitest"), &store).unwrap();
        std::os::unix::fs::symlink(
            ".pnpm/vitest@5.1.2/node_modules/vitest",
            root.join("node_modules/vitest"),
        )
        .unwrap();
        let steps = vitest_steps(&root, vec![node_change("src/a.js")], true)
            .unwrap_or_else(|error| panic!("internal link: {error}"));
        assert_eq!(steps.len(), 1, "{steps:?}");
        assert_eq!(steps[0].command, literal("src/a.js"));
    }
    {
        let outside = tempfile::tempdir().unwrap();
        let outside_install = outside.path().join("vitest");
        fs::create_dir_all(&outside_install).unwrap();
        fs::write(
            outside_install.join("package.json"),
            "{\"name\":\"vitest\",\"version\":\"5.1.2\"}\n",
        )
        .unwrap();
        fs::write(outside_install.join("vitest.mjs"), "// x\n").unwrap();
        let (_tmp, root) = vitest_fixture_under("repo", VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::remove_dir_all(root.join("node_modules/vitest")).unwrap();
        std::os::unix::fs::symlink(&outside_install, root.join("node_modules/vitest")).unwrap();
        let error = vitest_steps(&root, vec![node_change("src/a.js")], true)
            .expect_err("outside link must be refused");
        assert_eq!(error, vt3());
    }
    {
        let (_tmp, root) = vitest_fixture_under("repo", VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        let sibling = root.as_std_path().parent().unwrap().join("repo-evil");
        let sibling_install = sibling.join("vitest");
        fs::create_dir_all(&sibling_install).unwrap();
        fs::write(
            sibling_install.join("package.json"),
            "{\"name\":\"vitest\",\"version\":\"5.1.2\"}\n",
        )
        .unwrap();
        fs::write(sibling_install.join("vitest.mjs"), "// x\n").unwrap();
        fs::remove_dir_all(root.join("node_modules/vitest")).unwrap();
        std::os::unix::fs::symlink(&sibling_install, root.join("node_modules/vitest")).unwrap();
        let error = vitest_steps(&root, vec![node_change("src/a.js")], true)
            .expect_err("string-prefix sibling link must be refused");
        assert_eq!(error, vt3());
    }
    {
        let (_tmp, root) = vitest_fixture_under("repo", VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        std::os::unix::fs::symlink(root.join("src/a.js"), root.join("src/link.js")).unwrap();
        let error = vitest_steps(&root, vec![node_change("src/link.js")], true)
            .expect_err("symlinked code file must be refused");
        assert_eq!(error, vt5("src/link.js"));
    }
    for (entry, to_outside, label) in [
        ("package.json", true, "package.json link outside"),
        ("vitest.mjs", true, "vitest.mjs link outside"),
        ("package.json", false, "package.json link inside"),
        ("vitest.mjs", false, "vitest.mjs link inside"),
    ] {
        let outside = tempfile::tempdir().unwrap();
        let outside_file = outside.path().join("entry.txt");
        let body = if entry == "package.json" {
            "{\"name\":\"vitest\",\"version\":\"5.1.2\"}\n"
        } else {
            "// x\n"
        };
        fs::write(&outside_file, body).unwrap();
        let (_tmp, root) = vitest_fixture_under("repo", VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        let target = if to_outside {
            outside_file
        } else {
            let inside = root.join("inside-entry.txt");
            fs::write(&inside, body).unwrap();
            inside.into_std_path_buf()
        };
        let slot = root.join("node_modules/vitest").join(entry);
        fs::remove_file(&slot).unwrap();
        std::os::unix::fs::symlink(&target, slot.as_std_path()).unwrap();
        let result = vitest_steps(&root, vec![node_change("src/a.js")], true);
        if to_outside {
            assert_eq!(
                result.expect_err("outside entry link must be refused"),
                vt3(),
                "{label}"
            );
        } else {
            let steps = result.unwrap_or_else(|error| panic!("{label}: {error}"));
            assert_eq!(steps.len(), 1, "{label}: {steps:?}");
            assert_eq!(steps[0].command, literal("src/a.js"), "{label}");
        }
    }
}

/// `mklink` reads a forward slash as the start of a switch.
#[cfg(windows)]
fn mklink_path(path: &Path) -> String {
    path.to_string_lossy().replace('/', "\\")
}

#[cfg(windows)]
#[test]
fn vitest_fast_windows_link_containment() {
    let make_junction = |link: &Path, target: &Path| {
        let output = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(mklink_path(link))
            .arg(mklink_path(target))
            .output()
            .expect("run mklink");
        assert!(
            output.status.success(),
            "mklink /J {} {} failed: {}",
            link.display(),
            target.display(),
            String::from_utf8_lossy(&output.stderr)
        );
    };
    {
        let (_tmp, root) = vitest_fixture_under("repo", VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        let store = root.join(".store/vitest");
        fs::create_dir_all(store.parent().unwrap()).unwrap();
        fs::rename(root.join("node_modules/vitest"), &store).unwrap();
        let link = root.join("node_modules/vitest");
        make_junction(link.as_std_path(), store.as_std_path());
        let steps = vitest_steps(&root, vec![node_change("src/a.js")], true);
        fs::remove_dir(&link).unwrap();
        let steps = steps.unwrap_or_else(|error| panic!("internal junction: {error}"));
        assert_eq!(steps.len(), 1, "{steps:?}");
    }
    {
        let outside = tempfile::tempdir().unwrap();
        let outside_install = outside.path().join("vitest");
        fs::create_dir_all(&outside_install).unwrap();
        fs::write(
            outside_install.join("package.json"),
            "{\"name\":\"vitest\",\"version\":\"5.1.2\"}\n",
        )
        .unwrap();
        fs::write(outside_install.join("vitest.mjs"), "// x\n").unwrap();
        let (_tmp, root) = vitest_fixture_under("repo", VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        let link = root.join("node_modules/vitest");
        fs::remove_dir_all(&link).unwrap();
        make_junction(link.as_std_path(), &outside_install);
        let result = vitest_steps(&root, vec![node_change("src/a.js")], true);
        fs::remove_dir(&link).unwrap();
        assert_eq!(result.expect_err("outside junction must be refused"), vt3());
    }
    {
        let (_tmp, root) = vitest_fixture_under("repo", VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        let flipped: String = root
            .as_str()
            .chars()
            .map(|ch| {
                if ch.is_ascii_uppercase() {
                    ch.to_ascii_lowercase()
                } else if ch.is_ascii_lowercase() {
                    ch.to_ascii_uppercase()
                } else {
                    ch
                }
            })
            .collect();
        let flipped_root = camino::Utf8PathBuf::from(flipped);
        let result = vitest_steps_from(
            &flipped_root,
            root.as_std_path(),
            vec![node_change("src/a.js")],
            true,
        );
        let steps = result.unwrap_or_else(|error| panic!("case-variant root: {error}"));
        assert_eq!(steps.len(), 1, "{steps:?}");
    }
    {
        let (_tmp, root) = vitest_fixture_under("repo", VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        let verbatim = camino::Utf8PathBuf::from(format!("\\\\?\\{}", root.as_str()));
        let result = vitest_steps_from(
            &verbatim,
            root.as_std_path(),
            vec![node_change("src/a.js")],
            true,
        );
        let steps = result.unwrap_or_else(|error| panic!("verbatim root: {error}"));
        assert_eq!(steps.len(), 1, "{steps:?}");
    }
}

#[test]
fn vitest_fast_host_windows_plans_and_other_hosts_refuse_last() {
    {
        let (_tmp, root) = vitest_fixture(
            VITEST_PKG_RUN,
            "5.1.2",
            &["src/a.js", "src/b.ts", "src/a.test.js"],
        );
        let changes = || {
            vec![
                node_change("src/b.ts"),
                node_change("src/a.js"),
                node_change("src/a.js"),
            ]
        };
        let steps = vitest_steps(&root, changes(), true)
            .unwrap_or_else(|error| panic!("windows host plan: {error}"));
        assert_eq!(steps.len(), 2, "{steps:?}");
        let error = vitest_steps(&root, changes(), false).expect_err("other host must refuse");
        assert_eq!(error, vt7());
    }
    let check_both =
        |label: &str, root: &camino::Utf8Path, changes: Vec<ChangedFile>, expected: &str| {
            let on = vitest_steps(root, changes.clone(), true).expect_err(label);
            let off = vitest_steps(root, changes, false).expect_err(label);
            assert_eq!(on, expected, "{label} (windows)");
            assert_eq!(off, expected, "{label} (other)");
            assert_eq!(on, off, "{label}");
        };
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::remove_dir_all(root.join("node_modules/vitest")).unwrap();
        check_both("vt1", &root, vec![node_change("src/a.js")], &vt1());
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.3", &["src/a.js"]);
        check_both("vt2", &root, vec![node_change("src/a.js")], &vt2("5.1.3"));
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        check_both(
            "unowned",
            &root,
            vec![node_change("src/a.vue")],
            &format!("{}; {NODE_REMEDY}", node_unowned("src/a.vue")),
        );
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js", "vite.config.ts"]);
        check_both(
            "vt4",
            &root,
            vec![node_change("vite.config.ts")],
            &vt4("vite.config.ts"),
        );
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        check_both(
            "vt5",
            &root,
            vec![node_change("src/gone.js")],
            &vt5("src/gone.js"),
        );
    }
    {
        let five = ["src/a.js", "src/b.js", "src/c.js", "src/d.js", "src/e.js"];
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &five);
        let changes: Vec<ChangedFile> = five.iter().map(|path| node_change(path)).collect();
        check_both("vt6", &root, changes, &vt6(5));
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::write(
            root.join("vitest.config.ts"),
            "export default { test: { mergeReports: \"blobs\" } };\n",
        )
        .unwrap();
        check_both(
            "vt9",
            &root,
            vec![node_change("src/a.js")],
            &vt9("vitest.config.ts"),
        );
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::write(root.join("vitest.config.js"), [0xffu8, 0xfe, 0x00]).unwrap();
        check_both(
            "vt10",
            &root,
            vec![node_change("src/a.js")],
            &vt10("vitest.config.js"),
        );
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &[]);
        check_both(
            "no source",
            &root,
            vec![node_change("src/gone.test.js")],
            &format!("{NODE_NO_SOURCE}; {NODE_REMEDY}"),
        );
    }
    {
        let (_tmp, root) = vitest_fixture(
            "{\"scripts\":{\"test\":\"vitest run\",\"pretest\":\"x\"}}\n",
            "5.1.2",
            &["src/a.js"],
        );
        check_both(
            "lifecycle",
            &root,
            vec![node_change("src/a.js")],
            &format!("{VT_LIFECYCLE}; {NODE_REMEDY}"),
        );
    }
}

#[test]
fn vitest_fast_nested_invocation_refuses_before_any_other_vitest_fact() {
    let literal = "node node_modules/vitest/vitest.mjs related src/a.js --run --passWithNoTests=false --update=none --testNamePattern=. --clearCache=false --no-listTags --standalone=false --dangerouslyIgnoreUnhandledErrors=false --allowOnly=false --fsModuleCache=false --reporter=default --reporter=json --outputFile=.ledgerful/tmp/runner-reports/vitest-1.json --reporter=./.ledgerful/tmp/runner-reports/reporter-1.mjs";
    let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js", "src/a.test.js"]);
    let nested = root.join("src");
    let expected = vt8(root.as_std_path(), nested.as_std_path());
    for host_windows in [true, false] {
        let error = vitest_steps_from(
            &root,
            nested.as_std_path(),
            vec![node_change("src/a.js")],
            host_windows,
        )
        .expect_err("nested invocation must be refused");
        assert_eq!(error, expected, "host_windows={host_windows}");
    }
    let steps = vitest_steps_from(
        &root,
        root.as_std_path(),
        vec![node_change("src/a.js")],
        true,
    )
    .unwrap_or_else(|error| panic!("root cwd: {error}"));
    assert_eq!(steps.len(), 1, "{steps:?}");
    assert_eq!(steps[0].command, literal);
    let missing = root.join("no-such-folder");
    let error = vitest_steps_from(
        &root,
        missing.as_std_path(),
        vec![node_change("src/a.js")],
        true,
    )
    .expect_err("missing cwd must fail closed");
    assert_eq!(error, vt8(root.as_std_path(), missing.as_std_path()));
    let empty = Path::new("");
    let error = vitest_steps_from(&root, empty, vec![node_change("src/a.js")], true)
        .expect_err("empty cwd must fail closed");
    assert_eq!(error, vt8(root.as_std_path(), empty));
    assert!(
        error.contains("ledgerful verify is running from <unknown folder>"),
        "{error}"
    );
    {
        let (_tmp_no, root_no) =
            vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js", "src/a.test.js"]);
        fs::remove_dir_all(root_no.join("node_modules/vitest")).unwrap();
        let nested_no = root_no.join("src");
        let error = vitest_steps_from(
            &root_no,
            nested_no.as_std_path(),
            vec![node_change("src/a.js")],
            true,
        )
        .expect_err("nested invocation with no install must be VT8");
        assert_eq!(error, vt8(root_no.as_std_path(), nested_no.as_std_path()));
    }
    #[cfg(windows)]
    {
        let flipped: String = root
            .as_str()
            .chars()
            .map(|ch| {
                if ch.is_ascii_uppercase() {
                    ch.to_ascii_lowercase()
                } else if ch.is_ascii_lowercase() {
                    ch.to_ascii_uppercase()
                } else {
                    ch
                }
            })
            .collect();
        let flipped_cwd = PathBuf::from(flipped);
        let steps = vitest_steps_from(&root, &flipped_cwd, vec![node_change("src/a.js")], true)
            .unwrap_or_else(|error| panic!("case-variant cwd: {error}"));
        assert_eq!(steps.len(), 1, "{steps:?}");
        assert_eq!(steps[0].command, literal);
        let (_tmp_node, root_node) =
            vitest_fixture(NODE_PKG_TEST, "5.1.2", &["src/a.js", "src/a.test.js"]);
        let nested_node = root_node.join("src");
        let nested_steps = vitest_steps_from(
            &root_node,
            nested_node.as_std_path(),
            vec![node_change("src/a.js")],
            true,
        )
        .unwrap_or_else(|error| panic!("node --test from nested folder: {error}"));
        let root_steps = vitest_steps_from(
            &root_node,
            root_node.as_std_path(),
            vec![node_change("src/a.js")],
            true,
        )
        .unwrap_or_else(|error| panic!("node --test from root: {error}"));
        assert_eq!(nested_steps, root_steps);
        assert_eq!(nested_steps.len(), 1, "{nested_steps:?}");
        assert_eq!(nested_steps[0].command, "node --test src/a.test.js");
    }
}

#[test]
fn vitest_fast_settings_file_decline_table() {
    const NAMES: [&str; 12] = [
        "vitest.config.ts",
        "vitest.config.mts",
        "vitest.config.cts",
        "vitest.config.js",
        "vitest.config.mjs",
        "vitest.config.cjs",
        "vite.config.ts",
        "vite.config.mts",
        "vite.config.cts",
        "vite.config.js",
        "vite.config.mjs",
        "vite.config.cjs",
    ];
    const MENTION: &str = "export default { test: { mergeReports: \"blobs\" } };\n";
    const CLEAN: &str = "export default {};\n";
    let literal = |file: &str| {
        format!(
            "node node_modules/vitest/vitest.mjs related {file} --run --passWithNoTests=false --update=none --testNamePattern=. --clearCache=false --no-listTags --standalone=false --dangerouslyIgnoreUnhandledErrors=false --allowOnly=false --fsModuleCache=false --reporter=default --reporter=json --outputFile=.ledgerful/tmp/runner-reports/vitest-1.json --reporter=./.ledgerful/tmp/runner-reports/reporter-1.mjs"
        )
    };
    let expect_planned = |label: &str, root: &camino::Utf8Path| {
        let steps = vitest_steps(root, vec![node_change("src/a.js")], true)
            .unwrap_or_else(|error| panic!("{label}: {error}"));
        assert_eq!(steps.len(), 1, "{label}: {steps:?}");
        assert_eq!(steps[0].command, literal("src/a.js"), "{label}");
    };
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::write(root.join("vitest.config.ts"), MENTION).unwrap();
        let error = vitest_steps(&root, vec![node_change("src/a.js")], true)
            .expect_err("settings mention must be refused");
        assert_eq!(error, vt9("vitest.config.ts"));
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        expect_planned("no settings file control", &root);
    }
    for name in NAMES {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::write(root.join(name), MENTION).unwrap();
        let error = vitest_steps(&root, vec![node_change("src/a.js")], true)
            .expect_err("lookup name mention must be refused");
        assert_eq!(error, vt9(name), "{name}");
    }
    for name in NAMES {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::write(root.join(name), CLEAN).unwrap();
        expect_planned(name, &root);
    }
    for (body, refused) in [
        ("// mergeReports\n", true),
        ("const k = \"mergeReports\";\n", true),
        ("// mergereports\n", false),
        ("// merge-reports\n", false),
        ("// MergeReports\n", false),
    ] {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::write(root.join("vitest.config.ts"), body).unwrap();
        if refused {
            let error = vitest_steps(&root, vec![node_change("src/a.js")], true)
                .expect_err("mention must be refused");
            assert_eq!(error, vt9("vitest.config.ts"), "{body:?}");
        } else {
            expect_planned(body, &root);
        }
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::create_dir(root.join("vite.config.ts")).unwrap();
        let error = vitest_steps(&root, vec![node_change("src/a.js")], true)
            .expect_err("a folder named like a settings file must be VT10");
        assert_eq!(error, vt10("vite.config.ts"));
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::write(root.join("vitest.config.js"), [0xffu8, 0xfe, 0x00]).unwrap();
        let error = vitest_steps(&root, vec![node_change("src/a.js")], true)
            .expect_err("non-UTF-8 settings file must be VT10");
        assert_eq!(error, vt10("vitest.config.js"));
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::write(root.join("vitest.config.ts"), "a".repeat(1_048_576)).unwrap();
        expect_planned("1 MiB settings file", &root);
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::write(root.join("vitest.config.ts"), "a".repeat(1_048_577)).unwrap();
        let error = vitest_steps(&root, vec![node_change("src/a.js")], true)
            .expect_err("over 1 MiB settings file must be VT10");
        assert_eq!(error, vt10("vitest.config.ts"));
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::write(root.join("vitest.config.ts"), "").unwrap();
        expect_planned("empty settings file", &root);
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::write(root.join("vitest.config.ts"), CLEAN).unwrap();
        fs::write(root.join("vitest.config.js"), [0xffu8, 0xfe, 0x00]).unwrap();
        let error = vitest_steps(&root, vec![node_change("src/a.js")], true)
            .expect_err("clean first file beside unreadable second must be VT10");
        assert_eq!(error, vt10("vitest.config.js"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::write(root.join("clean.txt"), CLEAN).unwrap();
        std::os::unix::fs::symlink(root.join("clean.txt"), root.join("vitest.config.ts")).unwrap();
        let error = vitest_steps(&root, vec![node_change("src/a.js")], true)
            .expect_err("a symlink settings file must be VT10");
        assert_eq!(error, vt10("vitest.config.ts"));
        let (_tmp_dangling, root_dangling) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        std::os::unix::fs::symlink(
            root_dangling.join("does-not-exist.ts"),
            root_dangling.join("vitest.config.ts"),
        )
        .unwrap();
        let error = vitest_steps(&root_dangling, vec![node_change("src/a.js")], true)
            .expect_err("a dangling symlink settings file must be VT10");
        assert_eq!(error, vt10("vitest.config.ts"));
        let (_tmp_mode, root_mode) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        let mode_path = root_mode.join("vitest.config.ts");
        fs::write(&mode_path, CLEAN).unwrap();
        fs::set_permissions(&mode_path, fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::File::open(&mode_path).is_err() {
            let error = vitest_steps(&root_mode, vec![node_change("src/a.js")], true)
                .expect_err("an unreadable settings file must be VT10");
            assert_eq!(error, vt10("vitest.config.ts"));
        } else {
            eprintln!("skipping mode 000 row: the runner can still open the file");
        }
        let _ = fs::set_permissions(&mode_path, fs::Permissions::from_mode(0o644));
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::write(root.join("vitest.config.ts"), CLEAN).unwrap();
        fs::write(root.join("vite.config.ts"), MENTION).unwrap();
        let error = vitest_steps(&root, vec![node_change("src/a.js")], true)
            .expect_err("every present file of a folder is read");
        assert_eq!(error, vt9("vite.config.ts"));
    }
    for path in [
        "vitest.workspace.ts",
        "vitest.projects.ts",
        "vitest.setup.ts",
        "vitest.unit.config.ts",
        "vite.custom.config.ts",
        "vite.config.json",
        "sub/vite.config.ts",
    ] {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        if let Some(parent) = root.join(path).parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(root.join(path), MENTION).unwrap();
        expect_planned(path, &root);
    }
    let as_printed = |folder: &camino::Utf8Path, name: &str| {
        let canonical = dunce::canonicalize(folder.as_std_path()).expect("canonical folder");
        format!(
            "{}/{}",
            canonical.display().to_string().replace('\\', "/"),
            name
        )
    };
    {
        let (tmp, root) = vitest_fixture_under("repo", VITEST_PKG_RUN, "4.1.12", &["src/a.js"]);
        fs::write(tmp.path().join("vitest.config.ts"), MENTION).unwrap();
        let error = vitest_steps(&root, vec![node_change("src/a.js")], true)
            .expect_err("parent mention on 4.1.12 must be VT9");
        let printed = as_printed(
            &camino::Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap(),
            "vitest.config.ts",
        );
        assert_eq!(error, vt9(&printed));
    }
    {
        let (tmp, root) = vitest_fixture_under("repo", VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::write(tmp.path().join("vitest.config.ts"), MENTION).unwrap();
        expect_planned("5.1.2 ignores parent settings", &root);
    }
    {
        let (tmp, root) = vitest_fixture_under("a/b/repo", VITEST_PKG_RUN, "4.1.12", &["src/a.js"]);
        fs::write(tmp.path().join("a/vitest.config.ts"), MENTION).unwrap();
        let error = vitest_steps(&root, vec![node_change("src/a.js")], true)
            .expect_err("grandparent mention must be VT9");
        let a = camino::Utf8PathBuf::from_path_buf(tmp.path().join("a")).unwrap();
        assert_eq!(error, vt9(&as_printed(&a, "vitest.config.ts")));
    }
    {
        let (tmp, root) = vitest_fixture_under("repo", VITEST_PKG_RUN, "4.1.12", &["src/a.js"]);
        fs::write(root.join("vite.config.ts"), CLEAN).unwrap();
        fs::write(tmp.path().join("vitest.config.ts"), MENTION).unwrap();
        let steps = vitest_steps(&root, vec![node_change("src/a.js")], true)
            .unwrap_or_else(|error| panic!("clean root file stops the walk: {error}"));
        assert_eq!(steps.len(), 1, "{steps:?}");
        // 4.1.12 has no command line option for the file-module cache.
        assert_eq!(
            steps[0].command,
            literal("src/a.js").replace(" --fsModuleCache=false", "")
        );
    }
    {
        let (tmp, root) = vitest_fixture_under("repo", VITEST_PKG_RUN, "4.1.12", &["src/a.js"]);
        fs::write(tmp.path().join("vitest.config.js"), [0xffu8, 0xfe, 0x00]).unwrap();
        let error = vitest_steps(&root, vec![node_change("src/a.js")], true)
            .expect_err("unreadable parent settings must be VT10");
        let printed = as_printed(
            &camino::Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap(),
            "vitest.config.js",
        );
        assert_eq!(error, vt10(&printed));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        {
            let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
            fs::write(root.join("Vitest.Config.TS"), MENTION).unwrap();
            let error = vitest_steps(&root, vec![node_change("src/a.js")], true)
                .expect_err("mixed-case settings name must be VT9");
            assert_eq!(error, vt9("vitest.config.ts"));
        }
        {
            let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
            fs::write(root.join("vitest.config.ts"), CLEAN).unwrap();
            let _hold = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .open(root.join("vitest.config.ts"))
                .expect("hold settings file exclusively");
            let error = vitest_steps(&root, vec![node_change("src/a.js")], true)
                .expect_err("exclusively held settings file must be VT10");
            assert_eq!(error, vt10("vitest.config.ts"));
        }
        let make_junction = |link: &Path, target: &Path| {
            let output = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(mklink_path(link))
                .arg(mklink_path(target))
                .output()
                .expect("run mklink");
            assert!(
                output.status.success(),
                "mklink /J {} {} failed: {}",
                link.display(),
                target.display(),
                String::from_utf8_lossy(&output.stderr)
            );
        };
        {
            let (tmp, root) =
                vitest_fixture_under("real/repo", VITEST_PKG_RUN, "4.1.12", &["src/a.js"]);
            fs::write(tmp.path().join("real/vitest.config.ts"), CLEAN).unwrap();
            let outer = tmp.path().join("outer");
            fs::create_dir_all(&outer).unwrap();
            let alias = outer.join("alias");
            make_junction(&alias, root.as_std_path());
            fs::write(outer.join("vitest.config.ts"), MENTION).unwrap();
            let error = vitest_steps_from(&root, &alias, vec![node_change("src/a.js")], true)
                .expect_err("lexical alias chain must find the mention");
            let printed = as_printed(
                &camino::Utf8PathBuf::from_path_buf(outer.clone()).unwrap(),
                "vitest.config.ts",
            );
            fs::remove_dir(&alias).unwrap();
            assert_eq!(error, vt9(&printed));
            let steps = vitest_steps_from(
                &root,
                root.as_std_path(),
                vec![node_change("src/a.js")],
                true,
            )
            .unwrap_or_else(|error| panic!("canonical root must plan: {error}"));
            assert_eq!(steps.len(), 1, "{steps:?}");
        }
        {
            let (tmp, root) =
                vitest_fixture_under("real/repo", VITEST_PKG_RUN, "4.1.12", &["src/a.js"]);
            fs::write(tmp.path().join("real/vitest.config.ts"), CLEAN).unwrap();
            let alias = tmp.path().join("real/alias");
            make_junction(&alias, root.as_std_path());
            fs::write(tmp.path().join("vitest.config.ts"), MENTION).unwrap();
            let result = vitest_steps_from(&root, &alias, vec![node_change("src/a.js")], true);
            fs::remove_dir(&alias).unwrap();
            let steps = result.unwrap_or_else(|error| {
                panic!("converging chains with a clean common ancestor must plan: {error}")
            });
            assert_eq!(steps.len(), 1, "{steps:?}");
        }
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::write(root.join("vitest.config.ts"), MENTION).unwrap();
        let on = vitest_steps(&root, vec![node_change("src/a.js")], true)
            .expect_err("host windows true VT9");
        let off = vitest_steps(&root, vec![node_change("src/a.js")], false)
            .expect_err("host windows false VT9");
        assert_eq!(on, vt9("vitest.config.ts"));
        assert_eq!(off, on);
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::write(root.join("vitest.config.js"), [0xffu8, 0xfe, 0x00]).unwrap();
        let on = vitest_steps(&root, vec![node_change("src/a.js")], true)
            .expect_err("host windows true VT10");
        let off = vitest_steps(&root, vec![node_change("src/a.js")], false)
            .expect_err("host windows false VT10");
        assert_eq!(on, vt10("vitest.config.js"));
        assert_eq!(off, on);
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        fs::remove_dir_all(root.join("node_modules/vitest")).unwrap();
        fs::write(root.join("vitest.config.ts"), MENTION).unwrap();
        let error = vitest_steps(&root, vec![node_change("src/a.js")], true)
            .expect_err("no install beats settings mention");
        assert_eq!(error, vt1());
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js", "src/a.vue"]);
        fs::write(root.join("vitest.config.ts"), MENTION).unwrap();
        let error = vitest_steps(&root, vec![node_change("src/a.vue")], true)
            .expect_err("mention beats unowned path");
        assert_eq!(error, vt9("vitest.config.ts"));
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js", "vite.config.ts"]);
        fs::write(root.join("vitest.config.ts"), MENTION).unwrap();
        let error = vitest_steps(&root, vec![node_change("vite.config.ts")], true)
            .expect_err("mention beats changed config");
        assert_eq!(error, vt9("vitest.config.ts"));
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js", "src/a b.js"]);
        fs::write(root.join("vitest.config.ts"), MENTION).unwrap();
        let error = vitest_steps(&root, vec![node_change("src/a b.js")], true)
            .expect_err("mention beats special path");
        assert_eq!(error, vt9("vitest.config.ts"));
    }
}

#[test]
fn vitest_planned_commands_are_always_recognised_by_the_report_step() {
    use crate::verify::runner_evidence::{EvidenceSource, RunnerRecognition, recognise};
    let drift_spellings = [
        "./node_modules/vitest/vitest.mjs",
        "node_modules\\vitest\\vitest.mjs",
        "NODE_MODULES/vitest/vitest.mjs",
        "node_modules/vitest/./vitest.mjs",
        "/abs/node_modules/vitest/vitest.mjs",
        "node_modules/vitest/vitest.mjs ",
        "node_modules/vitest/dist/vitest.mjs",
        "vitest.mjs",
    ];
    for version in ["5.1.2", "4.1.12"] {
        let (_tmp, root) = vitest_fixture(
            VITEST_PKG_RUN,
            version,
            &["src/a.js", "src/b.ts", "src/c.js", "src/d.js"],
        );
        let changes = vec![
            node_change("src/a.js"),
            node_change("src/b.ts"),
            node_change("src/c.js"),
            node_change("src/d.js"),
        ];
        let steps =
            vitest_steps(&root, changes, true).unwrap_or_else(|error| panic!("{version}: {error}"));
        assert_eq!(steps.len(), 4, "{version}: {steps:?}");
        for (index, step) in steps.iter().enumerate() {
            let prepared = crate::verify::runner::prepare_rule_step(
                step,
                false,
                &crate::platform::process_policy::ProcessPolicy::default(),
            )
            .expect("prepare_rule_step accepts the planned command");
            match recognise(&prepared.args) {
                RunnerRecognition::Runner(found) => {
                    assert_eq!(found.expected_version, version, "{version}");
                    assert!(
                        matches!(
                            found.source,
                            EvidenceSource::ReportFile {
                                stem: "vitest",
                                ordinal,
                            } if ordinal == (index + 1) as u32
                        ),
                        "{version}: {:?}",
                        found.source
                    );
                }
                other => panic!("{version}: expected Runner, got {other:?}"),
            }
            for spelling in drift_spellings {
                let mut drifted = prepared.args.clone();
                drifted[0] = spelling.to_string();
                match recognise(&drifted) {
                    RunnerRecognition::Malformed(_) => {}
                    other => panic!("{version} {spelling}: expected Malformed, got {other:?}"),
                }
            }
            let mut unrelated = prepared.args.clone();
            unrelated[0] = "node_modules/jest/bin/jest.js".to_string();
            assert!(
                matches!(recognise(&unrelated), RunnerRecognition::Unrelated),
                "{version}: jest entry must be Unrelated"
            );
        }
    }
}

#[test]
fn vitest_lookup_names_follow_the_config_name_rule_and_the_search_dirs() {
    use crate::verify::runner_evidence::{
        MAX_SETTINGS_BYTES, VITEST_LOOKUP_NAMES, VITEST_RELEASES, settings_search_chains,
    };
    let expected_names = [
        "vitest.config.ts",
        "vitest.config.mts",
        "vitest.config.cts",
        "vitest.config.js",
        "vitest.config.mjs",
        "vitest.config.cjs",
        "vite.config.ts",
        "vite.config.mts",
        "vite.config.cts",
        "vite.config.js",
        "vite.config.mjs",
        "vite.config.cjs",
    ];
    assert_eq!(VITEST_LOOKUP_NAMES, expected_names);
    for name in expected_names {
        assert!(
            super::node::is_vitest_config_name(name),
            "{name} must satisfy the config name rule"
        );
    }
    assert_eq!(VITEST_RELEASES.len(), 2);
    let four = &VITEST_RELEASES[0];
    assert_eq!(four.version, "4.1.12");
    assert!(four.settings_walk_up);
    assert!(four.extra_flags.is_empty());
    let five = &VITEST_RELEASES[1];
    assert_eq!(five.version, "5.1.2");
    assert!(!five.settings_walk_up);
    assert_eq!(five.extra_flags, &["--fsModuleCache=false"][..]);
    assert_eq!(MAX_SETTINGS_BYTES, 1_048_576);
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let other_launch = root.join("sub");
    assert_eq!(
        settings_search_chains(root, &other_launch, false),
        vec![vec![root.to_path_buf()]]
    );
    let root_chain: Vec<PathBuf> = root.ancestors().map(Path::to_path_buf).collect();
    let chains = settings_search_chains(root, root, true);
    assert_eq!(chains.len(), 1);
    assert_eq!(chains[0].first().map(PathBuf::as_path), Some(root));
    assert_eq!(chains[0], root_chain);
    assert!(
        chains[0].last().is_some_and(|last| last.parent().is_none()),
        "{chains:?}"
    );
    let separate = tempfile::tempdir().expect("separate tempdir");
    let launch = separate.path();
    assert_ne!(launch, root);
    let chains = settings_search_chains(root, launch, true);
    assert_eq!(chains.len(), 2);
    assert_eq!(chains[0], root_chain);
    let launch_chain: Vec<PathBuf> = launch.ancestors().map(Path::to_path_buf).collect();
    assert_eq!(chains[1], launch_chain);
    let relative = Path::new("relative/folder");
    assert_eq!(settings_search_chains(root, relative, true).len(), 1);
}

// ---- 0702: pin today's behaviour before Mocha support ----

fn mocha_fixture(
    package: &str,
    version: &str,
    files: &[&str],
) -> (tempfile::TempDir, camino::Utf8PathBuf) {
    let mut entries: Vec<(String, String)> = vec![
        ("package.json".to_string(), package.to_string()),
        (
            "node_modules/mocha/package.json".to_string(),
            format!("{{\"name\":\"mocha\",\"version\":\"{version}\"}}\n"),
        ),
        (
            "node_modules/mocha/bin/mocha.js".to_string(),
            "throw new Error(\"the real Mocha must not run\");\n".to_string(),
        ),
    ];
    entries.extend(
        files
            .iter()
            .map(|path| ((*path).to_string(), "// x\n".to_string())),
    );
    let pairs: Vec<(&str, &str)> = entries
        .iter()
        .map(|(path, body)| (path.as_str(), body.as_str()))
        .collect();
    foreign_fixture(&pairs)
}

#[test]
fn mocha_pin_other_test_scripts_stay_refused() {
    for script in [
        "mocha --recursive",
        "mocha test",
        "mocha 'test/**/*.js'",
        "npx mocha",
        "mocha && eslint .",
        "NODE_ENV=test mocha",
        "cross-env CI=1 mocha",
        "mocha --config ci.json",
        "nyc mocha",
        "mocha  --exit",
        "_mocha",
    ] {
        let package = format!("{{\"scripts\":{{\"test\":\"{script}\"}}}}");
        let (_tmp, root) = mocha_fixture(&package, "12.0.3", &["src/a.js", "test/a.test.js"]);
        let plan = deno_plan(
            &root,
            vec![node_change("src/a.js")],
            &node_script_profile(),
            false,
        );
        assert_node_refused(&plan, NODE_NO_RUNNER, script);
    }
}

#[test]
fn mocha_pin_node_test_classification_not_widened() {
    let (_tmp_spec, root_spec) = foreign_fixture(&[
        ("package.json", NODE_PKG_TEST),
        ("src/a.js", "// x\n"),
        ("src/a.spec.js", "// x\n"),
    ]);
    let plan = node_plan(&root_spec, vec![node_change("src/a.js")]);
    assert_node_refused(
        &plan,
        &node_no_test_trigger("src/a.js"),
        "only spec beside source",
    );

    let (_tmp_helper, root_helper) = foreign_fixture(&[
        ("package.json", NODE_PKG_TEST),
        ("test/helper.js", "// x\n"),
    ]);
    let plan = node_plan(&root_helper, vec![node_change("test/helper.js")]);
    assert!(!plan.refused, "{plan:?}");
    assert_eq!(plan.fallback_reason, None, "{plan:?}");
    assert_eq!(
        commands(&plan),
        vec!["node --test test/helper.js"],
        "{plan:?}"
    );

    let (_tmp_mirror, root_mirror) = foreign_fixture(&[
        ("package.json", NODE_PKG_TEST),
        ("src/a.js", "// x\n"),
        ("test/a.test.js", "// x\n"),
    ]);
    let plan = node_plan(&root_mirror, vec![node_change("src/a.js")]);
    assert_node_refused(
        &plan,
        &node_no_test_trigger("src/a.js"),
        "only mirrored test",
    );
}

#[test]
fn mocha_pin_full_and_shared_plans() {
    let package =
        "{\"scripts\":{\"test\":\"mocha\",\"lint\":\"x\",\"test:ci\":\"x\",\"build\":\"x\"}}\n";
    let profile = node_profile();
    let want = [
        "git diff --cached --check",
        "git diff --check",
        "npm run build",
        "npm run lint",
        "npm run test:ci",
    ];

    let (_tmp_a, root_a) = mocha_fixture(package, "12.0.3", &["src/a.js"]);
    let plan = deno_plan(&root_a, vec![node_change("src/a.js")], &profile, true);
    assert!(!plan.refused, "{plan:?}");
    assert_eq!(node_sorted_commands(&plan), want, "{plan:?}");
    for command in commands(&plan) {
        assert!(!command.contains("mocha"), "{command}");
        assert_ne!(command, "npm run test", "{plan:?}");
    }

    let (_tmp_b, root_b) = mocha_fixture(
        package,
        "12.0.3",
        &["src/a.js", "package-lock.json", "yarn.lock"],
    );
    let detected = crate::platform::repository::detect_repository(root_b.as_std_path());
    assert_eq!(
        detected.node.as_ref().map(|node| &node.package_manager),
        Some(&crate::platform::repository::NodePackageManager::Ambiguous),
        "(b): {detected:?}"
    );
    let full = py_full_plan(
        &root_b,
        &detected,
        &Rules::default(),
        &crate::config::model::VerifyConfig::default(),
        &[],
    );
    assert_eq!(commands(&full), PY_FULL_G2.to_vec(), "(b): {full:?}");

    let (_tmp_c, root_c) = mocha_fixture(
        package,
        "12.0.3",
        &["src/config/settings.js", "src/config/settings.test.js"],
    );
    let plan = deno_plan(
        &root_c,
        deno_changes(&["src/config/settings.js"]),
        &profile,
        false,
    );
    assert!(!plan.refused, "{plan:?}");
    assert_eq!(
        plan.fallback_reason,
        Some(pinned_running_full("shared infrastructure touched")),
        "{plan:?}"
    );
    let full = py_full_plan(
        &root_c,
        &profile,
        &Rules::default(),
        &crate::config::model::VerifyConfig::default(),
        &[],
    );
    assert_eq!(commands(&plan), commands(&full), "{plan:?}");
    for command in commands(&plan) {
        assert!(!command.contains("mocha"), "{command}");
    }
}

#[test]
fn mocha_pin_documents_and_foreign_markers() {
    let package = "{\"scripts\":{\"test\":\"mocha\"}}\n";
    let docs = ["README.md", "CHANGELOG.md", "docs/guide.md"];
    let (_tmp_plain, root_plain) = foreign_fixture(&[
        ("package.json", package),
        ("README.md", "// x\n"),
        ("CHANGELOG.md", "// x\n"),
        ("docs/guide.md", "// x\n"),
    ]);
    let (_tmp_installed, root_installed) = mocha_fixture(
        package,
        "12.0.3",
        &["README.md", "CHANGELOG.md", "docs/guide.md"],
    );
    let profile = node_script_profile();
    for (label, root) in [
        ("without install", root_plain.as_path()),
        ("with install", root_installed.as_path()),
    ] {
        for path in docs {
            let plan = deno_plan(root, deno_changes(&[path]), &profile, false);
            assert!(!plan.refused, "{label} {path}: {plan:?}");
            assert!(plan.steps.is_empty(), "{label} {path}: {plan:?}");
            assert_eq!(plan.fallback_reason, None, "{label} {path}: {plan:?}");
        }
    }

    let (_tmp_marker, root_marker) =
        mocha_fixture(package, "12.0.3", &["src/a.js", "test/a.test.js"]);
    std::fs::write(
        root_marker.join("pyproject.toml"),
        "[project]\nname = \"fx\"\n",
    )
    .expect("pyproject.toml");
    let detected = crate::platform::repository::detect_repository(root_marker.as_std_path());
    let refused = deno_plan(&root_marker, deno_changes(&["src/a.js"]), &detected, false);
    assert!(refused.refused, "{refused:?}");
    assert!(refused.steps.is_empty(), "{refused:?}");
    assert_eq!(
        refused.fallback_reason.as_deref(),
        Some(NO_PLANNER_REFUSED),
        "{refused:?}"
    );
    let allowed = deno_plan(&root_marker, deno_changes(&["src/a.js"]), &detected, true);
    assert!(!allowed.refused, "{allowed:?}");
    assert_eq!(
        allowed.fallback_reason.as_deref(),
        Some(NO_PLANNER_FULL),
        "{allowed:?}"
    );
}

// ---- 0702: Mocha planner tests ----

use super::node::Host;

const MOCHA_PKG: &str = "{\"scripts\":{\"test\":\"mocha\"}}\n";

const MOCHA_NO_RUNNER: &str = "package.json has no `test` script, or it is the npm placeholder or anything other than exactly `node --test`, `vitest run`, `vitest` or `mocha`, so fast scope cannot tell which test files cover a change";

const MOCHA_LIFECYCLE: &str = "package.json has a `pretest` or `posttest` script, which npm runs around `test` and a direct `node --test`, `vitest run`, `vitest` or `mocha` run would skip";

const MOCHA_RM1: &str = "Mocha is not installed in node_modules at the repository root (node_modules/mocha/package.json must name mocha and give a version written MAJOR.MINOR.PATCH, and node_modules/mocha/bin/mocha.js must exist), so fast scope cannot start it (install the project's dependencies)";

const MOCHA_RM3: &str = "the installed Mocha (node_modules/mocha) resolves to a place outside the repository, which fast scope does not start";

const MOCHA_RM4B: &str = "fast scope stopped looking for Mocha settings after 64 parent folders, so it cannot tell which test files would run";

const MOCHA_RM7: &str =
    "fast scope plans Mocha only on Windows and Linux, the only hosts where it was observed";

const MOCHA_RM8: &str = "MOCHA_OPTIONS is set in the environment, which Mocha reads as extra options on top of the command line, so fast scope cannot tell what the run would do";

fn mocha_rm0(root: &Path, cwd: &Path) -> String {
    let root_text = dunce::canonicalize(root)
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| root.display().to_string());
    let cwd_text = if cwd.as_os_str().is_empty() {
        "<unknown folder>".to_string()
    } else {
        dunce::canonicalize(cwd)
            .map(|path| path.display().to_string())
            .unwrap_or_else(|_| cwd.display().to_string())
    };
    format!(
        "ledgerful verify is running from {cwd_text}, not from the repository root {root_text}; fast scope starts Mocha in the folder it was launched from, so it plans Mocha only when launched from the repository root (run it from {root_text})"
    )
}

fn mocha_rm2(version: &str) -> String {
    format!(
        "the installed Mocha is version {version}; fast scope plans Mocha 11.0.0 to 12.0.3 only (four releases were tried, and other releases have not been checked)"
    )
}

fn mocha_rm4(list: &str) -> String {
    format!(
        "the project has Mocha settings ({list}), which can add test files to, drop test files from or change the result of a run, so fast scope cannot tell which test files would run"
    )
}

fn mocha_rm4a(folder: &str) -> String {
    format!(
        "fast scope could not check {folder} for Mocha settings, so it cannot tell which test files would run"
    )
}

fn mocha_rm5(list: &str) -> String {
    format!(
        "changed file(s) in a folder named test that are not named like a Mocha test file (<name>.test.js, <name>.spec.js, <name>-test.js, <name>_test.js or test-<name>.js, or the same with .cjs or .mjs), so fast scope cannot tell a test from a helper or fixture: {list}"
    )
}

fn mocha_rm6(list: &str) -> String {
    format!(
        "no Mocha test file found for changed Node source file(s) (a test file is named <name>.test.js, <name>.spec.js, <name>-test.js, <name>_test.js or test-<name>.js, or the same with .cjs or .mjs, in the same folder or in the matching folder under test/): {list}"
    )
}

fn mocha_changed_description(n: usize) -> String {
    format!("Scoped: mocha on {n} changed test file(s)")
}

fn mocha_found_description(n: usize, k: usize) -> String {
    format!("Scoped: mocha on {n} file(s), {k} found by name for changed source file(s)")
}

fn mocha_steps(
    root: &camino::Utf8Path,
    changes: Vec<ChangedFile>,
    host: Host,
    cwd: &Path,
    options: Option<&std::ffi::OsStr>,
) -> Result<Vec<VerificationStep>, String> {
    let packet = ImpactPacket {
        changes,
        ..ImpactPacket::default()
    };
    super::node::plan_fast_steps_for_host(&packet, root.as_std_path(), host, cwd, options)
}

fn mocha_at_root(
    root: &camino::Utf8Path,
    changes: Vec<ChangedFile>,
) -> Result<Vec<VerificationStep>, String> {
    mocha_steps(root, changes, Host::Windows, root.as_std_path(), None)
}

fn mocha_command(files: &[&str]) -> String {
    format!(
        "node node_modules/mocha/bin/mocha.js --forbid-only --fail-zero --no-watch --no-dry-run --no-delay --no-invert --reporter=min {}",
        files.join(" ")
    )
}

fn assert_mocha_step(
    result: Result<Vec<VerificationStep>, String>,
    files: &[&str],
    description: &str,
    label: &str,
) {
    let steps = match result {
        Ok(steps) => steps,
        Err(error) => panic!("{label}: expected a Mocha plan, got refusal: {error}"),
    };
    assert_eq!(
        steps.len(),
        1,
        "{label}: expected exactly one step, got {steps:?}"
    );
    let step = &steps[0];
    assert_eq!(step.command, mocha_command(files), "{label}");
    assert_eq!(step.timeout_secs, 400, "{label}");
    assert!(!step.shell, "{label}");
    assert_eq!(step.budget_source.as_deref(), Some("auto"), "{label}");
    assert_eq!(step.description, description, "{label}");
}

fn assert_mocha_err(result: Result<Vec<VerificationStep>, String>, trigger: &str, label: &str) {
    let error = match result {
        Ok(steps) => panic!("{label}: expected a refusal, got plan: {steps:?}"),
        Err(error) => error,
    };
    assert_eq!(error, format!("{trigger}; {NODE_REMEDY}"), "{label}");
}

fn mocha_fixture_under(
    sub: &str,
    package: &str,
    version: &str,
    files: &[&str],
) -> (tempfile::TempDir, camino::Utf8PathBuf) {
    let mut entries: Vec<(String, String)> = vec![
        (format!("{sub}/package.json"), package.to_string()),
        (
            format!("{sub}/node_modules/mocha/package.json"),
            format!("{{\"name\":\"mocha\",\"version\":\"{version}\"}}\n"),
        ),
        (
            format!("{sub}/node_modules/mocha/bin/mocha.js"),
            "throw new Error(\"the real Mocha must not run\");\n".to_string(),
        ),
    ];
    entries.extend(
        files
            .iter()
            .map(|path| (format!("{sub}/{path}"), "// x\n".to_string())),
    );
    let pairs: Vec<(&str, &str)> = entries
        .iter()
        .map(|(path, body)| (path.as_str(), body.as_str()))
        .collect();
    let (tmp, _root) = foreign_fixture(&pairs);
    let root = camino::Utf8PathBuf::from_path_buf(tmp.path().join(sub)).expect("utf8 temp");
    (tmp, root)
}

fn mocha_settings_entry(folder: &Path, name: &str) -> String {
    let canonical = dunce::canonicalize(folder).expect("canonical settings folder");
    format!(
        "{}/{}",
        canonical.display().to_string().replace('\\', "/"),
        name
    )
}

#[test]
fn mocha_fast_command_and_recognition_table() {
    let plan_case = |label: &str,
                     package: &str,
                     fixture_files: &[&str],
                     changes: Vec<ChangedFile>,
                     expected_files: &[&str],
                     description: &str| {
        let (_tmp, root) = mocha_fixture(package, "12.0.3", fixture_files);
        for host in [Host::Windows, Host::Linux] {
            let result = mocha_steps(&root, changes.clone(), host, root.as_std_path(), None);
            assert_mocha_step(
                result,
                expected_files,
                description,
                &format!("{label} {host:?}"),
            );
        }
    };

    plan_case(
        "script mocha, changed test",
        MOCHA_PKG,
        &["src/a.js", "test/a.test.js"],
        vec![node_change("test/a.test.js")],
        &["test/a.test.js"],
        &mocha_changed_description(1),
    );
    plan_case(
        "script trimmed mocha, changed test",
        "{\"scripts\":{\"test\":\"  mocha  \"}}\n",
        &["src/a.js", "test/a.test.js"],
        vec![node_change("test/a.test.js")],
        &["test/a.test.js"],
        &mocha_changed_description(1),
    );
    plan_case(
        "extra unrelated scripts",
        "{\"scripts\":{\"test\":\"mocha\",\"lint\":\"eslint .\",\"build\":\"tsc\",\"start\":\"node index.js\"}}\n",
        &["src/a.js", "test/a.test.js"],
        vec![node_change("src/a.js")],
        &["test/a.test.js"],
        &mocha_found_description(1, 1),
    );
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &["src/a.js", "test/a.test.js"]);
        fs::create_dir_all(root.join("node_modules/vitest")).unwrap();
        fs::write(
            root.join("node_modules/vitest/package.json"),
            "{\"name\":\"vitest\",\"version\":\"5.1.2\"}\n",
        )
        .unwrap();
        fs::write(root.join("node_modules/vitest/vitest.mjs"), "// x\n").unwrap();
        for host in [Host::Windows, Host::Linux] {
            let result = mocha_steps(
                &root,
                vec![node_change("src/a.js")],
                host,
                root.as_std_path(),
                None,
            );
            assert_mocha_step(
                result,
                &["test/a.test.js"],
                &mocha_found_description(1, 1),
                &format!("second runner installed {host:?}"),
            );
        }
    }
    plan_case(
        "source with mirror test",
        MOCHA_PKG,
        &["src/a.js", "test/a.test.js"],
        vec![node_change("src/a.js")],
        &["test/a.test.js"],
        &mocha_found_description(1, 1),
    );
    plan_case(
        "source with sibling test",
        MOCHA_PKG,
        &["src/a.js", "src/a.test.js"],
        vec![node_change("src/a.js")],
        &["src/a.test.js"],
        &mocha_found_description(1, 1),
    );
    plan_case(
        "source plus changed mirror test counts as changed",
        MOCHA_PKG,
        &["src/a.js", "test/a.test.js"],
        vec![node_change("src/a.js"), node_change("test/a.test.js")],
        &["test/a.test.js"],
        &mocha_changed_description(1),
    );
    plan_case(
        "two sources and one changed test, sorted unique",
        MOCHA_PKG,
        &["src/a.js", "test/a.test.js", "src/b.js", "src/b.test.js"],
        vec![
            node_change("src/b.js"),
            node_change("src/a.js"),
            node_change("test/a.test.js"),
            node_change("src/a.js"),
        ],
        &["src/b.test.js", "test/a.test.js"],
        &mocha_found_description(2, 1),
    );

    let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &["src/a.js", "test/a.test.js"]);
    let steps = match mocha_steps(
        &root,
        vec![node_change("src/a.js")],
        Host::Windows,
        root.as_std_path(),
        None,
    ) {
        Ok(steps) => steps,
        Err(error) => panic!("prepare_rule_step fixture: {error}"),
    };
    assert_eq!(steps.len(), 1, "{steps:?}");
    let prepared = crate::verify::runner::prepare_rule_step(
        &steps[0],
        false,
        &crate::platform::process_policy::ProcessPolicy::default(),
    )
    .expect("prepare_rule_step accepts the planned Mocha command");
    assert_eq!(
        prepared.execution_mode,
        crate::verify::runner::ExecutionMode::Direct
    );
    assert_eq!(prepared.executable, "node");
    assert_eq!(
        prepared.args,
        vec![
            "node_modules/mocha/bin/mocha.js".to_string(),
            "--forbid-only".to_string(),
            "--fail-zero".to_string(),
            "--no-watch".to_string(),
            "--no-dry-run".to_string(),
            "--no-delay".to_string(),
            "--no-invert".to_string(),
            "--reporter=min".to_string(),
            "test/a.test.js".to_string(),
        ]
    );
}

#[test]
fn mocha_fast_project_gate_table() {
    let files = ["src/a.js", "test/a.test.js"];
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        fs::remove_file(root.join("package.json")).unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, NODE_BAD_MANIFEST, "missing package.json");
    }
    {
        let (_tmp, root) = mocha_fixture("{\n", "12.0.3", &files);
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, NODE_BAD_MANIFEST, "package.json is not JSON");
    }
    for (label, package) in [
        ("pretest", r#"{"scripts":{"test":"mocha","pretest":"x"}}"#),
        ("posttest", r#"{"scripts":{"test":"mocha","posttest":"x"}}"#),
        (
            "pretest empty",
            r#"{"scripts":{"test":"mocha","pretest":""}}"#,
        ),
        (
            "posttest empty",
            r#"{"scripts":{"test":"mocha","posttest":""}}"#,
        ),
    ] {
        let (_tmp, root) = mocha_fixture(package, "12.0.3", &files);
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, MOCHA_LIFECYCLE, label);
    }
    {
        let package = r#"{"scripts":{"test":"mocha --recursive"}}"#;
        let (_tmp, root) = mocha_fixture(package, "12.0.3", &files);
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, MOCHA_NO_RUNNER, "mocha --recursive");
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        let nested = root.join("src");
        let result = mocha_steps(
            &root,
            vec![node_change("src/a.js")],
            Host::Windows,
            nested.as_std_path(),
            None,
        );
        assert_mocha_err(
            result,
            &mocha_rm0(root.as_std_path(), nested.as_std_path()),
            "nested cwd",
        );
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        let empty = Path::new("");
        let result = mocha_steps(
            &root,
            vec![node_change("src/a.js")],
            Host::Windows,
            empty,
            None,
        );
        assert_mocha_err(result, &mocha_rm0(root.as_std_path(), empty), "empty cwd");
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        let result = mocha_steps(
            &root,
            vec![node_change("src/a.js")],
            Host::Other,
            root.as_std_path(),
            None,
        );
        assert_mocha_err(result, MOCHA_RM7, "Host::Other");
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &["src/a.js"]);
        let result = mocha_steps(
            &root,
            vec![node_change("src/a.js")],
            Host::Other,
            root.as_std_path(),
            None,
        );
        assert_mocha_err(
            result,
            &mocha_rm6("src/a.js"),
            "Host::Other with no matching test gives RM6",
        );
    }
    {
        let package = r#"{"scripts":{"test":"mocha","pretest":"x"}}"#;
        let (_tmp, root) = mocha_fixture(package, "12.0.3", &files);
        fs::remove_dir_all(root.join("node_modules")).unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, MOCHA_LIFECYCLE, "lifecycle beats missing install");
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        fs::remove_dir_all(root.join("node_modules")).unwrap();
        let nested = root.join("src");
        let result = mocha_steps(
            &root,
            vec![node_change("src/a.js")],
            Host::Windows,
            nested.as_std_path(),
            None,
        );
        assert_mocha_err(
            result,
            &mocha_rm0(root.as_std_path(), nested.as_std_path()),
            "RM0 beats RM1",
        );
    }
    {
        let (_tmp, root) = vitest_fixture(VITEST_PKG_RUN, "5.1.2", &["src/a.js"]);
        let result = mocha_steps(
            &root,
            vec![node_change("src/a.js")],
            Host::Linux,
            root.as_std_path(),
            None,
        );
        let error = result.expect_err("Vitest on Linux must keep its host refusal");
        assert_eq!(error, vt7(), "Vitest on Linux");
    }
}

#[test]
fn mocha_fast_install_table() {
    let files = ["src/a.js", "test/a.test.js"];
    let found = mocha_found_description(1, 1);
    for version in ["11.0.0", "11.8.0", "12.0.0", "12.0.2", "12.0.3", "11.99.99"] {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, version, &files);
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_step(result, &["test/a.test.js"], &found, version);
    }
    for version in ["10.99.99", "12.0.4", "12.1.0", "13.0.0", "1.0.0"] {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, version, &files);
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, &mocha_rm2(version), version);
    }
    for version in [
        "11.0",
        "v11.0.0",
        "11.0.0-beta.1",
        "11.0.0+x",
        "011.0.0",
        " 11.0.0",
    ] {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, version, &files);
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, MOCHA_RM1, version);
    }
    for (label, body) in [
        ("number version", "{\"name\":\"mocha\",\"version\":12}\n"),
        ("missing version", "{\"name\":\"mocha\"}\n"),
        (
            "name mocha-x",
            "{\"name\":\"mocha-x\",\"version\":\"12.0.3\"}\n",
        ),
    ] {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        fs::write(root.join("node_modules/mocha/package.json"), body).unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, MOCHA_RM1, label);
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        fs::remove_file(root.join("node_modules/mocha/bin/mocha.js")).unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, MOCHA_RM1, "no bin/mocha.js");
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        let entry = root.join("node_modules/mocha/bin/mocha.js");
        fs::remove_file(&entry).unwrap();
        fs::create_dir(&entry).unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, MOCHA_RM1, "bin/mocha.js is a folder");
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        fs::remove_dir_all(root.join("node_modules/mocha")).unwrap();
        fs::create_dir_all(root.join("node_modules/.bin")).unwrap();
        fs::write(
            root.join("node_modules/.bin/mocha"),
            "#!/usr/bin/env node\n",
        )
        .unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, MOCHA_RM1, "only node_modules/.bin/mocha");
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        fs::remove_dir_all(root.join("node_modules")).unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, MOCHA_RM1, "no node_modules");
    }
    let padded_install = |total: usize| {
        let prefix = "{\"name\":\"mocha\",\"version\":\"12.0.3\",\"pad\":\"";
        let suffix = "\"}\n";
        let body = format!(
            "{prefix}{}{suffix}",
            "a".repeat(total - prefix.len() - suffix.len())
        );
        assert_eq!(body.len(), total);
        body
    };
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        fs::write(
            root.join("node_modules/mocha/package.json"),
            padded_install(1_048_576),
        )
        .unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_step(result, &["test/a.test.js"], &found, "1 MiB package");
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        fs::write(
            root.join("node_modules/mocha/package.json"),
            padded_install(1_048_577),
        )
        .unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, MOCHA_RM1, "1 MiB plus one byte package");
    }
}

#[test]
fn mocha_fast_settings_table() {
    const NAMES: [&str; 7] = [
        ".mocharc.js",
        ".mocharc.cjs",
        ".mocharc.mjs",
        ".mocharc.json",
        ".mocharc.jsonc",
        ".mocharc.yaml",
        ".mocharc.yml",
    ];
    let files = ["src/a.js", "test/a.test.js"];
    let found = mocha_found_description(1, 1);

    // RM4a (an unreadable ancestor folder) is left out: no portable fixture
    // exists here; a unit test of the scan helper covers it in the next step.
    assert_eq!(
        mocha_rm4a("<folder>"),
        "fast scope could not check <folder> for Mocha settings, so it cannot tell which test files would run"
    );

    for name in NAMES {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        fs::write(root.join(name), "x\n").unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, &mocha_rm4(name), name);
    }
    for name in NAMES {
        let (tmp, root) = mocha_fixture_under("real/repo", MOCHA_PKG, "12.0.3", &files);
        let parent = tmp.path().join("real");
        fs::write(parent.join(name), "x\n").unwrap();
        let expected = mocha_settings_entry(&parent, name);
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, &mocha_rm4(&expected), name);
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        fs::create_dir(root.join(".mocharc.json")).unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(
            result,
            &mocha_rm4(".mocharc.json"),
            "settings name is a folder",
        );
    }
    {
        let (tmp, root) = mocha_fixture_under("repo", MOCHA_PKG, "12.0.3", &files);
        fs::write(root.join(".mocharc.yml"), "x\n").unwrap();
        fs::write(root.join(".mocharc.js"), "x\n").unwrap();
        let parent = tmp.path();
        fs::write(parent.join(".mocharc.json"), "x\n").unwrap();
        fs::write(parent.join(".mocharc.cjs"), "x\n").unwrap();
        let expected = format!(
            "{}, {}, {}, {}",
            ".mocharc.js",
            ".mocharc.yml",
            mocha_settings_entry(parent, ".mocharc.cjs"),
            mocha_settings_entry(parent, ".mocharc.json")
        );
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(
            result,
            &mocha_rm4(&expected),
            "root then ancestors in fixed order",
        );
    }
    for value in ["{}", "null"] {
        let package = format!("{{\"scripts\":{{\"test\":\"mocha\"}},\"mocha\":{value}}}\n");
        let (_tmp, root) = mocha_fixture(&package, "12.0.3", &files);
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, &mocha_rm4("package.json (mocha key)"), value);
    }
    {
        let package = r#"{"scripts":{"test":"mocha"},"mocha":null}"#;
        let (_tmp, root) = mocha_fixture(package, "12.0.3", &files);
        fs::write(root.join(".mocharc.yml"), "x\n").unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(
            result,
            &mocha_rm4(".mocharc.yml, package.json (mocha key)"),
            "root file before package key",
        );
    }
    {
        let (tmp, root) = mocha_fixture_under("real/repo", MOCHA_PKG, "12.0.3", &files);
        fs::write(
            tmp.path().join("real/package.json"),
            "{\"name\":\"parent\",\"mocha\":{\"spec\":\"x\"}}\n",
        )
        .unwrap();
        fs::write(root.join("test/mocha.opts"), "--recursive\n").unwrap();
        fs::write(root.join(".mocharc"), "x\n").unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_step(
            result,
            &["test/a.test.js"],
            &found,
            "parent key, mocha.opts and bare .mocharc plan",
        );
    }
    for (label, options) in [
        ("no options", None),
        ("empty options", Some("")),
        ("blank options", Some("  \t\n ")),
    ] {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        let options = options.map(std::ffi::OsStr::new);
        let result = mocha_steps(
            &root,
            vec![node_change("src/a.js")],
            Host::Windows,
            root.as_std_path(),
            options,
        );
        assert_mocha_step(result, &["test/a.test.js"], &found, label);
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        let result = mocha_steps(
            &root,
            vec![node_change("src/a.js")],
            Host::Windows,
            root.as_std_path(),
            Some(std::ffi::OsStr::new("--bail")),
        );
        assert_mocha_err(result, MOCHA_RM8, "--bail");
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        let result = mocha_steps(
            &root,
            vec![node_change("src/a.js")],
            Host::Windows,
            root.as_std_path(),
            Some(std::ffi::OsStr::from_bytes(b"--bail\xff")),
        );
        assert_mocha_err(result, MOCHA_RM8, "non-UTF-8 MOCHA_OPTIONS");
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        fs::write(root.join(".mocharc.json"), "x\n").unwrap();
        let result = mocha_steps(
            &root,
            vec![node_change("src/a.js")],
            Host::Windows,
            root.as_std_path(),
            Some(std::ffi::OsStr::new("--bail")),
        );
        assert_mocha_err(result, &mocha_rm4(".mocharc.json"), "RM4 beats RM8");
    }
    {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mut root_path = tmp.path().to_path_buf();
        for _ in 0..66 {
            root_path.push("a");
        }
        fs::create_dir_all(root_path.join("node_modules/mocha/bin")).unwrap();
        fs::write(root_path.join("package.json"), MOCHA_PKG).unwrap();
        fs::write(
            root_path.join("node_modules/mocha/package.json"),
            "{\"name\":\"mocha\",\"version\":\"12.0.3\"}\n",
        )
        .unwrap();
        fs::write(
            root_path.join("node_modules/mocha/bin/mocha.js"),
            "throw new Error(\"the real Mocha must not run\");\n",
        )
        .unwrap();
        fs::create_dir_all(root_path.join("src")).unwrap();
        fs::write(root_path.join("src/a.js"), "// x\n").unwrap();
        fs::create_dir_all(root_path.join("test")).unwrap();
        fs::write(root_path.join("test/a.test.js"), "// x\n").unwrap();
        let root = camino::Utf8PathBuf::from_path_buf(root_path).expect("utf8 depth root");
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, MOCHA_RM4B, "settings depth limit");
    }
}

#[test]
fn mocha_fast_selection_table() {
    for ext in ["js", "cjs", "mjs"] {
        let names = [
            format!("a.test.{ext}"),
            format!("a.spec.{ext}"),
            format!("a-test.{ext}"),
            format!("a_test.{ext}"),
            format!("test-a.{ext}"),
        ];
        for name in names {
            let beside = format!("src/{name}");
            let (_tmp_b, root_b) =
                mocha_fixture(MOCHA_PKG, "12.0.3", &["src/a.js", beside.as_str()]);
            let result = mocha_at_root(&root_b, vec![node_change("src/a.js")]);
            assert_mocha_step(
                result,
                &[beside.as_str()],
                &mocha_found_description(1, 1),
                &format!("beside {beside}"),
            );
            let mirror = format!("test/{name}");
            let (_tmp_m, root_m) =
                mocha_fixture(MOCHA_PKG, "12.0.3", &["src/a.js", mirror.as_str()]);
            let result = mocha_at_root(&root_m, vec![node_change("src/a.js")]);
            assert_mocha_step(
                result,
                &[mirror.as_str()],
                &mocha_found_description(1, 1),
                &format!("mirror {mirror}"),
            );
        }
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &["lib/b/c.js", "test/b/c.test.js"]);
        let result = mocha_at_root(&root, vec![node_change("lib/b/c.js")]);
        assert_mocha_step(
            result,
            &["test/b/c.test.js"],
            &mocha_found_description(1, 1),
            "lib prefix stripped",
        );
    }
    {
        let (_tmp, root) =
            mocha_fixture(MOCHA_PKG, "12.0.3", &["tools/x.js", "test/tools/x.test.js"]);
        let result = mocha_at_root(&root, vec![node_change("tools/x.js")]);
        assert_mocha_step(
            result,
            &["test/tools/x.test.js"],
            &mocha_found_description(1, 1),
            "no prefix mirrors under test/tools",
        );
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &["x.js", "test/x.test.js"]);
        let result = mocha_at_root(&root, vec![node_change("x.js")]);
        assert_mocha_step(
            result,
            &["test/x.test.js"],
            &mocha_found_description(1, 1),
            "root source mirrors under test",
        );
    }
    {
        let (_tmp, root) = mocha_fixture(
            MOCHA_PKG,
            "12.0.3",
            &[
                "src/lib/a.js",
                "test/lib/a.test.js",
                "test/src/lib/a.test.js",
            ],
        );
        let result = mocha_at_root(&root, vec![node_change("src/lib/a.js")]);
        assert_mocha_step(
            result,
            &["test/lib/a.test.js"],
            &mocha_found_description(1, 1),
            "only one leading src or lib is stripped",
        );
    }
    {
        let (_tmp, root) = mocha_fixture(
            MOCHA_PKG,
            "12.0.3",
            &["src/a.js", "src/a.test.js", "test/a.test.js"],
        );
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_step(
            result,
            &["src/a.test.js", "test/a.test.js"],
            &mocha_found_description(2, 2),
            "sibling and mirror both selected",
        );
    }
    for file in ["src/A.test.js", "test/A.test.js"] {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &["src/a.js", file]);
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(
            result,
            &mocha_rm6("src/a.js"),
            &format!("case differs {file}"),
        );
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &["test.js"]);
        let result = mocha_at_root(&root, vec![node_change("test.js")]);
        assert_mocha_step(
            result,
            &["test.js"],
            &mocha_changed_description(1),
            "changed test.js",
        );
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &["src/a.test.js"]);
        let result = mocha_at_root(&root, vec![py_change("src/a.js", "Deleted", None)]);
        assert_mocha_step(
            result,
            &["src/a.test.js"],
            &mocha_found_description(1, 1),
            "deleted source selects sibling test",
        );
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &[]);
        let result = mocha_at_root(&root, vec![py_change("src/a.test.js", "Deleted", None)]);
        assert_mocha_err(result, NODE_NO_SOURCE, "deleted test alone");
    }
    {
        let (_tmp, root) = mocha_fixture(
            MOCHA_PKG,
            "12.0.3",
            &["src/a.js", "src/b.js", "src/b.test.js"],
        );
        let result = mocha_at_root(
            &root,
            vec![node_change("src/a.js"), node_change("src/b.js")],
        );
        assert_mocha_err(
            result,
            &mocha_rm6("src/a.js"),
            "source without match beside runnable test",
        );
    }
    for path in ["test/helper.js", "test/support/user.js"] {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &[path]);
        let result = mocha_at_root(&root, vec![node_change(path)]);
        assert_mocha_err(result, &mocha_rm5(path), path);
    }
    {
        let (_tmp, root) = mocha_fixture(
            MOCHA_PKG,
            "12.0.3",
            &["Test/helper.js", "Test/helper.test.js"],
        );
        let result = mocha_at_root(&root, vec![node_change("Test/helper.js")]);
        assert_mocha_step(
            result,
            &["Test/helper.test.js"],
            &mocha_found_description(1, 1),
            "Test/helper.js is an ordinary source",
        );
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &["src/a.js"]);
        fs::create_dir_all(root.join("src/a.test.js")).unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(
            result,
            &mocha_rm6("src/a.js"),
            "directory named a.test.js is not a match",
        );
    }
}

#[test]
fn mocha_fast_shared_refusals_table() {
    let files = ["src/a.js", "test/a.test.js"];
    let control = |list: &str| format!("changed path(s) contain control characters: {list}");
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        let result = mocha_at_root(&root, vec![node_change("src/a\u{1}b.js")]);
        assert_mocha_err(
            result,
            &control("src/a\\u{1}b.js"),
            "control character in path",
        );
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        let result = mocha_at_root(
            &root,
            vec![py_change("src/b.js", "Renamed", Some("src/old\u{1}.js"))],
        );
        assert_mocha_err(
            result,
            &control("src/old\\u{1}.js"),
            "control character in old path",
        );
    }
    {
        let (_tmp, root) = mocha_fixture(
            MOCHA_PKG,
            "12.0.3",
            &["package-lock.json", "src/a.js", "test/a.test.js"],
        );
        let result = mocha_at_root(
            &root,
            vec![
                node_change("package.json"),
                node_change("package-lock.json"),
            ],
        );
        assert_mocha_err(
            result,
            &node_manifest("package-lock.json, package.json"),
            "package.json and package-lock.json",
        );
    }
    for path in [".gitignore", "src/a.ts", "src/a.jsx", "data.json"] {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &[path]);
        let result = mocha_at_root(&root, vec![node_change(path)]);
        assert_mocha_err(result, &node_unowned(path), path);
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &[".gitignore", "src/a.js"]);
        let result = mocha_at_root(
            &root,
            vec![node_change("package.json"), node_change(".gitignore")],
        );
        assert_mocha_err(
            result,
            &node_unowned(".gitignore"),
            "unowned beats manifest",
        );
    }
    for path in ["src/we ird.js", "src/-a.js"] {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &[path]);
        let result = mocha_at_root(&root, vec![node_change(path)]);
        assert_mocha_err(result, &node_special(path), path);
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &["pkg/a.js", "pkg/package.json"]);
        let result = mocha_at_root(&root, vec![node_change("pkg/a.js")]);
        assert_mocha_err(
            result,
            &format!("{NODE_NESTED}: pkg/a.js"),
            "nested package",
        );
    }
    {
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &files);
        let result = mocha_at_root(&root, vec![node_change("src/gone/a.js")]);
        assert_mocha_err(
            result,
            &node_missing_folder("./src/gone"),
            "missing source folder",
        );
    }
    #[cfg(unix)]
    {
        let path = "src/a\\b.js";
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &[path]);
        let result = mocha_at_root(&root, vec![node_change(path)]);
        assert_mocha_err(
            result,
            &node_special(path),
            "literal Unix backslash in file name",
        );
    }
    let names_for = |extra: usize| -> Vec<String> {
        (0..300)
            .map(|index| {
                if index == 0 {
                    format!("specs/t0000{}.test.js", "x".repeat(extra))
                } else {
                    format!("specs/t{index:04}.test.js")
                }
            })
            .collect()
    };
    {
        let names = names_for(1);
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let joined = refs.join(" ");
        assert_eq!(joined.len(), 6000);
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &refs);
        let changes: Vec<ChangedFile> = refs.iter().map(|path| node_change(path)).collect();
        let result = mocha_at_root(&root, changes);
        assert_mocha_step(
            result,
            &refs,
            &mocha_changed_description(300),
            "6000 joined bytes plan",
        );
    }
    {
        let names = names_for(2);
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let joined = refs.join(" ");
        assert_eq!(joined.len(), 6001);
        let (_tmp, root) = mocha_fixture(MOCHA_PKG, "12.0.3", &refs);
        let changes: Vec<ChangedFile> = refs.iter().map(|path| node_change(path)).collect();
        let result = mocha_at_root(&root, changes);
        assert_mocha_err(
            result,
            "too many test files to pass on one command line (300 files, 6001 bytes of arguments, limit 6000)",
            "6001 joined bytes refused",
        );
    }
}

#[cfg(unix)]
#[test]
fn mocha_fast_unix_links_and_real_ancestors() {
    use std::os::unix::fs::symlink;
    let files = ["src/a.js", "test/a.test.js"];
    let found = mocha_found_description(1, 1);
    {
        let (_tmp, root) = mocha_fixture_under("repo", MOCHA_PKG, "12.0.3", &files);
        let store = root.join("node_modules/.pnpm/mocha@12.0.3/node_modules/mocha");
        fs::create_dir_all(store.parent().unwrap()).unwrap();
        fs::rename(root.join("node_modules/mocha"), &store).unwrap();
        symlink(
            ".pnpm/mocha@12.0.3/node_modules/mocha",
            root.join("node_modules/mocha"),
        )
        .unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_step(result, &["test/a.test.js"], &found, "internal symlink");
    }
    {
        let (_tmp, root) = mocha_fixture_under("repo", MOCHA_PKG, "12.0.3", &files);
        let link = root.join("node_modules/mocha");
        fs::remove_dir_all(&link).unwrap();
        symlink("mocha-gone", &link).unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, MOCHA_RM1, "dangling symlink");
    }
    {
        let outside = tempfile::tempdir().unwrap();
        let outside_install = outside.path().join("mocha");
        fs::create_dir_all(outside_install.join("bin")).unwrap();
        fs::write(
            outside_install.join("package.json"),
            "{\"name\":\"mocha\",\"version\":\"12.0.3\"}\n",
        )
        .unwrap();
        fs::write(outside_install.join("bin/mocha.js"), "// x\n").unwrap();
        let (_tmp, root) = mocha_fixture_under("repo", MOCHA_PKG, "12.0.3", &files);
        let link = root.join("node_modules/mocha");
        fs::remove_dir_all(&link).unwrap();
        symlink(&outside_install, &link).unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, MOCHA_RM3, "outside symlink");
    }
    {
        let (_tmp, root) = mocha_fixture_under("repo", MOCHA_PKG, "12.0.3", &files);
        let sibling_install = root
            .as_std_path()
            .parent()
            .unwrap()
            .join("repo-x")
            .join("mocha");
        fs::create_dir_all(sibling_install.join("bin")).unwrap();
        fs::write(
            sibling_install.join("package.json"),
            "{\"name\":\"mocha\",\"version\":\"12.0.3\"}\n",
        )
        .unwrap();
        fs::write(sibling_install.join("bin/mocha.js"), "// x\n").unwrap();
        let link = root.join("node_modules/mocha");
        fs::remove_dir_all(&link).unwrap();
        symlink(&sibling_install, &link).unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        assert_mocha_err(result, MOCHA_RM3, "prefix sibling symlink");
    }
    {
        let (tmp, root) = mocha_fixture_under("real/repo", MOCHA_PKG, "12.0.3", &files);
        let real_parent = tmp.path().join("real");
        fs::write(real_parent.join(".mocharc.json"), "x\n").unwrap();
        let alias = camino::Utf8PathBuf::from_path_buf(tmp.path().join("alias")).unwrap();
        symlink(root.as_std_path(), alias.as_std_path()).unwrap();
        let result = mocha_steps(
            &alias,
            vec![node_change("src/a.js")],
            Host::Linux,
            alias.as_std_path(),
            None,
        );
        assert_mocha_err(
            result,
            &mocha_rm4(&mocha_settings_entry(&real_parent, ".mocharc.json")),
            "real ancestor settings through alias",
        );
    }
}

#[cfg(windows)]
#[test]
fn mocha_fast_windows_link_containment() {
    let make_junction = |link: &Path, target: &Path| {
        let output = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(mklink_path(link))
            .arg(mklink_path(target))
            .output()
            .expect("run mklink");
        assert!(
            output.status.success(),
            "mklink /J {} {} failed: {}",
            link.display(),
            target.display(),
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let files = ["src/a.js", "test/a.test.js"];
    let found = mocha_found_description(1, 1);
    {
        let (_tmp, root) = mocha_fixture_under("repo", MOCHA_PKG, "12.0.3", &files);
        let store = root.join(".store/mocha");
        fs::create_dir_all(store.parent().unwrap()).unwrap();
        fs::rename(root.join("node_modules/mocha"), &store).unwrap();
        let link = root.join("node_modules/mocha");
        make_junction(link.as_std_path(), store.as_std_path());
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        fs::remove_dir(&link).unwrap();
        assert_mocha_step(result, &["test/a.test.js"], &found, "internal junction");
    }
    {
        let (_tmp, root) = mocha_fixture_under("repo", MOCHA_PKG, "12.0.3", &files);
        let target = root.join("gone-target");
        fs::create_dir_all(&target).unwrap();
        let link = root.join("node_modules/mocha");
        fs::remove_dir_all(&link).unwrap();
        make_junction(link.as_std_path(), target.as_std_path());
        fs::remove_dir(&target).unwrap();
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        fs::remove_dir(&link).unwrap();
        assert_mocha_err(result, MOCHA_RM1, "dangling junction");
    }
    {
        let outside = tempfile::tempdir().unwrap();
        let outside_install = outside.path().join("mocha");
        fs::create_dir_all(outside_install.join("bin")).unwrap();
        fs::write(
            outside_install.join("package.json"),
            "{\"name\":\"mocha\",\"version\":\"12.0.3\"}\n",
        )
        .unwrap();
        fs::write(outside_install.join("bin/mocha.js"), "// x\n").unwrap();
        let (_tmp, root) = mocha_fixture_under("repo", MOCHA_PKG, "12.0.3", &files);
        let link = root.join("node_modules/mocha");
        fs::remove_dir_all(&link).unwrap();
        make_junction(link.as_std_path(), &outside_install);
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        fs::remove_dir(&link).unwrap();
        assert_mocha_err(result, MOCHA_RM3, "outside junction");
    }
    {
        let (_tmp, root) = mocha_fixture_under("repo", MOCHA_PKG, "12.0.3", &files);
        let sibling_install = root
            .as_std_path()
            .parent()
            .unwrap()
            .join("repo-x")
            .join("mocha");
        fs::create_dir_all(sibling_install.join("bin")).unwrap();
        fs::write(
            sibling_install.join("package.json"),
            "{\"name\":\"mocha\",\"version\":\"12.0.3\"}\n",
        )
        .unwrap();
        fs::write(sibling_install.join("bin/mocha.js"), "// x\n").unwrap();
        let link = root.join("node_modules/mocha");
        fs::remove_dir_all(&link).unwrap();
        make_junction(link.as_std_path(), &sibling_install);
        let result = mocha_at_root(&root, vec![node_change("src/a.js")]);
        fs::remove_dir(&link).unwrap();
        assert_mocha_err(result, MOCHA_RM3, "prefix sibling junction");
    }
    {
        let (_tmp, root) = mocha_fixture_under("repo", MOCHA_PKG, "12.0.3", &files);
        let flipped: String = root
            .as_str()
            .chars()
            .map(|ch| {
                if ch.is_ascii_uppercase() {
                    ch.to_ascii_lowercase()
                } else if ch.is_ascii_lowercase() {
                    ch.to_ascii_uppercase()
                } else {
                    ch
                }
            })
            .collect();
        let flipped_root = camino::Utf8PathBuf::from(flipped);
        let result = mocha_steps(
            &flipped_root,
            vec![node_change("src/a.js")],
            Host::Windows,
            root.as_std_path(),
            None,
        );
        assert_mocha_step(result, &["test/a.test.js"], &found, "case-variant root");
    }
    {
        let (_tmp, root) = mocha_fixture_under("repo", MOCHA_PKG, "12.0.3", &files);
        let verbatim = camino::Utf8PathBuf::from(format!("\\\\?\\{}", root.as_str()));
        let result = mocha_steps(
            &verbatim,
            vec![node_change("src/a.js")],
            Host::Windows,
            root.as_std_path(),
            None,
        );
        assert_mocha_step(result, &["test/a.test.js"], &found, "verbatim root");
    }
}
