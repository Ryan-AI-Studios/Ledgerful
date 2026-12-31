use rusqlite_migration::M;

/// Track 0889: what a file says about mounting routers of other files. A route
/// keeps the prefix of its own file in `own_prefix` and the name under which its
/// router leaves the file in `router`; `mount_prefix` is composed from these.
pub fn m61_route_mounts() -> Vec<M<'static>> {
    vec![M::up(
        "ALTER TABLE api_routes ADD COLUMN own_prefix TEXT;
        ALTER TABLE api_routes ADD COLUMN router TEXT;
        UPDATE api_routes SET own_prefix = mount_prefix;
        CREATE TABLE IF NOT EXISTS route_mounts (
            id          INTEGER PRIMARY KEY,
            file_id     INTEGER NOT NULL REFERENCES project_files(id) ON DELETE CASCADE,
            parent      TEXT,
            module      TEXT NOT NULL,
            name        TEXT NOT NULL,
            prefix      TEXT,
            replaces    INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS idx_route_mounts_file ON route_mounts(file_id);",
    )]
}
