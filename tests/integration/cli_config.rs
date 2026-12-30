use crate::common::{TempEnv, git_add_and_commit, run_cli, run_cli_isolated, setup_git_repo};
use serde_json::Value;
use serial_test::serial;
use std::fs;
use std::process::Command;
use tempfile::tempdir;

fn assert_isolated_config_command_succeeds(subcommand: &str) {
    let tmp = tempdir().unwrap();
    let root = tmp.path();

    setup_git_repo(root);
    fs::write(root.join("dummy.txt"), "content").unwrap();
    git_add_and_commit(root, "initial");

    let (stdout, stderr, code) = run_cli_isolated(root, &["init"]);
    assert_eq!(
        code, 0,
        "ledgerful init failed (code {code}): stderr={stderr} stdout={stdout}"
    );

    let (stdout, stderr, code) = run_cli_isolated(root, &["config", subcommand]);
    assert_eq!(
        code, 0,
        "ledgerful config {subcommand} failed (code {code}): stderr={stderr} stdout={stdout}"
    );
}

#[test]
#[allow(non_snake_case)]
fn test_config_verify_default__slow() {
    assert_isolated_config_command_succeeds("verify");
}

#[test]
#[allow(non_snake_case)]
fn test_config_view_shows_values__slow() {
    assert_isolated_config_command_succeeds("view");
}

#[test]
#[allow(non_snake_case)]
fn test_config_schema_output__slow() {
    assert_isolated_config_command_succeeds("schema");
}

/// 0131 DoD-2 end-to-end: `config schema` human + JSON empty wiring (not only
/// pure helpers). Fresh index with no `.env.example` → NoMatches honesty.
#[test]
#[allow(non_snake_case)]
fn test_config_schema_empty_cli_human_and_json_envelope__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();

    setup_git_repo(root);
    fs::write(root.join("dummy.txt"), "content").unwrap();
    // No `.env.example` → empty env_declarations after index.
    git_add_and_commit(root, "initial");

    let exe = env!("CARGO_BIN_EXE_ledgerful");
    let init_out = Command::new(exe)
        .arg("init")
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        init_out.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );

    let index_out = Command::new(exe)
        .args(["index", "--incremental"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        index_out.status.success(),
        "index failed: {}",
        String::from_utf8_lossy(&index_out.stderr)
    );

    let human_out = Command::new(exe)
        .args(["config", "schema"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        human_out.status.success(),
        "config schema failed: {}",
        String::from_utf8_lossy(&human_out.stderr)
    );
    let human = String::from_utf8_lossy(&human_out.stdout);
    assert!(
        human.contains("No env schema declarations")
            || human.contains(".env.example")
            || human.contains("index --incremental"),
        "human empty output should teach why/next-step, got: {human}"
    );
    assert!(
        human.contains("Variable") || human.contains("──"),
        "human path still prints the table header after the message, got: {human}"
    );

    let json_out = Command::new(exe)
        .args(["config", "schema", "--json"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        json_out.status.success(),
        "config schema --json failed: {}",
        String::from_utf8_lossy(&json_out.stderr)
    );
    let v: Value = serde_json::from_slice(&json_out.stdout).unwrap_or_else(|e| {
        panic!(
            "expected JSON object envelope for empty schema, parse error {e}: {}",
            String::from_utf8_lossy(&json_out.stdout)
        )
    });
    assert!(
        v.is_object(),
        "empty config schema --json must be honesty envelope object, got: {v}"
    );
    assert!(
        v.get("results")
            .and_then(|r| r.as_array())
            .is_some_and(|a| a.is_empty()),
        "expected results: [] in empty envelope: {v}"
    );
    let reason = v["emptyReason"].as_str().unwrap_or("");
    assert!(
        reason == "noMatches" || reason == "noIndexedData" || reason == "staleIndex",
        "expected emptyReason honesty token, got: {v}"
    );
    let message = v["message"].as_str().unwrap_or("");
    assert!(
        message.contains(".env.example")
            || message.contains("index --incremental")
            || message.contains("No env schema"),
        "JSON message should teach next step, got: {v}"
    );
}

/// CG-F35 (requirement #4, #7): `config diff` must separate "referenced in
/// production code but undeclared" from "referenced only from test/example
/// files but undeclared" rather than mixing both into one undifferentiated
/// list. The test/example-only signal must stay visible (not hidden behind
/// a flag) in both human and JSON output, just clearly separated.
#[test]
#[allow(non_snake_case)]
fn test_config_diff_separates_test_only_from_production_missing_declarations__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();

    setup_git_repo(root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("tests")).unwrap();
    fs::write(
        root.join("src/main.rs"),
        r#"fn main() { let _ = std::env::var("PROD_ONLY_VAR"); }"#,
    )
    .unwrap();
    fs::write(
        root.join("tests/some_test.rs"),
        r#"fn helper() { let _ = std::env::var("TEST_ONLY_VAR"); }"#,
    )
    .unwrap();
    git_add_and_commit(root, "initial");

    let exe = env!("CARGO_BIN_EXE_ledgerful");
    Command::new(exe)
        .arg("init")
        .current_dir(root)
        .output()
        .unwrap();
    let index_out = Command::new(exe)
        .args(["index", "--incremental"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        index_out.status.success(),
        "index failed: {}",
        String::from_utf8_lossy(&index_out.stderr)
    );

    // Human output: production gap stays in the primary section,
    // test-only gap appears in its own clearly-labeled section, not
    // suppressed.
    let human_out = Command::new(exe)
        .args(["config", "diff"])
        .current_dir(root)
        .output()
        .unwrap();
    let human_stdout = String::from_utf8_lossy(&human_out.stdout);
    assert!(
        human_stdout.contains("PROD_ONLY_VAR"),
        "expected production-only var in output: {human_stdout}"
    );
    assert!(
        human_stdout.contains("TEST_ONLY_VAR"),
        "expected test-only var to remain visible (not hidden), got: {human_stdout}"
    );
    assert!(
        human_stdout.contains("Test/example-only references"),
        "expected a clearly-labeled lower-priority section, got: {human_stdout}"
    );

    // JSON output: both sections present and machine-readable, with no
    // need for a special flag to see test-only entries.
    let json_out = Command::new(exe)
        .args(["config", "diff", "--json"])
        .current_dir(root)
        .output()
        .unwrap();
    let v: Value = serde_json::from_slice(&json_out.stdout).unwrap();

    let prod_vars: Vec<&str> = v["missing_declarations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["var_name"].as_str().unwrap())
        .collect();
    assert!(
        prod_vars.contains(&"PROD_ONLY_VAR"),
        "expected PROD_ONLY_VAR in missing_declarations: {v}"
    );
    assert!(
        !prod_vars.contains(&"TEST_ONLY_VAR"),
        "TEST_ONLY_VAR must not be mixed into the production section: {v}"
    );

    let test_only_vars: Vec<&str> = v["missing_declarations_test_or_example_only"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["var_name"].as_str().unwrap())
        .collect();
    assert!(
        test_only_vars.contains(&"TEST_ONLY_VAR"),
        "expected TEST_ONLY_VAR reachable in JSON without a special flag: {v}"
    );
}

/// TA19 R1/R2: `config diff -v` must not enable debug-level tracing output.
/// The global `-v` flag still controls tracing for every other command, but
/// for `config diff` it must be ignored so the report stays readable.
#[test]
#[serial_test::serial(env)]
#[allow(non_snake_case)]
fn config_diff_global_verbose_does_not_emit_debug_tracing__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();

    setup_git_repo(root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/main.rs"),
        r#"fn main() { let _ = std::env::var("LEDGERFUL_TEST_VAR"); }"#,
    )
    .unwrap();
    git_add_and_commit(root, "initial");

    let exe = env!("CARGO_BIN_EXE_ledgerful");
    Command::new(exe)
        .arg("init")
        .current_dir(root)
        .output()
        .unwrap();
    let index_out = Command::new(exe)
        .args(["index", "--incremental"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        index_out.status.success(),
        "index failed: {}",
        String::from_utf8_lossy(&index_out.stderr)
    );

    // Remove RUST_LOG so we are testing the `-v` flag in isolation.
    let _rust_log_guard = TempEnv::remove("RUST_LOG");
    let out = Command::new(exe)
        .args(["config", "diff", "-v"])
        .current_dir(root)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "config diff -v failed: {stderr}");
    assert!(
        !stderr.lines().any(|line| line.starts_with("DEBUG")),
        "expected no DEBUG tracing lines on stderr, got: {stderr}"
    );
    assert!(
        stdout.contains("LEDGERFUL_TEST_VAR"),
        "global -v should still act as the internal-env-var filter for config diff: {stdout}"
    );
}

#[derive(Clone, Copy)]
struct ConfigDiffCase {
    name: &'static str,
    /// Source-file fixture: either a `src/main.rs` snippet referencing an
    /// internal var, or a `.env.example` with the given contents.
    fixture: ConfigDiffFixture,
    /// Extra command-line args beyond `config diff`.
    extra_args: &'static [&'static str],
    /// Var names that must appear in `missing_declarations`.
    expect_in_missing: &'static [&'static str],
    /// Var names that must NOT appear in `missing_declarations`.
    expect_not_in_missing: &'static [&'static str],
    /// Var names that must appear in `internal_env_vars`.
    expect_in_internal: &'static [&'static str],
    /// Var names that must NOT appear in `internal_env_vars`.
    expect_not_in_internal: &'static [&'static str],
    /// If true, the JSON must not contain an `internal_env_vars` key at all.
    expect_internal_absent: bool,
    /// Var names that must appear in `unused_declarations`.
    expect_in_unused: &'static [&'static str],
    /// Var names that must NOT appear in `unused_declarations`.
    expect_not_in_unused: &'static [&'static str],
    /// Extra JSON assertions: (var_name, expected note, expected file_paths len).
    internal_note_checks: &'static [(&'static str, &'static str, usize)],
    /// Extra human-output assertions.
    human_contains: &'static [&'static str],
    /// For declared-but-unreferenced tail checks: var names that must not
    /// appear after the "Declared but not referenced in code:" heading.
    human_unused_tail_must_not_contain: &'static [&'static str],
}

#[derive(Clone, Copy)]
enum ConfigDiffFixture {
    MainRsInternal(&'static str),
    EnvExample(&'static str),
    EnvExampleWithSchema {
        env_example: &'static str,
        schema_json: &'static str,
    },
}

/// TA19 / TA21: consolidated `config diff` internal-env-var behavior.
/// The two blocked dimensions (DEBUG stderr + test-vs-prod separation) stay as
/// standalone tests above.
#[rstest::rstest]
#[case::default_internal_filtered(ConfigDiffCase {
    name: "default_internal_filtered",
    fixture: ConfigDiffFixture::MainRsInternal(
        r#"fn main() { let _ = std::env::var("LEDGERFUL_TEST_VAR"); }"#,
    ),
    extra_args: &["--json"],
    expect_in_missing: &[],
    expect_not_in_missing: &["LEDGERFUL_TEST_VAR"],
    expect_in_internal: &["LEDGERFUL_TEST_VAR"],
    expect_not_in_internal: &[],
    expect_internal_absent: false,
    expect_in_unused: &[],
    expect_not_in_unused: &[],
    internal_note_checks: &[],
    human_contains: &[],
    human_unused_tail_must_not_contain: &[],
})]
#[case::show_internal_lists_internal(ConfigDiffCase {
    name: "show_internal_lists_internal",
    fixture: ConfigDiffFixture::MainRsInternal(
        r#"fn main() { let _ = std::env::var("LEDGERFUL_TEST_VAR"); }"#,
    ),
    extra_args: &["--show-internal", "--json"],
    expect_in_missing: &["LEDGERFUL_TEST_VAR"],
    expect_not_in_missing: &[],
    expect_in_internal: &[],
    expect_not_in_internal: &[],
    expect_internal_absent: true,
    expect_in_unused: &[],
    expect_not_in_unused: &[],
    internal_note_checks: &[],
    human_contains: &[],
    human_unused_tail_must_not_contain: &[],
})]
#[case::default_internal_unused_filtered(ConfigDiffCase {
    name: "default_internal_unused_filtered",
    fixture: ConfigDiffFixture::EnvExample(
        "OLLAMA_CLOUD_API_KEY=\nOPENROUTER_API_KEY=\nUSED_NORMAL_VAR=\n",
    ),
    extra_args: &["--json"],
    expect_in_missing: &[],
    expect_not_in_missing: &[],
    expect_in_internal: &["OLLAMA_CLOUD_API_KEY", "OPENROUTER_API_KEY"],
    expect_not_in_internal: &[],
    expect_internal_absent: false,
    expect_in_unused: &["USED_NORMAL_VAR"],
    expect_not_in_unused: &["OLLAMA_CLOUD_API_KEY", "OPENROUTER_API_KEY"],
    internal_note_checks: &[("OLLAMA_CLOUD_API_KEY", "declared but not directly referenced", 0)],
    human_contains: &[
        "Internal env vars",
        "OLLAMA_CLOUD_API_KEY",
        "declared but not directly referenced",
    ],
    human_unused_tail_must_not_contain: &["OLLAMA_CLOUD_API_KEY"],
})]
#[case::show_internal_lists_internal_unused(ConfigDiffCase {
    name: "show_internal_lists_internal_unused",
    fixture: ConfigDiffFixture::EnvExample(
        "OLLAMA_CLOUD_API_KEY=\nOPENROUTER_API_KEY=\nUSED_NORMAL_VAR=\n",
    ),
    extra_args: &["--show-internal", "--json"],
    expect_in_missing: &[],
    expect_not_in_missing: &[],
    expect_in_internal: &[],
    expect_not_in_internal: &[],
    expect_internal_absent: true,
    expect_in_unused: &["OLLAMA_CLOUD_API_KEY", "OPENROUTER_API_KEY", "USED_NORMAL_VAR"],
    expect_not_in_unused: &[],
    internal_note_checks: &[],
    human_contains: &[],
    human_unused_tail_must_not_contain: &[],
})]
#[case::explicit_schema_keeps_internal_in_unused(ConfigDiffCase {
    name: "explicit_schema_keeps_internal_in_unused",
    fixture: ConfigDiffFixture::EnvExampleWithSchema {
        env_example: "EXPLICIT_LEDGERFUL_VAR=\nOLLAMA_CLOUD_API_KEY=\n",
        schema_json: r#"{"EXPLICIT_LEDGERFUL_VAR": "explicit"}"#,
    },
    extra_args: &["--json"],
    expect_in_missing: &[],
    expect_not_in_missing: &[],
    expect_in_internal: &["OLLAMA_CLOUD_API_KEY"],
    expect_not_in_internal: &["EXPLICIT_LEDGERFUL_VAR"],
    expect_internal_absent: false,
    expect_in_unused: &["EXPLICIT_LEDGERFUL_VAR"],
    expect_not_in_unused: &[],
    internal_note_checks: &[],
    human_contains: &[],
    human_unused_tail_must_not_contain: &[],
})]
fn config_diff_internal_var_handling(#[case] case: ConfigDiffCase) {
    let tmp = tempdir().unwrap();
    let root = tmp.path();

    setup_git_repo(root);
    match case.fixture {
        ConfigDiffFixture::MainRsInternal(src) => {
            fs::create_dir_all(root.join("src")).unwrap();
            fs::write(root.join("src/main.rs"), src).unwrap();
        }
        ConfigDiffFixture::EnvExample(contents) => {
            fs::write(root.join(".env.example"), contents).unwrap();
        }
        ConfigDiffFixture::EnvExampleWithSchema {
            env_example,
            schema_json: _,
        } => {
            fs::write(root.join(".env.example"), env_example).unwrap();
        }
    }
    git_add_and_commit(root, "initial");

    let exe = env!("CARGO_BIN_EXE_ledgerful");
    Command::new(exe)
        .arg("init")
        .current_dir(root)
        .output()
        .unwrap();

    if let ConfigDiffFixture::EnvExampleWithSchema { schema_json, .. } = case.fixture {
        fs::write(root.join(".ledgerful/schema.json"), schema_json).unwrap();
    }

    let index_out = Command::new(exe)
        .args(["index", "--incremental"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        index_out.status.success(),
        "index failed: {}",
        String::from_utf8_lossy(&index_out.stderr)
    );

    let mut args = vec!["config", "diff"];
    args.extend(case.extra_args);
    let out = Command::new(exe)
        .args(&args)
        .current_dir(root)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "config diff {:?} failed: {}",
        case.extra_args,
        String::from_utf8_lossy(&out.stderr)
    );

    let v: Value = serde_json::from_slice(&out.stdout).unwrap();

    let missing_vars: Vec<&str> = v["missing_declarations"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|entry| entry["var_name"].as_str().unwrap())
                .collect()
        })
        .unwrap_or_default();
    for var in case.expect_in_missing {
        assert!(
            missing_vars.contains(var),
            "case {}: expected {} in missing_declarations: {}",
            case.name,
            var,
            stdout
        );
    }
    for var in case.expect_not_in_missing {
        assert!(
            !missing_vars.contains(var),
            "case {}: {} must not be in missing_declarations: {}",
            case.name,
            var,
            stdout
        );
    }

    if case.expect_internal_absent {
        assert!(
            v.get("internal_env_vars").is_none(),
            "case {}: internal_env_vars key must be absent: {}",
            case.name,
            stdout
        );
    }

    let internal_entries: Vec<&Value> = v["internal_env_vars"]
        .as_array()
        .map(|arr| arr.iter().collect())
        .unwrap_or_default();
    let internal_names: Vec<&str> = internal_entries
        .iter()
        .map(|entry| entry["var_name"].as_str().unwrap())
        .collect();
    for var in case.expect_in_internal {
        assert!(
            internal_names.contains(var),
            "case {}: expected {} in internal_env_vars: {}",
            case.name,
            var,
            stdout
        );
    }
    for var in case.expect_not_in_internal {
        assert!(
            !internal_names.contains(var),
            "case {}: {} must not be in internal_env_vars: {}",
            case.name,
            var,
            stdout
        );
    }
    for (var, expected_note, expected_paths_len) in case.internal_note_checks {
        let entry = internal_entries
            .iter()
            .find(|e| e["var_name"].as_str() == Some(var))
            .unwrap_or_else(|| panic!("case {}: missing internal entry for {}", case.name, var));
        assert_eq!(
            entry["file_paths"].as_array().unwrap().len(),
            *expected_paths_len,
            "case {}: {} file_paths length mismatch: {}",
            case.name,
            var,
            stdout
        );
        assert_eq!(
            entry["note"].as_str(),
            Some(*expected_note),
            "case {}: {} note mismatch: {}",
            case.name,
            var,
            stdout
        );
    }

    let unused_vars: Vec<&str> = v["unused_declarations"]
        .as_array()
        .map(|arr| arr.iter().map(|entry| entry.as_str().unwrap()).collect())
        .unwrap_or_default();
    for var in case.expect_in_unused {
        assert!(
            unused_vars.contains(var),
            "case {}: expected {} in unused_declarations: {}",
            case.name,
            var,
            stdout
        );
    }
    for var in case.expect_not_in_unused {
        assert!(
            !unused_vars.contains(var),
            "case {}: {} must not be in unused_declarations: {}",
            case.name,
            var,
            stdout
        );
    }

    if !case.human_contains.is_empty() || !case.human_unused_tail_must_not_contain.is_empty() {
        let human_out = Command::new(exe)
            .args(["config", "diff"])
            .current_dir(root)
            .output()
            .unwrap();
        let human_stdout = String::from_utf8_lossy(&human_out.stdout);
        for text in case.human_contains {
            assert!(
                human_stdout.contains(*text),
                "case {}: human output missing {:?}: {}",
                case.name,
                text,
                human_stdout
            );
        }
        let unused_tail = human_stdout
            .split("Declared but not referenced in code:")
            .nth(1)
            .unwrap_or("");
        for var in case.human_unused_tail_must_not_contain {
            assert!(
                !unused_tail.contains(*var),
                "case {}: {} must not be in declared-but-unreferenced tail: {}",
                case.name,
                var,
                human_stdout
            );
        }
    }
}

#[test]
#[allow(non_snake_case)]
fn config_verify_json_malformed_toml_fail_envelope__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("dummy.txt"), "content").unwrap();
    git_add_and_commit(root, "initial");

    let exe = env!("CARGO_BIN_EXE_ledgerful");
    let init_out = Command::new(exe)
        .arg("init")
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        init_out.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );
    fs::write(
        root.join(".ledgerful").join("config.toml"),
        "not = [ valid toml",
    )
    .unwrap();

    let out = Command::new(exe)
        .args(["config", "verify", "--json"])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "malformed config must fail: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let v: Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("expected fail JSON object: {e}\n{stdout}"));
    assert_eq!(v["success"], false);
    assert_eq!(v["ok"], false);
    assert_eq!(v["schemaVersion"], 1);
    assert_eq!(v["kind"], "configVerify");
    assert!(
        v["errors"].as_array().is_some_and(|e| !e.is_empty()),
        "errors must be non-empty: {v}"
    );
}

#[test]
#[serial_test::serial(env)]
#[allow(non_snake_case)]
fn config_verify_base_url_origin_env__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("dummy.txt"), "content").unwrap();
    git_add_and_commit(root, "initial");

    let exe = env!("CARGO_BIN_EXE_ledgerful");
    let init_out = Command::new(exe)
        .arg("init")
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        init_out.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );
    fs::write(
        root.join(".ledgerful").join("config.toml"),
        "[local_model]\nprefer_local = true\n",
    )
    .unwrap();
    let _env = TempEnv::set("LEDGERFUL_LOCAL_MODEL_URL", "http://env-origin:11434");

    let out = Command::new(exe)
        .args([
            "config",
            "verify",
            "--json",
            "--section",
            "backend",
            "--verbose",
        ])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "verify failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let v: Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("expected verify array: {e}\n{stdout}"));
    let rows = v[0]["rows"].as_array().expect("rows");
    let base = rows
        .iter()
        .find(|r| r["label"] == "base_url")
        .unwrap_or_else(|| panic!("missing base_url in {v}"));
    assert_eq!(base["origin"], "env");
    assert_eq!(base["location"], "LEDGERFUL_LOCAL_MODEL_URL");
    assert_eq!(base["source"], "explicit");
    assert!(
        !base["value"].as_str().unwrap_or("").contains("secret"),
        "must not leak secrets: {base}"
    );

    let human = Command::new(exe)
        .args(["config", "verify", "--section", "backend", "--verbose"])
        .current_dir(root)
        .output()
        .unwrap();
    let human_out = String::from_utf8_lossy(&human.stdout);
    assert!(
        human_out.contains("explicit (env:LEDGERFUL_LOCAL_MODEL_URL)"),
        "human Source cell: {human_out}"
    );
}

#[test]
#[serial_test::serial(env)]
#[allow(non_snake_case)]
fn config_verify_base_url_origin_dotenv__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("dummy.txt"), "content").unwrap();
    // 0614 D1: an otherwise-valid root `.env` (untracked, git-ignored).
    fs::write(root.join(".gitignore"), ".env\n").unwrap();
    git_add_and_commit(root, "initial");

    let exe = env!("CARGO_BIN_EXE_ledgerful");
    let init_out = Command::new(exe)
        .arg("init")
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        init_out.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );
    fs::write(
        root.join(".ledgerful").join("config.toml"),
        "[local_model]\nprefer_local = true\n",
    )
    .unwrap();
    fs::write(
        root.join(".env"),
        "LEDGERFUL_LOCAL_MODEL_URL=http://dotenv-origin:11434\n",
    )
    .unwrap();
    let _unset = TempEnv::remove("LEDGERFUL_LOCAL_MODEL_URL");

    let out = Command::new(exe)
        .args([
            "config",
            "verify",
            "--json",
            "--section",
            "backend",
            "--verbose",
        ])
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "verify failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let v: Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("expected verify array: {e}\n{stdout}"));
    let rows = v[0]["rows"].as_array().expect("rows");
    // 0614 D1 (R8 rewrite): the repository `.env` never supplies a model URL.
    // With no URL from config or the process environment the backend stays
    // the default (not Local), no row has a dotenv origin, and the dotenv
    // value appears nowhere. A `base_url` row, if shown, has origin `default`.
    assert!(
        !v.to_string().contains("dotenv-origin"),
        "dotenv URL used: {v}"
    );
    assert!(
        rows.iter().all(|r| r["origin"] != "dotenv"),
        "a row claims a dotenv origin: {v}"
    );
    let backend_type = rows
        .iter()
        .find(|r| r["label"] == "type")
        .unwrap_or_else(|| panic!("missing type in {v}"));
    assert_ne!(
        backend_type["value"], "Local",
        "dotenv URL selected Local: {v}"
    );
    if let Some(base) = rows.iter().find(|r| r["label"] == "base_url") {
        assert_eq!(base["origin"], "default", "base_url row: {base}");
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("ignoring LEDGERFUL_LOCAL_MODEL_URL in the repository .env"),
        "names-only warning expected: {stderr}"
    );
    assert!(
        !stderr.contains("dotenv-origin"),
        "warning leaked the value: {stderr}"
    );

    let human = Command::new(exe)
        .args(["config", "verify", "--section", "backend", "--verbose"])
        .current_dir(root)
        .output()
        .unwrap();
    let human_out = String::from_utf8_lossy(&human.stdout);
    assert!(
        !human_out.contains("dotenv:LEDGERFUL_LOCAL_MODEL_URL")
            && !human_out.contains("dotenv-origin"),
        "human Source cell: {human_out}"
    );
}

fn inited_config_repo() -> tempfile::TempDir {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("dummy.txt"), "content").unwrap();
    git_add_and_commit(root, "initial");
    let (out, err, code) = run_cli(root, &["init"]);
    assert_eq!(code, 0, "init failed: {out}{err}");
    tmp
}

#[test]
#[serial(cwd)]
#[allow(non_snake_case)]
fn config_verify_human_unscoped_catalog_then_valid_then_next__slow() {
    let tmp = inited_config_repo();
    let (stdout, stderr, code) = run_cli(tmp.path(), &["config", "verify"]);
    assert_eq!(code, 0, "verify failed: {stdout}{stderr}");
    assert!(
        stdout.contains("Health catalog: Backend, Semantic, Ask, Gate"),
        "{stdout}"
    );
    assert!(stdout.contains("config verify --verbose"), "{stdout}");
    assert!(stdout.contains("config view --section"), "{stdout}");
    assert!(
        !stdout.contains("config set"),
        "Next must not name config set: {stdout}"
    );
    assert!(stdout.contains("Resolved Settings"), "{stdout}");
    assert!(stdout.contains("All configurations are valid."), "{stdout}");
    let resolved = stdout.find("Resolved Settings").expect("resolved");
    let catalog = stdout.find("Health catalog").expect("catalog");
    let valid = stdout.find("All configurations are valid.").expect("valid");
    let next = stdout.find("Next:").expect("next");
    assert!(
        resolved < catalog && catalog < valid && valid < next,
        "order Resolved < catalog < valid < Next in {stdout}"
    );

    let (verbose, verr, vcode) = run_cli(tmp.path(), &["config", "verify", "--verbose"]);
    assert_eq!(vcode, 0, "{verbose}{verr}");
    assert!(verbose.contains("config view --section"), "{verbose}");
    assert!(
        !verbose.contains("config verify --verbose"),
        "unscoped --verbose omits verify --verbose Next: {verbose}"
    );
}

#[test]
#[serial(cwd)]
#[allow(non_snake_case)]
fn config_verify_json_unscoped_is_bare_array_auto_omits_origin__slow() {
    let tmp = inited_config_repo();
    let (stdout, stderr, code) = run_cli(tmp.path(), &["config", "verify", "--json"]);
    assert_eq!(code, 0, "verify --json failed: {stdout}{stderr}");
    let trimmed = stdout.trim();
    assert!(
        trimmed.starts_with('['),
        "first non-ws must be [: {trimmed}"
    );
    assert!(
        !stdout.contains("Health catalog"),
        "json must not print catalog: {stdout}"
    );
    let v: Value = serde_json::from_str(trimmed).expect("bare array");
    let arr = v.as_array().expect("array");
    assert_eq!(arr.len(), 4, "{v}");
    let backend = arr
        .iter()
        .find(|s| s["section"] == "Backend")
        .expect("Backend");
    let ty = backend["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["label"] == "type")
        .expect("type");
    assert!(ty.get("origin").is_none(), "{ty}");
}

#[test]
#[serial(cwd)]
#[allow(non_snake_case)]
fn config_verify_json_verbose_embed_concurrency_has_default_origin__slow() {
    let tmp = inited_config_repo();
    let (stdout, stderr, code) = run_cli(tmp.path(), &["config", "verify", "--json", "--verbose"]);
    assert_eq!(code, 0, "verify --json --verbose failed: {stdout}{stderr}");
    let v: Value = serde_json::from_str(stdout.trim()).expect("bare array");
    let semantic = v
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["section"] == "Semantic")
        .expect("Semantic");
    let rows = semantic["rows"].as_array().unwrap();
    let embed = rows
        .iter()
        .find(|r| r["label"] == "embed_concurrency")
        .expect("embed_concurrency");
    assert_eq!(embed["source"], "default", "{embed}");
    assert_eq!(embed["origin"], "default", "{embed}");
    let ask = v
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["section"] == "Ask")
        .expect("Ask");
    let cli_timeout = ask["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["label"] == "cli_default_timeout_secs")
        .expect("cli_default_timeout_secs");
    assert!(cli_timeout.get("origin").is_none(), "{cli_timeout}");
    let effective = rows
        .iter()
        .find(|r| r["label"] == "embed_concurrency_effective")
        .expect("effective");
    assert!(effective.get("origin").is_none(), "{effective}");
}

#[test]
#[serial(cwd)]
#[allow(non_snake_case)]
fn config_verify_section_backend_human_next_and_json__slow() {
    let tmp = inited_config_repo();
    let (json_out, err, code) = run_cli(
        tmp.path(),
        &["config", "verify", "--json", "--section", "backend"],
    );
    assert_eq!(code, 0, "{json_out}{err}");
    let v: Value = serde_json::from_str(json_out.trim()).expect("array");
    let arr = v.as_array().expect("array");
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["section"], "Backend");

    let (human, herr, hcode) = run_cli(tmp.path(), &["config", "verify", "--section", "backend"]);
    assert_eq!(hcode, 0, "{human}{herr}");
    assert!(
        !human.contains("Health catalog:"),
        "scoped must not claim four-section catalog: {human}"
    );
    assert!(
        human.contains("config verify --section backend --verbose"),
        "{human}"
    );

    let (verbose, verr, vcode) = run_cli(
        tmp.path(),
        &["config", "verify", "--section", "backend", "--verbose"],
    );
    assert_eq!(vcode, 0, "{verbose}{verr}");
    assert!(
        !verbose.contains("config verify --section backend --verbose"),
        "verbose scoped omits Next: {verbose}"
    );
}

#[test]
#[serial(cwd)]
#[allow(non_snake_case)]
fn config_view_human_unscoped_names_section_key_and_json_has_no_envelope__slow() {
    let tmp = inited_config_repo();
    let (human, herr, hcode) = run_cli(tmp.path(), &["config", "view"]);
    assert_eq!(hcode, 0, "{human}{herr}");
    assert!(human.contains("config view --section"), "{human}");
    assert!(human.contains("--key"), "{human}");
    assert!(human.contains("config verify --verbose"), "{human}");

    let (json_out, jerr, jcode) = run_cli(tmp.path(), &["config", "view", "--json"]);
    assert_eq!(jcode, 0, "{json_out}{jerr}");
    let v: Value = serde_json::from_str(json_out.trim()).expect("object");
    assert!(v.get("schemaVersion").is_none(), "{v}");
    assert!(
        !json_out.contains("Next:"),
        "json dump must not include Next: {json_out}"
    );
}

#[test]
#[serial(cwd)]
#[allow(non_snake_case)]
fn config_view_section_gate_json_stays_object_slice__slow() {
    let tmp = inited_config_repo();
    let (stdout, stderr, code) = run_cli(
        tmp.path(),
        &["config", "view", "--json", "--section", "gate"],
    );
    assert_eq!(code, 0, "{stdout}{stderr}");
    let v: Value = serde_json::from_str(stdout.trim()).expect("object");
    assert!(v.get("schemaVersion").is_none(), "{v}");
    assert!(v.get("mode").is_some(), "{v}");
}

#[test]
#[serial(cwd)]
#[allow(non_snake_case)]
fn config_view_human_scoped_omits_next__slow() {
    let tmp = inited_config_repo();
    let (section_out, err, code) = run_cli(tmp.path(), &["config", "view", "--section", "gate"]);
    assert_eq!(code, 0, "{section_out}{err}");
    assert!(
        !section_out.contains("Next:"),
        "human --section must omit Next: {section_out}"
    );
    assert!(
        !section_out.contains("ledgerful config view --section"),
        "{section_out}"
    );

    let (key_out, kerr, kcode) = run_cli(
        tmp.path(),
        &["config", "view", "--section", "gate", "--key", "mode"],
    );
    assert_eq!(kcode, 0, "{key_out}{kerr}");
    assert!(!key_out.contains("Next:"), "{key_out}");
    assert!(
        !key_out.contains("ledgerful config view --section"),
        "{key_out}"
    );
}

/// Track 0860: both forms of `config set`, and the fix that a policy refusal
/// prints, followed literally after `init`.
#[test]
#[allow(non_snake_case)]
fn test_config_set_forms_and_policy_fix__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("dummy.txt"), "content").unwrap();
    git_add_and_commit(root, "initial");
    let ok = |args: &[&str]| {
        let (stdout, stderr, code) = run_cli_isolated(root, args);
        assert_eq!(code, 0, "{args:?}: stdout={stdout} stderr={stderr}");
    };
    ok(&["init"]);

    let config = root.join(".ledgerful").join("config.toml");
    let before = fs::read_to_string(&config).unwrap();
    ok(&["config", "set", "gate.mode=enforce"]);
    let one_argument = fs::read_to_string(&config).unwrap();
    fs::write(&config, &before).unwrap();
    ok(&["config", "set", "gate.mode", "enforce"]);
    assert_eq!(fs::read_to_string(&config).unwrap(), one_argument);
    fs::write(&config, &before).unwrap();

    let (_, stderr, code) = run_cli_isolated(root, &["config", "set", "gate.mode"]);
    assert_ne!(code, 0);
    assert!(stderr.contains("gate.mode=VALUE"), "{stderr}");

    // `whoami` is not on the built-in list, and `my-tool` is the user's own.
    ok(&["config", "set", "verify.allowed_commands", "['my-tool']"]);
    ok(&["config", "set", "verify.mode", "explicit"]);
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str("\n[[verify.steps]]\ndescription = \"whoami\"\ncommand = \"whoami\"\n");
    fs::write(&config, text).unwrap();

    let verify = ["verify", "--scope", "full"];
    let (stdout, stderr, code) = run_cli_isolated(root, &verify);
    assert_ne!(code, 0, "{stdout}");
    let output = format!("{stdout}\n{stderr}");
    let argument = output
        .lines()
        .find_map(|line| line.split_once("ledgerful config set \""))
        .and_then(|(_, rest)| rest.split_once('"'))
        .map(|(argument, _)| argument)
        .unwrap_or_else(|| panic!("no command in: {output}"));
    assert_eq!(argument, "verify.allowed_commands=['my-tool', 'whoami']");

    ok(&["config", "set", argument]);
    ok(&verify);
}
