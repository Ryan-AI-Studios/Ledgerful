use crate::common::{DirGuard, git_add_and_commit, run_cli, setup_git_repo};
use ledgerful::commands::dead_code::execute_dead_code;
use ledgerful::commands::init::execute_init;
use std::fs;
use tempfile::tempdir;

#[test]
#[allow(non_snake_case)]
fn dead_code_reports_unused_symbols__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();

    setup_git_repo(root);
    fs::write(root.join("dummy.txt"), "content").unwrap();
    git_add_and_commit(root, "initial");

    let _guard = DirGuard::new(root);
    execute_init(false, false).unwrap();

    // threshold 0.9, limit 50, auto_index false, include_traits false, prune false, expand false, explain None, json false
    let result = execute_dead_code(
        0.9, 50, false, false, false, false, false, false, None, false,
    );
    assert!(result.is_ok());
}

#[test]
#[allow(non_snake_case)]
fn test_dead_code_include_traits_flag__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();

    setup_git_repo(root);
    fs::write(root.join("dummy.txt"), "content").unwrap();
    git_add_and_commit(root, "initial");

    let _guard = DirGuard::new(root);
    execute_init(false, false).unwrap();

    // include_traits = true must not error even when no traits are present
    let result = execute_dead_code(
        0.9, 50, false, true, false, false, false, false, None, false,
    );
    assert!(result.is_ok());
}

/// Regression for CG-F15: `dead-code` used to open writable storage,
/// rebuild the reachability graph and run a SQL lookup per symbol, and
/// repeat git-history walks, which made it scale badly with symbol count
/// (34s-124s+ on a real repo with thousands of symbols). This seeds a
/// synthetic SQLite fixture directly (fast and deterministic, unlike
/// running the tree-sitter indexer over hundreds of real files) with a
/// reachable chain from a single entrypoint plus an equal number of
/// isolated/unreachable symbols, then asserts the command completes within
/// a bound generous enough to avoid CI flakiness but tight enough to catch
/// an O(n) or worse per-symbol regression.
#[test]
fn test_dead_code_bounded_latency_on_nontrivial_fixture() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();

    setup_git_repo(root);
    fs::write(root.join("dummy.txt"), "content").unwrap();
    git_add_and_commit(root, "initial");

    let _guard = DirGuard::new(root);
    execute_init(false, false).unwrap();
    seed_dead_code_fixture(500);

    let start = std::time::Instant::now();
    let result = execute_dead_code(
        0.75, 50, false, false, false, false, false, false, None, false,
    );
    let elapsed = start.elapsed();

    assert!(result.is_ok(), "dead-code command failed: {:?}", result);
    assert!(
        elapsed < std::time::Duration::from_secs(15),
        "dead-code took {:?} on a 500-symbol fixture; CG-F15 guards against \
         per-symbol DB round trips and graph rebuilds that scale badly",
        elapsed
    );
}

/// TA24 integration: `dead-code --explain <file>` finds symbols for indexed
/// files regardless of how the user types the path (forward slash, backslash,
/// `./` prefix, absolute path within repo).
#[test]
#[allow(non_snake_case)]
fn test_dead_code_explain_resolves_varied_path_formats__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();

    setup_git_repo(root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn unused() {}").unwrap();
    git_add_and_commit(root, "initial");

    let _guard = DirGuard::new(root);
    execute_init(false, false).unwrap();

    let absolute = root.join("src/main.rs").to_string_lossy().to_string();
    let mut indexed = vec![
        "src/main.rs".to_string(),
        "src\\main.rs".to_string(),
        "./src/main.rs".to_string(),
        "src/main.rs/".to_string(),
        absolute,
    ];
    #[cfg(target_os = "windows")]
    indexed.push("SRC\\MAIN.RS".to_string());
    #[cfg(not(target_os = "windows"))]
    let _ = &mut indexed; // Suppress unused_mut on non-windows

    for path in indexed {
        let result = execute_dead_code(
            0.9,
            50,
            false,
            false,
            false,
            false,
            false,
            false,
            Some(path.clone()),
            false,
        );
        assert!(result.is_ok(), "--explain {path:?} failed: {result:?}");
    }
}

/// TA24 integration: `dead-code --explain <file>` on a non-indexed file prints
/// the "not found" message and exits 0 (informational, not an error).
#[test]
#[allow(non_snake_case)]
fn test_dead_code_explain_non_indexed_file_exits_zero__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();

    setup_git_repo(root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
    git_add_and_commit(root, "initial");

    let _guard = DirGuard::new(root);
    execute_init(false, false).unwrap();

    let result = execute_dead_code(
        0.9,
        50,
        false,
        false,
        false,
        false,
        false,
        false,
        Some("src/missing.rs".to_string()),
        false,
    );
    assert!(
        result.is_ok(),
        "non-indexed --explain should exit 0: {result:?}"
    );
}

/// 0149: `dead-code --json` exercises the real scan + envelope path (not just
/// hand-built serializers or early-reject arms).
#[test]
#[allow(non_snake_case)]
fn dead_code_json_emits_schema_version_1_envelope__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();

    setup_git_repo(root);
    fs::write(root.join("dummy.txt"), "content").unwrap();
    git_add_and_commit(root, "initial");

    let _guard = DirGuard::new(root);
    execute_init(false, false).unwrap();
    // Enough unreachable symbols so findings are non-empty under a low threshold.
    seed_dead_code_fixture(40);

    let (stdout, stderr, code) = run_cli(
        root,
        &["dead-code", "--json", "--threshold", "0.5", "--limit", "50"],
    );
    assert_eq!(code, 0, "dead-code --json must exit 0; stderr={stderr}");
    assert!(
        stderr.trim().is_empty(),
        "dead-code --json success must have empty stderr, got: {stderr:?}"
    );
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|e| {
        panic!("stdout must be pure JSON envelope: {e}; stdout={stdout}");
    });
    assert_eq!(v["schemaVersion"], 1);
    assert_eq!(v["threshold"], 0.5);
    assert_eq!(v["limit"], 50);
    assert!(v["includeTraits"].is_boolean());
    assert!(v["truncated"].is_boolean());
    assert!(v["findingCount"].as_u64().is_some());
    let findings = v["findings"].as_array().expect("findings array");
    assert_eq!(findings.len() as u64, v["findingCount"].as_u64().unwrap());
    assert!(
        !findings.is_empty(),
        "seeded fixture should yield findings; got empty"
    );
    assert!(
        v["heuristicNote"].as_str().is_some_and(|s| !s.is_empty()),
        "heuristicNote required"
    );
}

#[test]
#[allow(non_snake_case)]
fn dead_code_json_echoes_include_flags__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();

    setup_git_repo(root);
    fs::write(root.join("dummy.txt"), "content").unwrap();
    git_add_and_commit(root, "initial");

    let _guard = DirGuard::new(root);
    execute_init(false, false).unwrap();
    seed_dead_code_fixture(8);

    let (stdout, stderr, code) = run_cli(
        root,
        &[
            "dead-code",
            "--json",
            "--include-tests",
            "--include-vendor",
            "--limit",
            "10",
        ],
    );
    assert_eq!(code, 0, "dead-code --json must exit 0; stderr={stderr}");
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|e| {
        panic!("stdout must be pure JSON envelope: {e}; stdout={stdout}");
    });
    assert_eq!(v["schemaVersion"], 1);
    assert_eq!(v["includeTests"], true);
    assert_eq!(v["includeVendor"], true);
    assert!(v["includeTraits"].is_boolean());
    assert_eq!(
        v["heuristicNote"],
        "Heuristic evidence — not proof of dead code. Factors include reachability, git activity, and test coverage."
    );
}

/// 0149 C2: overfetch honesty — limit smaller than fixture candidates ⇒ truncated.
#[test]
#[allow(non_snake_case)]
fn dead_code_json_truncated_via_overfetch__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();

    setup_git_repo(root);
    fs::write(root.join("dummy.txt"), "content").unwrap();
    git_add_and_commit(root, "initial");

    let _guard = DirGuard::new(root);
    execute_init(false, false).unwrap();
    // 100 symbols → ~50 unreachable candidates; limit 2 must truncate.
    seed_dead_code_fixture(100);

    let (stdout, stderr, code) = run_cli(
        root,
        &["dead-code", "--json", "--threshold", "0.5", "--limit", "2"],
    );
    assert_eq!(code, 0, "dead-code --json must exit 0; stderr={stderr}");
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|e| {
        panic!("stdout must be pure JSON: {e}; stdout={stdout}");
    });
    assert_eq!(v["schemaVersion"], 1);
    assert_eq!(v["limit"], 2);
    assert_eq!(
        v["truncated"], true,
        "expected truncated=true when candidates exceed limit; envelope={v}"
    );
    assert_eq!(v["findingCount"], 2);
    assert_eq!(v["findings"].as_array().unwrap().len(), 2);
}

/// 0149 DoD-2: top-level `status --json` payload identity with `ledger status --json`.
#[test]
#[allow(non_snake_case)]
fn status_json_matches_ledger_status_json_field_set__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();

    setup_git_repo(root);
    fs::write(root.join("dummy.txt"), "content").unwrap();
    git_add_and_commit(root, "initial");

    let _guard = DirGuard::new(root);
    execute_init(false, false).unwrap();

    let (top_out, top_err, top_code) = run_cli(root, &["status", "--json"]);
    let (led_out, led_err, led_code) = run_cli(root, &["ledger", "status", "--json"]);
    assert_eq!(top_code, 0, "status --json failed: {top_err}");
    assert_eq!(led_code, 0, "ledger status --json failed: {led_err}");
    assert!(
        top_err.trim().is_empty(),
        "status --json stderr must be empty: {top_err:?}"
    );

    let top: serde_json::Value = serde_json::from_str(top_out.trim()).expect("status --json parse");
    let led: serde_json::Value =
        serde_json::from_str(led_out.trim()).expect("ledger status --json parse");
    assert_eq!(top["schemaVersion"], 1);
    assert_eq!(led["schemaVersion"], 1);

    let top_keys: std::collections::BTreeSet<_> =
        top.as_object().expect("object").keys().cloned().collect();
    let led_keys: std::collections::BTreeSet<_> =
        led.as_object().expect("object").keys().cloned().collect();
    assert_eq!(
        top_keys, led_keys,
        "status --json and ledger status --json must share the same field set"
    );
    // Same clean fixture ⇒ payloads should match (deterministic).
    assert_eq!(
        top, led,
        "same workspace state must yield identical status envelopes"
    );
}

/// `symbol_count / 2` symbols reachable from a single `ENTRYPOINT`, plus the
/// same number of fully isolated (unreachable) symbols as dead-code
/// candidates. Bypasses the tree-sitter indexer for speed and determinism.
fn seed_dead_code_fixture(symbol_count: usize) {
    let cwd = std::env::current_dir().unwrap();
    let root = camino::Utf8Path::from_path(&cwd).unwrap();
    let layout = ledgerful::state::layout::Layout::new(root);
    layout.ensure_state_dir().unwrap();

    let storage = ledgerful::state::storage::StorageManager::init(
        layout.state_subdir().join("ledger.db").as_std_path(),
    )
    .unwrap();
    let conn = storage.get_connection();
    // One transaction for the whole fixture, not one per row.
    conn.execute_batch("BEGIN").unwrap();

    conn.execute(
        "INSERT INTO project_files (id, file_path, last_indexed_at) VALUES \
         (0, 'src/main.rs', '2026-01-01T00:00:00Z')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_symbols (id, file_id, qualified_name, symbol_name, symbol_kind, entrypoint_kind, last_indexed_at) \
         VALUES (0, 0, 'main', 'main', 'Function', 'ENTRYPOINT', '2026-01-01T00:00:00Z')",
        [],
    )
    .unwrap();

    let reachable_count = symbol_count / 2;
    for i in 1..=symbol_count {
        let file_id = i as i64;
        let file_path = format!("src/gen_{i}.rs");
        conn.execute(
            "INSERT INTO project_files (id, file_path, last_indexed_at) VALUES (?1, ?2, '2026-01-01T00:00:00Z')",
            (file_id, file_path),
        )
        .unwrap();

        let name = format!("fn_{i}");
        conn.execute(
            "INSERT INTO project_symbols (id, file_id, qualified_name, symbol_name, symbol_kind, last_indexed_at) \
             VALUES (?1, ?1, ?2, ?2, 'Function', '2026-01-01T00:00:00Z')",
            (file_id, name),
        )
        .unwrap();

        if i <= reachable_count {
            // Chain each reachable symbol off the previous one (or main),
            // so reachability requires a real graph walk, not a trivial check.
            let caller_id = (i - 1) as i64;
            conn.execute(
                "INSERT INTO structural_edges (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id) \
                 VALUES (?1, ?1, ?2, ?2)",
                (caller_id, file_id),
            )
            .unwrap();
        }
        // Symbols beyond reachable_count are left with no edges at all:
        // unreachable, and therefore dead-code candidates.
    }

    conn.execute(
        "INSERT OR REPLACE INTO index_metadata (key, value) VALUES ('call_graph_built', ?1)",
        [ledgerful::index::call_graph::RESOLVE_RULES],
    )
    .unwrap();

    conn.execute(
        "INSERT INTO test_mapping (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id, mapping_kind, last_indexed_at) \
         VALUES (0, 0, 0, 0, 'IMPORT', '2026-01-01T00:00:00Z')",
        [],
    )
    .unwrap();

    conn.execute_batch("COMMIT").unwrap();
    storage.shutdown().unwrap();
}

/// 0363: dyn trait-impl `analyze` is not Unreachable; unused free fn still is;
/// unused trait-impl `name` stays Unreachable when this fixture has no `.name()` calls.
#[test]
#[allow(non_snake_case)]
fn dead_code_trait_impl_analyze_not_unreachable_unused_stays__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("dummy.txt"), "content").unwrap();
    git_add_and_commit(root, "initial");

    let root_str = root.to_str().expect("utf-8 temp path");
    let (init_stdout, init_stderr, init_code) = run_cli(root, &["-C", root_str, "init"]);
    assert_eq!(
        init_code, 0,
        "init failed stdout={init_stdout} stderr={init_stderr}"
    );
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src").join("main.rs"),
        r#"
trait P {
    fn analyze(&self);
    fn name(&self);
}
struct T;
impl P for T {
    fn analyze(&self) {}
    fn name(&self) {}
}
fn run(p: &dyn P) {
    p.analyze();
}
fn unused() {}
fn main() {
    run(&T);
}
"#,
    )
    .unwrap();
    git_add_and_commit(root, "fixture");

    let (stdout, stderr, code) = run_cli(root, &["index", "--incremental"]);
    assert_eq!(
        code, 0,
        "index --incremental failed stdout={stdout} stderr={stderr}"
    );

    let (stdout, stderr, code) = run_cli(
        root,
        &["dead-code", "--json", "--threshold", "0", "--limit", "50"],
    );
    assert_eq!(code, 0, "dead-code --json failed stderr={stderr}");
    let v: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("json parse: {e}; stdout={stdout}"));
    assert_eq!(v["schemaVersion"], 1);
    let findings = v["findings"].as_array().expect("findings");

    fn factors_of<'a>(
        findings: &'a [serde_json::Value],
        name: &str,
    ) -> Option<&'a Vec<serde_json::Value>> {
        findings
            .iter()
            .find(|f| f["symbolName"] == name)
            .and_then(|f| f["factors"].as_array())
    }

    let analyze_rows: Vec<&serde_json::Value> = findings
        .iter()
        .filter(|f| f["symbolName"] == "analyze")
        .collect();
    assert!(
        !analyze_rows.is_empty(),
        "expected analyze rows at threshold 0; findings={findings:?}"
    );
    let impl_analyze_omits_unreachable = analyze_rows.iter().any(|f| {
        !f["factors"].as_array().is_some_and(|factors| {
            factors
                .iter()
                .any(|x| x.as_str() == Some("unreachableFromEntrypoints"))
        })
    });
    assert!(
        impl_analyze_omits_unreachable,
        "impl analyze (impl_trait) must omit Unreachable; rows={analyze_rows:?}"
    );

    let unused_factors = factors_of(findings, "unused")
        .unwrap_or_else(|| panic!("unused must be listed at threshold 0; findings={findings:?}"));
    assert!(
        unused_factors
            .iter()
            .any(|x| x.as_str() == Some("unreachableFromEntrypoints")),
        "unused must stay Unreachable: {unused_factors:?}"
    );

    let name_factors = factors_of(findings, "name")
        .unwrap_or_else(|| panic!("name must stay listed in this fixture; findings={findings:?}"));
    assert!(
        name_factors
            .iter()
            .any(|x| x.as_str() == Some("unreachableFromEntrypoints")),
        "unused trait-impl name must stay Unreachable: {name_factors:?}"
    );

    let (expl, eerr, ecode) = run_cli(root, &["dead-code", "--explain", "src/main.rs"]);
    assert_eq!(ecode, 0, "explain failed stderr={eerr}");
    assert!(
        expl.contains("Only Function/Method symbols are scored."),
        "0314 scope line missing: {expl}"
    );
    assert!(
        expl.contains(
            "Rust, Python, JavaScript, TypeScript and trait-impl methods that a call without a known target may reach, and what they call, are not scored as unreachable."
        ),
        "0363 scope line missing: {expl}"
    );
    assert!(
        !expl.contains("File 'src/main.rs' not found"),
        "indexed file must not use not-found copy: {expl}"
    );
}

/// 0363 / agy O-02: indexed file whose callables all drop below threshold.
#[test]
#[allow(non_snake_case)]
fn dead_code_explain_indexed_empty_findings_copy__slow() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::write(root.join("dummy.txt"), "content").unwrap();
    git_add_and_commit(root, "initial");

    let root_str = root.to_str().expect("utf-8 temp path");
    let (init_stdout, init_stderr, init_code) = run_cli(root, &["-C", root_str, "init"]);
    assert_eq!(
        init_code, 0,
        "init failed stdout={init_stdout} stderr={init_stderr}"
    );
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src").join("main.rs"),
        r#"
trait P { fn analyze(&self); }
struct T;
impl P for T {
    fn analyze(&self) {}
}
fn run(p: &dyn P) { p.analyze(); }
fn main() { run(&T); }
"#,
    )
    .unwrap();
    git_add_and_commit(root, "analyze-only");

    let (stdout, stderr, code) = run_cli(root, &["index", "--incremental"]);
    assert_eq!(
        code, 0,
        "index --incremental failed stdout={stdout} stderr={stderr}"
    );

    let (expl, eerr, ecode) = run_cli(root, &["dead-code", "--explain", "src/main.rs"]);
    assert_eq!(ecode, 0, "explain failed stderr={eerr}");
    assert!(
        expl.contains("No findings for 'src/main.rs' above threshold"),
        "empty indexed explain copy missing: {expl}"
    );
    assert!(
        expl.contains("Heuristic evidence — not proof of dead code"),
        "honesty footer missing: {expl}"
    );
    assert!(
        expl.contains("Only Function/Method symbols are scored."),
        "0314 scope line missing: {expl}"
    );
    assert!(
        expl.contains(
            "Rust, Python, JavaScript, TypeScript and trait-impl methods that a call without a known target may reach, and what they call, are not scored as unreachable."
        ),
        "0363 scope line missing: {expl}"
    );
    assert!(
        !expl.contains("not found in the knowledge graph"),
        "must not use not-found copy: {expl}"
    );
}
