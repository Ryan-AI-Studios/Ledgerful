use rusqlite_migration::M;

/// Track 0737: Rust logging was counted wrongly. A data change only: it sets the
/// "rows may be missing" mark of `derived_rows`, so that old counts are not
/// compared with new ones. A table without rows has nothing to compare.
pub fn m59_observability_recount() -> Vec<M<'static>> {
    vec![M::up(
        "INSERT OR REPLACE INTO index_metadata (key, value) \
         SELECT 'derived_rows_missing:observability_patterns', '1' \
         WHERE EXISTS (SELECT 1 FROM observability_patterns);",
    )]
}

#[cfg(test)]
mod tests {
    use crate::state::migrations::get_migrations;
    use rusqlite::Connection;

    #[test]
    fn an_empty_table_is_not_marked() {
        let mut conn = Connection::open_in_memory().unwrap();
        get_migrations().to_latest(&mut conn).unwrap();
        let marks: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM index_metadata WHERE key LIKE 'derived_rows_missing:%'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(marks, 0);
    }
}
