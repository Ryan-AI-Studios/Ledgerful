//! 0738: the exported documents.

use super::*;
use crate::state::migrations::get_migrations;

/// Two files hold a function named `helper`. `run` in `src/a/x.rs` calls the one
/// in `src/b/y.rs` twice, and the one of its own file once.
const SAME_NAME: &str = "
    INSERT INTO project_files (id, file_path, parse_status, last_indexed_at) VALUES
        (1, 'src/a/x.rs', 'OK', 't'), (2, 'src/b/y.rs', 'OK', 't');
    INSERT INTO project_symbols
        (id, file_id, qualified_name, symbol_name, symbol_kind, line_start, is_public,
         last_indexed_at) VALUES
        (1, 1, 'run', 'run', 'Function', 1, 1, 't'),
        (2, 1, 'helper', 'helper', 'Function', 5, 0, 't'),
        (3, 2, 'helper', 'helper', 'Function', 1, 1, 't');
    INSERT INTO structural_edges
        (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id) VALUES
        (1, 1, 3, 2), (1, 1, 3, 2), (1, 1, 2, 1);
    INSERT INTO structural_edges (caller_symbol_id, caller_file_id, unresolved_callee)
        VALUES (3, 2, 'run');
";

fn index(sql: &[&str]) -> Connection {
    let mut conn = Connection::open_in_memory().expect("open");
    get_migrations().to_latest(&mut conn).expect("migrate");
    for batch in sql {
        conn.execute_batch(batch).expect("fixture");
    }
    conn
}

/// An index with a finished call graph, by the current rules.
fn complete(sql: &[&str]) -> Connection {
    let conn = index(sql);
    crate::index::call_graph::set_built(&conn).expect("built");
    conn
}

/// The documents of `conn`, by name.
fn documents(conn: &Connection) -> BTreeMap<String, String> {
    let directory = tempfile::tempdir().expect("tempdir");
    let output = Utf8Path::from_path(directory.path()).expect("utf8");
    let names = select(None).expect("all");
    export(conn, output, &names)
        .expect("export")
        .into_iter()
        .map(|path| {
            (
                path.file_stem().expect("name").to_string(),
                std::fs::read_to_string(&path).expect("read"),
            )
        })
        .collect()
}

#[test]
fn a_dependency_goes_from_the_calling_file_to_the_called_file() {
    let docs = documents(&complete(&[SAME_NAME]));
    assert_eq!(docs.len(), 5);

    let graph = &docs["dependency_graph"];
    assert!(graph.contains("| src/a/x.rs | src/b/y.rs | 2 |"), "{graph}");
    assert!(!graph.contains("| src/b/y.rs | src/a/x.rs |"), "{graph}");
    assert!(!graph.contains("| src/a/x.rs | src/a/x.rs |"), "{graph}");
    assert!(
        graph.contains("    n1[\"src/a/x.rs\"]\n    n2[\"src/b/y.rs\"]\n    n1 -->|2| n2\n"),
        "{graph}"
    );
    let map = &docs["module_map"];
    assert!(map.contains("| src/a | src/b | 2 |"), "{map}");
    let summary = &docs["module_summary"];
    assert!(summary.contains("| src/a | 1 | 1 | 0 |"), "{summary}");
    assert!(summary.contains("| src/b | 1 | 0 | 1 |"), "{summary}");
    let symbols = &docs["symbol_index"];
    assert!(
        symbols.contains("| src/b/y.rs | 1 | helper | Function | yes |"),
        "{symbols}"
    );
    assert!(docs["ci_pipeline_map"].contains("no CI jobs"));
}

#[test]
fn a_deleted_file_does_not_count() {
    let conn = complete(&[
        SAME_NAME,
        "UPDATE project_files SET parse_status = 'DELETED' WHERE id = 2;",
    ]);
    for (name, content) in documents(&conn) {
        assert!(!content.contains("src/b"), "{name}: {content}");
    }
}

#[test]
fn a_diagram_has_the_strongest_edges_and_the_table_has_all() {
    let mut sql = String::from(
        "INSERT INTO project_files (id, file_path, parse_status, last_indexed_at) VALUES \
         (1, 'src/main.rs', 'OK', 't'), (2, 'tests/it.rs', 'OK', 't');\
         INSERT INTO project_symbols \
         (id, file_id, qualified_name, symbol_name, symbol_kind, last_indexed_at) VALUES \
         (1, 1, 'main', 'main', 'Function', 't'), (2, 2, 'it', 'it', 'Function', 't');",
    );
    for n in 100..221 {
        sql.push_str(&format!(
            "INSERT INTO project_files (id, file_path, parse_status, last_indexed_at) \
             VALUES ({n}, 'src/m{n}.rs', 'OK', 't');\
             INSERT INTO project_symbols \
             (id, file_id, qualified_name, symbol_name, symbol_kind, last_indexed_at) \
             VALUES ({n}, {n}, 'f', 'f', 'Function', 't');\
             INSERT INTO structural_edges \
             (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id) \
             VALUES (1, 1, {n}, {n});"
        ));
    }
    // The last file by name has the most calls; the test file calls it too.
    sql.push_str(
        "INSERT INTO structural_edges \
         (caller_symbol_id, caller_file_id, callee_symbol_id, callee_file_id) VALUES \
         (1, 1, 220, 220), (2, 2, 220, 220), (2, 2, 220, 220), (2, 2, 220, 220);",
    );
    let docs = documents(&complete(&[&sql]));
    let graph = &docs["dependency_graph"];
    assert!(graph.contains("100 here, 122 in the table"), "{graph}");
    assert_eq!(graph.matches(" -->").count(), 100);
    assert!(graph.contains("    n2[\"src/m220.rs\"]\n"), "{graph}");
    assert!(!graph.contains("[\"tests/it.rs\"]"), "{graph}");
    assert!(
        graph.contains("| tests/it.rs | src/m220.rs | 3 |"),
        "{graph}"
    );
    assert_eq!(graph.matches("\n| src/main.rs |").count(), 121);
}

#[test]
fn an_empty_index_or_graph_is_said_in_one_sentence() {
    for (name, content) in documents(&index(&[])) {
        assert!(content.contains("The index holds no files."), "{name}");
    }
    let docs = documents(&index(&[SAME_NAME]));
    for name in ["module_map", "module_summary", "dependency_graph"] {
        let content = &docs[name];
        assert!(content.contains("call graph is not complete"), "{content}");
        assert!(!content.contains("src/a"), "{content}");
    }
    assert!(docs["symbol_index"].contains("src/a/x.rs"));
}

#[test]
fn the_same_index_gives_the_same_bytes() {
    let conn = complete(&[SAME_NAME]);
    assert_eq!(documents(&conn), documents(&conn));
}

#[test]
fn a_job_waits_only_for_a_job_of_its_own_workflow() {
    let conn = index(&[
        "INSERT INTO project_files (id, file_path, parse_status, last_indexed_at) VALUES \
         (1, '.github/workflows/ci.yml', 'OK', 't'), \
         (2, '.github/workflows/release.yml', 'OK', 't');\
         INSERT INTO ci_gates (ci_file_id, platform, job_name, needs, last_indexed_at) VALUES \
         (1, 'github_actions', 'build', NULL, 't'), \
         (2, 'github_actions', 'build', NULL, 't'), \
         (2, 'github_actions', 'publish', 'build, sign', 't');",
    ]);
    let docs = documents(&conn);
    let map = &docs["ci_pipeline_map"];
    assert!(map.contains("shows 2 of 2 links"), "{map}");
    assert!(
        !map.contains("[\".github/workflows/ci.yml: build\"]"),
        "{map}"
    );
    assert!(
        map.contains("| .github/workflows/release.yml |  | publish |  | build, sign |"),
        "{map}"
    );
}

#[test]
fn cells_and_labels_are_escaped() {
    assert_eq!(cell("a|b`c\nd<e>"), "a\\|b\\`c d\\<e>");
    assert_eq!(cell("src/snake_case_name.rs"), "src/snake_case_name.rs");
    assert_eq!(cell("pkg/__init__.py"), "pkg/\\_\\_init\\_\\_.py");
    assert_eq!(cell("_private"), "\\_private");
    assert_eq!(
        cell("app/[slug](x)/*~&amp;"),
        "app/\\[slug](x)/\\*\\~\\&amp;"
    );
    assert_eq!(label("a\"#`b\n"), "a#quot;#35;#96;b ");
}

#[test]
fn an_unknown_document_type_lists_the_types() {
    let error = select(Some("module_map,symbol_table"))
        .expect_err("unknown")
        .to_string();
    assert!(error.contains("'symbol_table'"), "{error}");
    assert!(error.contains("dependency_graph, symbol_index"), "{error}");
    assert_eq!(
        select(Some("symbol_index, module_map")).expect("known"),
        ["module_map", "symbol_index"]
    );
}

#[test]
fn a_document_that_cannot_be_written_is_an_error() {
    let directory = tempfile::tempdir().expect("tempdir");
    let output = Utf8Path::from_path(directory.path()).expect("utf8");
    std::fs::create_dir(output.join("symbol_index.md")).expect("in the way");
    let error = export(&index(&[]), output, &["symbol_index"]).expect_err("not writable");
    assert!(error.to_string().contains("symbol_index.md"), "{error}");
    assert!(!output.join("symbol_index.md.tmp").exists());
}
