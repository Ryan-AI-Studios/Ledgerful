use super::*;
use crate::index::symbols::SymbolKind;
use crate::state::migrations::get_migrations;
use crate::state::storage::StorageManager;
use rusqlite::Connection;
use std::path::PathBuf;

fn in_memory_storage() -> StorageManager {
    let conn = Connection::open_in_memory().unwrap();
    let mut conn = conn;
    get_migrations().to_latest(&mut conn).unwrap();
    StorageManager::init_from_conn(conn)
}

#[test]
fn test_call_kind_default_confidence() {
    assert!((CallKind::Direct.default_confidence() - 1.0).abs() < f64::EPSILON);
    assert!((CallKind::MethodCall.default_confidence() - 1.0).abs() < f64::EPSILON);
    assert!((CallKind::TraitDispatch.default_confidence() - 0.8).abs() < f64::EPSILON);
    assert!((CallKind::Dynamic.default_confidence() - 0.5).abs() < f64::EPSILON);
    assert!((CallKind::External.default_confidence() - 0.3).abs() < f64::EPSILON);
}

#[test]
fn test_resolution_status_as_str() {
    assert_eq!(ResolutionStatus::Resolved.as_str(), "RESOLVED");
    assert_eq!(ResolutionStatus::Ambiguous.as_str(), "AMBIGUOUS");
    assert_eq!(ResolutionStatus::Unresolved.as_str(), "UNRESOLVED");
    assert_eq!(ResolutionStatus::Capped.as_str(), "CAPPED");
}

#[test]
fn test_call_kind_as_str() {
    assert_eq!(CallKind::Direct.as_str(), "DIRECT");
    assert_eq!(CallKind::MethodCall.as_str(), "METHOD_CALL");
    assert_eq!(CallKind::TraitDispatch.as_str(), "TRAIT_DISPATCH");
    assert_eq!(CallKind::Dynamic.as_str(), "DYNAMIC");
    assert_eq!(CallKind::External.as_str(), "EXTERNAL");
}

#[test]
fn test_call_graph_builder_empty_symbols() {
    let storage = in_memory_storage();
    let builder = CallGraphBuilder::new(&storage, PathBuf::from("/tmp/test_repo"));

    let stats = builder.build().unwrap();
    assert_eq!(stats.total_edges, 0);
    assert_eq!(stats.files_processed, 0);
    assert_eq!(stats.files_skipped, 0);
}

#[test]
fn test_call_graph_builder_with_data() {
    let storage = in_memory_storage();

    // Insert a project_file and two symbols
    let conn = storage.get_connection();
    conn.execute(
        "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        ("src/lib.rs", "Rust", "hash1", 100, "2026-05-01T00:00:00Z"),
    )
    .unwrap();
    let file_id = conn.last_insert_rowid();

    conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, is_public, confidence, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            (file_id, "crate::caller_fn", "caller_fn", "Function", 1, 1.0, "2026-05-01T00:00:00Z"),
        ).unwrap();
    conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, is_public, confidence, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            (file_id, "crate::callee_fn", "callee_fn", "Function", 1, 1.0, "2026-05-01T00:00:00Z"),
        ).unwrap();

    // Build with a nonexistent repo path so files get skipped
    let builder = CallGraphBuilder::new(&storage, PathBuf::from("/tmp/nonexistent_repo_12345"));
    let stats = builder.build().unwrap();

    // Files should be skipped since the repo path doesn't exist
    assert_eq!(stats.files_skipped, 1);
    assert_eq!(stats.total_edges, 0);
}

#[test]
fn test_parse_symbol_kind() {
    assert_eq!(parse_symbol_kind("Function"), SymbolKind::Function);
    assert_eq!(parse_symbol_kind("Method"), SymbolKind::Method);
    assert_eq!(parse_symbol_kind("Class"), SymbolKind::Class);
    assert_eq!(parse_symbol_kind("Struct"), SymbolKind::Struct);
    assert_eq!(parse_symbol_kind("Enum"), SymbolKind::Enum);
    assert_eq!(parse_symbol_kind("Trait"), SymbolKind::Trait);
    assert_eq!(parse_symbol_kind("Interface"), SymbolKind::Interface);
    assert_eq!(parse_symbol_kind("Type"), SymbolKind::Type);
    assert_eq!(parse_symbol_kind("Variable"), SymbolKind::Variable);
    assert_eq!(parse_symbol_kind("Constant"), SymbolKind::Constant);
    assert_eq!(parse_symbol_kind("Module"), SymbolKind::Module);
    assert_eq!(parse_symbol_kind("Unknown"), SymbolKind::Function);
}

#[test]
fn test_call_graph_stats_serialization() {
    let stats = CallGraphStats {
        total_edges: 100,
        resolved_edges: 80,
        unresolved_edges: 10,
        ambiguous_edges: 10,
        files_processed: 5,
        files_skipped: 1,
    };
    let json = serde_json::to_string(&stats).unwrap();
    assert!(json.contains("total_edges"));
    assert!(json.contains("resolved_edges"));
}

#[test]
fn test_enumerate_from_route_handler() {
    use crate::impact::packet::ApiRoute;

    let graph = CallGraph {
        edges: vec![
            CallEdge {
                caller_name: "handler_a".to_string(),
                caller_file: PathBuf::from("src/routes.rs"),
                callee_name: "service_b".to_string(),
                callee_file: Some(PathBuf::from("src/service.rs")),
                call_kind: CallKind::Direct,
                resolution_status: ResolutionStatus::Resolved,
                confidence: 1.0,
                evidence: "".to_string(),
                self_type: None,
                args: None,
                at: None,
            },
            CallEdge {
                caller_name: "service_b".to_string(),
                caller_file: PathBuf::from("src/service.rs"),
                callee_name: "dao_c".to_string(),
                callee_file: Some(PathBuf::from("src/dao.rs")),
                call_kind: CallKind::Direct,
                resolution_status: ResolutionStatus::Resolved,
                confidence: 1.0,
                evidence: "".to_string(),
                self_type: None,
                args: None,
                at: None,
            },
        ],
    };

    let routes = vec![ApiRoute {
        method: "GET".to_string(),
        path_pattern: "/users".to_string(),
        handler_symbol_name: Some("handler_a".to_string()),
        framework: "Axum".to_string(),
        route_source: "src/routes.rs".to_string(),
        mount_prefix: None,
        own_prefix: None,
        router: None,
        is_dynamic: false,
        route_confidence: 1.0,
        evidence: String::new(),
        auth_requirements: None,
        schema_refs: None,
        owning_service: None,
        consumers: None,
    }];

    let chains = graph.enumerate_call_chains(&routes, 5);
    assert!(!chains.is_empty());
    assert_eq!(chains[0].nodes[0].symbol, "handler_a");
    assert!(
        chains
            .iter()
            .any(|c| c.nodes.len() == 3 && c.nodes[2].symbol == "dao_c"),
        "expected a chain of length 3 ending at dao_c"
    );
}

#[test]
fn test_cycle_terminates_at_max_depth() {
    use crate::impact::packet::ApiRoute;

    // Cyclic graph: A -> B -> A
    let graph = CallGraph {
        edges: vec![
            CallEdge {
                caller_name: "A".to_string(),
                caller_file: PathBuf::from("a.rs"),
                callee_name: "B".to_string(),
                callee_file: Some(PathBuf::from("b.rs")),
                call_kind: CallKind::Direct,
                resolution_status: ResolutionStatus::Resolved,
                confidence: 1.0,
                evidence: "".to_string(),
                self_type: None,
                args: None,
                at: None,
            },
            CallEdge {
                caller_name: "B".to_string(),
                caller_file: PathBuf::from("b.rs"),
                callee_name: "A".to_string(),
                callee_file: Some(PathBuf::from("a.rs")),
                call_kind: CallKind::Direct,
                resolution_status: ResolutionStatus::Resolved,
                confidence: 1.0,
                evidence: "".to_string(),
                self_type: None,
                args: None,
                at: None,
            },
        ],
    };

    let routes = vec![ApiRoute {
        method: "GET".to_string(),
        path_pattern: "/".to_string(),
        handler_symbol_name: Some("A".to_string()),
        framework: "Axum".to_string(),
        route_source: "a.rs".to_string(),
        mount_prefix: None,
        own_prefix: None,
        router: None,
        is_dynamic: false,
        route_confidence: 1.0,
        evidence: String::new(),
        auth_requirements: None,
        schema_refs: None,
        owning_service: None,
        consumers: None,
    }];

    let chains = graph.enumerate_call_chains(&routes, 3);
    assert!(
        chains.iter().any(|c| c.has_cycle),
        "expected at least one chain with has_cycle=true"
    );
    // Should terminate and not loop infinitely
}

#[test]
fn test_stdlib_excluded() {
    use crate::impact::packet::ApiRoute;

    let graph = CallGraph {
        edges: vec![
            CallEdge {
                caller_name: "handler".to_string(),
                caller_file: PathBuf::from("src/main.rs"),
                callee_name: "std::fs::read".to_string(),
                callee_file: Some(PathBuf::from("std")),
                call_kind: CallKind::Direct,
                resolution_status: ResolutionStatus::Resolved,
                confidence: 1.0,
                evidence: "".to_string(),
                self_type: None,
                args: None,
                at: None,
            },
            CallEdge {
                caller_name: "handler".to_string(),
                caller_file: PathBuf::from("src/main.rs"),
                callee_name: "user_fn".to_string(),
                callee_file: Some(PathBuf::from("src/lib.rs")),
                call_kind: CallKind::Direct,
                resolution_status: ResolutionStatus::Resolved,
                confidence: 1.0,
                evidence: "".to_string(),
                self_type: None,
                args: None,
                at: None,
            },
        ],
    };

    let routes = vec![ApiRoute {
        method: "GET".to_string(),
        path_pattern: "/".to_string(),
        handler_symbol_name: Some("handler".to_string()),
        framework: "Axum".to_string(),
        route_source: "src/main.rs".to_string(),
        mount_prefix: None,
        own_prefix: None,
        router: None,
        is_dynamic: false,
        route_confidence: 1.0,
        evidence: String::new(),
        auth_requirements: None,
        schema_refs: None,
        owning_service: None,
        consumers: None,
    }];

    let chains = graph.enumerate_call_chains(&routes, 5);
    for chain in &chains {
        for node in &chain.nodes {
            assert_ne!(
                node.symbol, "std::fs::read",
                "stdlib symbol should be excluded from chains"
            );
        }
    }
}

/// E2E Test 1: Full pipeline — Rust call chain
/// Creates a temp Rust project, seeds the DB with file/symbol rows,
/// runs CallGraphBuilder::build(), and verifies structural_edges.
#[test]
fn test_full_pipeline_rust_call_chain() {
    use std::fs;

    // 1. Create a temporary directory with a Rust project structure
    let dir = tempfile::tempdir().expect("failed to create temp dir");
    let src_dir = dir.path().join("src");
    fs::create_dir_all(&src_dir).expect("failed to create src dir");

    let main_rs_content = r#"fn main() {
    helper();
}
fn helper() {
    internal();
}
fn internal() {}
"#;
    let main_rs_path = src_dir.join("main.rs");
    fs::write(&main_rs_path, main_rs_content).expect("failed to write main.rs");

    // 2. Create an in-memory DB with migrations applied
    let storage = in_memory_storage();

    // 3. Insert project_files and project_symbols entries matching the real file
    let conn = storage.get_connection();
    conn.execute(
        "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        (
            "src/main.rs",
            "Rust",
            "hash_e2e",
            100,
            "2026-05-01T00:00:00Z",
        ),
    )
    .unwrap();
    let file_id = conn.last_insert_rowid();

    // Insert three symbols: main, helper, internal
    for (qualified, name) in [
        ("main", "main"),
        ("helper", "helper"),
        ("internal", "internal"),
    ] {
        conn.execute(
                "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, is_public, confidence, last_indexed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                (file_id, qualified, name, "Function", 0, 1.0, "2026-05-01T00:00:00Z"),
            ).unwrap();
    }

    // 4. Run CallGraphBuilder::build() pointing at the temp directory
    let builder = CallGraphBuilder::new(&storage, dir.path().to_path_buf());
    let stats = builder.build().expect("call graph build failed");

    // Should have processed 1 file
    assert_eq!(stats.files_processed, 1, "expected 1 file processed");
    assert_eq!(stats.files_skipped, 0, "expected 0 files skipped");

    // 5. Verify structural_edges contains the expected edges
    let mut stmt = conn
        .prepare(
            "SELECT caller_symbol_id, callee_symbol_id, call_kind, resolution_status
                 FROM structural_edges",
        )
        .unwrap();

    let edges: Vec<(i64, Option<i64>, String, String)> = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<i64>>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();

    // Should have at least 2 edges: main->helper and helper->internal
    assert!(
        edges.len() >= 2,
        "expected at least 2 edges, got {}",
        edges.len()
    );

    // 6. Verify edges have call_kind = 'DIRECT' and resolution_status = 'RESOLVED'
    for edge in &edges {
        assert_eq!(
            edge.2, "DIRECT",
            "expected call_kind DIRECT, got {}",
            edge.2
        );
        assert_eq!(
            edge.3, "RESOLVED",
            "expected resolution_status RESOLVED, got {}",
            edge.3
        );
    }

    // Also verify via symbol names that main->helper and helper->internal exist
    // Look up caller symbol names for the edges we found
    let mut caller_names: Vec<String> = Vec::new();
    let mut callee_names: Vec<String> = Vec::new();
    for edge in &edges {
        let caller_name: String = conn
            .query_row(
                "SELECT symbol_name FROM project_symbols WHERE id = ?1",
                [edge.0],
                |row| row.get(0),
            )
            .unwrap();
        let callee_name: Option<String> = edge.1.and_then(|cid| {
            conn.query_row(
                "SELECT symbol_name FROM project_symbols WHERE id = ?1",
                [cid],
                |row| row.get(0),
            )
            .ok()
        });
        caller_names.push(caller_name.clone());
        callee_names.push(callee_name.unwrap_or_default());
    }

    // Verify main->helper edge exists
    assert!(
        caller_names
            .iter()
            .zip(callee_names.iter())
            .any(|(c, e)| c == "main" && e == "helper"),
        "expected main->helper edge, got callers={:?} callees={:?}",
        caller_names,
        callee_names
    );

    // Verify helper->internal edge exists
    assert!(
        caller_names
            .iter()
            .zip(callee_names.iter())
            .any(|(c, e)| c == "helper" && e == "internal"),
        "expected helper->internal edge, got callers={:?} callees={:?}",
        caller_names,
        callee_names
    );
}

/// 0092 rolled-in: Py/TS production-path negative — json.loads / axios.get
/// must persist as UNRESOLVED even with a same-file Function of that name.
#[test]
fn production_path_json_loads_and_axios_get_unresolved() {
    use std::fs;

    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    fs::create_dir_all(&src).unwrap();

    // Python: free Function loads + json.loads call
    fs::write(
        src.join("app.py"),
        r#"
def loads(x):
    return x

def caller():
    return json.loads(x)
"#,
    )
    .unwrap();

    // TypeScript: free Function get + axios.get call
    fs::write(
        src.join("client.ts"),
        r#"
export function get() { return 1; }
export function run() { return axios.get("/x"); }
"#,
    )
    .unwrap();

    let storage = in_memory_storage();
    let conn = storage.get_connection();

    conn.execute(
        "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        ("src/app.py", "Python", "h1", 50, "2026-05-01T00:00:00Z"),
    )
    .unwrap();
    let py_id = conn.last_insert_rowid();
    for (qn, name) in [("loads", "loads"), ("caller", "caller")] {
        conn.execute(
                "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, is_public, confidence, last_indexed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                (py_id, qn, name, "Function", 1, 1.0, "2026-05-01T00:00:00Z"),
            )
            .unwrap();
    }

    conn.execute(
        "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        (
            "src/client.ts",
            "TypeScript",
            "h2",
            50,
            "2026-05-01T00:00:00Z",
        ),
    )
    .unwrap();
    let ts_id = conn.last_insert_rowid();
    for (qn, name) in [("get", "get"), ("run", "run")] {
        conn.execute(
                "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, is_public, confidence, last_indexed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                (ts_id, qn, name, "Function", 1, 1.0, "2026-05-01T00:00:00Z"),
            )
            .unwrap();
    }

    let builder = CallGraphBuilder::new(&storage, dir.path().to_path_buf());
    let stats = builder.build().expect("build");
    assert!(stats.total_edges >= 2);

    let mut stmt = conn
        .prepare(
            "SELECT unresolved_callee, resolution_status, callee_symbol_id \
                 FROM structural_edges \
                 WHERE unresolved_callee IN ('json.loads', 'axios.get') \
                    OR (resolution_status = 'RESOLVED' AND callee_symbol_id IS NOT NULL)",
        )
        .unwrap();
    let rows: Vec<(Option<String>, String, Option<i64>)> = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<i64>>(2)?,
            ))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();

    let json_edge = rows
        .iter()
        .find(|(u, _, _)| u.as_deref() == Some("json.loads"));
    assert!(
        json_edge.is_some(),
        "expected json.loads edge, got {rows:?}"
    );
    assert_eq!(json_edge.unwrap().1, "UNRESOLVED");
    assert!(json_edge.unwrap().2.is_none());

    let axios_edge = rows
        .iter()
        .find(|(u, _, _)| u.as_deref() == Some("axios.get"));
    assert!(
        axios_edge.is_some(),
        "expected axios.get edge, got {rows:?}"
    );
    assert_eq!(axios_edge.unwrap().1, "UNRESOLVED");
    assert!(axios_edge.unwrap().2.is_none());
}

/// DoD-1: bindings round-trip through replace_file_bindings.
#[test]
fn file_bindings_round_trip_persist() {
    use crate::index::bindings::FileBinding;
    use crate::index::rows::{load_file_bindings_map, replace_file_bindings};

    let storage = in_memory_storage();
    let conn = storage.get_connection();
    conn.execute(
        "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        ("src/util/mod.rs", "Rust", "h", 10, "2026-05-01T00:00:00Z"),
    )
    .unwrap();
    let file_id = conn.last_insert_rowid();

    let bindings = vec![
        FileBinding {
            bound_name: "fs".into(),
            source_path: "fs".into(),
            binding_kind: "mod".into(),
            is_enumerable: true,
            is_local: true,
        },
        FileBinding {
            bound_name: "Map".into(),
            source_path: "std::collections::HashMap".into(),
            binding_kind: "use".into(),
            is_enumerable: true,
            is_local: false,
        },
        FileBinding {
            bound_name: "*".into(),
            source_path: "foo::*".into(),
            binding_kind: "use_wildcard".into(),
            is_enumerable: false,
            is_local: false,
        },
    ];
    replace_file_bindings(conn, file_id, &bindings).unwrap();

    let map = load_file_bindings_map(conn, file_id).unwrap();
    assert!(map.get("fs").is_some_and(|b| b.is_local && b.is_enumerable));
    assert!(map.get("Map").is_some_and(|b| !b.is_local));
    assert!(map.get("*").is_some_and(|b| !b.is_enumerable));

    // Empty replace clears
    replace_file_bindings(conn, file_id, &[]).unwrap();
    let map2 = load_file_bindings_map(conn, file_id).unwrap();
    assert!(map2.is_empty());
}

/// DoD-6: full CallGraphBuilder structural_edges identity on tempfile
/// fixture (two builds over identical DB+files must match).
#[test]
fn full_vs_full_structural_edges_identity() {
    use std::fs;

    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("src");
    fs::create_dir_all(src.join("util")).unwrap();
    fs::write(
        src.join("util/mod.rs"),
        "pub mod fs;\nfn caller() { fs::local_write(); }\n",
    )
    .unwrap();
    fs::write(src.join("util/fs.rs"), "pub fn local_write() {}\n").unwrap();
    fs::write(
        src.join("main.rs"),
        "use std::fs;\nfn main() { fs::write(\"x\", b\"\"); }\n",
    )
    .unwrap();

    let storage = in_memory_storage();
    let conn = storage.get_connection();

    // util/mod.rs
    conn.execute(
        "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        ("src/util/mod.rs", "Rust", "h1", 40, "2026-05-01T00:00:00Z"),
    )
    .unwrap();
    let mod_id = conn.last_insert_rowid();
    conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, is_public, confidence, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            (mod_id, "caller", "caller", "Function", 0, 1.0, "2026-05-01T00:00:00Z"),
        )
        .unwrap();
    crate::index::rows::replace_file_bindings(
        conn,
        mod_id,
        &[crate::index::bindings::FileBinding {
            bound_name: "fs".into(),
            source_path: "fs".into(),
            binding_kind: "mod".into(),
            is_enumerable: true,
            is_local: true,
        }],
    )
    .unwrap();

    // util/fs.rs
    conn.execute(
        "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        ("src/util/fs.rs", "Rust", "h2", 30, "2026-05-01T00:00:00Z"),
    )
    .unwrap();
    let fs_id = conn.last_insert_rowid();
    conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, is_public, confidence, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            (
                fs_id,
                "local_write",
                "local_write",
                "Function",
                1,
                1.0,
                "2026-05-01T00:00:00Z",
            ),
        )
        .unwrap();

    // main.rs with std::fs
    conn.execute(
        "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        ("src/main.rs", "Rust", "h3", 50, "2026-05-01T00:00:00Z"),
    )
    .unwrap();
    let main_id = conn.last_insert_rowid();
    conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, is_public, confidence, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            (main_id, "main", "main", "Function", 0, 1.0, "2026-05-01T00:00:00Z"),
        )
        .unwrap();
    crate::index::rows::replace_file_bindings(
        conn,
        main_id,
        &[crate::index::bindings::FileBinding {
            bound_name: "fs".into(),
            source_path: "std::fs".into(),
            binding_kind: "use".into(),
            is_enumerable: true,
            is_local: false,
        }],
    )
    .unwrap();

    let builder = CallGraphBuilder::new(&storage, dir.path().to_path_buf());
    builder.build().expect("build 1");

    let edges1: Vec<(i64, Option<i64>, Option<String>, String)> = {
        let mut stmt = conn
                .prepare(
                    "SELECT caller_symbol_id, callee_symbol_id, unresolved_callee, resolution_status \
                     FROM structural_edges ORDER BY caller_symbol_id, unresolved_callee, resolution_status",
                )
                .unwrap();
        stmt.query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
    };

    // Clear edges and rebuild (identity of resolve path)
    conn.execute("DELETE FROM structural_edges", []).unwrap();
    builder.build().expect("build 2");

    let edges2: Vec<(i64, Option<i64>, Option<String>, String)> = {
        let mut stmt = conn
                .prepare(
                    "SELECT caller_symbol_id, callee_symbol_id, unresolved_callee, resolution_status \
                     FROM structural_edges ORDER BY caller_symbol_id, unresolved_callee, resolution_status",
                )
                .unwrap();
        stmt.query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
    };

    assert_eq!(edges1, edges2, "repeated full build must be byte-identical");

    // Dual-direction fs check on persisted edges
    let mut stmt = conn
        .prepare(
            "SELECT pf.file_path, se.resolution_status, se.callee_symbol_id, se.unresolved_callee \
                 FROM structural_edges se \
                 JOIN project_files pf ON se.caller_file_id = pf.id \
                 WHERE se.unresolved_callee LIKE 'fs.%' OR se.unresolved_callee LIKE 'fs::%' \
                    OR (se.resolution_status = 'RESOLVED' AND se.unresolved_callee IS NULL)",
        )
        .unwrap();
    let edge_rows: Vec<(String, String, Option<i64>, Option<String>)> = stmt
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();

    let mod_edges: Vec<_> = edge_rows
        .iter()
        .filter(|(p, _, _, _)| p.contains("util/mod"))
        .collect();
    let main_edges: Vec<_> = edge_rows
        .iter()
        .filter(|(p, _, _, u)| {
            p.contains("main.rs") && u.as_deref().is_some_and(|s| s.starts_with("fs."))
        })
        .collect();

    // mod-bound fs::local_write should resolve
    assert!(
        mod_edges
            .iter()
            .any(|(_, st, cid, _)| st == "RESOLVED" && cid.is_some()),
        "mod-bound fs call should resolve, got {mod_edges:?}"
    );
    // std::fs write must stay unresolved
    assert!(
        main_edges
            .iter()
            .any(|(_, st, cid, _)| st == "UNRESOLVED" && cid.is_none()),
        "std::fs call must stay unresolved, got {main_edges:?}"
    );
}

/// DoD-6: live full CallGraphBuilder vs IncrementalSyncEngine structural_edges
/// identity on a hermetic multi-file tempfile (name-keyed edge dump).
#[test]
fn full_vs_incremental_structural_edges_identity() {
    use crate::config::model::Config;
    use crate::index::incremental::IncrementalSyncEngine;
    use crate::index::orchestrator::ProjectIndexer;
    use crate::state::storage_cozo::CozoStorage;
    use crate::watch::batch::{WatchBatch, WatchEvent, WatchEventKind};
    use camino::Utf8PathBuf;
    use std::fs;

    let dir = tempfile::tempdir().expect("tempdir");
    let repo_path = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).expect("utf8 path");
    let src = dir.path().join("src");
    fs::create_dir_all(src.join("util")).unwrap();

    // Multi-file fixture: crate:: paths + local mod binding + external use.
    fs::write(
        src.join("lib.rs"),
        r#"
mod util;

pub fn entry() {
    util::run();
    crate::util::run();
}
"#,
    )
    .unwrap();
    fs::write(
        src.join("util/mod.rs"),
        r#"
pub mod fs;

pub fn run() {
    fs::local_write();
    crate::util::fs::local_write();
}
"#,
    )
    .unwrap();
    fs::write(
        src.join("util/fs.rs"),
        r#"
pub fn local_write() {}
"#,
    )
    .unwrap();
    fs::write(
        src.join("main.rs"),
        r#"
use std::fs;

fn main() {
    fs::write("x", b"");
}
"#,
    )
    .unwrap();

    // Storage with Cozo (required by IncrementalSyncEngine process_batch).
    let conn = Connection::open_in_memory().unwrap();
    let mut conn = conn;
    get_migrations().to_latest(&mut conn).unwrap();
    let mut storage = StorageManager::init_from_conn(conn);
    let cozo = CozoStorage::new(&std::path::PathBuf::from("")).unwrap();
    storage.set_cozo(Some(cozo));

    let indexer = ProjectIndexer::new(storage, repo_path.clone(), Config::default());
    let mut engine = IncrementalSyncEngine::new(indexer, repo_path.clone());

    let batch = WatchBatch::new(vec![
        WatchEvent {
            path: repo_path.join("src/lib.rs"),
            kind: WatchEventKind::Create,
        },
        WatchEvent {
            path: repo_path.join("src/util/mod.rs"),
            kind: WatchEventKind::Create,
        },
        WatchEvent {
            path: repo_path.join("src/util/fs.rs"),
            kind: WatchEventKind::Create,
        },
        WatchEvent {
            path: repo_path.join("src/main.rs"),
            kind: WatchEventKind::Create,
        },
    ]);
    let delta = engine.process_batch(&batch).expect("incremental index");
    assert!(
        delta.files_processed >= 4,
        "expected all fixture files processed, got {}",
        delta.files_processed
    );

    fn dump_edge_keys(conn: &Connection) -> Vec<(String, String, String, String, String)> {
        let mut stmt = conn
                .prepare(
                    "SELECT pf.file_path, ps_caller.symbol_name, \
                            COALESCE(ps_callee.symbol_name, se.unresolved_callee, ''), \
                            se.resolution_status, se.call_kind \
                     FROM structural_edges se \
                     JOIN project_files pf ON se.caller_file_id = pf.id \
                     JOIN project_symbols ps_caller ON se.caller_symbol_id = ps_caller.id \
                     LEFT JOIN project_symbols ps_callee ON se.callee_symbol_id = ps_callee.id \
                     ORDER BY pf.file_path, ps_caller.symbol_name, 3, se.resolution_status, se.call_kind",
                )
                .unwrap();
        let mut keys: Vec<(String, String, String, String, String)> = stmt
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        keys.sort();
        keys
    }

    let conn = engine.indexer.storage().get_connection();
    let incremental_keys = dump_edge_keys(conn);
    assert!(
        !incremental_keys.is_empty(),
        "incremental path must produce structural_edges"
    );

    // Clear edges only — keep files/symbols/bindings for the full builder path.
    conn.execute("DELETE FROM structural_edges", []).unwrap();

    let builder = CallGraphBuilder::new(engine.indexer.storage(), dir.path().to_path_buf());
    builder.build().expect("full CallGraphBuilder");
    let full_keys = dump_edge_keys(conn);

    assert_eq!(
        incremental_keys, full_keys,
        "full vs incremental structural_edges keys must match\nincremental={incremental_keys:?}\nfull={full_keys:?}"
    );

    // Sanity: mod-bound local_write resolves; std::fs write stays unresolved.
    assert!(
        full_keys.iter().any(|(_, caller, callee, status, _)| {
            caller == "run" && callee == "local_write" && status == "RESOLVED"
        }),
        "expected resolved local_write from util::run, got {full_keys:?}"
    );
    assert!(
        full_keys.iter().any(|(_, caller, callee, status, _)| {
            caller == "main" && callee.contains("fs") && status == "UNRESOLVED"
        }),
        "expected unresolved std::fs call from main, got {full_keys:?}"
    );
}

/// 0731: a call through an imported (re-exported) type gives the same edge
/// after a commit of the caller, after `watch` indexes it and after a full index.
#[test]
fn imported_type_call_has_the_same_edge_on_every_index_path() {
    use crate::config::model::Config;
    use crate::index::incremental::IncrementalSyncEngine;
    use crate::index::orchestrator::ProjectIndexer;
    use crate::watch::batch::{WatchBatch, WatchEvent, WatchEventKind};
    use camino::Utf8PathBuf;
    use std::fs;

    fn dump(indexer: &ProjectIndexer) -> Vec<(String, Option<String>, String)> {
        let mut stmt = indexer
            .storage()
            .get_connection()
            .prepare(
                "SELECT caller.qualified_name, callee.qualified_name, se.resolution_status \
                 FROM structural_edges se \
                 JOIN project_symbols caller ON se.caller_symbol_id = caller.id \
                 LEFT JOIN project_symbols callee ON se.callee_symbol_id = callee.id \
                 ORDER BY 1, 2, 3",
            )
            .unwrap();
        stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    }

    let repo = tempfile::tempdir().expect("repo");
    let state = tempfile::tempdir().expect("state");
    let root = Utf8PathBuf::from_path_buf(repo.path().to_path_buf()).expect("utf8 path");
    fs::create_dir_all(repo.path().join("src/shapes")).unwrap();
    for (path, content) in [
        ("src/lib.rs", "mod caller;\nmod shapes;\n"),
        (
            "src/shapes/mod.rs",
            "mod widget;\npub use widget::Widget;\n",
        ),
        (
            "src/shapes/widget.rs",
            "pub struct Widget;\nimpl Widget {\n    pub fn build() {}\n}\n",
        ),
        (
            "src/caller.rs",
            "use crate::shapes::Widget;\npub fn make() {\n    Widget::build();\n}\n",
        ),
    ] {
        fs::write(repo.path().join(path), content).unwrap();
    }
    let storage = StorageManager::init(&state.path().join("ledger.db")).expect("storage");
    let mut indexer = ProjectIndexer::new(storage, root.clone(), Config::default());
    indexer.full_index().expect("full index");
    indexer.build_call_graph().expect("build");

    fs::write(
        repo.path().join("src/caller.rs"),
        "use crate::shapes::Widget;\npub fn make() {\n    let _edited = 1;\n    Widget::build();\n}\n",
    )
    .unwrap();
    indexer.incremental_index().expect("incremental index");
    indexer.build_call_graph().expect("build after the commit");
    let after_commit = dump(&indexer);
    assert!(
        after_commit.contains(&(
            "make".to_string(),
            Some("Widget.build".to_string()),
            "RESOLVED".to_string()
        )),
        "{after_commit:?}"
    );

    indexer.full_index().expect("second full index");
    indexer.build_call_graph().expect("second build");
    assert_eq!(dump(&indexer), after_commit);

    let mut engine = IncrementalSyncEngine::new(indexer, root.clone());
    engine
        .process_batch(&WatchBatch::new(vec![WatchEvent {
            path: root.join("src/caller.rs"),
            kind: WatchEventKind::Modify,
        }]))
        .expect("watch");
    assert_eq!(dump(&engine.indexer), after_commit);
}

/// 0739: a Rust method call is bound by how it is written, the same on the full
/// build and after `watch` indexed the caller.
#[test]
fn rust_method_calls_bind_alike_on_every_index_path() {
    use crate::config::model::Config;
    use crate::index::incremental::IncrementalSyncEngine;
    use crate::index::orchestrator::ProjectIndexer;
    use crate::watch::batch::{WatchBatch, WatchEvent, WatchEventKind};
    use camino::Utf8PathBuf;
    use std::fs;

    fn dump(indexer: &ProjectIndexer) -> Vec<(String, String, String)> {
        let mut stmt = indexer
            .storage()
            .get_connection()
            .prepare(
                "SELECT caller.qualified_name, \
                        COALESCE(callee.qualified_name, se.unresolved_callee, ''), \
                        se.resolution_status \
                 FROM structural_edges se \
                 JOIN project_symbols caller ON se.caller_symbol_id = caller.id \
                 LEFT JOIN project_symbols callee ON se.callee_symbol_id = callee.id \
                 WHERE se.call_kind = 'METHOD_CALL' \
                 ORDER BY 1, 2, 3",
            )
            .unwrap();
        stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    }

    // `Zed.visit` comes last and takes the calls of `Queue.visit` as their
    // caller, which is looked up by its bare name. `self` must still be `Queue`.
    let caller = r#"pub struct Queue;
impl Queue {
    pub fn len(&self) -> usize {
        0
    }
    pub fn visit(&self) {
        let _ = self.len();
    }
    pub fn closed(&self) {
        let f = || self.len();
    }
    pub fn outer(&self) {
        fn nested(q: &Queue) {
            q.len();
        }
    }
}
pub trait Drain {
    fn step(&self) {}
    fn drain_all(&self) {
        self.step();
    }
}
pub struct Pipe;
impl Drain for Pipe {
    fn step(&self) {}
    fn flush_all(&self) {
        self.step();
    }
}
pub struct Zed;
impl Zed {
    pub fn len(&self) -> usize {
        1
    }
    pub fn visit(&self) {}
}
pub fn outside(value: Option<u8>, page: Page) {
    value.expect("set");
    page.tidy();
    page.render();
    page.state_subdir();
}
"#;
    let repo = tempfile::tempdir().expect("repo");
    let state = tempfile::tempdir().expect("state");
    let root = Utf8PathBuf::from_path_buf(repo.path().to_path_buf()).expect("utf8 path");
    fs::create_dir_all(repo.path().join("src")).unwrap();
    for (path, content) in [
        ("src/lib.rs", "mod caller;\nmod helpers;\n"),
        ("src/caller.rs", caller),
        (
            "src/helpers.rs",
            "pub fn tidy() {}\npub struct Child;\nimpl Child {\n    pub fn expect(&self, _why: &str) {}\n    pub fn state_subdir(&self) {}\n}\n",
        ),
        (
            "src/view.py",
            "class View:\n    def render(self):\n        pass\n",
        ),
    ] {
        fs::write(repo.path().join(path), content).unwrap();
    }
    let storage = StorageManager::init(&state.path().join("ledger.db")).expect("storage");
    let mut indexer = ProjectIndexer::new(storage, root.clone(), Config::default());
    indexer.full_index().expect("full index");
    indexer.build_call_graph().expect("build");
    let full = dump(&indexer);

    for (caller, callee, status) in [
        ("Queue.closed", "Queue.len", "RESOLVED"),
        ("nested", "len", "AMBIGUOUS"),
        ("Drain.drain_all", "Drain.step", "RESOLVED"),
        ("Pipe.flush_all", "Pipe.step", "RESOLVED"),
        ("outside", "expect", "AMBIGUOUS"),
        ("outside", "tidy", "UNRESOLVED"),
        ("outside", "render", "UNRESOLVED"),
        ("outside", "Child.state_subdir", "RESOLVED"),
    ] {
        let edge = (caller.to_string(), callee.to_string(), status.to_string());
        assert!(full.contains(&edge), "missing {edge:?} in {full:?}");
    }

    assert!(
        full.iter().any(|(caller, callee, status)| {
            caller.ends_with(".visit") && callee == "Queue.len" && status == "RESOLVED"
        }),
        "{full:?}"
    );

    let mut engine = IncrementalSyncEngine::new(indexer, root.clone());
    engine
        .process_batch(&WatchBatch::new(vec![WatchEvent {
            path: root.join("src/caller.rs"),
            kind: WatchEventKind::Modify,
        }]))
        .expect("watch");
    assert_eq!(dump(&engine.indexer), full);
}

/// 0753: no link that the language does not allow, the same on the full build
/// and after `watch` indexed the callers.
#[test]
fn impossible_links_are_left_out_on_every_index_path() {
    use crate::config::model::Config;
    use crate::index::incremental::IncrementalSyncEngine;
    use crate::index::orchestrator::ProjectIndexer;
    use crate::watch::batch::{WatchBatch, WatchEvent, WatchEventKind};
    use camino::Utf8PathBuf;
    use std::fs;

    fn dump(indexer: &ProjectIndexer) -> Vec<(String, String, String)> {
        let mut stmt = indexer
            .storage()
            .get_connection()
            .prepare(
                "SELECT caller.qualified_name, \
                        COALESCE(callee.qualified_name, se.unresolved_callee, ''), \
                        se.resolution_status \
                 FROM structural_edges se \
                 JOIN project_symbols caller ON se.caller_symbol_id = caller.id \
                 LEFT JOIN project_symbols callee ON se.callee_symbol_id = callee.id \
                 ORDER BY 1, 2, 3",
            )
            .unwrap();
        stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    }

    let callers = [
        (
            "src/caller.rs",
            r#"use crate::support::*;
use crate::support::imported;
pub fn product(agent: Agent) {
    agent.route();
    handler();
    mutate();
    imported();
    local();
    only();
    paint();
    spawn_native();
    TempEnv::set();
    Lang::handler();
}
fn local() {}
"#,
        ),
        (
            "tests/suite.rs",
            "mod helpers;\nuse helpers::{Router, mutate};\nfn suite(router: Router) {\n    router.route();\n    mutate();\n}\n",
        ),
        ("native/io.c", "void shut(void) {\n    exit(1);\n}\n"),
        ("tools/run.py", "def run():\n    paint()\n"),
    ];
    let others = [
        (
            "src/lib.rs",
            "mod caller;\nmod support;\n#[cfg(test)]\n#[path = \"../tests/common/guard.rs\"]\nmod guard;\n",
        ),
        (
            "src/support.rs",
            "pub fn imported() {}\npub fn only() {}\npub struct Lang;\nimpl Lang {\n    pub fn handler() {}\n}\npub struct Log;\nimpl Log {\n    pub fn exit(&self) {}\n}\n",
        ),
        (
            "tests/common/guard.rs",
            "pub struct TempEnv;\nimpl TempEnv {\n    pub fn set() {}\n}\n",
        ),
        (
            "tests/helpers.rs",
            "pub struct Router;\nimpl Router {\n    pub fn route(&self) {}\n}\npub fn mutate() {}\npub fn only() {}\n",
        ),
        ("web/view.js", "function paint() {}\n"),
        (
            "native/spawn.c",
            "int spawn_native(void) {\n    return 0;\n}\n",
        ),
    ];
    let repo = tempfile::tempdir().expect("repo");
    let state = tempfile::tempdir().expect("state");
    let root = Utf8PathBuf::from_path_buf(repo.path().to_path_buf()).expect("utf8 path");
    for (path, content) in callers.iter().chain(others.iter()) {
        let file = repo.path().join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
    }
    let storage = StorageManager::init(&state.path().join("ledger.db")).expect("storage");
    let mut indexer = ProjectIndexer::new(storage, root.clone(), Config::default());
    indexer.full_index().expect("full index");
    indexer.build_call_graph().expect("build");
    let full = dump(&indexer);

    for (caller, callee, status) in [
        ("product", "route", "UNRESOLVED"),
        ("product", "handler", "UNRESOLVED"),
        ("product", "mutate", "UNRESOLVED"),
        ("product", "imported", "RESOLVED"),
        ("product", "local", "RESOLVED"),
        ("product", "only", "RESOLVED"),
        ("product", "paint", "UNRESOLVED"),
        ("product", "spawn_native", "AMBIGUOUS"),
        ("product", "TempEnv.set", "RESOLVED"),
        ("product", "Lang.handler", "RESOLVED"),
        ("suite", "Router.route", "RESOLVED"),
        ("suite", "mutate", "RESOLVED"),
        ("shut", "exit", "AMBIGUOUS"),
        ("run", "paint", "UNRESOLVED"),
    ] {
        let edge = (caller.to_string(), callee.to_string(), status.to_string());
        assert!(full.contains(&edge), "missing {edge:?} in {full:?}");
    }

    let mut engine = IncrementalSyncEngine::new(indexer, root.clone());
    let events = callers
        .iter()
        .map(|(path, _)| WatchEvent {
            path: root.join(path),
            kind: WatchEventKind::Modify,
        })
        .collect();
    engine
        .process_batch(&WatchBatch::new(events))
        .expect("watch");
    assert_eq!(dump(&engine.indexer), full);
}

/// 0740: `Self::name` and calls with type arguments are bound, the same on the
/// full build and after `watch` indexed the caller.
#[test]
fn self_path_and_type_argument_calls_bind_alike_on_every_index_path() {
    use crate::config::model::Config;
    use crate::index::incremental::IncrementalSyncEngine;
    use crate::index::orchestrator::ProjectIndexer;
    use crate::watch::batch::{WatchBatch, WatchEvent, WatchEventKind};
    use camino::Utf8PathBuf;
    use std::fs;

    fn dump(indexer: &ProjectIndexer) -> Vec<(String, String, String, String)> {
        let mut stmt = indexer
            .storage()
            .get_connection()
            .prepare(
                "SELECT caller.qualified_name, \
                        COALESCE(callee.qualified_name, callee.symbol_name, se.unresolved_callee, ''), \
                        se.resolution_status, se.call_kind \
                 FROM structural_edges se \
                 JOIN project_symbols caller ON se.caller_symbol_id = caller.id \
                 LEFT JOIN project_symbols callee ON se.callee_symbol_id = callee.id \
                 ORDER BY 1, 2, 3, 4",
            )
            .unwrap();
        stmt.query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
    }

    let caller = r#"use crate::helpers;
pub struct Gauge;
impl Gauge {
    fn unit() {}
    fn scale<T>() {}
    fn size<T>(&self) {}
    pub fn run(&self) {
        Self::unit();
        Self::scale::<u8>();
        self.size::<u8>();
        Self::Missing(1);
        fn inner() {
            Self::unit();
        }
    }
}
pub struct Dial;
impl Dial {
    fn unit() {}
    pub fn spin() {
        Self::unit();
    }
}
pub struct Holder<T>(T);
impl<T> Holder<T> {
    fn make() {}
    pub fn build() {
        Self::make();
    }
}
pub trait Named {
    fn label() {}
    fn show() {
        Self::label();
    }
}
fn free<T>() {}
pub fn outside(row: Unknown) {
    free::<u8>();
    helpers::tidy::<u8>();
    Holder::<u8>::make();
    row.expect::<u8>();
    row.fetch::<u8>();
}
"#;
    let repo = tempfile::tempdir().expect("repo");
    let state = tempfile::tempdir().expect("state");
    let root = Utf8PathBuf::from_path_buf(repo.path().to_path_buf()).expect("utf8 path");
    fs::create_dir_all(repo.path().join("src")).unwrap();
    for (path, content) in [
        ("src/lib.rs", "mod caller;\nmod helpers;\n"),
        ("src/caller.rs", caller),
        (
            "src/helpers.rs",
            "pub fn tidy<T>() {}\npub struct Row;\nimpl Row {\n    pub fn expect<T>(&self) {}\n    pub fn fetch<T>(&self) {}\n}\n",
        ),
    ] {
        fs::write(repo.path().join(path), content).unwrap();
    }
    let storage = StorageManager::init(&state.path().join("ledger.db")).expect("storage");
    let mut indexer = ProjectIndexer::new(storage, root.clone(), Config::default());
    indexer.full_index().expect("full index");
    indexer.build_call_graph().expect("build");
    let full = dump(&indexer);

    for (caller, callee, status, kind) in [
        ("Gauge.run", "Gauge.unit", "RESOLVED", "DIRECT"),
        ("Gauge.run", "Gauge.scale", "RESOLVED", "DIRECT"),
        ("Gauge.run", "Gauge.size", "RESOLVED", "METHOD_CALL"),
        ("Gauge.run", "Self.Missing", "UNRESOLVED", "DIRECT"),
        ("inner", "Self.unit", "UNRESOLVED", "DIRECT"),
        ("Dial.spin", "Dial.unit", "RESOLVED", "DIRECT"),
        ("Holder.build", "Holder.make", "RESOLVED", "DIRECT"),
        ("Named.show", "Named.label", "RESOLVED", "DIRECT"),
        ("outside", "free", "RESOLVED", "DIRECT"),
        ("outside", "tidy", "RESOLVED", "DIRECT"),
        ("outside", "Holder.make", "RESOLVED", "DIRECT"),
        ("outside", "expect", "AMBIGUOUS", "METHOD_CALL"),
        ("outside", "Row.fetch", "RESOLVED", "METHOD_CALL"),
    ] {
        let edge = (
            caller.to_string(),
            callee.to_string(),
            status.to_string(),
            kind.to_string(),
        );
        assert!(full.contains(&edge), "missing {edge:?} in {full:?}");
    }

    let mut engine = IncrementalSyncEngine::new(indexer, root.clone());
    engine
        .process_batch(&WatchBatch::new(vec![WatchEvent {
            path: root.join("src/caller.rs"),
            kind: WatchEventKind::Modify,
        }]))
        .expect("watch");
    assert_eq!(dump(&engine.indexer), full);
}

/// 0189 B2: native wipe must keep SCIP evidence rows.
#[test]
fn build_wipes_native_edges_and_keeps_scip() {
    let storage = in_memory_storage();
    let conn = storage.get_connection();
    conn.execute(
        "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        ("src/lib.rs", "Rust", "h", 20, "2026-05-01T00:00:00Z"),
    )
    .unwrap();
    let file_id = conn.last_insert_rowid();
    conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, is_public, confidence, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            (file_id, "caller", "caller", "Function", 1, 1.0, "2026-05-01T00:00:00Z"),
        )
        .unwrap();
    let caller_id = conn.last_insert_rowid();
    conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, is_public, confidence, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            (file_id, "helper", "helper", "Function", 1, 1.0, "2026-05-01T00:00:00Z"),
        )
        .unwrap();
    let helper_id = conn.last_insert_rowid();

    conn.execute(
        "INSERT INTO structural_edges \
             (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id, \
              call_kind, resolution_status, confidence, evidence) \
             VALUES (?1, ?2, ?3, ?4, 'DIRECT', 'RESOLVED', 1.0, 'native-test')",
        (caller_id, file_id, helper_id, file_id),
    )
    .unwrap();
    conn.execute(
        "INSERT INTO structural_edges \
             (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id, \
              call_kind, resolution_status, confidence, evidence) \
             VALUES (?1, ?2, ?3, ?4, 'DIRECT', 'RESOLVED', 1.0, 'scip:ref')",
        (caller_id, file_id, helper_id, file_id),
    )
    .unwrap();

    let builder = CallGraphBuilder::new(&storage, PathBuf::from("/tmp/nonexistent_0189_scip"));
    builder.build().expect("build");

    let scip: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM structural_edges WHERE evidence LIKE 'scip:%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let native_fixture: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM structural_edges WHERE evidence = 'native-test'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(scip, 1, "SCIP evidence row must survive native rebuild");
    assert_eq!(
        native_fixture, 0,
        "native-only rows must be wiped inside the rebuild transaction"
    );
}

/// 0189 R1: empty `project_symbols` skips without DELETE (leftover natives stay).
#[test]
fn build_empty_symbols_skips_without_wiping_natives() {
    let storage = in_memory_storage();
    let conn = storage.get_connection();
    conn.execute(
        "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        ("src/lib.rs", "Rust", "h", 20, "2026-05-01T00:00:00Z"),
    )
    .unwrap();
    let file_id = conn.last_insert_rowid();
    conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, is_public, confidence, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            (file_id, "caller", "caller", "Function", 1, 1.0, "2026-05-01T00:00:00Z"),
        )
        .unwrap();
    let caller_id = conn.last_insert_rowid();
    conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, is_public, confidence, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            (file_id, "helper", "helper", "Function", 1, 1.0, "2026-05-01T00:00:00Z"),
        )
        .unwrap();
    let helper_id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO structural_edges \
             (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id, \
              call_kind, resolution_status, confidence, evidence) \
             VALUES (?1, ?2, ?3, ?4, 'DIRECT', 'RESOLVED', 1.0, 'native-test')",
        (caller_id, file_id, helper_id, file_id),
    )
    .unwrap();
    conn.execute(
        "INSERT INTO structural_edges \
             (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id, \
              call_kind, resolution_status, confidence, evidence) \
             VALUES (?1, ?2, ?3, ?4, 'DIRECT', 'RESOLVED', 1.0, 'scip:ref')",
        (caller_id, file_id, helper_id, file_id),
    )
    .unwrap();
    // FK requires symbols to insert edges; drop them so build() sees an empty table.
    conn.execute_batch("PRAGMA foreign_keys = OFF; DELETE FROM project_symbols;")
        .unwrap();

    let symbol_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM project_symbols", [], |r| r.get(0))
        .unwrap();
    assert_eq!(symbol_count, 0, "fixture must have no project_symbols");

    let builder = CallGraphBuilder::new(&storage, PathBuf::from("/tmp/nonexistent_0189_skip"));
    let stats = builder.build().expect("build");
    assert_eq!(stats.total_edges, 0);
    assert_eq!(stats.files_processed, 0);
    assert_eq!(stats.files_skipped, 0);

    let scip: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM structural_edges WHERE evidence LIKE 'scip:%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let native_fixture: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM structural_edges WHERE evidence = 'native-test'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(scip, 1, "SCIP evidence row must survive empty-symbol skip");
    assert_eq!(
        native_fixture, 1,
        "native rows must remain when build() skips for empty symbols"
    );
}

fn count_edges_by_evidence_pred(storage: &StorageManager, sql: &str) -> i64 {
    storage
        .get_connection()
        .query_row(sql, [], |r| r.get(0))
        .unwrap()
}

fn seed_caller_helper_source(storage: &StorageManager) -> tempfile::TempDir {
    use std::fs;

    let dir = tempfile::tempdir().expect("temp dir");
    let src_dir = dir.path().join("src");
    fs::create_dir_all(&src_dir).expect("src dir");
    fs::write(
        src_dir.join("lib.rs"),
        "fn helper() {}\nfn caller() { helper(); }\n",
    )
    .expect("write lib.rs");

    let conn = storage.get_connection();
    conn.execute(
        "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        ("src/lib.rs", "Rust", "h", 40, "2026-05-01T00:00:00Z"),
    )
    .unwrap();
    let file_id = conn.last_insert_rowid();
    conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, is_public, confidence, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            (file_id, "caller", "caller", "Function", 1, 1.0, "2026-05-01T00:00:00Z"),
        )
        .unwrap();
    let caller_id = conn.last_insert_rowid();
    conn.execute(
            "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, is_public, confidence, last_indexed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            (file_id, "helper", "helper", "Function", 1, 1.0, "2026-05-01T00:00:00Z"),
        )
        .unwrap();
    let helper_id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO structural_edges \
             (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id, \
              call_kind, resolution_status, confidence, evidence) \
             VALUES (?1, ?2, ?3, ?4, 'DIRECT', 'RESOLVED', 1.0, 'scip:ref')",
        (caller_id, file_id, helper_id, file_id),
    )
    .unwrap();
    dir
}

/// 0189 R1: two successful rebuilds must not stack native rows.
#[test]
fn build_twice_keeps_native_edge_count_stable() {
    let storage = in_memory_storage();
    let dir = seed_caller_helper_source(&storage);
    let builder = CallGraphBuilder::new(&storage, dir.path().to_path_buf());
    builder.build().expect("first build");
    let n = count_edges_by_evidence_pred(
        &storage,
        "SELECT COUNT(*) FROM structural_edges WHERE evidence NOT LIKE 'scip:%'",
    );
    assert!(n > 0, "fixture must produce native edges, got {n}");
    builder.build().expect("second build");
    let n2 = count_edges_by_evidence_pred(
        &storage,
        "SELECT COUNT(*) FROM structural_edges WHERE evidence NOT LIKE 'scip:%'",
    );
    assert_eq!(n2, n, "second build must replace natives, not stack them");
    let scip = count_edges_by_evidence_pred(
        &storage,
        "SELECT COUNT(*) FROM structural_edges WHERE evidence LIKE 'scip:%'",
    );
    assert_eq!(scip, 1, "SCIP row must survive both rebuilds");
}

/// 0189 R1: INSERT abort after wipe-in-tx must restore pre-build natives.
#[test]
fn build_wipe_rolls_back_when_insert_aborts() {
    let storage = in_memory_storage();
    let dir = seed_caller_helper_source(&storage);
    let builder = CallGraphBuilder::new(&storage, dir.path().to_path_buf());
    builder.build().expect("first build");
    let n = count_edges_by_evidence_pred(
        &storage,
        "SELECT COUNT(*) FROM structural_edges WHERE evidence NOT LIKE 'scip:%'",
    );
    assert!(n > 0, "fixture must produce native edges, got {n}");
    let scip_before = count_edges_by_evidence_pred(
        &storage,
        "SELECT COUNT(*) FROM structural_edges WHERE evidence LIKE 'scip:%'",
    );

    storage
        .get_connection()
        .execute(
            "CREATE TRIGGER fail_native_insert BEFORE INSERT ON structural_edges
                 BEGIN
                   SELECT RAISE(ABORT, 'injected rebuild failure');
                 END;",
            [],
        )
        .unwrap();
    let err = builder.build();
    assert!(
        err.is_err(),
        "injected insert abort must fail build: {err:?}"
    );

    let n_after = count_edges_by_evidence_pred(
        &storage,
        "SELECT COUNT(*) FROM structural_edges WHERE evidence NOT LIKE 'scip:%'",
    );
    assert_eq!(n_after, n, "failed build must roll back the native wipe");
    let scip_after = count_edges_by_evidence_pred(
        &storage,
        "SELECT COUNT(*) FROM structural_edges WHERE evidence LIKE 'scip:%'",
    );
    assert_eq!(
        scip_after, scip_before,
        "SCIP row must survive aborted rebuild"
    );
}

/// `(caller, callee)` of the calls of one file, `-` for no callee.
fn dump(indexer: &crate::index::orchestrator::ProjectIndexer, file: &str) -> Vec<(String, String)> {
    let mut stmt = indexer
        .storage()
        .get_connection()
        .prepare(
            "SELECT caller.qualified_name, COALESCE(callee.qualified_name, '-') \
             FROM structural_edges se \
             JOIN project_symbols caller ON se.caller_symbol_id = caller.id \
             JOIN project_files pf ON se.caller_file_id = pf.id \
             LEFT JOIN project_symbols callee ON se.callee_symbol_id = callee.id \
             WHERE pf.file_path = ?1 ORDER BY 1, 2",
        )
        .unwrap();
    stmt.query_map([file], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

/// 0796: each call goes to the helper around it, else to the function outside,
/// the same on the full build and after `watch` indexed the file.
#[test]
fn a_call_goes_to_the_helper_of_its_own_function() {
    use crate::config::model::Config;
    use crate::index::incremental::IncrementalSyncEngine;
    use crate::index::orchestrator::ProjectIndexer;
    use crate::watch::batch::{WatchBatch, WatchEvent, WatchEventKind};
    use camino::Utf8PathBuf;
    use std::fs;

    // File, the function outside, and the rest.
    let sources = [
        (
            "src/lib.rs",
            "fn help() {}\n",
            "fn one() {\n    fn help() {}\n    help();\n}\n\
             fn two() {\n    fn help() {}\n    help();\n}\n\
             fn three() {\n    help();\n}\n\
             fn four(help: fn()) {\n    help();\n}\n",
        ),
        (
            "src/app.ts",
            "function help() {}\n",
            "function one() {\n  function help() {}\n  help();\n}\n\
             const two = () => {\n  const help = () => {};\n  help();\n};\n\
             function three() {\n  help();\n}\n\
             function four(help: () => void) {\n  help();\n}\n",
        ),
        (
            "src/app.py",
            "def help():\n    pass\n",
            "def one():\n    def help():\n        pass\n    help()\n\
             def two():\n    def help():\n        pass\n    help()\n\
             def three():\n    help()\n\
             def four(help):\n    help()\n",
        ),
    ];
    for with_outside in [true, false] {
        let repo = tempfile::tempdir().expect("repo");
        let state = tempfile::tempdir().expect("state");
        let root = Utf8PathBuf::from_path_buf(repo.path().to_path_buf()).expect("utf8 path");
        fs::create_dir_all(repo.path().join("src")).unwrap();
        for (path, outside, rest) in sources {
            let outside = if with_outside { outside } else { "" };
            fs::write(repo.path().join(path), format!("{outside}{rest}")).unwrap();
        }
        let storage = StorageManager::init(&state.path().join("ledger.db")).expect("storage");
        let mut indexer = ProjectIndexer::new(storage, root.clone(), Config::default());
        indexer.full_index().expect("full index");
        indexer.build_call_graph().expect("build");

        let third = if with_outside { "help" } else { "-" };
        let expected: Vec<(String, String)> = [
            ("four", "-"),
            ("one", "one::help"),
            ("three", third),
            ("two", "two::help"),
        ]
        .map(|(caller, callee)| (caller.to_string(), callee.to_string()))
        .to_vec();
        for (path, ..) in sources {
            assert_eq!(dump(&indexer, path), expected, "{path} {with_outside}");
        }

        let mut engine = IncrementalSyncEngine::new(indexer, root.clone());
        for (path, ..) in sources {
            engine
                .process_batch(&WatchBatch::new(vec![WatchEvent {
                    path: root.join(path),
                    kind: WatchEventKind::Modify,
                }]))
                .expect("watch");
            assert_eq!(dump(&engine.indexer, path), expected, "watch {path}");
        }
    }
}

/// 0796: a call in a function without the helper reaches neither a method nor a
/// helper of the tests, and follows its import.
#[test]
fn a_call_without_a_helper_reaches_no_method_and_no_test() {
    use crate::config::model::Config;
    use crate::index::orchestrator::ProjectIndexer;
    use camino::Utf8PathBuf;
    use std::fs;

    const RUST: &str = "fn one() {\n    fn help() {}\n    help();\n}\n\
        fn two() {\n    help();\n}\n\
        #[cfg(test)]\nmod tests {\n    fn help() {}\n    #[test]\n    fn t() { help(); }\n}\n";
    let imported = format!("use crate::other::help;\n{RUST}");
    let glob = format!("use crate::other::*;\n{RUST}");
    let files = [
        (
            "src/lib.rs",
            "mod other;\nmod plain;\nmod imported;\nmod glob;\n",
        ),
        ("src/other.rs", "pub fn help() {}\n"),
        ("src/plain.rs", RUST),
        ("src/imported.rs", imported.as_str()),
        ("src/glob.rs", glob.as_str()),
        (
            "src/app.ts",
            "class A {\n  help() {}\n}\n\
             function one() {\n  function help() {}\n  help();\n}\n\
             function two() {\n  function help() {}\n  help();\n}\n\
             function three() {\n  help();\n}\n",
        ),
        (
            "src/app.py",
            "class A:\n    def help(self):\n        pass\n\
             def one():\n    def help():\n        pass\n    help()\n\
             def two():\n    def help():\n        pass\n    help()\n\
             def three():\n    help()\n",
        ),
    ];
    let repo = tempfile::tempdir().expect("repo");
    let state = tempfile::tempdir().expect("state");
    let root = Utf8PathBuf::from_path_buf(repo.path().to_path_buf()).expect("utf8 path");
    fs::create_dir_all(repo.path().join("src")).unwrap();
    for (path, content) in files {
        fs::write(repo.path().join(path), content).unwrap();
    }
    let storage = StorageManager::init(&state.path().join("ledger.db")).expect("storage");
    let mut indexer = ProjectIndexer::new(storage, root, Config::default());
    indexer.full_index().expect("full index");
    indexer.build_call_graph().expect("build");

    let nested = [("one", "one::help"), ("three", "-"), ("two", "two::help")];
    let rust = |second| [("one", "one::help"), ("t", "tests::help"), ("two", second)];
    for (path, expected) in [
        ("src/plain.rs", rust("-")),
        ("src/imported.rs", rust("help")),
        ("src/glob.rs", rust("help")),
        ("src/app.ts", nested),
        ("src/app.py", nested),
    ] {
        let expected = expected.map(|(caller, callee)| (caller.to_string(), callee.to_string()));
        assert_eq!(dump(&indexer, path), expected, "{path}");
    }
}

/// 0880: `watch` and a full build give a call of twins the same rows, one for
/// each, also outside any function.
#[test]
fn go_twins_have_the_same_rows_after_watch_and_a_full_build() {
    use crate::config::model::Config;
    use crate::index::incremental::IncrementalSyncEngine;
    use crate::index::orchestrator::ProjectIndexer;
    use crate::state::storage_cozo::CozoStorage;
    use crate::watch::batch::{WatchBatch, WatchEvent, WatchEventKind};
    use camino::Utf8PathBuf;
    use std::fs;

    let dir = tempfile::tempdir().expect("tempdir");
    let repo_path = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).expect("utf8 path");
    fs::create_dir_all(dir.path().join("plat")).unwrap();
    fs::write(dir.path().join("go.mod"), "module ex.com/m\n\ngo 1.22\n").unwrap();
    let files = [
        ("plat/open_windows.go", "package plat\n\nfunc Open() {}\n"),
        ("plat/open_unix.go", "package plat\n\nfunc Open() {}\n"),
        (
            "main.go",
            "package main\n\nimport \"ex.com/m/plat\"\n\nvar x = plat.Open()\n\n\
             func main() { plat.Open() }\n",
        ),
    ];
    for (path, text) in files {
        fs::write(dir.path().join(path), text).unwrap();
    }

    let mut conn = Connection::open_in_memory().unwrap();
    get_migrations().to_latest(&mut conn).unwrap();
    let mut storage = StorageManager::init_from_conn(conn);
    let cozo = CozoStorage::new(&std::path::PathBuf::from("")).unwrap();
    storage.set_cozo(Some(cozo));
    let indexer = ProjectIndexer::new(storage, repo_path.clone(), Config::default());
    let mut engine = IncrementalSyncEngine::new(indexer, repo_path.clone());
    let batch = WatchBatch::new(
        files
            .iter()
            .map(|(path, _)| WatchEvent {
                path: repo_path.join(path),
                kind: WatchEventKind::Create,
            })
            .collect(),
    );
    engine.process_batch(&batch).expect("incremental index");

    fn dump(conn: &Connection) -> Vec<String> {
        let mut stmt = conn
            .prepare(
                "SELECT f.file_path || ' ' || e.resolution_status \
                 FROM structural_edges e \
                 JOIN project_files f ON f.id = e.callee_file_id \
                 UNION ALL \
                 SELECT 'use ' || f.file_path FROM file_uses u \
                 JOIN project_symbols s ON s.id = u.callee_symbol_id \
                 JOIN project_files f ON f.id = s.file_id \
                 ORDER BY 1",
            )
            .unwrap();
        stmt.query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }
    let expected = [
        "plat/open_unix.go RESOLVED",
        "plat/open_windows.go RESOLVED",
        "use plat/open_unix.go",
        "use plat/open_windows.go",
    ];
    let conn = engine.indexer.storage().get_connection();
    assert_eq!(dump(conn), expected, "watch");

    conn.execute_batch("DELETE FROM structural_edges; DELETE FROM file_uses")
        .unwrap();
    let builder = CallGraphBuilder::new(engine.indexer.storage(), dir.path().to_path_buf());
    builder.build().expect("full CallGraphBuilder");
    assert_eq!(dump(conn), expected, "full");
}
