use crate::cli::args::{
    ArchitectureCommands, AskArgs, AuditArgs, ChangeContextArgs, Cli, Commands, ConfigureArgs,
    DeadCodeArgs, DemoArgs, DoctorArgs, GraphCommands, GraphExportFormatArg, ImpactArgs, InitArgs,
    LedgerCommands, ResetArgs, ReviewArgs, ScanArgs, SearchTrigramsArgs, SessionArgs, SetupArgs,
    StatusArgs, SurfacesArgs, TimingsCliArgs, UpdateArgs, VizArgs, WatchArgs,
};
use miette::{IntoDiagnostic, Result};
use std::env;
use std::path::{Path, PathBuf};

mod config;
mod defaults;
mod export;
mod index;
mod ledger;
mod ops;
mod search;
mod verify;

use config::dispatch_config;
use defaults::{
    dispatch_federate, dispatch_gate, dispatch_policy, dispatch_release, dispatch_services,
    federate_or_default, gate_or_default, policy_or_default, release_or_default,
    services_or_default,
};
use export::dispatch_export;
use index::dispatch_index;
use ledger::dispatch_ledger;
#[cfg(feature = "mcp")]
use ops::dispatch_mcp;
#[cfg(feature = "usage-metrics")]
use ops::dispatch_usage;
use ops::{dispatch_intent, dispatch_internal, dispatch_schedule};
use search::dispatch_search;
use verify::dispatch_verify;

fn dispatch_architecture(
    command: ArchitectureCommands,
    verified_binary_startup: bool,
    proposal_cwd: &Path,
) -> Result<()> {
    use crate::commands::architecture::proposal::{ProposalRequest, evaluate};

    match command {
        ArchitectureCommands::Propose {
            from,
            to,
            kind,
            head,
            context,
            ..
        } => {
            let request = ProposalRequest {
                from,
                to,
                kind,
                head,
                context,
            };
            let packet = evaluate(request, proposal_cwd)?;
            crate::output::json::emit(&packet)
        }
        ArchitectureCommands::Check { .. } => {
            crate::commands::architecture::execute_architecture(command, verified_binary_startup)
        }
    }
}

/// Run the Architecture command from the ordinary fresh Windows executable.
///
/// # Safety
/// Call once from the executable entry path, before any SQLite connection or
/// background work can open its database. An embedded caller must use
/// [run_with], which cannot admit live WAL reads without this qualification.
#[cfg(windows)]
#[doc(hidden)]
pub unsafe fn run_architecture_from_binary(cli: Cli) -> Result<()> {
    let Commands::Architecture { command } = cli.command else {
        return Err(miette::miette!("expected the Architecture command"));
    };
    let ingress = apply_cli_directory(cli.directory.as_deref())?;
    dispatch_architecture(command, true, ingress.as_deref().unwrap_or(Path::new(".")))
}

pub fn run_with(cli: Cli) -> Result<()> {
    let ingress = apply_cli_directory(cli.directory.as_deref())?;
    let proposal_cwd = ingress.as_deref().unwrap_or(Path::new("."));
    #[cfg(feature = "mcp")]
    if cli.command.is_mcp_server() {
        return crate::commands::mcp::execute_mcp_server_from(proposal_cwd);
    }
    // This explicitly passive path must bypass startup config migration and
    // optional telemetry/state writers, as well as the regular index dispatch.
    if let Commands::Index(args) = &cli.command
        && args.is_dependency_evidence_only()
    {
        return index::dispatch_dependency_evidence(args);
    }
    // Repair must not write before its verified backup (or at all in a
    // preview): bypass startup migration, telemetry and the schema prompt.
    // `--semantic-dry-run` keeps its documented precedence over every mode.
    if let Commands::Index(args) = &cli.command
        && args.repair_metadata
        && args.semantic_dry_run.is_none()
    {
        return index::dispatch_repair_metadata(args);
    }
    // Architecture reads existing state even when ordinary startup would migrate it.
    if let Commands::Architecture { command } = cli.command {
        return dispatch_architecture(command, false, proposal_cwd);
    }
    // Explicit producers own their storage authorization. Bypass startup state and
    // telemetry so a refused publication cannot initialize the evidence store.
    if let Commands::ChangeEvidence { command } = &cli.command {
        return crate::commands::change_evidence::execute(command);
    }
    // Delay opt-in fast telemetry until the planner takes the ordinary path.
    // A pure refusal and an explicit preview must not touch generic storage.
    if matches!(&cli.command, Commands::Verify(args)
        if crate::commands::verify::isolated_capture_preview(args.capture_change_evidence, args.dry_run)
            || (args.capture_change_evidence && args.scope.is_some_and(crate::verify::plan::VerifyScope::is_fast)))
    {
        #[cfg(feature = "self-timing")]
        let shape = cli.command.argv_shape();
        let Commands::Verify(args) = cli.command else {
            unreachable!("the isolated preview is always verify");
        };
        let layout = crate::commands::helpers::get_layout()?;
        #[cfg(feature = "self-timing")]
        let mut timed = None;
        #[cfg(feature = "usage-metrics")]
        let mut ordinary_path = false;
        let result = dispatch_verify(&layout, args, cli.verbose, &mut |layout| {
            #[cfg(feature = "self-timing")]
            {
                timed = Some(crate::observability::self_timing::TimedCommand::start(
                    "verify", &shape,
                ));
            }
            #[cfg(feature = "usage-metrics")]
            {
                ordinary_path = true;
            }
            load_startup_config(layout).map(drop)
        });
        #[cfg(feature = "usage-metrics")]
        if ordinary_path {
            record_command_usage("verify");
        }
        #[cfg(feature = "self-timing")]
        if let Some(timed) = timed {
            timed.finish(if result.is_ok() { 0 } else { 1 });
        }
        return result;
    }
    let current_dir = env::current_dir().into_diagnostic()?;

    // Global commands must not mutate the current repository before dispatch.
    // `load_startup_config` migrates legacy state (retired brand dir ->
    // `.ledgerful`) against the *resolved* state path, which would violate the
    // read-only invariant for `ledger status --global` and `timings --global`.
    // For global commands we load only the user-level config; the per-repo
    // global path does not need the current repo's config.
    //
    // Non-global: resolve via `get_layout()` (discover + shared state for linked
    // worktrees). Never use raw cwd as repo root — nested dirs used to create
    // orphan `{subdir}/.ledgerful` trees.
    let config = if is_global_command(&cli.command) {
        load_user_config().unwrap_or_default()
    } else if matches!(&cli.command, Commands::Verify(args) if args.capture_change_evidence) {
        // The capture startup must qualify the existing database before the
        // ordinary startup path can migrate legacy state.
        Default::default()
    } else if env::var(crate::commands::helpers::LEDGERFUL_STATE_DIR_ENV).is_ok() {
        // Override present: fail closed on relative/empty/invalid values.
        let layout = crate::commands::helpers::get_layout()?;
        load_startup_config(&layout)?
    } else {
        match crate::commands::helpers::get_layout() {
            Ok(layout) => load_startup_config(&layout)?,
            Err(e) => {
                tracing::debug!("Skipping per-repo startup config (no resolvable worktree): {e}");
                Default::default()
            }
        }
    };

    // Capture the command name for usage metrics before moving `cli.command`
    #[cfg(feature = "usage-metrics")]
    let command_name = cli.command.command_name();

    // Self-timing capture (Track 0043): RAII guard; drop flushes one batch.
    #[cfg(feature = "self-timing")]
    let timed = {
        let name = cli.command.command_name();
        let shape = cli.command.argv_shape();
        crate::observability::self_timing::TimedCommand::start(name, &shape)
    };

    let result = match cli.command {
        Commands::Init(InitArgs {
            force,
            enforce,
            operator_pack,
        }) => crate::commands::init::execute_init_with(force, enforce, operator_pack),
        Commands::Gate { command } => dispatch_gate(gate_or_default(command)),
        Commands::Policy { command } => dispatch_policy(policy_or_default(command)),
        Commands::Release { json, command } => dispatch_release(release_or_default(command), json),
        Commands::Setup(SetupArgs { yes, skip_scan }) => {
            crate::commands::setup::execute_setup(yes, skip_scan)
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
        }) => crate::commands::scan::execute_scan_with_save(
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
            !no_save,
        ),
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
        }) => crate::commands::impact::execute_impact_with_opts(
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
            None,
        ),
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
            let opts = crate::commands::change_context::ChangeContextOpts::from_cli(
                Some(detail),
                Some(max_files),
                base_ref,
                blast_depth,
                paths,
                include_governance,
                timeout,
            )?;
            crate::commands::change_context::execute_change_context(opts, json)
        }
        Commands::Session(SessionArgs { json }) => crate::commands::session::execute_session(json),
        Commands::Configure(ConfigureArgs { json, apply }) => {
            crate::commands::configure::execute_configure(json, &apply)
        }
        Commands::Review(ReviewArgs {
            range,
            json,
            requirements,
            id,
            timeout,
            include_mentions,
        }) => crate::commands::review::execute_review(
            range,
            json,
            requirements,
            id,
            timeout,
            include_mentions,
        ),
        Commands::Index(args) => dispatch_index(args).or_else(handle_schema_error),
        Commands::Search(args) => dispatch_search(current_dir, args).or_else(handle_schema_error),
        Commands::Hotspots { args } => crate::commands::hotspots::execute_hotspots(args),
        Commands::Endpoints(args) => crate::commands::endpoints::execute_endpoints(args),
        Commands::Symbols(args) => crate::commands::symbols::execute_symbols(args),
        Commands::Surfaces(SurfacesArgs { json }) => {
            crate::commands::surfaces::execute_surfaces(json)
        }
        Commands::Federate { command } => dispatch_federate(federate_or_default(command)),
        Commands::Bridge { subcommand } => crate::commands::bridge::execute(subcommand),
        Commands::Export { command } => dispatch_export(command),
        Commands::Services { command } => dispatch_services(services_or_default(command), &config),
        Commands::DataModels(args) => crate::commands::data_models::execute_data_models(args),
        Commands::Ci(args) => crate::commands::deploy::execute_ci(args),
        Commands::Deploy(args) => crate::commands::deploy::execute_deploy(args),
        Commands::Dependencies(args) => crate::commands::dependencies::execute_dependencies(args),
        Commands::Observability(args) => {
            crate::commands::observability::execute_observability(args)
        }
        Commands::Security(args) => crate::commands::security::execute_security(args),
        Commands::Tests(args) => crate::commands::test_mapping::execute_tests_for_entity(args),
        Commands::Ledger { command } => dispatch_ledger(command),
        #[cfg(any(feature = "openapi", feature = "web"))]
        Commands::Openapi => {
            let json = crate::commands::web::api::generate_openapi_json();
            println!("{}", json);
            return Ok(());
        }
        Commands::Verify(args) => {
            let layout = crate::commands::helpers::get_layout()?;
            dispatch_verify(&layout, args, cli.verbose, &mut |layout| {
                load_startup_config(layout).map(drop)
            })
        }
        Commands::Ask(AskArgs {
            query,
            semantic,
            limit,
            mode,
            narrative,
            backend,
            auto_index,
            timeout,
            no_kg_fallback,
            auto_scan,
        }) => {
            let query = if query.is_empty() {
                None
            } else {
                Some(query.join(" "))
            };
            crate::commands::ask::execute_ask(crate::commands::ask::ExecuteAskOpts {
                query,
                semantic,
                limit,
                mode,
                narrative,
                backend,
                auto_index,
                timeout_secs: timeout,
                no_kg_fallback,
                auto_scan,
            })
            .or_else(handle_schema_error)
        }
        Commands::Intent { command } => dispatch_intent(command),
        Commands::Reset(ResetArgs {
            remove_config,
            remove_rules,
            include_ledger,
            all,
            yes,
            dry_run,
        }) => crate::commands::reset::execute_reset(
            remove_config,
            remove_rules,
            include_ledger,
            all,
            yes,
            dry_run,
        ),
        Commands::Doctor(DoctorArgs {
            json,
            apply_hook_refresh,
            dry_run,
            full,
            fix,
            yes,
        }) => crate::commands::doctor::execute_doctor(crate::commands::doctor::DoctorRunOpts {
            json,
            apply_hook_refresh,
            dry_run,
            full,
            quiet: crate::cli::resolve_quiet(cli.quiet),
            fix,
            yes,
        }),
        Commands::Status(StatusArgs { json, compact }) => {
            crate::commands::ledger::execute_ledger_status(
                crate::commands::ledger::LedgerStatusOpts {
                    entity_filter: None,
                    compact,
                    exit_code: false,
                    verify_signatures: false,
                    json,
                    all: false,
                    strict_observe_signal: false,
                },
            )
        }
        Commands::Config { command } => dispatch_config(command, cli.verbose),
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
        }) => crate::commands::dead_code::execute_dead_code(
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
        ),
        Commands::Viz(VizArgs {
            output,
            limit,
            depth,
            entity,
            view,
        }) => {
            let path = output.map(std::path::PathBuf::from);
            crate::commands::viz::execute_viz(path, limit, depth, entity, view)
        }
        Commands::Graph { command } => match command {
            GraphCommands::Export(args) => {
                let format = match args.format {
                    GraphExportFormatArg::Graphml => {
                        crate::commands::graph_export::GraphExportFormat::Graphml
                    }
                    GraphExportFormatArg::Cypher => {
                        crate::commands::graph_export::GraphExportFormat::Cypher
                    }
                };
                crate::commands::graph_export::execute_graph_export(
                    format,
                    args.output.map(std::path::PathBuf::from),
                    args.limit,
                    args.entity,
                    args.depth,
                )
            }
            GraphCommands::Path(args) => {
                crate::commands::graph_path::execute_graph_path(args.from, args.to, args.relation)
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
        }) => crate::commands::update::execute_update(
            migrate,
            binary,
            force,
            force_unlock,
            fast,
            dry_run,
            repair_hooks,
        ),
        Commands::Watch(WatchArgs {
            interval,
            json,
            no_graph_sync,
        }) => crate::commands::watch::execute_watch(interval, json, no_graph_sync),
        #[cfg(feature = "sync")]
        Commands::Sync { subcommand } => crate::commands::sync::handle(subcommand),
        Commands::SearchTrigrams(SearchTrigramsArgs {
            trigrams,
            limit,
            json,
        }) => crate::commands::search::execute_search_trigrams(
            trigrams,
            limit,
            json,
            crate::cli::resolve_quiet(cli.quiet),
        ),
        Commands::Audit(AuditArgs {
            entity,
            pos_entity,
            include_unaudited,
            limit,
            offset,
            json,
            timeout,
        }) => crate::commands::ledger_audit::execute_ledger_audit(
            entity.or(pos_entity),
            include_unaudited,
            limit,
            offset,
            json,
            timeout,
        ),
        #[cfg(feature = "daemon")]
        Commands::Daemon { interval } => crate::commands::daemon::execute_daemon(interval),
        #[cfg(feature = "viz-server")]
        Commands::VizServer {
            port,
            bind,
            open,
            stop,
        } => crate::commands::viz_server::execute_viz_server(port, bind, open, stop),
        #[cfg(feature = "web")]
        Commands::Web { command } => crate::commands::web::execute_web(command),
        Commands::Internal { command } => dispatch_internal(command),
        #[cfg(feature = "usage-metrics")]
        Commands::Usage { command } => dispatch_usage(command),
        #[cfg(feature = "mcp")]
        Commands::Mcp { command } => dispatch_mcp(command),
        Commands::Schedule { subcommand } => dispatch_schedule(subcommand),
        Commands::ChangeEvidence { .. } => {
            unreachable!("explicit producer dispatches before startup")
        }
        Commands::Baseline { command } => crate::commands::baseline::execute_baseline(command),
        Commands::Architecture { .. } => {
            unreachable!("architecture dispatches before startup")
        }
        Commands::Demo(DemoArgs {
            keep,
            output,
            force,
        }) => crate::commands::demo::execute_demo(keep, output, force),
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
            // Opt-in/out write user config only — allow with or without --global.
            if opt_in || opt_out {
                crate::commands::timings::execute_timings(crate::commands::timings::TimingsArgs {
                    global: false,
                    json: false,
                    top: None,
                    days: None,
                    export: None,
                    inner: false,
                    command: None,
                    flame: false,
                    explain: None,
                    prune: false,
                    older_than: None,
                    opt_in,
                    opt_out,
                })
            } else if global {
                let user_config = load_user_config()?;
                crate::state::rollup::execute_timings_global(
                    &user_config.global_rollup,
                    crate::state::rollup::GlobalTimingsArgs {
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
                    },
                )
            } else {
                crate::commands::timings::execute_timings(crate::commands::timings::TimingsArgs {
                    global: false,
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
                    opt_in: false,
                    opt_out: false,
                })
            }
        }
        Commands::Bench(args) => crate::commands::bench::execute_bench(args),
    };

    #[cfg(feature = "usage-metrics")]
    record_command_usage(command_name);

    // Finish self-timing after the host command completes (exit code 0/1).
    #[cfg(feature = "self-timing")]
    {
        let code = if result.is_ok() { 0 } else { 1 };
        timed.finish(code);
    }

    result
}

#[cfg(feature = "usage-metrics")]
fn record_command_usage(command_name: &str) {
    let hook = std::panic::AssertUnwindSafe(|| {
        crate::commands::usage::increment_counter(command_name);
        crate::commands::usage::try_flush();
    });
    if let Err(e) = std::panic::catch_unwind(hook) {
        // Best-effort: debug-level is correct for a panic in a
        // never-fail hook. If a panic happens, the bug is in
        // M7's code; downstream observability (not M7's concern)
        // should be the place to count panics.
        tracing::debug!("Usage metrics hook panicked: {:?}", e);
    }
}

/// Apply global `-C` / `--directory` after parse and before layout/dispatch.
///
/// - `None` / `Some("")` → no-op (git `-C ""` leaves cwd)
/// - whitespace-only → fail-closed (not a directory)
/// - leading `~` / `~/` / `~\` expanded; missing / non-dir → miette
/// - last-wins is clap `Option<String>` (this function sees one path)
pub(crate) fn apply_cli_directory(directory: Option<&str>) -> Result<Option<PathBuf>> {
    let Some(raw) = directory else {
        return Ok(None);
    };
    if raw.is_empty() {
        return Ok(None);
    }
    if raw.trim().is_empty() {
        return Err(miette::miette!("directory {raw:?} is not a directory"));
    }
    let path = crate::platform::expand_leading_tilde(raw)?;
    if !path.exists() {
        return Err(miette::miette!(
            "directory '{}' does not exist",
            path.display()
        ));
    }
    if !path.is_dir() {
        return Err(miette::miette!(
            "path '{}' is not a directory",
            path.display()
        ));
    }
    // `chdir` can resolve aliases that later disappear from `current_dir()`.
    // The passive proposal must qualify the explicit spelling supplied at
    // ingress. Ordinary commands still use the effective cwd after `chdir`.
    let ingress = if path.is_absolute() {
        path.clone()
    } else {
        env::current_dir().map_or_else(|_| path.clone(), |cwd| cwd.join(&path))
    };
    env::set_current_dir(&path)
        .map_err(|e| miette::miette!("failed to change directory to '{}': {e}", path.display()))?;
    Ok(Some(ingress))
}

/// Return true for commands that operate across discovered repos and must not
/// write to the current repo before dispatch.
fn is_global_command(cmd: &Commands) -> bool {
    matches!(
        cmd,
        Commands::Ledger {
            command: LedgerCommands::Status { global: true, .. },
        } | Commands::Timings(TimingsCliArgs { global: true, .. })
    )
}

/// Fixed startup warning on config load failure. Names neither the file nor
/// the parse stage: loader wrapping cannot prove those details. Doctor
/// reports the selected source separately.
const CONFIG_LOAD_FALLBACK_WARN: &str = "Configuration load failed. Using default configuration.";

/// Fixed global rollup warning on user config load failure (mirrors startup).
const GLOBAL_CONFIG_LOAD_FALLBACK_WARN: &str =
    "Global rollup configuration load failed. Using default configuration.";

pub(super) fn load_startup_config(
    layout: &crate::state::layout::Layout,
) -> Result<crate::config::model::Config> {
    migrate_startup_layout(layout)?;
    // DoD-7: warn-then-default on parse failure (same idiom as load_user_config).
    // Do NOT introduce deny_unknown_fields — old configs must keep loading;
    // unknown keys are reported via doctor / serde_ignored (DoD-8).
    match crate::config::load::load_config(layout) {
        Ok(cfg) => Ok(cfg),
        Err(_) => {
            tracing::warn!("{CONFIG_LOAD_FALLBACK_WARN}");
            Ok(Default::default())
        }
    }
}

pub(crate) fn migrate_startup_layout(layout: &crate::state::layout::Layout) -> Result<()> {
    // 0094: migrate + gitignore side-effect live at this seam (not in `state`)
    // so the state crate does not depend on git. On rename we ensure
    // `.ledgerful/` is ignored — finishing an operation the tool started
    // (spec §3.1 / §4 single exception). The stale legacy gitignore line is
    // left in place and only reported by doctor.
    let renamed = layout.migrate_legacy_state_dir()?;
    if renamed {
        match crate::git::ignore::add_to_gitignore(&layout.root, ".ledgerful/") {
            Ok(true) => {
                tracing::info!("Added .ledgerful/ to .gitignore after migrating state directory")
            }
            Ok(false) => {}
            Err(e) => {
                tracing::warn!("Failed to add .ledgerful/ to .gitignore after state migration: {e}")
            }
        }
    }
    Ok(())
}

pub(super) fn load_user_config() -> Result<crate::config::model::Config> {
    // `user_config_dir()` returns the Ledgerful state directory (e.g. `~/.ledgerful`
    // or the value of `LEDGERFUL_CONFIG_HOME`). `Layout::new` expects the repo-root
    // equivalent — i.e. the parent of the state directory — so that it can append
    // `.ledgerful/config.toml` itself. This assumes `LEDGERFUL_CONFIG_HOME` points
    // to a directory whose parent acts as the user-level repo root.
    let config_dir = crate::state::rollup::user_config_dir()?;
    let Some(parent) = config_dir.parent() else {
        return Err(miette::miette!(
            "user config directory '{}' has no parent",
            config_dir.display()
        ));
    };
    let layout = crate::state::layout::Layout::new(
        camino::Utf8Path::from_path(parent)
            .ok_or_else(|| miette::miette!("user config directory parent is not valid UTF-8"))?,
    );
    match crate::config::load::load_config(&layout) {
        Ok(cfg) => Ok(cfg),
        Err(_) => {
            tracing::warn!("{GLOBAL_CONFIG_LOAD_FALLBACK_WARN}");
            Ok(Default::default())
        }
    }
}

fn handle_schema_error(err: miette::Error) -> Result<()> {
    let is_schema_mismatch = if let Some(state_err) = err.downcast_ref::<crate::state::StateError>()
    {
        matches!(state_err, crate::state::StateError::SchemaMismatch)
    } else {
        false
    };

    if is_schema_mismatch && crate::util::term::is_interactive() {
        use inquire::Confirm;
        if let Ok(true) = Confirm::new("Schema mismatch detected. Run 'update --migrate' now?")
            .with_default(true)
            .prompt()
        {
            crate::commands::update::execute_update(true, false, true, false, false, false, false)?;
            return Ok(());
        }
    }
    Err(err)
}

#[cfg(test)]
mod rename_tests {
    use super::*;
    use camino::Utf8Path;
    use std::sync::{Mutex, OnceLock};

    /// Serialize cwd-mutating tests so parallel nextest workers do not race.
    fn cwd_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    #[test]
    fn startup_config_migrates_legacy_state_before_loading() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let legacy = root.join(concat!(".change", "guard"));
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(
            legacy.join("config.toml"),
            "[verify]\ndefault_timeout_secs = 917\n",
        )
        .unwrap();
        let layout = crate::state::layout::Layout::new(root);

        let config = load_startup_config(&layout).unwrap();

        assert_eq!(config.verify.default_timeout_secs, 917);
        assert!(!legacy.exists());
        assert!(layout.config_file().exists());
    }

    /// DoD-1: Design-shaped fixture — legacy dir + gitignore only legacy path.
    /// After migrate, `.ledgerful/` is present in `.gitignore`.
    #[test]
    fn startup_migration_ensures_ledgerful_gitignore() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let legacy = root.join(concat!(".change", "guard"));
        std::fs::create_dir_all(legacy.join("state")).unwrap();
        std::fs::write(legacy.join("state").join("marker"), "x").unwrap();
        // Only the legacy path is ignored (Design shape).
        std::fs::write(
            root.join(".gitignore"),
            format!("target/\n.{}/\n", concat!("change", "guard")),
        )
        .unwrap();

        let layout = crate::state::layout::Layout::new(root);
        let _ = load_startup_config(&layout).unwrap();

        assert!(!legacy.exists());
        assert!(layout.state_dir.exists());
        let gi = std::fs::read_to_string(root.join(".gitignore")).unwrap();
        assert!(
            gi.lines()
                .any(|l| crate::git::ignore::gitignore_patterns_equivalent(l, ".ledgerful/")),
            ".gitignore must contain a .ledgerful/ equivalent after migration; got:\n{gi}"
        );
    }

    /// DoD-1 / R3: repo already ignoring `.ledgerful/` gets no .gitignore write.
    #[test]
    fn startup_migration_no_gitignore_write_when_already_present() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let legacy = root.join(concat!(".change", "guard"));
        std::fs::create_dir_all(&legacy).unwrap();
        let original_gi = "target/\n.ledgerful/\n";
        std::fs::write(root.join(".gitignore"), original_gi).unwrap();

        let layout = crate::state::layout::Layout::new(root);
        let _ = load_startup_config(&layout).unwrap();

        let after = std::fs::read_to_string(root.join(".gitignore")).unwrap();
        assert_eq!(after, original_gi);
    }

    /// DoD-7: malformed config produces a warning (via tracing) and defaults.
    #[test]
    fn startup_config_malformed_uses_defaults_without_panic() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let layout = crate::state::layout::Layout::new(root);
        layout.ensure_state_dir().unwrap();
        std::fs::write(layout.config_file(), "this is not = valid toml {{").unwrap();

        let config = load_startup_config(&layout).unwrap();
        // Defaults: strict is false.
        assert!(!config.core.strict);
    }

    /// DoD-7 (0554): fallback warn is a fixed neutral constant. It names no
    /// file, parse stage or error text, and says default configuration.
    #[test]
    fn config_load_fallback_warn_message_is_fixed_and_neutral() {
        assert_eq!(
            CONFIG_LOAD_FALLBACK_WARN,
            "Configuration load failed. Using default configuration."
        );
        assert_eq!(
            GLOBAL_CONFIG_LOAD_FALLBACK_WARN,
            "Global rollup configuration load failed. Using default configuration."
        );
        for msg in [CONFIG_LOAD_FALLBACK_WARN, GLOBAL_CONFIG_LOAD_FALLBACK_WARN] {
            assert!(!msg.contains(".ledgerful"), "must not name a path: {msg}");
            assert!(!msg.contains("TOML"), "must not name a parse stage: {msg}");
        }
    }

    /// DoD-10: global command path must not rename the legacy state directory.
    /// Invokes the real `run_with` dispatch path (not the rollup builder alone).
    #[test]
    fn global_command_does_not_rename_legacy_state_dir() {
        let _guard = cwd_lock().lock().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let legacy = root.join(concat!(".change", "guard"));
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("marker"), "preserve").unwrap();

        let original = std::env::current_dir().unwrap();
        std::env::set_current_dir(tmp.path()).unwrap();

        let cli = Cli {
            verbose: false,
            quiet: false,
            directory: None,
            command: Commands::Timings(TimingsCliArgs {
                global: true,
                json: true,
                top: None,
                days: None,
                export: None,
                inner: false,
                command: None,
                flame: false,
                explain: None,
                prune: false,
                older_than: None,
                opt_in: false,
                opt_out: false,
            }),
        };
        // May fail for unrelated reasons (no timing data / user config); rename
        // must still not have occurred.
        let _ = run_with(cli);

        std::env::set_current_dir(original).unwrap();

        assert!(
            legacy.exists(),
            "global command must not rename legacy state directory"
        );
        assert!(
            !root.join(".ledgerful").exists()
                || std::fs::read_to_string(legacy.join("marker")).unwrap() == "preserve",
            "legacy marker must remain under the legacy path"
        );
        assert_eq!(
            std::fs::read_to_string(legacy.join("marker")).unwrap(),
            "preserve"
        );
    }
}

#[cfg(test)]
mod apply_cli_directory_tests {
    use super::apply_cli_directory;
    use std::fs;

    #[test]
    fn none_and_empty_are_ok_noops() {
        apply_cli_directory(None).expect("None is a no-op");
        apply_cli_directory(Some("")).expect("empty is a no-op");
    }

    #[test]
    fn whitespace_only_fails_closed() {
        let space = apply_cli_directory(Some(" ")).expect_err("space is not empty");
        assert!(
            space.to_string().contains("not a directory"),
            "whitespace-only must fail closed; got {space}"
        );
        let tab = apply_cli_directory(Some("\t")).expect_err("tab is not empty");
        assert!(
            tab.to_string().contains("not a directory"),
            "tab-only must fail closed; got {tab}"
        );
    }

    #[test]
    fn missing_path_fails_closed() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("does-not-exist-0200");
        let missing_str = missing.to_str().expect("utf-8 temp path");
        let err = apply_cli_directory(Some(missing_str)).expect_err("missing path");
        let msg = err.to_string();
        assert!(
            msg.contains("does not exist") || msg.contains("not a directory"),
            "missing -C path must fail closed; got {msg}"
        );
    }

    #[test]
    fn file_path_is_not_a_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("not-a-dir.txt");
        fs::write(&file, "x").unwrap();
        let err = apply_cli_directory(Some(file.to_str().unwrap())).expect_err("file");
        assert!(
            err.to_string().contains("not a directory"),
            "file -C path must fail closed; got {err}"
        );
    }

    #[test]
    #[serial_test::serial(cwd)]
    fn sets_process_cwd() {
        let original = std::env::current_dir().unwrap();
        let _guard = crate::tests::DirGuard::new(&original);
        let tmp = tempfile::tempdir().unwrap();
        apply_cli_directory(Some(tmp.path().to_str().unwrap())).expect("chdir");
        let after = std::env::current_dir().unwrap();
        let after_canon = fs::canonicalize(&after).unwrap();
        let tmp_canon = fs::canonicalize(tmp.path()).unwrap();
        assert_eq!(
            after_canon, tmp_canon,
            "apply_cli_directory must set cwd; after={after:?}"
        );
    }
}
