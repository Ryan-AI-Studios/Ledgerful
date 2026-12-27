use crate::cli::args::*;
use crate::commands::bridge::BridgeCommands;
use crate::commands::data_models::DataModelSubcommands;
use crate::commands::observability::ObservabilitySubcommands;
use crate::commands::security::SecuritySubcommands;

impl Commands {
    /// Long flag names that are present (values stripped). Used only for hashing.
    pub(super) fn present_flag_names(&self) -> Vec<&'static str> {
        let mut f = Vec::new();
        match self {
            Commands::Init(InitArgs {
                force,
                enforce,
                operator_pack,
            }) => {
                if *force {
                    f.push("force");
                }
                if *enforce {
                    f.push("enforce");
                }
                if *operator_pack {
                    f.push("operator_pack");
                }
            }
            Commands::ChangeContext(ChangeContextArgs {
                json,
                detail,
                max_files,
                base_ref,
                blast_depth,
                paths,
                include_governance,
                timeout,
            }) => {
                if *json {
                    f.push("json");
                }
                if detail != "minimal" {
                    f.push("detail");
                }
                if *max_files != 20 {
                    f.push("max_files");
                }
                if base_ref.is_some() {
                    f.push("base_ref");
                }
                if blast_depth.is_some() {
                    f.push("blast_depth");
                }
                if !paths.is_empty() {
                    f.push("paths");
                }
                if *include_governance {
                    f.push("include_governance");
                }
                if timeout.is_some() {
                    f.push("timeout");
                }
            }
            Commands::Session(SessionArgs { json }) => {
                if *json {
                    f.push("json");
                }
            }
            Commands::Configure(ConfigureArgs { json, apply }) => {
                if *json {
                    f.push("json");
                }
                if !apply.is_empty() {
                    f.push("apply");
                }
            }
            Commands::Review(ReviewArgs {
                json,
                requirements,
                id,
                timeout,
                include_mentions,
                ..
            }) => {
                if *json {
                    f.push("json");
                }
                if !requirements.is_empty() {
                    f.push("requirements");
                }
                if id.is_some() {
                    f.push("id");
                }
                if timeout.is_some() {
                    f.push("timeout");
                }
                if *include_mentions {
                    f.push("include_mentions");
                }
            }
            Commands::Scan(ScanArgs {
                impact,
                summary,
                json,
                out,
                base_ref,
                pr,
                format,
                blast_depth,
                paths,
                include_governance,
                mode,
                full,
                timeout,
                no_save,
            }) => {
                if *impact {
                    f.push("impact");
                }
                if *summary {
                    f.push("summary");
                }
                if *json {
                    f.push("json");
                }
                if out.is_some() {
                    f.push("out");
                }
                if base_ref.is_some() {
                    f.push("base_ref");
                }
                if pr.is_some() {
                    f.push("pr");
                }
                if format.is_some() {
                    f.push("format");
                }
                if blast_depth.is_some() {
                    f.push("blast_depth");
                }
                if !paths.is_empty() {
                    f.push("paths");
                }
                if *include_governance {
                    f.push("include_governance");
                }
                if mode.is_some() {
                    f.push("mode");
                }
                if *full {
                    f.push("full");
                }
                if timeout.is_some() {
                    f.push("timeout");
                }
                if *no_save {
                    f.push("no_save");
                }
            }
            Commands::Impact(ImpactArgs {
                all_parents,
                summary,
                telemetry,
                dead_code,
                json,
                out,
                blast_depth,
                paths,
                include_governance,
                timeout,
            }) => {
                if *all_parents {
                    f.push("all_parents");
                }
                if *summary {
                    f.push("summary");
                }
                if *telemetry {
                    f.push("telemetry");
                }
                if *dead_code {
                    f.push("dead_code");
                }
                if *json {
                    f.push("json");
                }
                if out.is_some() {
                    f.push("out");
                }
                if blast_depth.is_some() {
                    f.push("blast_depth");
                }
                if !paths.is_empty() {
                    f.push("paths");
                }
                if *include_governance {
                    f.push("include_governance");
                }
                if timeout.is_some() {
                    f.push("timeout");
                }
            }
            Commands::Index(IndexArgs {
                incremental,
                full,
                analyze_graph,
                docs,
                contracts,
                semantic,
                scip,
                auto_scip,
                export_docs,
                doc_type,
                dependency_evidence,
                dependency_scip_file,
                check,
                json,
                strict,
                concurrency,
                semantic_dry_run,
                fast,
                repair_metadata,
                dry_run,
                yes,
            }) => {
                if *incremental {
                    f.push("incremental");
                }
                if *full {
                    f.push("full");
                }
                if *analyze_graph {
                    f.push("analyze_graph");
                }
                if *docs {
                    f.push("docs");
                }
                if *contracts {
                    f.push("contracts");
                }
                if *semantic {
                    f.push("semantic");
                }
                if scip.is_some() {
                    f.push("scip");
                }
                if *auto_scip {
                    f.push("auto_scip");
                }
                if *export_docs {
                    f.push("export_docs");
                }
                if doc_type.is_some() {
                    f.push("doc_type");
                }
                if *dependency_evidence {
                    f.push("dependency_evidence");
                }
                if dependency_scip_file.is_some() {
                    f.push("dependency_scip_file");
                }
                if *check {
                    f.push("check");
                }
                if *json {
                    f.push("json");
                }
                if *strict {
                    f.push("strict");
                }
                if concurrency.is_some() {
                    f.push("concurrency");
                }
                if semantic_dry_run.is_some() {
                    f.push("semantic_dry_run");
                }
                if *fast {
                    f.push("fast");
                }
                if *repair_metadata {
                    f.push("repair_metadata");
                }
                if *dry_run {
                    f.push("dry_run");
                }
                if *yes {
                    f.push("yes");
                }
            }
            Commands::Verify(VerifyArgs {
                command,
                tx_id,
                no_predict,
                explain,
                entity,
                health,
                signatures,
                chain,
                against_export,
                exact,
                strict_signatures,
                accept_adoption,
                dry_run,
                base_ref,
                auto_index,
                allow_full_fallback,
                capture_change_evidence,
                json,
                // `scope` is Option after 0288 (omitted vs explicit). Record the
                // flag *name* unconditionally; values are stripped from the hash.
                // Values are stripped: record "scope" unconditionally so fast/full group
                // separately only if we include the enum discriminant without user paths.
                // Spec: flag *names* only. Recording "scope" for every verify run is fine
                // and keeps path/tx_id out of the hash.
                scope: _,
                timeout,
            }) => {
                if timeout.is_some() {
                    f.push("timeout");
                }
                if command.is_some() {
                    f.push("command");
                }
                if tx_id.is_some() {
                    f.push("tx_id");
                }
                if *no_predict {
                    f.push("no_predict");
                }
                if *explain {
                    f.push("explain");
                }
                if entity.is_some() {
                    f.push("entity");
                }
                if *health {
                    f.push("health");
                }
                if *signatures {
                    f.push("signatures");
                }
                if *chain {
                    f.push("chain");
                }
                if against_export.is_some() {
                    f.push("against_export");
                }
                if *exact {
                    f.push("exact");
                }
                if *strict_signatures {
                    f.push("strict_signatures");
                }
                if *accept_adoption {
                    f.push("accept_adoption");
                }
                if *dry_run {
                    f.push("dry_run");
                }
                if base_ref.is_some() {
                    f.push("base_ref");
                }
                // Always note scope was part of the shape (defaulted or not).
                f.push("scope");
                if *auto_index {
                    f.push("auto_index");
                }
                if *allow_full_fallback {
                    f.push("allow_full_fallback");
                }
                if *capture_change_evidence {
                    f.push("capture_change_evidence");
                }
                if *json {
                    f.push("json");
                }
            }
            Commands::Timings(TimingsCliArgs {
                global,
                json,
                top,
                days,
                export,
                inner,
                command,
                flame,
                explain,
                prune,
                older_than,
                opt_in,
                opt_out,
            }) => {
                if *global {
                    f.push("global");
                }
                if *json {
                    f.push("json");
                }
                if top.is_some() {
                    f.push("top");
                }
                if days.is_some() {
                    f.push("days");
                }
                if export.is_some() {
                    f.push("export");
                }
                if *inner {
                    f.push("inner");
                }
                if command.is_some() {
                    f.push("command");
                }
                if *flame {
                    f.push("flame");
                }
                if explain.is_some() {
                    f.push("explain");
                }
                if *prune {
                    f.push("prune");
                }
                if older_than.is_some() {
                    f.push("older_than");
                }
                if *opt_in {
                    f.push("opt_in");
                }
                if *opt_out {
                    f.push("opt_out");
                }
            }
            Commands::Bench(BenchCliArgs {
                fixture,
                workload,
                runs,
                output,
                json,
                host_class,
                rss_trace,
                compare,
                check,
            }) => {
                if fixture.is_some() {
                    f.push("fixture");
                }
                if *workload != crate::cli::args::BenchWorkload::IndexCold {
                    f.push("workload");
                }
                if *runs != crate::cli::args::DEFAULT_BENCH_RUNS {
                    f.push("runs");
                }
                if output.is_some() {
                    f.push("output");
                }
                if *json {
                    f.push("json");
                }
                if host_class != "unspecified" {
                    f.push("host_class");
                }
                if rss_trace.is_some() {
                    f.push("rss_trace");
                }
                if !compare.is_empty() {
                    f.push("compare");
                }
                if !check.is_empty() {
                    f.push("check");
                }
            }
            Commands::Search(SearchCliArgs {
                query: _,
                regex,
                semantic,
                limit,
                index,
                json,
                json_lines,
                auto_index,
                hybrid,
            }) => {
                // Values (query text) never enter the shape — flag names only.
                if *regex {
                    f.push("regex");
                }
                if *semantic {
                    f.push("semantic");
                }
                // `limit` always has a clap default; record when non-default so
                // workload-affecting overrides group separately.
                if *limit != 10 {
                    f.push("limit");
                }
                if *index {
                    f.push("index");
                }
                if *json {
                    f.push("json");
                }
                if *json_lines {
                    f.push("json_lines");
                }
                if *auto_index {
                    f.push("auto_index");
                }
                if *hybrid {
                    f.push("hybrid");
                }
            }
            Commands::Hotspots { args } => {
                if args.limit.is_some() {
                    f.push("limit");
                }
                if args.commits.is_some() {
                    f.push("commits");
                }
                if args.days.is_some() {
                    f.push("days");
                }
                if args.since.is_some() {
                    f.push("since");
                }
                if args.json {
                    f.push("json");
                }
                if args.auto_index {
                    f.push("auto_index");
                }
                if args.all_parents {
                    f.push("all_parents");
                }
                if args.centrality {
                    f.push("centrality");
                }
                if args.entity.is_some() {
                    f.push("entity");
                }
                if args.semantic {
                    f.push("semantic");
                }
                if args.snapshot {
                    f.push("snapshot");
                }
                if args.include.is_some() {
                    f.push("include");
                }
                if args.timeout.is_some() {
                    f.push("timeout");
                }
                match &args.command {
                    Some(HotspotSubcommands::Trend {
                        entity,
                        days: _,
                        limit: _,
                        all,
                        json,
                        bootstrap,
                        samples,
                        force,
                    }) => {
                        f.push("trend");
                        if entity.is_some() {
                            f.push("entity");
                        }
                        // days always present with default on Trend — always part of shape
                        f.push("days");
                        // limit always present with default on Trend (summary cap)
                        f.push("limit");
                        if *all {
                            f.push("all");
                        }
                        if *json {
                            f.push("json");
                        }
                        if *bootstrap {
                            f.push("bootstrap");
                        }
                        if samples.is_some() {
                            f.push("samples");
                        }
                        if *force {
                            f.push("force");
                        }
                    }
                    Some(HotspotSubcommands::Explain { json, .. }) => {
                        f.push("explain");
                        if *json {
                            f.push("json");
                        }
                    }
                    Some(HotspotSubcommands::Budget {
                        json,
                        threshold,
                        fail,
                    }) => {
                        f.push("budget");
                        if *json {
                            f.push("json");
                        }
                        if threshold.is_some() {
                            f.push("threshold");
                        }
                        if *fail {
                            f.push("fail");
                        }
                    }
                    None => {}
                }
            }
            Commands::Endpoints(args) => {
                f.extend(args.present_flag_names());
            }
            Commands::Symbols(args) => {
                f.extend(args.present_flag_names());
            }
            Commands::Surfaces(SurfacesArgs { json }) => {
                if *json {
                    f.push("json");
                }
            }
            Commands::Ask(AskArgs {
                query: _,
                semantic,
                limit,
                mode: _,
                narrative,
                backend,
                auto_index,
                timeout,
                no_kg_fallback,
                auto_scan,
            }) => {
                if *semantic {
                    f.push("semantic");
                }
                if *limit != 10 {
                    f.push("limit");
                }
                // mode always present (default analyze) — include name for shape.
                f.push("mode");
                if *narrative {
                    f.push("narrative");
                }
                if backend.is_some() {
                    f.push("backend");
                }
                if *auto_index {
                    f.push("auto_index");
                }
                if timeout.is_some() {
                    f.push("timeout");
                }
                if *no_kg_fallback {
                    f.push("no_kg_fallback");
                }
                if *auto_scan {
                    f.push("auto_scan");
                }
            }
            Commands::Config { command } => match command {
                ConfigCommands::Verify {
                    json,
                    section,
                    verbose,
                } => {
                    if *json {
                        f.push("json");
                    }
                    if section.is_some() {
                        f.push("section");
                    }
                    if *verbose {
                        f.push("verbose");
                    }
                }
                ConfigCommands::View { json, section, key } => {
                    if *json {
                        f.push("json");
                    }
                    if section.is_some() {
                        f.push("section");
                    }
                    if key.is_some() {
                        f.push("key");
                    }
                }
                ConfigCommands::Schema { json } => {
                    if *json {
                        f.push("json");
                    }
                }
                ConfigCommands::Diff {
                    json,
                    show_internal,
                } => {
                    if *json {
                        f.push("json");
                    }
                    if *show_internal {
                        f.push("show_internal");
                    }
                }
                ConfigCommands::Set { .. } | ConfigCommands::Unset { .. } => {}
                ConfigCommands::Models {
                    answers,
                    embeddings,
                    url,
                    model,
                    provider,
                    dimensions,
                    backup,
                    backup_url,
                    backup_model,
                    backup_provider,
                    json,
                } => {
                    for (present, name) in [
                        (answers.is_some(), "answers"),
                        (embeddings.is_some(), "embeddings"),
                        (url.is_some(), "url"),
                        (model.is_some(), "model"),
                        (provider.is_some(), "provider"),
                        (dimensions.is_some(), "dimensions"),
                        (backup.is_some(), "backup"),
                        (backup_url.is_some(), "backup_url"),
                        (backup_model.is_some(), "backup_model"),
                        (backup_provider.is_some(), "backup_provider"),
                        (*json, "json"),
                    ] {
                        if present {
                            f.push(name);
                        }
                    }
                }
            },
            Commands::DeadCode(DeadCodeArgs {
                threshold,
                limit,
                auto_index,
                include_traits,
                include_tests,
                include_vendor,
                prune,
                expand,
                explain,
                json,
            }) => {
                if (*threshold - 0.75).abs() > f64::EPSILON {
                    f.push("threshold");
                }
                if *limit != 50 {
                    f.push("limit");
                }
                if *auto_index {
                    f.push("auto_index");
                }
                if *include_traits {
                    f.push("include_traits");
                }
                if *include_tests {
                    f.push("include_tests");
                }
                if *include_vendor {
                    f.push("include_vendor");
                }
                if *prune {
                    f.push("prune");
                }
                if *expand {
                    f.push("expand");
                }
                if explain.is_some() {
                    f.push("explain");
                }
                if *json {
                    f.push("json");
                }
            }
            Commands::Ledger { command } => match command {
                LedgerCommands::Start { force, .. } => {
                    // category/message/entity are values — names only via presence of required flags.
                    f.push("category");
                    f.push("message");
                    if *force {
                        f.push("force");
                    }
                }
                LedgerCommands::Commit {
                    tx_id,
                    summary: _,
                    reason: _,
                    breaking,
                    force,
                    with_git,
                    git_message,
                    no_signoff,
                    dry_run,
                } => {
                    if tx_id.is_some() {
                        f.push("tx_id");
                    }
                    f.push("summary");
                    f.push("reason");
                    if *breaking {
                        f.push("breaking");
                    }
                    if *force {
                        f.push("force");
                    }
                    if *with_git {
                        f.push("with_git");
                    }
                    if git_message.is_some() {
                        f.push("git_message");
                    }
                    if *no_signoff {
                        f.push("no_signoff");
                    }
                    if *dry_run {
                        f.push("dry_run");
                    }
                }
                LedgerCommands::Status {
                    all,
                    entity,
                    compact,
                    exit_code,
                    strict_observe_signal,
                    verify_signatures,
                    json,
                    global,
                    repo,
                    reindex,
                    opt_out,
                    opt_in,
                } => {
                    if *all {
                        f.push("all");
                    }
                    if entity.is_some() {
                        f.push("entity");
                    }
                    if *compact {
                        f.push("compact");
                    }
                    if *exit_code {
                        f.push("exit_code");
                    }
                    if *strict_observe_signal {
                        f.push("strict_observe_signal");
                    }
                    if *verify_signatures {
                        f.push("verify_signatures");
                    }
                    if *json {
                        f.push("json");
                    }
                    if *global {
                        f.push("global");
                    }
                    if repo.is_some() {
                        f.push("repo");
                    }
                    if *reindex {
                        f.push("reindex");
                    }
                    if *opt_out {
                        f.push("opt_out");
                    }
                    if *opt_in {
                        f.push("opt_in");
                    }
                }
                LedgerCommands::Search {
                    query: _,
                    category,
                    days,
                    breaking,
                    limit,
                    offset,
                    json,
                    include_rollback,
                } => {
                    if category.is_some() {
                        f.push("category");
                    }
                    if days.is_some() {
                        f.push("days");
                    }
                    if *breaking {
                        f.push("breaking");
                    }
                    if *limit != 10 {
                        f.push("limit");
                    }
                    if *offset != 0 {
                        f.push("offset");
                    }
                    if *json {
                        f.push("json");
                    }
                    if *include_rollback {
                        f.push("include_rollback");
                    }
                }
                LedgerCommands::Rollback { .. } => {
                    f.push("reason");
                }
                LedgerCommands::Atomic { force, .. } => {
                    f.push("category");
                    f.push("summary");
                    f.push("reason");
                    if *force {
                        f.push("force");
                    }
                }
                LedgerCommands::Reconcile {
                    tx_id,
                    pattern,
                    all,
                    reason,
                } => {
                    if tx_id.is_some() {
                        f.push("tx_id");
                    }
                    if pattern.is_some() {
                        f.push("pattern");
                    }
                    if *all {
                        f.push("all");
                    }
                    if reason.is_some() {
                        f.push("reason");
                    }
                }
                LedgerCommands::Adopt {
                    pattern,
                    all,
                    category: _,
                    summary: _,
                    reason: _,
                } => {
                    if pattern.is_some() {
                        f.push("pattern");
                    }
                    if *all {
                        f.push("all");
                    }
                    f.push("category");
                    f.push("summary");
                    f.push("reason");
                }
                LedgerCommands::Gc {
                    stale,
                    orphans,
                    ttl_hours,
                    force,
                    dry_run,
                } => {
                    if *stale {
                        f.push("stale");
                    }
                    if *orphans {
                        f.push("orphans");
                    }
                    if *ttl_hours != 72 {
                        f.push("ttl_hours");
                    }
                    if *force {
                        f.push("force");
                    }
                    if *dry_run {
                        f.push("dry_run");
                    }
                }
                LedgerCommands::Register { command } => match command {
                    RegisterCommands::Rule { .. } => {
                        f.push("category");
                        f.push("reason");
                    }
                    RegisterCommands::Validator { timeout, .. } => {
                        f.push("command");
                        f.push("category");
                        if *timeout != 30 {
                            f.push("timeout");
                        }
                    }
                },
                // Optional category is positional (not a long flag).
                LedgerCommands::Stack { json, .. } => {
                    if *json {
                        f.push("json");
                    }
                }
                LedgerCommands::Adr { command } => match command {
                    AdrSubcommands::Export { output: _, days } => {
                        // output always has a default path — record presence of days only
                        // when set; output path is a value and never enters the hash, but
                        // the flag name is always part of export shape.
                        f.push("output");
                        if days.is_some() {
                            f.push("days");
                        }
                    }
                    AdrSubcommands::UpdateStatus { .. } => {}
                    AdrSubcommands::Link { .. } => {
                        f.push("supersedes");
                    }
                    AdrSubcommands::Review { message, .. } => {
                        if message.is_some() {
                            f.push("message");
                        }
                    }
                    AdrSubcommands::List { json, status } => {
                        if *json {
                            f.push("json");
                        }
                        if status.is_some() {
                            f.push("status");
                        }
                    }
                },
                LedgerCommands::Validator { command } => match command {
                    ValidatorSubcommands::List { json } => {
                        if *json {
                            f.push("json");
                        }
                    }
                    ValidatorSubcommands::Enable { .. }
                    | ValidatorSubcommands::Disable { .. }
                    | ValidatorSubcommands::Remove { .. }
                    | ValidatorSubcommands::Doctor => {}
                },
                LedgerCommands::Graph(args) => {
                    if args.json {
                        f.push("json");
                    }
                    if args.compact {
                        f.push("compact");
                    }
                    if !args.layer.is_empty() {
                        f.push("layer");
                    }
                }
                LedgerCommands::Audit {
                    entity,
                    pos_entity: _,
                    include_unaudited,
                    limit,
                    offset,
                    json,
                    timeout,
                } => {
                    if entity.is_some() {
                        f.push("entity");
                    }
                    if *include_unaudited {
                        f.push("include_unaudited");
                    }
                    if *limit != 10 {
                        f.push("limit");
                    }
                    if *offset != 0 {
                        f.push("offset");
                    }
                    if *json {
                        f.push("json");
                    }
                    if timeout.is_some() {
                        f.push("timeout");
                    }
                }
                LedgerCommands::Note { message, .. } => {
                    if message.is_some() {
                        f.push("message");
                    }
                }
                LedgerCommands::ReSign {
                    tx,
                    all_invalid,
                    all,
                    dry_run,
                    yes,
                } => {
                    if tx.is_some() {
                        f.push("tx");
                    }
                    if *all_invalid {
                        f.push("all_invalid");
                    }
                    if *all {
                        f.push("all");
                    }
                    if *dry_run {
                        f.push("dry_run");
                    }
                    if *yes {
                        f.push("yes");
                    }
                }
                LedgerCommands::Resume { tx_id } => {
                    if tx_id.is_some() {
                        f.push("tx");
                    }
                }
                LedgerCommands::ExportProvenance {
                    out_path,
                    force,
                    limit,
                    offset,
                } => {
                    if out_path.is_some() {
                        f.push("out_path");
                    }
                    if *force {
                        f.push("force");
                    }
                    if limit.is_some() {
                        f.push("limit");
                    }
                    if *offset != 0 {
                        f.push("offset");
                    }
                }
                LedgerCommands::ExportPublic {
                    sign,
                    key,
                    leave_out,
                    ..
                } => {
                    // output is required — values stripped; record flag name only.
                    f.push("output");
                    if *sign {
                        f.push("sign");
                    }
                    if key.is_some() {
                        f.push("key");
                    }
                    if leave_out.is_some() {
                        f.push("leave_out");
                    }
                }
                LedgerCommands::HookRepair { force } => {
                    if *force {
                        f.push("force");
                    }
                }
                LedgerCommands::Recovery { command } => match command {
                    crate::cli::args::RecoveryCommands::Plan { json, output: _ } => {
                        f.push("output");
                        if *json {
                            f.push("json");
                        }
                    }
                    crate::cli::args::RecoveryCommands::Apply {
                        manifest: _,
                        yes,
                        json,
                    } => {
                        f.push("manifest");
                        if *yes {
                            f.push("yes");
                        }
                        if *json {
                            f.push("json");
                        }
                    }
                },
                LedgerCommands::Diagnose {
                    json,
                    limit,
                    offset,
                    output,
                    manifest,
                } => {
                    if *json {
                        f.push("json");
                    }
                    if *limit != 100 {
                        f.push("limit");
                    }
                    if *offset != 0 {
                        f.push("offset");
                    }
                    if output.is_some() {
                        f.push("output");
                    }
                    if *manifest {
                        f.push("manifest");
                    }
                }
                LedgerCommands::RecoverOrphan {
                    promote,
                    abandon,
                    reason,
                } => {
                    if *promote {
                        f.push("promote");
                    }
                    if *abandon {
                        f.push("abandon");
                    }
                    if reason.is_some() {
                        f.push("reason");
                    }
                }
            },
            Commands::Setup(SetupArgs { yes, skip_scan }) => {
                if *yes {
                    f.push("yes");
                }
                if *skip_scan {
                    f.push("skip_scan");
                }
            }
            Commands::Policy { command } => match command {
                None => {}
                Some(PolicyCommands::Check {
                    pr,
                    fail_on,
                    policy,
                    format,
                }) => {
                    if pr.is_some() {
                        f.push("pr");
                    }
                    if fail_on.is_some() {
                        f.push("fail_on");
                    }
                    if policy.is_some() {
                        f.push("policy");
                    }
                    if format.is_some() {
                        f.push("format");
                    }
                }
            },
            // Parent `json` for both `None` and `Some(Pins)` so T18 argv_shape matches.
            Commands::Release { json, command: _ } => {
                if *json {
                    f.push("json");
                }
            }
            Commands::Audit(AuditArgs {
                entity,
                pos_entity: _,
                include_unaudited,
                limit,
                offset,
                json,
                timeout,
            }) => {
                if entity.is_some() {
                    f.push("entity");
                }
                if *include_unaudited {
                    f.push("include_unaudited");
                }
                if *limit != 10 {
                    f.push("limit");
                }
                if *offset != 0 {
                    f.push("offset");
                }
                if *json {
                    f.push("json");
                }
                if timeout.is_some() {
                    f.push("timeout");
                }
            }
            Commands::Doctor(DoctorArgs {
                json,
                apply_hook_refresh,
                dry_run,
                full,
                fix,
                yes,
            }) => {
                if *json {
                    f.push("json");
                }
                if *apply_hook_refresh {
                    f.push("apply-hook-refresh");
                }
                if *fix {
                    f.push("fix");
                }
                if *yes {
                    f.push("yes");
                }
                if *dry_run {
                    f.push("dry-run");
                }
                if *full {
                    f.push("full");
                }
            }
            Commands::Status(StatusArgs { json, compact }) => {
                if *json {
                    f.push("json");
                }
                if *compact {
                    f.push("compact");
                }
            }
            Commands::Gate { command } => match command {
                // `mode` is a positional optional value, not a long flag.
                None | Some(GateCommands::Mode { .. }) => {}
            },
            Commands::Viz(VizArgs {
                output,
                limit,
                depth,
                entity,
                view,
            }) => {
                if output.is_some() {
                    f.push("output");
                }
                if *limit != 1000 {
                    f.push("limit");
                }
                if *depth != 2 {
                    f.push("depth");
                }
                if entity.is_some() {
                    f.push("entity");
                }
                if view != "graph" {
                    f.push("view");
                }
            }
            Commands::Graph { command } => match command {
                GraphCommands::Export(args) => {
                    if args.output.is_some() {
                        f.push("output");
                    }
                    f.push("format");
                    if args.entity.is_some() {
                        f.push("entity");
                    }
                    if args.depth.is_some() {
                        f.push("depth");
                    }
                    if args.limit != crate::commands::graph_export::DEFAULT_LIMIT {
                        f.push("limit");
                    }
                }
                GraphCommands::Path(args) => {
                    f.push("from");
                    f.push("to");
                    if args.relation.is_some() {
                        f.push("relation");
                    }
                }
            },
            Commands::Update(UpdateArgs {
                migrate,
                binary,
                force,
                force_unlock,
                fast,
                dry_run,
                repair_hooks,
            }) => {
                if *migrate {
                    f.push("migrate");
                }
                if *binary {
                    f.push("binary");
                }
                if *force {
                    f.push("force");
                }
                if *force_unlock {
                    f.push("force_unlock");
                }
                if *fast {
                    f.push("fast");
                }
                if *dry_run {
                    f.push("dry_run");
                }
                if *repair_hooks {
                    f.push("repair_hooks");
                }
            }
            Commands::Watch(WatchArgs {
                interval,
                json,
                no_graph_sync,
            }) => {
                if *interval != 0 {
                    f.push("interval");
                }
                if *json {
                    f.push("json");
                }
                if *no_graph_sync {
                    f.push("no_graph_sync");
                }
            }
            Commands::Reset(ResetArgs {
                remove_config,
                remove_rules,
                include_ledger,
                all,
                yes,
                dry_run,
            }) => {
                if *remove_config {
                    f.push("remove_config");
                }
                if *remove_rules {
                    f.push("remove_rules");
                }
                if *include_ledger {
                    f.push("include_ledger");
                }
                if *all {
                    f.push("all");
                }
                if *yes {
                    f.push("yes");
                }
                if *dry_run {
                    f.push("dry_run");
                }
            }
            Commands::Export { command } => match command {
                ExportCommands::Evidence {
                    profile: _,
                    out,
                    force,
                    control,
                } => {
                    // profile always present with default — include name for shape.
                    f.push("profile");
                    if out.is_some() {
                        f.push("out");
                    }
                    if *force {
                        f.push("force");
                    }
                    if !control.is_empty() {
                        f.push("control");
                    }
                }
                ExportCommands::Head { out, force, stdout } => {
                    let out_is_dash = out.as_ref().is_some_and(|p| p.as_os_str() == "-");
                    let stdout_mode = *stdout || out_is_dash;
                    if stdout_mode {
                        f.push("stdout");
                    }
                    // Record real path outs only (not the `-` stdout sentinel).
                    if out.is_some() && !out_is_dash {
                        f.push("out");
                    }
                    if !stdout_mode && *force {
                        f.push("force");
                    }
                }
            },
            Commands::Federate { command } => match command {
                None | Some(FederateCommands::Scan) => {}
                Some(FederateCommands::Status { json }) => {
                    if *json {
                        f.push("json");
                    }
                }
                Some(FederateCommands::Export {
                    dry_run,
                    json,
                    out,
                    limit,
                }) => {
                    if *dry_run {
                        f.push("dry_run");
                    }
                    if *json {
                        f.push("json");
                    }
                    if out.is_some() {
                        f.push("out");
                    }
                    if *limit != 200 {
                        f.push("limit");
                    }
                }
            },
            Commands::Services { command } => match command {
                None => {}
                Some(ServiceSubcommands::Diff(args)) => {
                    if args.full {
                        f.push("full");
                    }
                    if args.json {
                        f.push("json");
                    }
                    if args.preview {
                        f.push("preview");
                    }
                    if args.include.is_some() {
                        f.push("include");
                    }
                }
            },
            Commands::DataModels(args) => match &args.command {
                DataModelSubcommands::List {
                    all,
                    min_confidence,
                    include_fixtures,
                    json,
                } => {
                    if *all {
                        f.push("all");
                    }
                    if (*min_confidence - 0.5).abs() > f64::EPSILON {
                        f.push("min_confidence");
                    }
                    if *include_fixtures {
                        f.push("include-fixtures");
                    }
                    if *json {
                        f.push("json");
                    }
                }
                DataModelSubcommands::Impact {
                    changed,
                    include_fixtures,
                    json,
                } => {
                    if *changed {
                        f.push("changed");
                    }
                    if *include_fixtures {
                        f.push("include-fixtures");
                    }
                    if *json {
                        f.push("json");
                    }
                }
            },
            Commands::Ci(args) => match &args.command {
                None => {}
                Some(crate::commands::deploy::CiSubcommands::Diff { json: true }) => {
                    f.push("json");
                }
                Some(crate::commands::deploy::CiSubcommands::Diff { json: false }) => {}
            },
            Commands::Deploy(args) => match &args.command {
                None => {}
                Some(crate::commands::deploy::DeploySubcommands::Impact {
                    changed,
                    json,
                    timeout,
                }) => {
                    if *changed {
                        f.push("changed");
                    }
                    if *json {
                        f.push("json");
                    }
                    if timeout.is_some() {
                        f.push("timeout");
                    }
                }
            },
            Commands::Dependencies(args) => match &args.command {
                None => {}
                Some(crate::commands::dependencies::DependencySubcommands::List {
                    json,
                    verbose,
                    all,
                }) => {
                    if *json {
                        f.push("json");
                    }
                    if *verbose {
                        f.push("verbose");
                    }
                    if *all {
                        f.push("all");
                    }
                }
                Some(crate::commands::dependencies::DependencySubcommands::Audit {
                    json, ..
                }) => {
                    // input path is a value — never hashed; only flag name.
                    f.push("input");
                    if *json {
                        f.push("json");
                    }
                }
            },
            Commands::Observability(args) => match &args.command {
                ObservabilitySubcommands::Coverage { json, preview }
                | ObservabilitySubcommands::Diff { json, preview } => {
                    if *json {
                        f.push("json");
                    }
                    if *preview {
                        f.push("preview");
                    }
                }
            },
            Commands::Security(args) => match &args.command {
                SecuritySubcommands::Impact {
                    inventory,
                    changed,
                    json,
                } => {
                    if *inventory {
                        f.push("inventory");
                    }
                    if *changed {
                        f.push("changed");
                    }
                    if *json {
                        f.push("json");
                    }
                }
                SecuritySubcommands::Boundaries { json, verbose } => {
                    if *json {
                        f.push("json");
                    }
                    if *verbose {
                        f.push("verbose");
                    }
                }
            },
            Commands::Tests(args) => {
                if args.entity.is_some() {
                    f.push("entity");
                }
                if args.json {
                    f.push("json");
                }
            }
            Commands::Bridge { subcommand } => match subcommand {
                BridgeCommands::Export {
                    out,
                    stdout,
                    pretty,
                    hotspots,
                    ledger,
                    scope,
                    madr,
                    json,
                    timeout,
                } => {
                    if out.is_some() {
                        f.push("out");
                    }
                    if *stdout {
                        f.push("stdout");
                    }
                    if *pretty {
                        f.push("pretty");
                    }
                    if *hotspots {
                        f.push("hotspots");
                    }
                    if *ledger {
                        f.push("ledger");
                    }
                    if scope.is_some() {
                        f.push("scope");
                    }
                    if *madr {
                        f.push("madr");
                    }
                    if *json {
                        f.push("json");
                    }
                    if timeout.is_some() {
                        f.push("timeout");
                    }
                }
                BridgeCommands::Import { .. } => {
                    f.push("input");
                }
                BridgeCommands::Query { json, .. } => {
                    if *json {
                        f.push("json");
                    }
                }
            },
            Commands::Intent { command } => match command {
                IntentCommands::Demo => {}
            },
            Commands::Schedule { subcommand } => match subcommand {
                crate::commands::schedule::ScheduleSubcommands::SetupNightly {
                    dry_run,
                    uninstall,
                } => {
                    if *dry_run {
                        f.push("dry_run");
                    }
                    if *uninstall {
                        f.push("uninstall");
                    }
                }
                crate::commands::schedule::ScheduleSubcommands::RunNightly => {}
            },
            Commands::ChangeEvidence {
                command:
                    ChangeEvidenceCommands::AttestBaseline { json, .. }
                    | ChangeEvidenceCommands::Prepare { json, .. },
            } => {
                if *json {
                    f.push("json");
                }
            }
            Commands::Baseline { command } => match command {
                BaselineCommands::Create { json, .. } | BaselineCommands::List { json } => {
                    if *json {
                        f.push("json");
                    }
                }
                BaselineCommands::Show { json, .. } => {
                    if *json {
                        f.push("json");
                    }
                }
                BaselineCommands::Compare {
                    json,
                    all,
                    fail_on_regression,
                    ..
                } => {
                    if *json {
                        f.push("json");
                    }
                    if *all {
                        f.push("all");
                    }
                    if *fail_on_regression {
                        f.push("fail_on_regression");
                    }
                }
            },
            Commands::Architecture {
                command:
                    ArchitectureCommands::Check {
                        config,
                        baseline,
                        json,
                        fail,
                    },
            } => {
                if config.is_some() {
                    f.push("config");
                }
                if baseline.is_some() {
                    f.push("baseline");
                }
                if *json {
                    f.push("json");
                }
                if *fail {
                    f.push("fail");
                }
            }
            Commands::Architecture {
                command: ArchitectureCommands::Propose { context, json, .. },
            } => {
                f.extend(["from", "to", "kind", "head"]);
                if context.is_some() {
                    f.push("context");
                }
                if *json {
                    f.push("json");
                }
            }
            Commands::Demo(DemoArgs {
                keep,
                output,
                force,
            }) => {
                if *keep {
                    f.push("keep");
                }
                if output.is_some() {
                    f.push("output");
                }
                if *force {
                    f.push("force");
                }
            }
            Commands::SearchTrigrams(SearchTrigramsArgs { limit, json, .. }) => {
                if *json {
                    f.push("json");
                }
                if *limit != super::super::SEARCH_TRIGRAMS_DEFAULT_LIMIT {
                    f.push("limit");
                }
            }
            Commands::Internal { command } => match command {
                // msg_file is positional; no long flag names.
                InternalCommands::HookCommitMsg { .. } | InternalCommands::HookPostCommit => {}
            },
            #[cfg(feature = "daemon")]
            Commands::Daemon { interval } => {
                if *interval != 1000 {
                    f.push("interval");
                }
            }
            #[cfg(feature = "viz-server")]
            Commands::VizServer {
                port,
                bind,
                open,
                stop,
            } => {
                if *port != 9000 {
                    f.push("port");
                }
                if bind != "127.0.0.1" {
                    f.push("bind");
                }
                if *open {
                    f.push("open");
                }
                if *stop {
                    f.push("stop");
                }
            }
            #[cfg(feature = "web")]
            Commands::Web { command } => match command {
                WebCommands::Start(args) => {
                    if args.port != 52001 {
                        f.push("port");
                    }
                    if args.bind != "127.0.0.1" {
                        f.push("bind");
                    }
                    if args.spa_dir.is_some() {
                        f.push("spa_dir");
                    }
                    if args.open {
                        f.push("open");
                    }
                    if args.allow_public {
                        f.push("allow_public");
                    }
                    if args.background {
                        f.push("background");
                    }
                    if args.disable_change_evidence {
                        f.push("disable_change_evidence");
                    }
                    // print_token defaults to false (0090 W1); record only when opted in.
                    if args.print_token {
                        f.push("print_token");
                    }
                    if args.token.is_some() {
                        f.push("token");
                    }
                }
                WebCommands::Stop => {}
                WebCommands::Status { json } => {
                    if *json {
                        f.push("json");
                    }
                }
            },
            #[cfg(feature = "sync")]
            Commands::Sync { subcommand } => match subcommand {
                SyncSubcommands::Init { force, with_secret } => {
                    if *force {
                        f.push("force");
                    }
                    if with_secret.is_some() {
                        f.push("with_secret");
                    }
                }
                SyncSubcommands::Pair {
                    code,
                    list,
                    revoke,
                    force,
                } => {
                    if code.is_some() {
                        f.push("code");
                    }
                    if *list {
                        f.push("list");
                    }
                    if revoke.is_some() {
                        f.push("revoke");
                    }
                    if *force {
                        f.push("force");
                    }
                }
                SyncSubcommands::Run { once } => {
                    if *once {
                        f.push("once");
                    }
                }
                SyncSubcommands::Setup { enable, json } => {
                    if *enable {
                        f.push("enable");
                    }
                    if *json {
                        f.push("json");
                    }
                }
                SyncSubcommands::Status { json } => {
                    if *json {
                        f.push("json");
                    }
                }
                SyncSubcommands::Verify { json, .. } => {
                    // path is positional value — never hashed.
                    if *json {
                        f.push("json");
                    }
                }
                SyncSubcommands::Cursor { set, json } => {
                    if set.is_some() {
                        f.push("set");
                    }
                    if *json {
                        f.push("json");
                    }
                }
                SyncSubcommands::Log { tail, json, failed } => {
                    if tail.is_some() {
                        f.push("tail");
                    }
                    if *json {
                        f.push("json");
                    }
                    if *failed {
                        f.push("failed");
                    }
                }
            },
            #[cfg(feature = "usage-metrics")]
            Commands::Usage { command: _ } => {}
            #[cfg(feature = "mcp")]
            Commands::Mcp { command } => match command {
                None | Some(McpCommands::Serve) => {}
                Some(McpCommands::Install {
                    platforms,
                    scope,
                    launcher,
                    dry_run,
                    force,
                    no_backup,
                    json,
                }) => {
                    if !platforms.is_empty() {
                        f.push("platform");
                    }
                    if scope.is_some() {
                        f.push("scope");
                    }
                    // launcher always has a default; record non-default only
                    if *launcher != McpLauncher::Auto {
                        f.push("launcher");
                    }
                    if *dry_run {
                        f.push("dry_run");
                    }
                    if *force {
                        f.push("force");
                    }
                    if *no_backup {
                        f.push("no_backup");
                    }
                    if *json {
                        f.push("json");
                    }
                }
                Some(McpCommands::Uninstall {
                    platforms,
                    scope,
                    dry_run,
                    json,
                }) => {
                    if !platforms.is_empty() {
                        f.push("platform");
                    }
                    if scope.is_some() {
                        f.push("scope");
                    }
                    if *dry_run {
                        f.push("dry_run");
                    }
                    if *json {
                        f.push("json");
                    }
                }
                Some(McpCommands::Status { json }) => {
                    if *json {
                        f.push("json");
                    }
                }
            },
            #[cfg(any(feature = "openapi", feature = "web"))]
            Commands::Openapi => {}
        }
        f
    }
}
