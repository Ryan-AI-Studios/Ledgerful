//! 0186 — committed engine dogfood pack: hermetic CLI populate + fixture-isolation.

use crate::common::{git_add_and_commit, setup_git_repo};
use std::fs;
use std::path::Path;
use tempfile::tempdir;

fn cargo_root() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
#[allow(non_snake_case)]
fn examples_config_parses_with_two_service_definitions__slow() {
    let path = cargo_root().join("docs/examples/config.toml");
    let content = fs::read_to_string(&path).unwrap();
    let cfg: ledgerful::config::model::Config =
        toml::from_str(&content).expect("examples config.toml must parse");
    assert_eq!(cfg.services.definitions.len(), 2);
    assert_eq!(cfg.services.definitions[0].name, "ledgerful");
    assert_eq!(cfg.services.definitions[1].name, "ledgerful-mcp");
    assert!(cfg.coverage.enabled, "0186-D example is fully-enabled");
    assert!(cfg.coverage.services.enabled);
    assert!(cfg.coverage.deploy.enabled);
}

fn run_cli(dir: &Path, args: &[&str]) -> (String, String, i32) {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_ledgerful"))
        .args(args)
        .current_dir(dir)
        .env("LEDGERFUL_NON_INTERACTIVE", "1")
        .env("NO_COLOR", "1")
        .env_remove("FORCE_COLOR")
        .env_remove("CLICOLOR_FORCE")
        .output()
        .expect("failed to run ledgerful");
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        output.status.code().unwrap_or(-1),
    )
}

fn init_temp_repo() -> tempfile::TempDir {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    setup_git_repo(root);
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src").join("lib.rs"), "pub fn main() {}\n").unwrap();
    git_add_and_commit(root, "initial");
    let (stdout, stderr, code) = run_cli(root, &["init"]);
    assert_eq!(code, 0, "init failed; stdout={stdout} stderr={stderr}");
    tmp
}

/// 0186-C: copying committed `.env.example` + `index --incremental` populates schema.
#[test]
#[allow(non_snake_case)]
fn env_example_incremental_index_makes_config_schema_ready__slow() {
    let tmp = init_temp_repo();
    let root = tmp.path();
    let src = cargo_root().join(".env.example");
    fs::copy(&src, root.join(".env.example")).unwrap();
    git_add_and_commit(root, "add env.example");

    let (stdout, stderr, code) = run_cli(root, &["index", "--incremental"]);
    assert_eq!(
        code, 0,
        "index --incremental failed; stdout={stdout} stderr={stderr}"
    );

    let (stdout, stderr, code) = run_cli(root, &["config", "schema", "--json"]);
    assert_eq!(code, 0, "config schema --json; stderr={stderr}");
    let v: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("expected populated schema JSON object: {e}\n{stdout}"));
    assert_eq!(
        v["schemaVersion"], 1,
        "schema envelope schemaVersion: {stdout}"
    );
    let rows = v["results"]
        .as_array()
        .unwrap_or_else(|| panic!("populated schema must expose results[], got: {stdout}"));
    assert_eq!(
        v["resultCount"],
        rows.len(),
        "resultCount must match results length: {stdout}"
    );
    assert_eq!(
        rows.len(),
        21,
        "expected frozen v1 21 declarations after incremental index, got {}: {stdout}",
        rows.len()
    );
    let names: Vec<&str> = rows
        .iter()
        .map(|r| r["varName"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(
        names,
        [
            "GEMINI_API_KEY",
            "LEDGERFUL_ASK_MODEL_1",
            "LEDGERFUL_ASK_PROVIDER_1",
            "LEDGERFUL_BRIDGE",
            "LEDGERFUL_CLOUD_POLICY",
            "LEDGERFUL_CONFIG_HOME",
            "LEDGERFUL_DEFAULT_CONFIG",
            "LEDGERFUL_NON_INTERACTIVE",
            "LEDGERFUL_NO_NETWORK",
            "LEDGERFUL_NO_TUI",
            "LEDGERFUL_PARENT_PID",
            "LEDGERFUL_QUIET",
            "LEDGERFUL_STATE_DIR",
            "LEDGERFUL_STRICT_OBSERVE_SIGNAL",
            "LEDGERFUL_SYNC_SECRET",
            "LEDGERFUL_TABLE_STYLE",
            "LEDGERFUL_WEB_PEER_ALLOWLIST",
            "LEDGERFUL_WEB_TOKEN",
            "OLLAMA_API_KEY",
            "OLLAMA_CLOUD_API_KEY",
            "OPENROUTER_API_KEY",
        ]
    );
    assert!(
        rows.iter()
            .any(|r| r["varName"] == "GEMINI_API_KEY" && r["isSecret"] == true),
        "GEMINI_API_KEY must be declared secret: {stdout}"
    );
    let quiet = rows
        .iter()
        .find(|r| r["varName"] == "LEDGERFUL_QUIET")
        .unwrap_or_else(|| panic!("LEDGERFUL_QUIET row missing: {stdout}"));
    assert_eq!(
        quiet["required"], false,
        "empty .env.example KEY= is not required: {stdout}"
    );
    assert_eq!(
        quiet["sourceKind"], "dotenvExample",
        "schema sourceKind must round-trip DOTENV_EXAMPLE: {stdout}"
    );

    let (human_schema, stderr, code) = run_cli(root, &["config", "schema"]);
    assert_eq!(code, 0, "config schema; stderr={stderr}");
    assert!(
        human_schema.contains("LEDGERFUL_QUIET"),
        "human schema must list LEDGERFUL_QUIET, got: {human_schema}"
    );
    assert!(
        human_schema.contains("DOTENV_EXAMPLE"),
        "human schema Source must print DOTENV_EXAMPLE, got: {human_schema}"
    );
    assert!(
        !human_schema.contains("YES"),
        "human schema must not print Req YES for dotenv rows, got: {human_schema}"
    );
    // Source-column token, not substring of LEDGERFUL_CONFIG_HOME / LEDGERFUL_DEFAULT_CONFIG.
    assert!(
        !human_schema
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .any(|tok| tok == "CONFIG"),
        "human schema must not print Source CONFIG, got: {human_schema}"
    );

    let (surfaces, stderr, code) = run_cli(root, &["surfaces", "--json"]);
    assert_eq!(code, 0, "surfaces --json; stderr={stderr}");
    let s: serde_json::Value = serde_json::from_str(surfaces.trim()).expect("surfaces JSON");
    let schema = s["surfaces"]
        .as_array()
        .expect("surfaces")
        .iter()
        .find(|row| row["id"] == "schema")
        .expect("schema row");
    assert_eq!(schema["status"], "ready", "0186-C schema ready: {surfaces}");
}

/// Cedar pack + `--analyze-graph` makes `security boundaries` non-empty.
#[test]
#[allow(non_snake_case)]
fn daemon_api_cedar_analyze_graph_makes_security_ready__slow() {
    let tmp = init_temp_repo();
    let root = tmp.path();
    let src = cargo_root().join("policies").join("daemon-api.cedar");
    fs::create_dir_all(root.join("policies")).unwrap();
    fs::copy(&src, root.join("policies").join("daemon-api.cedar")).unwrap();
    // Mirror live `api_routes`: Axum builder routes are nest-relative (the
    // extractor has no `.nest(` arm), and both exchange spellings exist —
    // the `/api` one with a closure handler (handler `unknown`), as on the
    // real daemon (router.rs + middleware.rs test route).
    let routes_src = r#"
use axum::routing::{get, post};
use axum::Router;

pub fn build_router() -> Router {
    let api_router = Router::new()
        .route("/session", get(session_handler))
        .route("/status", get(status_handler))
        .route("/snapshot", get(snapshot_handler))
        .route("/ledger", get(ledger_handler))
        .route("/hotspots", get(hotspots_handler))
        .route("/config", get(config_handler))
        .route("/security/boundaries", get(security_boundaries_handler))
        .route("/session/exchange", post(session_exchange_handler));
    Router::new().nest("/api", api_router)
}

pub fn test_router() -> Router {
    Router::new().route("/api/session/exchange", post(|| async { "ok" }))
}

async fn session_handler() {}
async fn status_handler() {}
async fn snapshot_handler() {}
async fn ledger_handler() {}
async fn hotspots_handler() {}
async fn config_handler() {}
async fn security_boundaries_handler() {}
async fn session_exchange_handler() {}
"#;
    fs::write(root.join("src").join("router.rs"), routes_src).unwrap();
    git_add_and_commit(root, "add cedar pack");

    let (stdout, stderr, code) = run_cli(root, &["index", "--analyze-graph"]);
    assert_eq!(
        code, 0,
        "index --analyze-graph failed; stdout={stdout} stderr={stderr}"
    );

    let state = root.join(".ledgerful").join("state");
    let db_len = std::fs::metadata(state.join("ledger.db"))
        .map(|m| m.len())
        .ok();
    let cozo_len = std::fs::metadata(state.join("ledger.cozo"))
        .map(|m| m.len())
        .ok();
    let session_existed = state.join("cli-session.json").exists()
        || root.join(".ledgerful").join("cli-session.json").exists();

    let (stdout, stderr, code) = run_cli(root, &["security", "boundaries", "--json"]);
    assert_eq!(code, 0, "security boundaries --json; stderr={stderr}");
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).expect("boundaries JSON");
    assert!(
        v.get("emptyReason").is_none(),
        "expected populated security boundaries, got: {stdout}"
    );
    let auth = v["boundaries"]["auth_nodes"]
        .as_array()
        .expect("auth_nodes");
    let policy_n = auth.iter().filter(|n| n["category"] == "policy").count();
    let action_n = auth.iter().filter(|n| n["category"] == "action").count();
    assert_eq!(policy_n, 8, "expected 8 policy nodes: {stdout}");
    assert_eq!(action_n, 8, "expected 8 action nodes: {stdout}");
    assert_eq!(v["pdp"], false, "additive pdp:false: {stdout}");
    assert_eq!(v["schemaVersion"], 1, "0359 freeze lift: {stdout}");
    assert_eq!(v["kind"], "securityBoundaries", "{stdout}");
    assert_eq!(v["authorization"], "declared", "{stdout}");
    assert_eq!(v["freshness"]["status"], "available", "{stdout}");
    assert_eq!(v["freshness"]["source"], "cozoGraph", "{stdout}");
    let obj = v.as_object().expect("object");
    let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    assert_eq!(keys.first().copied(), Some("schemaVersion"), "{keys:?}");
    let links_i = keys.iter().position(|k| *k == "links").expect("links key");
    let meta_i = keys.iter().position(|k| *k == "meta").expect("meta key");
    assert!(links_i < meta_i, "links before meta: {keys:?}");
    let links = v["links"].as_array().expect("links");
    assert_eq!(
        v["resultCount"].as_u64().unwrap_or(0) as usize,
        links.len(),
        "resultCount counts links: {stdout}"
    );
    assert!(!links.is_empty(), "populated links: {stdout}");
    let expected_ids: [&str; 8] = [
        "route_get_api_status",
        "route_get_api_session",
        "route_post_api_session_exchange",
        "route_get_api_snapshot",
        "route_get_api_ledger",
        "route_get_api_hotspots",
        "route_get_api_config",
        "route_get_api_security_boundaries",
    ];
    let policy_labels: Vec<&str> = auth
        .iter()
        .filter(|n| n["category"] == "policy")
        .filter_map(|n| n["label"].as_str())
        .collect();
    assert_eq!(
        policy_labels.len(),
        8,
        "exactly 8 policy labels: {policy_labels:?} stdout={stdout}"
    );
    assert!(
        policy_labels.iter().all(|l| l.starts_with("route_")),
        "all 8 labels must be @id: {policy_labels:?}"
    );
    for want in expected_ids {
        assert!(
            policy_labels.contains(&want),
            "policy labels must include every @id (missing {want}): {stdout}"
        );
    }
    for link in links {
        let id = link["id"].as_str().unwrap_or_default();
        assert!(
            expected_ids.contains(&id),
            "links[].id must be a known @id, got {id}: {stdout}"
        );
        assert_eq!(link["enforcement"], "none", "{stdout}");
        assert_eq!(link["linkKind"], "inferred", "{stdout}");
        let sf = link["sourceFile"]
            .as_str()
            .expect("populated links must join sourceFile");
        assert_eq!(sf, "policies/daemon-api.cedar", "{link}");
        assert!(!sf.contains('\\'), "sourceFile slash-relative: {sf}");
        assert!(
            link.get("sourceMissing").is_none(),
            "present sourceFile omits sourceMissing: {link}"
        );
    }
    for edge in v["boundaries"]["boundary_edges"]
        .as_array()
        .expect("boundary_edges for freeze")
    {
        assert!(
            edge.get("source_file").is_none()
                && edge.get("sourceFile").is_none()
                && edge.get("effect").is_none(),
            "boundary_edges value shape frozen: {edge}"
        );
    }
    assert!(
        auth.iter().all(|n| !n["label"]
            .as_str()
            .unwrap_or_default()
            .contains("Policy: permit")),
        "no Policy: permit labels: {stdout}"
    );
    let edges = v["boundaries"]["boundary_edges"]
        .as_array()
        .expect("boundary_edges");
    let exchange_edges: Vec<_> = edges
        .iter()
        .filter(|e| {
            e["policy_label"]
                .as_str()
                .unwrap_or_default()
                .contains("session_exchange")
        })
        .collect();
    assert_eq!(
        exchange_edges.len(),
        1,
        "exactly one exchange edge expected: {stdout}"
    );
    assert_eq!(
        exchange_edges[0]["target_label"].as_str(),
        Some("POST /api/session/exchange"),
        "prefer /api spelling for exchange: {stdout}"
    );
    let get_targets: Vec<&str> = edges
        .iter()
        .filter_map(|e| e["target_label"].as_str())
        .filter(|t| t.starts_with("GET "))
        .collect();
    for want in [
        "GET /status",
        "GET /session",
        "GET /snapshot",
        "GET /ledger",
        "GET /hotspots",
        "GET /config",
        "GET /security/boundaries",
    ] {
        assert!(
            get_targets.contains(&want),
            "missing nest-relative {want} after re-index; targets={get_targets:?} stdout={stdout}"
        );
    }

    let (human, stderr, code) = run_cli(root, &["security", "boundaries"]);
    assert_eq!(code, 0, "security boundaries human; stderr={stderr}");
    assert!(
        human.contains("not a live PDP") && human.contains("Bearer"),
        "PDP/Bearer line: {human}"
    );
    for want in expected_ids {
        assert!(
            human.contains(want),
            "default human must show each @id (missing {want}): {human}"
        );
    }
    assert!(
        !human.contains("Policy: permit"),
        "no Policy: permit: {human}"
    );
    assert!(
        !human.contains("Authorization Nodes"),
        "URN table default-off: {human}"
    );
    assert!(
        !human.contains("urn:ledgerful:"),
        "default human must not dump URNs: {human}"
    );
    // 0509: the Target cell is the operator-facing route (`links[].path`), so a
    // unique product mount prints the mounted path, not the indexed pattern.
    assert!(
        human.contains("GET /api/session"),
        "Target column is the mounted endpoint route GET /api/session: {human}"
    );
    assert!(
        human.contains("Source") && human.contains("Enforcement") && human.contains("none"),
        "human Source/Enforcement columns: {human}"
    );
    assert!(
        human.contains("policies/daemon-api.cedar"),
        "human Source column shows cedar path: {human}"
    );

    let (json_verbose, stderr, code) =
        run_cli(root, &["security", "boundaries", "--json", "--verbose"]);
    assert_eq!(code, 0, "json --verbose; stderr={stderr}");
    assert_eq!(
        json_verbose.trim(),
        stdout.trim(),
        "--json --verbose must match --json"
    );

    let db_after = std::fs::metadata(state.join("ledger.db"))
        .map(|m| m.len())
        .ok();
    let cozo_after = std::fs::metadata(state.join("ledger.cozo"))
        .map(|m| m.len())
        .ok();
    assert_eq!(
        db_after, db_len,
        "security boundaries must not grow ledger.db"
    );
    assert_eq!(
        cozo_after, cozo_len,
        "security boundaries must not grow ledger.cozo"
    );
    assert!(
        session_existed
            || (!state.join("cli-session.json").exists()
                && !root.join(".ledgerful").join("cli-session.json").exists()),
        "security boundaries must not write cli-session.json"
    );

    let (verbose, stderr, code) = run_cli(root, &["security", "boundaries", "--verbose"]);
    assert_eq!(code, 0, "security boundaries --verbose; stderr={stderr}");
    assert!(
        verbose.contains("Authorization Nodes"),
        "verbose URN table: {verbose}"
    );
    assert!(
        verbose.contains("urn:ledgerful:policy") || verbose.contains("urn:ledgerful:action"),
        "verbose URNs: {verbose}"
    );
    let link_idx = verbose
        .find("Cross-Surface Boundary Links")
        .expect("links heading");
    let auth_idx = verbose.find("Authorization Nodes").expect("auth heading");
    assert!(
        auth_idx > link_idx,
        "Authorization Nodes must appear after Cross-Surface Boundary Links"
    );

    let (surfaces, stderr, code) = run_cli(root, &["surfaces", "--json"]);
    assert_eq!(code, 0, "surfaces --json; stderr={stderr}");
    let s: serde_json::Value = serde_json::from_str(surfaces.trim()).expect("surfaces JSON");
    let security = s["surfaces"]
        .as_array()
        .expect("surfaces")
        .iter()
        .find(|row| row["id"] == "security")
        .expect("security row");
    assert_eq!(
        security["status"], "ready",
        "security ready after analyze-graph: {surfaces}"
    );
}

/// 0185-A: fixture Cedar under `tests/fixtures/policies` is not product graph content.
#[test]
#[allow(non_snake_case)]
fn fixture_only_under_tests_fixtures_leaves_security_empty__slow() {
    let tmp = init_temp_repo();
    let root = tmp.path();
    let src = cargo_root().join("tests/fixtures/policies/dogfood_policy.cedar");
    let dest_dir = root.join("tests").join("fixtures").join("policies");
    fs::create_dir_all(&dest_dir).unwrap();
    fs::copy(&src, dest_dir.join("dogfood_policy.cedar")).unwrap();
    assert!(
        !root.join("policies").exists(),
        "must not place fixture at repo-root policies/"
    );
    git_add_and_commit(root, "add fixture only");

    let (stdout, stderr, code) = run_cli(root, &["index", "--analyze-graph"]);
    assert_eq!(
        code, 0,
        "index --analyze-graph failed; stdout={stdout} stderr={stderr}"
    );

    let (stdout, stderr, code) = run_cli(root, &["security", "boundaries", "--json"]);
    assert_eq!(code, 0, "security boundaries --json; stderr={stderr}");
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).expect("boundaries JSON");
    assert!(
        v.get("emptyReason").is_some(),
        "fixture-only must stay empty (0185-A), got: {stdout}"
    );
    assert_eq!(
        v["pdp"], false,
        "empty graph must include pdp: false: {stdout}"
    );

    let (surfaces, stderr, code) = run_cli(root, &["surfaces", "--json"]);
    assert_eq!(code, 0, "surfaces --json; stderr={stderr}");
    let s: serde_json::Value = serde_json::from_str(surfaces.trim()).expect("surfaces JSON");
    let security = s["surfaces"]
        .as_array()
        .expect("surfaces")
        .iter()
        .find(|row| row["id"] == "security")
        .expect("security row");
    assert_eq!(
        security["status"], "empty",
        "fixture-only security stays empty: {surfaces}"
    );
}

fn init_cedar_indexed_clean_repo() -> tempfile::TempDir {
    let tmp = init_temp_repo();
    let root = tmp.path();
    let src = cargo_root().join("policies").join("daemon-api.cedar");
    fs::create_dir_all(root.join("policies")).unwrap();
    fs::copy(&src, root.join("policies").join("daemon-api.cedar")).unwrap();
    git_add_and_commit(root, "add cedar pack");

    let (stdout, stderr, code) = run_cli(root, &["index", "--analyze-graph"]);
    assert_eq!(
        code, 0,
        "index --analyze-graph failed; stdout={stdout} stderr={stderr}"
    );
    tmp
}

/// 0208-A/D: indexed Cedar + clean tree → `--changed` is CleanDiff, not add-Cedar.
#[test]
#[allow(non_snake_case)]
fn security_impact_changed_clean_tree_is_clean_diff__slow() {
    let tmp = init_cedar_indexed_clean_repo();
    let root = tmp.path();

    let (stdout, stderr, code) = run_cli(root, &["security", "impact", "--changed", "--json"]);
    assert_eq!(code, 0, "security impact --changed --json; stderr={stderr}");
    let v: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("expected empty-state JSON object: {e}\n{stdout}"));
    assert_eq!(
        v["emptyReason"].as_str(),
        Some("cleanDiff"),
        "clean tree with indexed Cedar must be cleanDiff, got: {stdout}"
    );
    assert_eq!(
        v["indexedCount"].as_u64(),
        Some(8),
        "indexedCount must be the unfiltered policy count, got: {stdout}"
    );
    assert!(
        v.as_object().is_some(),
        "empty --changed JSON must stay an object envelope, got: {stdout}"
    );

    let (human, stderr, code) = run_cli(root, &["security", "impact", "--changed"]);
    assert_eq!(code, 0, "security impact --changed; stderr={stderr}");
    assert!(
        !human.contains("Add Cedar policy files"),
        "CleanDiff must not lie about missing Cedar files, got: {human}"
    );
    assert!(
        human.contains("0 of 8 policies match changed files"),
        "CleanDiff human summary must use the unfiltered denominator, got: {human}"
    );

    let (bare_json, stderr, code) = run_cli(root, &["security", "impact", "--json"]);
    assert_eq!(code, 0, "security impact --json; stderr={stderr}");
    let bare: serde_json::Value = serde_json::from_str(bare_json.trim())
        .unwrap_or_else(|e| panic!("expected CleanDiff JSON: {e}\n{bare_json}"));
    assert_eq!(bare["scope"], "changed", "{bare_json}");
    assert_eq!(bare["emptyReason"], "cleanDiff", "{bare_json}");
    assert_eq!(bare["resultCount"], 0, "{bare_json}");
    assert_eq!(bare["indexedCount"], 8, "{bare_json}");
    assert_eq!(bare["coverage"]["policies"], 8, "{bare_json}");
    assert!(
        bare["impacted"]
            .as_array()
            .is_some_and(|rows| rows.is_empty()),
        "{bare_json}"
    );
}

/// 0207-A1: dirty `policies/daemon-api.cedar` → `--changed --json` is an object with `impacted`.
#[test]
#[allow(non_snake_case)]
fn security_impact_changed_dirty_cedar_returns_source_file_array__slow() {
    let tmp = init_cedar_indexed_clean_repo();
    let root = tmp.path();
    let cedar = root.join("policies").join("daemon-api.cedar");
    let mut content = fs::read(&cedar).unwrap();
    content.push(b'\n');
    fs::write(&cedar, content).unwrap();

    let (stdout, stderr, code) = run_cli(root, &["security", "impact", "--changed", "--json"]);
    assert_eq!(code, 0, "security impact --changed --json; stderr={stderr}");
    let v: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("expected impact JSON: {e}\n{stdout}"));
    assert!(
        v.is_object(),
        "dirty --changed JSON must be an object envelope, got: {stdout}"
    );
    let rows = v["impacted"]
        .as_array()
        .unwrap_or_else(|| panic!("dirty --changed JSON must expose impacted[], got: {stdout}"));
    assert_eq!(rows.len(), 8, "expected 8 changed policies: {stdout}");
    assert!(
        rows.iter().all(|row| {
            row["source_file"] == "policies/daemon-api.cedar" && row["is_changed"] == true
        }),
        "every changed item must expose slash-folded source_file and is_changed, got: {stdout}"
    );
    assert!(
        v.get("indexedCount").is_some(),
        "populated/dirty --changed JSON must include indexedCount, got: {stdout}"
    );
}

/// 0146 keep: `security impact --changed` must not create or rewrite latest-impact.json.
#[test]
#[allow(non_snake_case)]
fn test_security_impact_changed_does_not_rewrite_latest_impact__slow() {
    let tmp = init_temp_repo();
    let root = tmp.path();
    let report_path = root
        .join(".ledgerful")
        .join("reports")
        .join("latest-impact.json");
    fs::create_dir_all(report_path.parent().expect("reports parent")).expect("mkdir reports");
    let seed = r#"{"schemaVersion":"v1","headHash":"SEED_MARKER_0146_B4","riskReasons":["seed-do-not-clobber"]}"#;
    fs::write(&report_path, seed).expect("seed latest-impact.json");
    let before = fs::read(&report_path).expect("read seeded report");
    assert!(
        std::str::from_utf8(&before)
            .expect("utf8 seed")
            .contains("SEED_MARKER_0146_B4"),
        "precondition: seed marker present"
    );

    git_add_and_commit(root, "post-init clean");

    let (stdout, stderr, code) = run_cli(root, &["security", "impact", "--changed", "--json"]);
    assert_eq!(
        code, 0,
        "security impact --changed --json must succeed; stdout={stdout} stderr={stderr}"
    );

    assert!(
        report_path.is_file(),
        "seeded latest-impact.json must still exist after filter CLI"
    );
    let after = fs::read(&report_path).expect("read report after filter CLI");
    assert_eq!(
        before, after,
        "security impact --changed must not rewrite latest-impact.json \
         (filter path must not call execute_impact_silent / write_impact_report)"
    );

    fs::remove_file(&report_path).expect("remove seeded report");
    assert!(!report_path.exists(), "precondition: report absent");

    let (stdout, stderr, code) = run_cli(root, &["security", "impact", "--changed", "--json"]);
    assert_eq!(
        code, 0,
        "second clean-tree run must succeed; stdout={stdout} stderr={stderr}"
    );
    assert!(
        !report_path.exists(),
        "security impact --changed must not create latest-impact.json when absent"
    );
}

const COVERAGE_LIMITATION: &str =
    "Declared Cedar @id coverage only. Daemon auth is Bearer (0090), not a PDP.";

const DECLARED_NOT_ENFORCED_UTF8: &str =
    "declared Cedar coverage only — not runtime enforcement (daemon auth is Bearer).";
const DECLARED_NOT_ENFORCED_ASCII: &str =
    "declared Cedar coverage only -- not runtime enforcement (daemon auth is Bearer).";

fn contains_declared_not_enforced(human: &str) -> bool {
    human.contains(DECLARED_NOT_ENFORCED_UTF8) || human.contains(DECLARED_NOT_ENFORCED_ASCII)
}

fn find_declared_not_enforced(human: &str) -> Option<usize> {
    human
        .find(DECLARED_NOT_ENFORCED_UTF8)
        .or_else(|| human.find(DECLARED_NOT_ENFORCED_ASCII))
}

fn assert_coverage_shape(v: &serde_json::Value, stdout: &str) {
    let c = &v["coverage"];
    assert!(
        c.get("policies").and_then(|x| x.as_u64()).is_some(),
        "coverage.policies must be a number: {stdout}"
    );
    assert!(
        c.get("linkedEndpoints").and_then(|x| x.as_u64()).is_some(),
        "coverage.linkedEndpoints must be a number: {stdout}"
    );
    assert!(
        c.get("indexedEndpoints").and_then(|x| x.as_u64()).is_some(),
        "coverage.indexedEndpoints must be a number: {stdout}"
    );
    assert_eq!(
        c["limitation"].as_str(),
        Some(COVERAGE_LIMITATION),
        "coverage.limitation lock: {stdout}"
    );
    assert!(
        !c["limitation"]
            .as_str()
            .unwrap_or_default()
            .contains("0186"),
        "limitation must not mention the 0186 pack: {stdout}"
    );
}

/// 0317: unfiltered impact is inventory of declared Cedar, not a changed hit-list.
#[test]
#[allow(non_snake_case)]
fn security_impact_unfiltered_scope_is_inventory__slow() {
    let tmp = init_cedar_indexed_clean_repo();
    let root = tmp.path();

    let (stdout, stderr, code) = run_cli(root, &["security", "impact", "--inventory", "--json"]);
    assert_eq!(
        code, 0,
        "security impact --inventory --json; stderr={stderr}"
    );
    let v: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("expected impact JSON: {e}\n{stdout}"));
    assert_eq!(v["scope"], "inventory", "unfiltered scope: {stdout}");
    assert_eq!(v["authorization"], "declared", "{stdout}");
    assert_eq!(v["indexedCount"], 8, "{stdout}");
    assert_eq!(
        v["resultCount"], v["indexedCount"],
        "unfiltered resultCount must equal indexedCount: {stdout}"
    );
    assert_eq!(
        v["coverage"]["policies"], v["indexedCount"],
        "coverage.policies must copy 0208-C indexedCount: {stdout}"
    );
    assert_coverage_shape(&v, &stdout);
    let rows = v["impacted"]
        .as_array()
        .unwrap_or_else(|| panic!("impacted[]: {stdout}"));
    assert_eq!(rows.len(), 8, "{stdout}");
    assert!(
        rows.iter().all(|row| {
            row["is_changed"] == false
                && row["enforcement"] == "none"
                && row["mountProvenance"] == "unknown"
                && row.get("mountedPath").is_none()
                && row.get("mountPrefix").is_none()
        }),
        "clean tree inventory items: {stdout}"
    );
    let mut by_label = std::collections::BTreeMap::new();
    for row in rows {
        let label = row["label"]
            .as_str()
            .unwrap_or_else(|| panic!("label string: {row}"));
        by_label.insert(label.to_string(), row);
        assert!(
            row["id"]
                .as_str()
                .unwrap_or_default()
                .starts_with("urn:ledgerful:policy:"),
            "JSON id stays URN: {row}"
        );
    }
    let expected: [(&str, &str); 8] = [
        ("route_get_api_status", "GET /api/status"),
        ("route_get_api_session", "GET /api/session"),
        (
            "route_post_api_session_exchange",
            "POST /api/session/exchange",
        ),
        ("route_get_api_snapshot", "GET /api/snapshot"),
        ("route_get_api_ledger", "GET /api/ledger"),
        ("route_get_api_hotspots", "GET /api/hotspots"),
        ("route_get_api_config", "GET /api/config"),
        (
            "route_get_api_security_boundaries",
            "GET /api/security/boundaries",
        ),
    ];
    for (id, action) in expected {
        let row = by_label
            .get(id)
            .unwrap_or_else(|| panic!("missing {id}: {stdout}"));
        assert_eq!(
            row["declaredAction"].as_str(),
            Some(action),
            "{id} declaredAction: {stdout}"
        );
    }
}

/// 0317: --changed CleanDiff is scope=changed; no declared one-liner.
#[test]
#[allow(non_snake_case)]
fn security_impact_changed_scope_is_changed__slow() {
    let tmp = init_cedar_indexed_clean_repo();
    let root = tmp.path();

    let (stdout, stderr, code) = run_cli(root, &["security", "impact", "--changed", "--json"]);
    assert_eq!(code, 0, "security impact --changed --json; stderr={stderr}");
    let v: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("expected empty-state JSON: {e}\n{stdout}"));
    assert_eq!(v["scope"], "changed", "{stdout}");
    assert_eq!(v["authorization"], "declared", "{stdout}");
    assert_eq!(v["emptyReason"], "cleanDiff", "{stdout}");
    assert_eq!(v["indexedCount"], 8, "{stdout}");
    assert_eq!(v["coverage"]["policies"], 8, "{stdout}");
    assert_coverage_shape(&v, &stdout);

    let (human, stderr, code) = run_cli(root, &["security", "impact", "--changed"]);
    assert_eq!(code, 0, "security impact --changed; stderr={stderr}");
    assert!(
        human.contains("Security Policy Impact"),
        "changed title: {human}"
    );
    assert!(
        !human.contains("Security Policy Impact Analysis"),
        "never Analysis: {human}"
    );
    // 0874: the "0 of N" line says that this is declared coverage.
    assert!(
        contains_declared_not_enforced(&human),
        "CleanDiff match count must carry the declared one-liner: {human}"
    );
    assert!(
        human.contains("0 of 8 policies match changed files"),
        "0208 denominator: {human}"
    );
}

/// 0317: inventory title on populated and empty unfiltered human.
#[test]
#[allow(non_snake_case)]
fn security_impact_human_titles_for_diff_and_inventory__slow() {
    let tmp = init_cedar_indexed_clean_repo();
    let root = tmp.path();
    let (human, stderr, code) = run_cli(root, &["security", "impact"]);
    assert_eq!(code, 0, "security impact; stderr={stderr}");
    assert!(
        human.contains("Security Policy Impact"),
        "bare diff title: {human}"
    );
    assert!(
        human.contains("0 of 8 policies match changed files"),
        "bare CleanDiff denominator: {human}"
    );
    assert!(
        contains_declared_not_enforced(&human),
        "bare CleanDiff match count carries the declared one-liner: {human}"
    );

    let (human, stderr, code) = run_cli(root, &["security", "impact", "--inventory"]);
    assert_eq!(code, 0, "security impact --inventory; stderr={stderr}");
    assert!(
        human.contains("Security Policy Inventory"),
        "inventory title: {human}"
    );
    assert!(
        !human.contains("Security Policy Impact Analysis"),
        "never Analysis: {human}"
    );
    assert!(
        human.contains("route_get_api_status"),
        "Policy column is @id: {human}"
    );
    assert!(
        !human.contains("urn:ledgerful:policy:"),
        "human Policy column must not dump URNs: {human}"
    );
    assert!(
        human.contains("Policy")
            && human.contains("Source")
            && human.contains("Effect")
            && human.contains("Changed?"),
        "header Policy | Source | Effect | Changed?: {human}"
    );

    let empty = init_temp_repo();
    let (empty_human, stderr, code) = run_cli(empty.path(), &["security", "impact"]);
    assert_eq!(code, 0, "empty security impact; stderr={stderr}");
    assert!(
        empty_human.contains("Security Policy Impact"),
        "empty diff title: {empty_human}"
    );
    assert!(
        empty_human.contains(
            "Knowledge graph is populated, but no Cedar policy/principal/action/resource nodes exist. This repo has no Cedar policy files configured — add them under 'policies/' and run `ledgerful index --analyze-graph` to populate this surface."
        ),
        "empty init is noMatches: {empty_human}"
    );
    assert!(
        !empty_human.contains("Security Policy Impact Analysis"),
        "empty never Analysis: {empty_human}"
    );
    assert!(
        !contains_declared_not_enforced(&empty_human),
        "empty must omit the declared one-liner: {empty_human}"
    );
}

/// 0317: one-liner immediately under title; Source column is source_file.
#[test]
#[allow(non_snake_case)]
fn security_impact_human_source_and_one_liner__slow() {
    let tmp = init_cedar_indexed_clean_repo();
    let root = tmp.path();
    let (human, stderr, code) = run_cli(root, &["security", "impact", "--inventory"]);
    assert_eq!(code, 0, "security impact --inventory; stderr={stderr}");
    let title = human
        .find("Security Policy Inventory")
        .unwrap_or_else(|| panic!("title missing: {human}"));
    let title_end = title + "Security Policy Inventory".len();
    let one =
        find_declared_not_enforced(&human).unwrap_or_else(|| panic!("one-liner missing: {human}"));
    assert!(one > title_end, "one-liner must follow the title: {human}");
    let between = &human[title_end..one];
    assert!(
        !between.contains("Policy") && !between.contains("Source"),
        "one-liner must be immediately under the title, before the table: {human}"
    );
    assert!(
        human.contains("policies/daemon-api.cedar"),
        "Source column: {human}"
    );
    assert!(
        human.contains("indexed policies (inventory)"),
        "inventory footer: {human}"
    );
}

/// 0317: coverage on empty + populated impact and CLI boundaries.
#[test]
#[allow(non_snake_case)]
fn security_coverage_always_emitted__slow() {
    let empty = init_temp_repo();
    for args in [
        ["security", "impact", "--json"].as_slice(),
        ["security", "boundaries", "--json"].as_slice(),
    ] {
        let (stdout, stderr, code) = run_cli(empty.path(), args);
        assert_eq!(code, 0, "{args:?}; stderr={stderr}");
        let v: serde_json::Value = serde_json::from_str(stdout.trim())
            .unwrap_or_else(|e| panic!("JSON {args:?}: {e}\n{stdout}"));
        assert_coverage_shape(&v, &stdout);
        assert_eq!(v["authorization"], "declared", "{stdout}");
        if args[1] == "boundaries" {
            assert_eq!(v["pdp"], false, "{stdout}");
            assert_eq!(v["schemaVersion"], 1, "{stdout}");
            assert_eq!(v["kind"], "securityBoundaries", "{stdout}");
            assert_eq!(v["freshness"]["status"], "empty", "{stdout}");
            assert_eq!(v["freshness"]["source"], "cozoGraph", "{stdout}");
            assert!(v.get("emptyReason").is_some(), "{stdout}");
            assert_eq!(v["resultCount"], 0, "{stdout}");
            assert!(
                v["links"].as_array().is_some_and(|a| a.is_empty()),
                "{stdout}"
            );
        }
    }

    let tmp = init_cedar_indexed_clean_repo();
    let root = tmp.path();
    let (stdout, stderr, code) = run_cli(root, &["security", "impact", "--json"]);
    assert_eq!(code, 0, "populated impact; stderr={stderr}");
    let impact: serde_json::Value = serde_json::from_str(stdout.trim()).expect("impact JSON");
    assert_coverage_shape(&impact, &stdout);
    assert_eq!(impact["coverage"]["policies"], impact["indexedCount"]);

    let (stdout, stderr, code) = run_cli(root, &["security", "boundaries", "--json"]);
    assert_eq!(code, 0, "populated boundaries; stderr={stderr}");
    let bounds: serde_json::Value = serde_json::from_str(stdout.trim()).expect("boundaries JSON");
    assert_coverage_shape(&bounds, &stdout);
    assert_eq!(bounds["pdp"], false, "{stdout}");
    assert_eq!(bounds["schemaVersion"], 1, "{stdout}");
    assert_eq!(bounds["kind"], "securityBoundaries", "{stdout}");
    assert_eq!(bounds["freshness"]["status"], "available", "{stdout}");
    let linked = bounds["coverage"]["linkedEndpoints"]
        .as_u64()
        .expect("linkedEndpoints");
    let edges = bounds["boundaries"]["boundary_edges"]
        .as_array()
        .expect("boundary_edges");
    let heading_n = edges.len() as u64;
    assert!(
        linked <= heading_n,
        "linkedEndpoints ({linked}) cannot exceed all refined edges ({heading_n}): {stdout}"
    );

    let (human, stderr, code) = run_cli(root, &["security", "boundaries"]);
    assert_eq!(code, 0, "boundaries human; stderr={stderr}");
    let footer = format!(
        "Declared coverage: {linked} unique endpoint targets of {heading_n} cross-surface links; {} indexed endpoint nodes. Not all HTTP routes have a Cedar permit.",
        bounds["coverage"]["indexedEndpoints"]
    );
    assert!(
        human.contains(&footer),
        "human linked must match JSON linkedEndpoints; footer={footer}\nhuman={human}"
    );
}

/// 0317 / R-0208-2: two Cedar files, dirty one → n of indexed with n < indexed.
#[test]
#[allow(non_snake_case)]
fn security_impact_two_file_changed_denominator__slow() {
    let tmp = init_cedar_indexed_clean_repo();
    let root = tmp.path();
    fs::write(
        root.join("policies").join("extra.cedar"),
        r#"@id("route_get_health")
permit (
    principal,
    action == Action::"GET /health",
    resource
);
"#,
    )
    .unwrap();
    git_add_and_commit(root, "add second cedar file");
    let (stdout, stderr, code) = run_cli(root, &["index", "--analyze-graph"]);
    assert_eq!(
        code, 0,
        "re-index two-file pack; stdout={stdout} stderr={stderr}"
    );

    let extra = root.join("policies").join("extra.cedar");
    let mut content = fs::read(&extra).unwrap();
    content.push(b'\n');
    fs::write(&extra, content).unwrap();

    let (stdout, stderr, code) = run_cli(root, &["security", "impact", "--changed", "--json"]);
    assert_eq!(code, 0, "two-file --changed --json; stderr={stderr}");
    let v: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("expected impact JSON: {e}\n{stdout}"));
    let n = v["impacted"]
        .as_array()
        .map(|a| a.len())
        .unwrap_or_else(|| panic!("impacted[]: {stdout}"));
    let indexed = v["indexedCount"]
        .as_u64()
        .unwrap_or_else(|| panic!("indexedCount: {stdout}")) as usize;
    assert!(
        n < indexed && n >= 1,
        "expected n < indexed with at least one dirty policy, n={n} indexed={indexed}: {stdout}"
    );
    assert_eq!(v["coverage"]["policies"], indexed, "{stdout}");
    assert_eq!(v["scope"], "changed", "{stdout}");

    let (human, stderr, code) = run_cli(root, &["security", "impact", "--changed"]);
    assert_eq!(code, 0, "two-file --changed; stderr={stderr}");
    let summary = format!("{n} of {indexed} policies match changed files");
    assert!(
        human.contains(&summary),
        "R-0208-2 populated denominator: expected `{summary}`, got: {human}"
    );
    assert!(
        human.contains("Security Policy Impact"),
        "changed title: {human}"
    );
    assert!(
        contains_declared_not_enforced(&human),
        "populated --changed prints the one-liner: {human}"
    );

    let (bare, stderr, code) = run_cli(root, &["security", "impact", "--json"]);
    assert_eq!(code, 0, "two-file bare --json; stderr={stderr}");
    let bare_v: serde_json::Value = serde_json::from_str(bare.trim())
        .unwrap_or_else(|e| panic!("expected impact JSON: {e}\n{bare}"));
    let bare_n = bare_v["impacted"]
        .as_array()
        .map(|a| a.len())
        .unwrap_or_else(|| panic!("impacted[]: {bare}"));
    assert_eq!(bare_v["scope"], "changed", "{bare}");
    assert_eq!(
        bare_v["indexedCount"].as_u64(),
        Some(indexed as u64),
        "{bare}"
    );
    assert_eq!(bare_n, n, "{bare}");
}

#[test]
#[allow(non_snake_case)]
fn security_impact_unrelated_readme_is_clean_diff__slow() {
    let tmp = init_cedar_indexed_clean_repo();
    let root = tmp.path();
    fs::write(root.join("README.md"), "unrelated\n").unwrap();

    let (stdout, stderr, code) = run_cli(root, &["security", "impact", "--json"]);
    assert_eq!(code, 0, "bare --json; stderr={stderr}");
    let v: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("expected JSON: {e}\n{stdout}"));
    assert_eq!(v["emptyReason"], "cleanDiff", "{stdout}");
    assert_eq!(v["indexedCount"], 8, "{stdout}");
    assert_eq!(v["resultCount"], 0, "{stdout}");

    let (stdout, stderr, code) = run_cli(root, &["security", "impact", "--inventory", "--json"]);
    assert_eq!(code, 0, "inventory --json; stderr={stderr}");
    let inventory: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("expected JSON: {e}\n{stdout}"));
    let rows = inventory["impacted"].as_array().expect("impacted");
    assert_eq!(rows.len(), 8, "{stdout}");
    assert!(
        rows.iter()
            .all(|row| row["is_changed"] == false && row["mountProvenance"] == "unknown"),
        "{stdout}"
    );
}

#[test]
#[allow(non_snake_case)]
fn security_impact_deleted_policy_file_is_changed__slow() {
    let tmp = init_cedar_indexed_clean_repo();
    let root = tmp.path();
    fs::remove_file(root.join("policies").join("daemon-api.cedar")).unwrap();

    let (stdout, stderr, code) = run_cli(root, &["security", "impact", "--json"]);
    assert_eq!(code, 0, "bare --json; stderr={stderr}");
    let v: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("expected JSON: {e}\n{stdout}"));
    assert_eq!(v["resultCount"], 8, "{stdout}");
    assert_eq!(v["indexedCount"], 8, "{stdout}");
    let rows = v["impacted"].as_array().expect("impacted");
    assert!(
        rows.iter().all(|row| {
            row["is_changed"] == true
                && row["changeEvidence"] == "policyFile"
                && row["sourceMissing"] == true
        }),
        "{stdout}"
    );
}
