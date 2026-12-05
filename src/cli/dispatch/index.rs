use crate::cli::args::IndexArgs;
use miette::Result;

pub(super) fn dispatch_index(args: IndexArgs) -> Result<()> {
    crate::commands::index::execute_index(crate::commands::index::IndexArgs {
        incremental: args.incremental,
        full: args.full,
        check: args.check,
        strict: args.strict,
        json: args.json,
        analyze_graph: args.analyze_graph,
        docs: args.docs,
        contracts: args.contracts,
        semantic: args.semantic,
        scip: args.scip,
        auto_scip: args.auto_scip,
        export_docs: args.export_docs,
        doc_type: args.doc_type,
        concurrency: args.concurrency,
        semantic_dry_run: args.semantic_dry_run,
        fast: args.fast,
        repair_metadata: args.repair_metadata,
        dry_run: args.dry_run,
        yes: args.yes,
    })
}

pub(super) fn dispatch_dependency_evidence(args: &IndexArgs) -> Result<()> {
    crate::commands::index::dependency_evidence::execute(
        args.json,
        args.dependency_scip_file.as_deref(),
    )
}

/// `index --repair-metadata`: isolated from startup migration, self-timing,
/// usage metrics and the schema-mismatch prompt (0613).
pub(super) fn dispatch_repair_metadata(args: &IndexArgs) -> Result<()> {
    crate::commands::index::repair::run_repair_metadata(
        crate::commands::index::repair::RepairRequest {
            dry_run: args.dry_run,
            yes: args.yes,
            json: args.json,
        },
    )
}
