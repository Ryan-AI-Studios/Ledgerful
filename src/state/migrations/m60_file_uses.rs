use rusqlite_migration::M;

/// Track 0798: `file_uses`, the functions a file calls or names outside any
/// function. Such a use has no caller symbol, so `structural_edges` cannot hold
/// it. The table is empty until the call graph is built again.
pub fn m60_file_uses() -> Vec<M<'static>> {
    vec![M::up(
        "CREATE TABLE IF NOT EXISTS file_uses (
            id                  INTEGER PRIMARY KEY AUTOINCREMENT,
            file_id             INTEGER NOT NULL REFERENCES project_files(id),
            callee_symbol_id    INTEGER NOT NULL REFERENCES project_symbols(id),
            is_call             INTEGER NOT NULL,
            line                INTEGER NOT NULL,
            evidence            TEXT NOT NULL,
            UNIQUE (file_id, callee_symbol_id)
        );
        CREATE INDEX IF NOT EXISTS idx_file_uses_callee ON file_uses(callee_symbol_id);",
    )]
}
