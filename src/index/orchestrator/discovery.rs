use super::ProjectIndexer;
use crate::index::walker::RepoWalker;
use camino::Utf8PathBuf;
use miette::{IntoDiagnostic, Result};
use std::path::PathBuf;

pub fn discover_files(indexer: &ProjectIndexer) -> Result<Vec<Utf8PathBuf>> {
    RepoWalker::new(
        indexer.repo_path.clone(),
        super::SUPPORTED_EXTENSIONS,
        super::BINARY_EXTENSIONS,
    )
    .discover_files()
}

pub fn discover_doc_files(indexer: &ProjectIndexer) -> Result<Vec<Utf8PathBuf>> {
    RepoWalker::new(
        indexer.repo_path.clone(),
        super::SUPPORTED_EXTENSIONS,
        super::BINARY_EXTENSIONS,
    )
    .discover_doc_files()
}

pub fn get_semantic_sample_files(
    indexer: &ProjectIndexer,
) -> Result<Vec<(std::path::PathBuf, String)>> {
    let conn = indexer.storage.get_connection();
    let mut stmt = conn
        .prepare(
            // 0619: equal symbol counts tie-break by normalized path, so the
            // 10-file cap does not depend on row ids.
            r"SELECT pf.file_path
              FROM project_files pf
              WHERE pf.parse_status = 'OK'
                AND pf.language IN ('Rust', 'TypeScript', 'Python', 'Go', 'Cpp')
              ORDER BY (SELECT COUNT(*) FROM project_symbols ps WHERE ps.file_id = pf.id) DESC,
                       replace(pf.file_path, '\', '/') ASC, pf.id
              LIMIT 10",
        )
        .into_diagnostic()?;

    let rows: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .into_diagnostic()?
        .collect::<Result<Vec<_>, _>>()
        .into_diagnostic()?;
    drop(stmt);

    let mut files = Vec::new();
    for path_str in rows {
        let full_path = indexer.repo_path.join(&path_str);
        if let Ok(content) = crate::util::fs::read_to_string_with_encoding(full_path.as_std_path())
        {
            files.push((PathBuf::from(full_path.as_str()), content));
        }
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::model::Config;
    use crate::state::storage::StorageManager;

    /// 0619: `n` on-disk Rust files `src/sNN.rs` with equal symbol counts,
    /// seeded forward or reversed; returns the sampled relative paths.
    fn sampled_paths(n: usize, reverse: bool) -> Vec<String> {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::state::migrations::get_migrations()
            .to_latest(&mut conn)
            .unwrap();
        let mut order: Vec<usize> = (0..n).collect();
        if reverse {
            order.reverse();
        }
        for i in order {
            let rel = format!("src/s{i:02}.rs");
            std::fs::write(dir.path().join(&rel), "pub fn sample() {}\n").unwrap();
            conn.execute(
                "INSERT INTO project_files (file_path, language, parse_status, last_indexed_at) VALUES (?1, 'Rust', 'OK', 'now')",
                [&rel],
            )
            .unwrap();
            let file_id = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, is_public, confidence, last_indexed_at)
                 VALUES (?1, 'sample', 'sample', 'Function', 1, 1.0, 'now')",
                [file_id],
            )
            .unwrap();
        }
        let root = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).expect("utf8 tempdir");
        let indexer = ProjectIndexer::new(
            StorageManager::init_from_conn(conn),
            root.clone(),
            Config::default(),
        );
        get_semantic_sample_files(&indexer)
            .expect("sample")
            .into_iter()
            .map(|(path, _)| {
                Utf8PathBuf::from_path_buf(path)
                    .expect("utf8 path")
                    .strip_prefix(&root)
                    .expect("under root")
                    .as_str()
                    .replace('\\', "/")
            })
            .collect()
    }

    /// 0619 DoD-6 (RED on base): equal symbol counts must tie-break by path,
    /// so the 10-file cap does not depend on insertion order.
    #[test]
    fn semantic_sample_cap_breaks_ties_by_path_not_row_order() {
        let expected: Vec<String> = (0..10).map(|i| format!("src/s{i:02}.rs")).collect();
        let forward = sampled_paths(11, false);
        let reverse = sampled_paths(11, true);
        assert_eq!(
            forward, reverse,
            "reversed insert order must not change the sample"
        );
        assert_eq!(forward, expected, "path-first 10; src/s10.rs omitted");
    }

    /// Control: under the cap, both seedings sample every file.
    #[test]
    fn semantic_sample_under_cap_returns_all_in_both_orders() {
        let mut forward = sampled_paths(10, false);
        let mut reverse = sampled_paths(10, true);
        forward.sort();
        reverse.sort();
        assert_eq!(forward.len(), 10);
        assert_eq!(forward, reverse);
    }
}
