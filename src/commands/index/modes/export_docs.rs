use crate::index::ProjectIndexer;
use crate::state::layout::Layout;
use miette::Result;

/// Export-docs mode: write the documents of the SQLite index.
pub(super) fn execute_export_docs_mode(
    indexer: &ProjectIndexer,
    layout: &Layout,
    documents: &[&str],
) -> Result<()> {
    let docs_dir = layout.docs_dir();
    layout.ensure_dir(&docs_dir)?;
    let conn = indexer.storage().get_connection();
    for path in crate::docs::export::export(conn, &docs_dir, documents)? {
        println!("Doc: {path}");
    }
    Ok(())
}
