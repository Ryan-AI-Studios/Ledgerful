use crate::cli::args::{
    ChangeContextArgs, Cli, Commands, DoctorArgs, GraphCommands, GraphExportFormatArg, ImpactArgs,
    InitArgs, LedgerCommands, ScanArgs,
};
use crate::ledger::types::Category;
use clap::{CommandFactory, Parser};

fn parse(args: &[&str]) -> Commands {
    let mut full = vec!["ledgerful"];
    full.extend_from_slice(args);
    Cli::try_parse_from(full).unwrap().command
}

#[test]
fn search_trigrams_json_is_machine_output() {
    assert!(parse(&["search-trigrams", "led", "--json"]).is_machine_output());
    assert!(!parse(&["search-trigrams", "led"]).is_machine_output());
    assert!(parse(&["bridge", "query", "q", "--json"]).is_machine_output());
    assert!(parse(&["bridge", "query", "--json", "q"]).is_machine_output());
    assert!(!parse(&["bridge", "query", "q"]).is_machine_output());
    assert!(parse(&["bridge", "export", "--json"]).is_machine_output());
    assert!(parse(&["bridge", "export", "--stdout"]).is_machine_output());
    assert!(parse(&["bridge", "export", "-o", "-"]).is_machine_output());
    assert!(!parse(&["bridge", "export"]).is_machine_output());
    assert!(!parse(&["bridge", "export", "--out", "snap.json"]).is_machine_output());
    assert!(
        parse(&["bridge", "query", "q", "--json"])
            .argv_shape()
            .contains("json"),
        "argv_shape must record json: {}",
        parse(&["bridge", "query", "q", "--json"]).argv_shape()
    );
    assert!(
        parse(&["bridge", "query", "configuration", "provenance", "--json"]).is_machine_output(),
        "unquoted two words + --json after tokens is machine"
    );
    assert!(
        parse(&["bridge", "query", "--json", "configuration", "provenance"]).is_machine_output(),
        "unquoted two words + --json before tokens is machine"
    );
    assert!(
        parse(&["bridge", "query", "configuration", "--json", "provenance"]).is_machine_output(),
        "unquoted two words + --json between tokens is machine"
    );
    assert_eq!(
        parse(&["bridge", "query", "configuration", "provenance", "--json"]).argv_shape(),
        "bridge_query|json",
        "query words must not leak into argv_shape"
    );
    assert_eq!(
        parse(&["bridge", "query", "configuration", "--json", "provenance"]).argv_shape(),
        "bridge_query|json",
        "between-tokens query words must not leak into argv_shape"
    );
    let shape = parse(&["search-trigrams", "led", "--json"]).argv_shape();
    assert!(
        shape.contains("json"),
        "argv_shape must record json: {shape}"
    );
}

#[test]
fn machine_mode_selected_for_json_flags() {
    assert!(parse(&["verify", "--json"]).is_machine_output());
    assert!(parse(&["ledger", "status", "--json"]).is_machine_output());
    assert!(parse(&["scan", "--impact", "--json"]).is_machine_output());
    assert!(parse(&["config", "view", "--json"]).is_machine_output());
    assert!(parse(&["search", "foo", "--json"]).is_machine_output());
    assert!(parse(&["search", "foo", "--json-lines"]).is_machine_output());
    assert!(
        Cli::try_parse_from(["ledgerful", "search", "foo", "--json", "--json-lines"]).is_err(),
        "search --json and --json-lines must conflict"
    );
    assert!(parse(&["index", "--check", "--json"]).is_machine_output());
    assert!(parse(&["timings", "--json"]).is_machine_output());
    assert!(parse(&["hotspots", "--json"]).is_machine_output());
    assert!(parse(&["audit", "--json"]).is_machine_output());
    assert!(parse(&["ledger", "audit", "--json"]).is_machine_output());
    assert!(!parse(&["audit"]).is_machine_output());
    assert!(!parse(&["ledger", "audit"]).is_machine_output());
    assert!(parse(&["hotspots", "explain", "src/lib.rs", "--json"]).is_machine_output());
    assert!(parse(&["hotspots", "--json", "explain", "src/lib.rs"]).is_machine_output());
    assert!(!parse(&["hotspots", "explain", "src/lib.rs"]).is_machine_output());
    assert!(parse(&["hotspots", "budget", "--json"]).is_machine_output());
    assert!(!parse(&["hotspots", "budget"]).is_machine_output());
    assert!(
        parse(&["hotspots", "budget", "--json"])
            .argv_shape()
            .contains("json"),
        "{}",
        parse(&["hotspots", "budget", "--json"]).argv_shape()
    );
    match parse(&["hotspots", "explain", "src/lib.rs", "--json"]) {
        Commands::Hotspots { args } => {
            assert!(args.command.as_ref().is_some_and(|c| matches!(
                c,
                crate::cli::HotspotSubcommands::Explain { json: true, .. }
            )),);
            assert!(
                parse(&["hotspots", "explain", "src/lib.rs", "--json"])
                    .argv_shape()
                    .contains("json"),
                "{}",
                parse(&["hotspots", "explain", "src/lib.rs", "--json"]).argv_shape()
            );
        }
        other => panic!("expected explain, got {other:?}"),
    }
    match parse(&["hotspots", "--include", "tests"]) {
        Commands::Hotspots { args } => {
            assert_eq!(args.include, Some(crate::cli::HotspotIncludeScope::Tests));
        }
        other => panic!("expected hotspots, got {other:?}"),
    }
    match parse(&["hotspots", "--include", "docs"]) {
        Commands::Hotspots { args } => {
            assert_eq!(args.include, Some(crate::cli::HotspotIncludeScope::Docs));
        }
        other => panic!("expected hotspots, got {other:?}"),
    }
    match parse(&["hotspots", "--include", "vendor"]) {
        Commands::Hotspots { args } => {
            assert_eq!(args.include, Some(crate::cli::HotspotIncludeScope::Vendor));
        }
        other => panic!("expected hotspots, got {other:?}"),
    }
    assert!(
        Cli::try_parse_from(["ledgerful", "hotspots", "--include", "nope"]).is_err(),
        "--include must only accept tests, docs, or vendor"
    );
    assert!(parse(&["symbols", "--json"]).is_machine_output());
    assert!(!parse(&["symbols"]).is_machine_output());
    assert_eq!(parse(&["symbols"]).command_name(), "symbols");
    assert!(parse(&["surfaces", "--json"]).is_machine_output());
    assert!(!parse(&["surfaces"]).is_machine_output());
    assert_eq!(parse(&["surfaces"]).command_name(), "surfaces");
    assert!(parse(&["review", "HEAD~1..HEAD", "--json"]).is_machine_output());
    assert!(!parse(&["review", "HEAD~1..HEAD"]).is_machine_output());
    assert_eq!(
        parse(&["review", "HEAD~1..HEAD", "--json"]).command_name(),
        "review"
    );
    assert!(parse(&["tour", "--json"]).is_machine_output());
    assert!(!parse(&["tour"]).is_machine_output());
    assert_eq!(parse(&["tour"]).command_name(), "surfaces");
    assert!(parse(&["release", "--json"]).is_machine_output());
    assert!(parse(&["release", "pins", "--json"]).is_machine_output());
    assert!(!parse(&["release"]).is_machine_output());
    assert!(!parse(&["release", "pins"]).is_machine_output());
    assert_eq!(parse(&["release"]).command_name(), "release_pins");
    assert_eq!(parse(&["release", "pins"]).command_name(), "release_pins");
    assert!(
        Cli::try_parse_from(["ledgerful", "symbols", "--limit", "5001"]).is_err(),
        "symbols --limit > 5000 must be rejected"
    );
    assert!(
        Cli::try_parse_from(["ledgerful", "symbols", "--limit", "0"]).is_err(),
        "symbols --limit 0 must be rejected"
    );
    #[cfg(feature = "sync")]
    {
        assert!(!parse(&["sync", "setup"]).is_machine_output());
        assert!(parse(&["sync", "setup", "--json"]).is_machine_output());
        assert!(!parse(&["sync", "status"]).is_machine_output());
        assert!(parse(&["sync", "status", "--json"]).is_machine_output());
        assert!(!parse(&["sync", "run", "--once"]).is_machine_output());
        assert_eq!(parse(&["sync", "setup"]).command_name(), "sync_setup");
        assert_eq!(parse(&["sync", "status"]).command_name(), "sync_status");
        assert!(!parse(&["sync", "cursor"]).is_machine_output());
        assert!(parse(&["sync", "cursor", "--json"]).is_machine_output());
        assert!(!parse(&["sync", "log"]).is_machine_output());
        assert!(parse(&["sync", "log", "--json"]).is_machine_output());
        assert!(!parse(&["sync", "verify", "x.lfbundle"]).is_machine_output());
        assert!(parse(&["sync", "verify", "x.lfbundle", "--json"]).is_machine_output());
    }
    assert!(!parse(&["federate"]).is_machine_output());
    assert!(!parse(&["federate", "status"]).is_machine_output());
    assert!(parse(&["federate", "status", "--json"]).is_machine_output());
    assert!(parse(&["federate", "export", "--json"]).is_machine_output());
    assert!(!parse(&["federate", "export", "--dry-run"]).is_machine_output());
    assert!(parse(&["services", "list", "--preview", "--json"]).is_machine_output());
    assert!(!parse(&["services", "list", "--preview"]).is_machine_output());
    assert!(
        parse(&["services", "list", "--preview"])
            .argv_shape()
            .contains("preview"),
        "{}",
        parse(&["services", "list", "--preview"]).argv_shape()
    );
    #[cfg(feature = "web")]
    {
        assert!(!parse(&["web", "status"]).is_machine_output());
        assert!(parse(&["web", "status", "--json"]).is_machine_output());
        assert!(!parse(&["web", "start"]).is_machine_output());
        assert!(
            Cli::try_parse_from(["ledgerful", "web"]).is_err(),
            "bare web still requires a subcommand"
        );
    }
    #[cfg(feature = "sync")]
    {
        assert!(
            Cli::try_parse_from(["ledgerful", "sync", "cursor", "--json", "--set", "x"]).is_err(),
            "cursor --json --set must conflict"
        );
    }
}

#[test]
fn machine_mode_selected_for_scan_format_json() {
    assert!(parse(&["scan", "--pr", "main...HEAD", "--format", "json"]).is_machine_output());
    assert!(!parse(&["scan", "--pr", "main...HEAD", "--format", "text"]).is_machine_output());
}

#[test]
fn machine_mode_selected_for_mcp() {
    #[cfg(feature = "mcp")]
    {
        assert!(parse(&["mcp"]).is_machine_output());
        assert!(parse(&["mcp", "serve"]).is_machine_output());
        assert!(!parse(&["mcp", "install"]).is_machine_output());
        assert!(parse(&["mcp", "install", "--json"]).is_machine_output());
        assert!(!parse(&["mcp", "uninstall"]).is_machine_output());
        assert!(parse(&["mcp", "uninstall", "--json"]).is_machine_output());
        assert!(!parse(&["mcp", "status"]).is_machine_output());
        assert!(parse(&["mcp", "status", "--json"]).is_machine_output());
        assert_eq!(parse(&["mcp"]).command_name(), "mcp");
        assert_eq!(parse(&["mcp", "serve"]).command_name(), "mcp");
        assert_eq!(parse(&["mcp", "install"]).command_name(), "mcp_install");
        assert_eq!(parse(&["mcp", "uninstall"]).command_name(), "mcp_uninstall");
        assert_eq!(parse(&["mcp", "status"]).command_name(), "mcp_status");
    }
}

#[test]
fn human_commands_not_machine() {
    assert!(!parse(&["doctor"]).is_machine_output());
    assert!(!parse(&["verify"]).is_machine_output());
    assert!(!parse(&["verify", "--signatures"]).is_machine_output());
    assert!(!parse(&["ledger", "status"]).is_machine_output());
    assert!(!parse(&["scan", "--impact"]).is_machine_output());
}

#[test]
fn verify_json_diagnostic_flags_are_machine_output() {
    assert!(parse(&["verify", "--json", "--dry-run"]).is_machine_output());
    assert!(parse(&["verify", "--json", "--health"]).is_machine_output());
    assert!(parse(&["verify", "--json", "--signatures"]).is_machine_output());
    assert!(!parse(&["verify", "--signatures"]).is_machine_output());
}

#[test]
fn export_head_stdout_is_machine_output() {
    assert!(parse(&["export", "head", "--stdout"]).is_machine_output());
    assert!(parse(&["export", "head", "-o", "-"]).is_machine_output());
    assert!(parse(&["export", "head", "--out", "-"]).is_machine_output());
    assert!(!parse(&["export", "head"]).is_machine_output());
    assert!(!parse(&["export", "head", "-o", "head.json"]).is_machine_output());
    assert!(!parse(&["export", "evidence", "--profile", "soc2"]).is_machine_output());
}

#[test]
fn adr_list_json_is_machine_output() {
    assert!(parse(&["ledger", "adr", "list", "--json"]).is_machine_output());
    assert!(!parse(&["ledger", "adr", "list"]).is_machine_output());
    assert!(!parse(&["ledger", "export-provenance"]).is_machine_output());
}

#[test]
fn graph_compact_layer_argv_shape() {
    let compact = parse(&["ledger", "graph", "abc", "--compact"]).argv_shape();
    assert!(
        compact.contains("compact"),
        "argv_shape must record compact: {compact}"
    );
    let layered = parse(&["ledger", "graph", "abc", "--layer", "exact"]).argv_shape();
    assert!(
        layered.contains("layer"),
        "argv_shape must record layer: {layered}"
    );
}

#[test]
fn graph_layer_unknown_value_rejected() {
    let err = Cli::try_parse_from(["ledgerful", "ledger", "graph", "abc", "--layer", "nope"]);
    assert!(err.is_err(), "expected ValueEnum reject, got {err:?}");
}

#[test]
fn bench_fixture_required_unless_compare() {
    let err = Cli::try_parse_from(["ledgerful", "bench"]);
    assert!(err.is_err(), "bench without --fixture must fail clap");
    let cmd = parse(&["bench", "--fixture", "C:\\tmp\\fx", "--json"]);
    assert!(cmd.is_machine_output());
    assert_eq!(cmd.command_name(), "bench");
    assert!(
        cmd.argv_shape().contains("fixture"),
        "argv_shape must record fixture: {}",
        cmd.argv_shape()
    );
}

#[test]
fn bench_unknown_workload_rejected() {
    let err = Cli::try_parse_from([
        "ledgerful",
        "bench",
        "--fixture",
        ".",
        "--workload",
        "hotspots-semantic",
    ]);
    assert!(err.is_err(), "expected ValueEnum reject, got {err:?}");
}

#[test]
fn bench_compare_conflicts_with_fixture() {
    let err = Cli::try_parse_from([
        "ledgerful",
        "bench",
        "--fixture",
        ".",
        "--compare",
        "a.json",
        "b.json",
    ]);
    assert!(
        err.is_err(),
        "expected --compare / --fixture conflict, got {err:?}"
    );
}

#[test]
fn bench_check_parses_without_fixture() {
    let cmd = parse(&["bench", "--json", "--check", "receipt.json"]);
    assert!(cmd.is_machine_output());
    assert!(
        cmd.argv_shape().contains("check"),
        "argv_shape must record check: {}",
        cmd.argv_shape()
    );
}

#[test]
fn bench_without_fixture_compare_or_check_rejected() {
    let err = Cli::try_parse_from(["ledgerful", "bench", "--json"]);
    assert!(
        err.is_err(),
        "bench needs --fixture, --compare or --check: {err:?}"
    );
}

#[test]
fn bench_host_class_is_recorded_in_argv_shape() {
    let cmd = parse(&[
        "bench",
        "--fixture",
        ".",
        "--host-class",
        "local-windows-2026-11",
    ]);
    assert!(
        cmd.argv_shape().contains("host_class"),
        "argv_shape must record host_class: {}",
        cmd.argv_shape()
    );
    let default = parse(&["bench", "--fixture", "."]);
    assert!(
        !default.argv_shape().contains("host_class"),
        "the unspecified default must not be recorded: {}",
        default.argv_shape()
    );
}

#[test]
fn bench_rss_trace_is_recorded_in_argv_shape_only_when_set() {
    let cmd = parse(&[
        "bench",
        "--fixture",
        ".",
        "--rss-trace",
        "output/bench/trace.jsonl",
    ]);
    assert!(
        cmd.argv_shape().contains("rss_trace"),
        "argv_shape must record rss_trace: {}",
        cmd.argv_shape()
    );
    let default = parse(&["bench", "--fixture", "."]);
    assert!(
        !default.argv_shape().contains("rss_trace"),
        "an untraced run must not record rss_trace: {}",
        default.argv_shape()
    );
}

#[rstest::rstest]
#[case("--fixture")]
#[case("--workload")]
#[case("--runs")]
#[case("--output")]
#[case("--host-class")]
#[case("--rss-trace")]
fn bench_check_conflicts_with_run_flags(#[case] flag: &str) {
    let mut argv = vec!["ledgerful", "bench", "--check", "receipt.json", flag];
    match flag {
        "--fixture" | "--output" | "--host-class" | "--rss-trace" => argv.push("x"),
        "--workload" => argv.push("index-cold"),
        "--runs" => argv.push("3"),
        other => panic!("unhandled flag {other}"),
    }
    let err = Cli::try_parse_from(argv);
    assert!(
        err.is_err(),
        "expected --check / {flag} conflict, got {err:?}"
    );
}

#[test]
fn bench_compare_conflicts_with_check() {
    let err = Cli::try_parse_from([
        "ledgerful",
        "bench",
        "--compare",
        "a.json",
        "b.json",
        "--check",
        "c.json",
    ]);
    assert!(
        err.is_err(),
        "expected --compare / --check conflict, got {err:?}"
    );
}

#[test]
fn bench_compare_conflicts_with_host_class() {
    let err = Cli::try_parse_from([
        "ledgerful",
        "bench",
        "--compare",
        "a.json",
        "b.json",
        "--host-class",
        "local-windows-2026-11",
    ]);
    assert!(
        err.is_err(),
        "expected --compare / --host-class conflict, got {err:?}"
    );
}

#[test]
fn bench_compare_conflicts_with_rss_trace() {
    let err = Cli::try_parse_from([
        "ledgerful",
        "bench",
        "--compare",
        "a.json",
        "b.json",
        "--rss-trace",
        "trace.jsonl",
    ]);
    assert!(
        err.is_err(),
        "expected --compare / --rss-trace conflict, got {err:?}"
    );
}

#[test]
fn graph_compact_json_refused() {
    let err = Cli::try_parse_from(["ledgerful", "ledger", "graph", "abc", "--compact", "--json"]);
    assert!(
        err.is_err(),
        "expected --compact --json conflict, got {err:?}"
    );
}

#[test]
fn export_head_argv_shape_stdout_mode() {
    // argv_shape is "export_head|flag1,flag2" with sorted flag names.
    let stdout_shape = parse(&["export", "head", "--stdout"]).argv_shape();
    assert_eq!(stdout_shape, "export_head|stdout");

    let dash_shape = parse(&["export", "head", "-o", "-"]).argv_shape();
    assert_eq!(dash_shape, "export_head|stdout");

    // force is ignored in stdout mode (not recorded).
    let force_stdout = parse(&["export", "head", "--stdout", "--force"]).argv_shape();
    assert_eq!(force_stdout, "export_head|stdout");

    let redundant = parse(&["export", "head", "--stdout", "-o", "-"]).argv_shape();
    assert_eq!(redundant, "export_head|stdout");

    let file_shape = parse(&["export", "head", "-o", "x.json", "--force"]).argv_shape();
    assert_eq!(file_shape, "export_head|force,out");
}

#[test]
fn doctor_json_is_machine_output() {
    assert!(parse(&["doctor", "--json"]).is_machine_output());
    assert!(!parse(&["doctor"]).is_machine_output());
}

#[test]
fn status_json_is_machine_output() {
    assert!(parse(&["status", "--json"]).is_machine_output());
    assert!(!parse(&["status"]).is_machine_output());
    assert_eq!(parse(&["status", "--json"]).command_name(), "status");
}

#[test]
fn dead_code_json_is_machine_output() {
    assert!(parse(&["dead-code", "--json"]).is_machine_output());
    assert!(!parse(&["dead-code"]).is_machine_output());
    assert_eq!(parse(&["dead-code", "--json"]).command_name(), "dead_code");
}

#[test]
fn change_context_json_is_machine_output() {
    assert!(parse(&["change-context", "--json"]).is_machine_output());
    assert!(!parse(&["change-context"]).is_machine_output());
    let cmd = parse(&["change-context", "--json", "--base-ref", "HEAD~1"]);
    assert!(cmd.is_machine_output());
    assert_eq!(cmd.command_name(), "change_context");
}

#[test]
fn session_json_is_machine_output() {
    assert!(parse(&["session", "--json"]).is_machine_output());
    assert!(!parse(&["session"]).is_machine_output());
    assert_eq!(parse(&["session"]).command_name(), "session");
    assert_eq!(parse(&["session", "--json"]).command_name(), "session");
    assert_eq!(parse(&["session", "--json"]).argv_shape(), "session|json");
}

#[test]
fn init_operator_pack_parses_and_argv_shape() {
    let cmd = parse(&["init", "--operator-pack"]);
    match &cmd {
        Commands::Init(InitArgs {
            force,
            enforce,
            operator_pack,
        }) => {
            assert!(!*force);
            assert!(!*enforce);
            assert!(*operator_pack);
        }
        other => panic!("expected Init, got {other:?}"),
    }
    assert_eq!(cmd.argv_shape(), "init|operator_pack");
    let bare = parse(&["init"]);
    match &bare {
        Commands::Init(InitArgs { operator_pack, .. }) => assert!(!*operator_pack),
        other => panic!("expected Init, got {other:?}"),
    }
    assert_eq!(bare.argv_shape(), "init");
}

#[test]
fn configure_json_is_machine_output() {
    assert!(parse(&["configure", "--json"]).is_machine_output());
    assert!(!parse(&["configure"]).is_machine_output());
    assert_eq!(parse(&["configure"]).command_name(), "configure");
    assert_eq!(parse(&["configure", "--json"]).command_name(), "configure");
    assert_eq!(
        parse(&["configure", "--json"]).argv_shape(),
        "configure|json"
    );
    let with_apply = parse(&["configure", "--json", "--apply", "coverage.global"]);
    assert!(with_apply.is_machine_output());
    assert_eq!(with_apply.command_name(), "configure");
}

#[test]
fn paths_comma_and_repeated_parse() {
    // Comma form
    let cli = Cli::try_parse_from([
        "ledgerful",
        "change-context",
        "--paths",
        "src/a.rs,src/b.rs",
    ])
    .expect("comma paths");
    match cli.command {
        Commands::ChangeContext(ChangeContextArgs { paths, .. }) => {
            assert_eq!(paths, vec!["src/a.rs", "src/b.rs"]);
        }
        other => panic!("expected ChangeContext, got {other:?}"),
    }
    // Repeated --paths
    let cli = Cli::try_parse_from([
        "ledgerful",
        "change-context",
        "--paths",
        "src/a.rs",
        "--paths",
        "src/b.rs",
    ])
    .expect("repeated paths");
    match cli.command {
        Commands::ChangeContext(ChangeContextArgs { paths, .. }) => {
            assert_eq!(paths, vec!["src/a.rs", "src/b.rs"]);
        }
        other => panic!("expected ChangeContext, got {other:?}"),
    }
    // Impact flags
    let cli = Cli::try_parse_from([
        "ledgerful",
        "impact",
        "--paths",
        "src/foo.rs",
        "--include-governance",
    ])
    .expect("impact paths");
    match cli.command {
        Commands::Impact(ImpactArgs {
            paths,
            include_governance,
            ..
        }) => {
            assert_eq!(paths, vec!["src/foo.rs"]);
            assert!(include_governance);
        }
        other => panic!("expected Impact, got {other:?}"),
    }
}

#[test]
fn quiet_does_not_imply_machine() {
    // Quiet is a separate state; only --json selects machine mode.
    let cli = Cli::try_parse_from(["ledgerful", "--quiet", "verify"]).unwrap();
    assert!(cli.quiet);
    assert!(!cli.command.is_machine_output());
    let cli_json = Cli::try_parse_from(["ledgerful", "--quiet", "verify", "--json"]).unwrap();
    assert!(cli_json.quiet);
    assert!(cli_json.command.is_machine_output());
}

#[test]
fn ledger_stack_json_is_machine_and_argv_shape() {
    assert!(parse(&["ledger", "stack", "--json"]).is_machine_output());
    assert!(!parse(&["ledger", "stack"]).is_machine_output());
    assert_eq!(parse(&["ledger", "stack"]).argv_shape(), "ledger_stack");
    assert_eq!(
        parse(&["ledger", "stack", "--json"]).argv_shape(),
        "ledger_stack|json"
    );
    match parse(&["ledger", "stack", "--json"]) {
        Commands::Ledger {
            command: LedgerCommands::Stack { json, category },
        } => {
            assert!(json);
            assert!(category.is_none());
        }
        other => panic!("expected ledger stack --json, got {other:?}"),
    }
}

#[test]
fn ledger_stack_json_parses_before_or_after_category() {
    match parse(&["ledger", "stack", "BUGFIX", "--json"]) {
        Commands::Ledger {
            command: LedgerCommands::Stack { json, category },
        } => {
            assert!(json);
            assert_eq!(category, Some(Category::Bugfix));
        }
        other => panic!("expected stack BUGFIX --json, got {other:?}"),
    }
    match parse(&["ledger", "stack", "--json", "BUGFIX"]) {
        Commands::Ledger {
            command: LedgerCommands::Stack { json, category },
        } => {
            assert!(json);
            assert_eq!(category, Some(Category::Bugfix));
        }
        other => panic!("expected stack --json BUGFIX, got {other:?}"),
    }
}

#[cfg(feature = "daemon")]
#[test]
fn daemon_about_names_lsp_and_stdio_on_first_line() {
    let cmd = Cli::command();
    let daemon = cmd.find_subcommand("daemon").expect("daemon subcommand");
    let about = daemon
        .get_about()
        .map(|s| s.to_string())
        .unwrap_or_default();
    assert!(about.contains("LSP"), "about={about}");
    assert!(about.contains("stdio"), "about={about}");
    assert!(!about.to_lowercase().contains("background daemon"));
    let interval = daemon
        .get_arguments()
        .find(|a| a.get_id() == "interval")
        .expect("interval arg");
    let help = interval
        .get_help()
        .map(|s| s.to_string())
        .unwrap_or_default();
    assert!(help.contains("unused"), "interval help={help}");
}

fn rendered_about(cmd: &clap::Command) -> String {
    let about = cmd.get_about().map(|s| s.to_string()).unwrap_or_default();
    let long = cmd
        .get_long_about()
        .map(|s| s.to_string())
        .unwrap_or_default();
    format!("{about}\n{long}")
}

fn about_line(cmd: &clap::Command) -> String {
    cmd.get_about().map(|s| s.to_string()).unwrap_or_default()
}

#[test]
fn help_status_about_is_ledger_pending() {
    let status = Cli::command()
        .find_subcommand("status")
        .expect("status")
        .clone();
    assert_eq!(
        about_line(&status),
        "Ledger pending and drift, same bytes as ledger status --json or --compact. Not git status and not doctor."
    );
}

#[test]
fn help_audit_about_is_ledger_velocity() {
    let cmd = Cli::command();
    let expected =
        "Ledger velocity and entity churn. Not dependencies audit and not a vulnerability scan.";
    let audit = cmd.find_subcommand("audit").expect("audit").clone();
    assert_eq!(about_line(&audit), expected);
    let ledger = cmd.find_subcommand("ledger").expect("ledger").clone();
    let ledger_audit = ledger.find_subcommand("audit").expect("ledger audit");
    assert_eq!(about_line(ledger_audit), expected);
}

#[test]
fn help_dependencies_audit_about_is_osv_import() {
    let cmd = Cli::command();
    let dependencies = cmd
        .find_subcommand("dependencies")
        .expect("dependencies")
        .clone();
    let audit = dependencies
        .find_subcommand("audit")
        .expect("dependencies audit");
    assert_eq!(
        about_line(audit),
        "Import an OSV-Scanner JSON report. Does not run a scanner. Not ledgerful audit."
    );
}

#[test]
fn help_graph_and_search_trigrams_stay() {
    let cmd = Cli::command();
    let graph = cmd.find_subcommand("graph").expect("graph").clone();
    let graph_help = rendered_about(&graph);
    assert!(
        graph_help.contains("not ledger graph"),
        "graph help={graph_help}"
    );
    let trigrams = cmd
        .find_subcommand("search-trigrams")
        .expect("search-trigrams")
        .clone();
    assert!(trigrams.is_hide_set());
    assert!(
        about_line(&trigrams).contains("trigram"),
        "search-trigrams about={}",
        about_line(&trigrams)
    );
}

#[test]
fn ledger_stack_quiet_does_not_imply_machine() {
    let cli = Cli::try_parse_from(["ledgerful", "--quiet", "ledger", "stack"]).unwrap();
    assert!(cli.quiet);
    assert!(!cli.command.is_machine_output());
}

/// 0174-B: doctor --full parses; argv_shape includes full.
#[test]
fn doctor_full_flag_parses_and_argv_shape() {
    let cli = Cli::try_parse_from(["ledgerful", "doctor", "--full"]).expect("parse --full");
    match cli.command {
        Commands::Doctor(DoctorArgs {
            json,
            apply_hook_refresh,
            dry_run,
            full,
            fix,
            yes,
        }) => {
            assert!(!json);
            assert!(!apply_hook_refresh);
            assert!(!dry_run);
            assert!(full);
            assert!(!fix);
            assert!(!yes);
        }
        other => panic!("expected Doctor, got {other:?}"),
    }
    let shape = Cli::try_parse_from(["ledgerful", "doctor", "--full", "--json"])
        .unwrap()
        .command
        .argv_shape();
    assert!(
        shape.contains("full"),
        "argv_shape must include full: {shape}"
    );
    assert!(
        shape.contains("json"),
        "argv_shape must include json: {shape}"
    );
}

/// 0226 clap matrix: `--fix` / `--yes` / `--dry-run` / hook-refresh.
#[test]
fn doctor_fix_clap_matrix() {
    assert!(
        Cli::try_parse_from(["ledgerful", "doctor", "--dry-run"]).is_err(),
        "--dry-run requires --fix or --apply-hook-refresh"
    );
    assert!(
        Cli::try_parse_from(["ledgerful", "doctor", "--fix", "--apply-hook-refresh"]).is_err(),
        "--fix conflicts with --apply-hook-refresh"
    );
    assert!(
        Cli::try_parse_from(["ledgerful", "doctor", "--yes"]).is_err(),
        "--yes requires --fix"
    );
    Cli::try_parse_from(["ledgerful", "doctor", "--fix", "--dry-run"]).expect("--fix --dry-run");
    Cli::try_parse_from(["ledgerful", "doctor", "--json", "--fix", "--dry-run"])
        .expect("--json + --fix --dry-run allowed");
    Cli::try_parse_from(["ledgerful", "doctor", "--apply-hook-refresh", "--dry-run"])
        .expect("--apply-hook-refresh --dry-run");
    let json_refresh =
        Cli::try_parse_from(["ledgerful", "doctor", "--json", "--apply-hook-refresh"]);
    assert!(
        json_refresh.is_ok(),
        "--json + --apply-hook-refresh still parses; execute_doctor rejects without --dry-run"
    );
    Cli::try_parse_from([
        "ledgerful",
        "doctor",
        "--json",
        "--apply-hook-refresh",
        "--dry-run",
    ])
    .expect("--json + --apply-hook-refresh --dry-run parses for hookRefreshPreview");
    let cli = Cli::try_parse_from(["ledgerful", "doctor", "--fix", "--yes"]).expect("--fix --yes");
    match cli.command {
        Commands::Doctor(DoctorArgs {
            fix, yes, dry_run, ..
        }) => {
            assert!(fix);
            assert!(yes);
            assert!(!dry_run);
        }
        other => panic!("expected Doctor, got {other:?}"),
    }
    let shape = Cli::try_parse_from(["ledgerful", "doctor", "--fix", "--dry-run"])
        .unwrap()
        .command
        .argv_shape();
    assert!(shape.contains("fix"), "{shape}");
    assert!(shape.contains("dry-run"), "{shape}");
}

#[test]
fn re_sign_all_flag_parses() {
    let cli = Cli::try_parse_from(["ledgerful", "ledger", "re-sign", "--all", "--dry-run"])
        .expect("--all must parse");
    match cli.command {
        Commands::Ledger {
            command:
                LedgerCommands::ReSign {
                    all,
                    all_invalid,
                    tx,
                    dry_run,
                    yes,
                },
        } => {
            assert!(all);
            assert!(!all_invalid);
            assert!(tx.is_none());
            assert!(dry_run);
            assert!(!yes);
        }
        other => panic!("expected ReSign, got {other:?}"),
    }
}

#[test]
fn re_sign_all_conflicts_with_all_invalid_and_tx() {
    assert!(
        Cli::try_parse_from(["ledgerful", "ledger", "re-sign", "--all", "--all-invalid",]).is_err(),
        "--all must conflict with --all-invalid"
    );
    assert!(
        Cli::try_parse_from(["ledgerful", "ledger", "re-sign", "--all", "--tx", "abc"]).is_err(),
        "--all must conflict with --tx"
    );
    assert!(
        Cli::try_parse_from([
            "ledgerful",
            "ledger",
            "re-sign",
            "--all-invalid",
            "--tx",
            "abc",
        ])
        .is_err(),
        "--all-invalid must conflict with --tx"
    );
}

#[test]
fn scan_mode_docs_requires_impact_and_rejects_unknown() {
    use crate::cli::args::ScanImpactMode;
    let err = Cli::try_parse_from(["ledgerful", "scan", "--mode", "fast"])
        .expect_err("--mode fast must be clap-rejected")
        .to_string();
    assert!(
        err.contains("invalid value") || err.contains("possible values") || err.contains("fast"),
        "expected ValueEnum reject, got {err}"
    );

    let parsed = Cli::try_parse_from(["ledgerful", "scan", "--impact", "--mode", "docs"])
        .expect("scan --impact --mode docs");
    match parsed.command {
        Commands::Scan(ScanArgs {
            impact, mode, full, ..
        }) => {
            assert!(impact);
            assert!(matches!(mode, Some(ScanImpactMode::Docs)));
            assert!(!full);
        }
        other => panic!("expected Scan, got {other:?}"),
    }

    let with_full =
        Cli::try_parse_from(["ledgerful", "scan", "--impact", "--mode", "docs", "--full"])
            .expect("scan --impact --mode docs --full");
    match with_full.command {
        Commands::Scan(ScanArgs { full, mode, .. }) => {
            assert!(full);
            assert!(matches!(mode, Some(ScanImpactMode::Docs)));
        }
        other => panic!("expected Scan, got {other:?}"),
    }

    // `--mode docs` without `--impact` parses; execute rejects with miette
    // before gitScan (see validate_mode_requires_impact).
    let no_impact = Cli::try_parse_from(["ledgerful", "scan", "--mode", "docs"])
        .expect("parse succeeds; execute requires --impact");
    match no_impact.command {
        Commands::Scan(ScanArgs { impact, mode, .. }) => {
            assert!(!impact);
            assert!(matches!(mode, Some(ScanImpactMode::Docs)));
        }
        other => panic!("expected Scan, got {other:?}"),
    }
    assert_eq!(
        parse(&["scan", "--impact", "--mode", "docs"]).argv_shape(),
        "scan|impact,mode"
    );
}

#[test]
fn graph_export_format_required() {
    let bare = Cli::try_parse_from(["ledgerful", "graph"]);
    assert!(bare.is_err(), "bare graph must not default to export");
    let missing = Cli::try_parse_from(["ledgerful", "graph", "export"]);
    let err = missing.expect_err("format is required").to_string();
    assert!(
        err.to_ascii_lowercase().contains("format"),
        "missing --format should name the flag, got {err}"
    );
}

#[test]
fn graph_export_limit_range_rejects_0_and_1001() {
    for bad in ["0", "1001"] {
        let err = Cli::try_parse_from([
            "ledgerful",
            "graph",
            "export",
            "--format",
            "graphml",
            "--limit",
            bad,
        ]);
        assert!(err.is_err(), "--limit {bad} must be a clap error");
    }
    match parse(&["graph", "export", "--format", "graphml", "--limit", "1"]) {
        Commands::Graph {
            command: GraphCommands::Export(args),
        } => {
            assert_eq!(args.limit, 1);
            assert_eq!(args.format, GraphExportFormatArg::Graphml);
            assert!(args.depth.is_none());
        }
        other => panic!("expected graph export, got {other:?}"),
    }
    match parse(&["graph", "export", "--format", "cypher", "--limit", "1000"]) {
        Commands::Graph {
            command: GraphCommands::Export(args),
        } => {
            assert_eq!(args.limit, 1000);
            assert_eq!(args.format, GraphExportFormatArg::Cypher);
        }
        other => panic!("expected graph export, got {other:?}"),
    }
}

#[test]
fn graph_path_records_from_to_and_optional_relation() {
    match parse(&["graph", "path", "--from", "a", "--to", "b"]) {
        Commands::Graph {
            command: GraphCommands::Path(args),
        } => {
            assert_eq!(args.from, "a");
            assert_eq!(args.to, "b");
            assert!(args.relation.is_none());
        }
        other => panic!("expected graph path, got {other:?}"),
    }
    let parsed = parse(&["graph", "path", "--from", "a", "--to", "b"]);
    assert_eq!(parsed.command_name(), "graph_path");
    assert!(!parsed.is_machine_output());
    assert_eq!(parsed.argv_shape(), "graph_path|from,to");
    let shaped = parse(&[
        "graph",
        "path",
        "--relation",
        "calls",
        "--from",
        "a",
        "--to",
        "b",
    ]);
    assert_eq!(shaped.argv_shape(), "graph_path|from,relation,to");
    assert!(Cli::try_parse_from(["ledgerful", "graph", "path"]).is_err());
}

#[test]
fn graph_export_command_name() {
    let parsed = parse(&["graph", "export", "--format", "graphml"]);
    assert_eq!(parsed.command_name(), "graph_export");
    assert!(!parsed.is_machine_output());
    assert_eq!(parsed.argv_shape(), "graph_export|format");
    let shaped = parse(&[
        "graph",
        "export",
        "--format",
        "cypher",
        "--limit",
        "1",
        "--entity",
        "a",
        "--depth",
        "0",
        "--output",
        "out.graphml",
    ]);
    assert_eq!(
        shaped.argv_shape(),
        "graph_export|depth,entity,format,limit,output"
    );
    match shaped {
        Commands::Graph {
            command: GraphCommands::Export(args),
        } => {
            assert_eq!(args.depth, Some(0));
            assert_eq!(args.entity.as_deref(), Some("a"));
        }
        other => panic!("expected graph export, got {other:?}"),
    }
}

#[test]
#[allow(non_snake_case)]
fn graph_export_help__names_knowledge_graph() {
    let mut cmd = Cli::command();
    let long_help = cmd.render_long_help().to_string();
    assert!(
        long_help.contains("knowledge graph"),
        "root help should name the knowledge graph"
    );
    let graph = cmd.find_subcommand_mut("graph").expect("graph subcommand");
    let graph_help = graph.render_long_help().to_string();
    assert!(graph_help.contains("knowledge graph"));
    assert!(
        graph_help.contains("not ledger graph"),
        "graph help must say this is not ledger graph, got {graph_help}"
    );
}

#[test]
fn baseline_json_is_machine_output() {
    for argv in [
        vec!["baseline", "create", "base1", "--json"],
        vec!["baseline", "list", "--json"],
        vec!["baseline", "show", "base1", "--json"],
        vec!["baseline", "compare", "base1", "--json"],
    ] {
        assert!(
            parse(&argv).is_machine_output(),
            "expected machine output for {argv:?}"
        );
        let mut human = argv.clone();
        human.retain(|a| *a != "--json");
        assert!(
            !parse(&human).is_machine_output(),
            "expected human output for {human:?}"
        );
    }
}

#[test]
fn architecture_check_json_is_machine_output() {
    assert!(parse(&["architecture", "check", "--json"]).is_machine_output());
    assert!(!parse(&["architecture", "check"]).is_machine_output());
    assert!(
        parse(&[
            "architecture",
            "check",
            "--config",
            "rules.toml",
            "--baseline",
            "before",
            "--json",
            "--fail",
        ])
        .is_machine_output()
    );
}

#[test]
fn architecture_check_command_name() {
    assert_eq!(
        parse(&["architecture", "check"]).command_name(),
        "architecture_check"
    );
}

#[test]
fn architecture_check_argv_shapes() {
    assert_eq!(
        parse(&["architecture", "check"]).argv_shape().trim(),
        "architecture_check"
    );
    assert_eq!(
        parse(&[
            "architecture",
            "check",
            "--baseline",
            "before",
            "--fail",
            "--json"
        ])
        .argv_shape()
        .trim(),
        "architecture_check|baseline,fail,json",
    );
    assert_eq!(
        parse(&[
            "architecture",
            "check",
            "--config",
            "rules.toml",
            "--baseline",
            "before",
            "--fail",
            "--json"
        ])
        .argv_shape()
        .trim(),
        "architecture_check|baseline,config,fail,json",
    );
}

#[test]
fn architecture_propose_metadata_tracks_flag_names_only() {
    let required = [
        "architecture",
        "propose",
        "--from",
        "caller.rs",
        "--to",
        "target.rs",
        "--kind",
        "fileCall",
        "--head",
        "0123456789012345678901234567890123456789",
    ];
    let prepare = parse(&required);
    assert!(prepare.is_machine_output());
    assert_eq!(prepare.command_name(), "architecture_propose");
    assert_eq!(
        prepare.argv_shape(),
        "architecture_propose|from,head,kind,to"
    );

    let replay = parse(&[&required[..], &["--context", "candidate", "--json"]].concat());
    assert!(replay.is_machine_output());
    assert_eq!(replay.command_name(), "architecture_propose");
    assert_eq!(
        replay.argv_shape(),
        "architecture_propose|context,from,head,json,kind,to"
    );
}

#[test]
fn architecture_requires_subcommand() {
    assert!(Cli::try_parse_from(["ledgerful", "architecture"]).is_err());
}

#[test]
fn baseline_command_names() {
    assert_eq!(
        parse(&["baseline", "create", "x"]).command_name(),
        "baseline_create"
    );
    assert_eq!(parse(&["baseline", "list"]).command_name(), "baseline_list");
    assert_eq!(
        parse(&["baseline", "show", "x"]).command_name(),
        "baseline_show"
    );
    assert_eq!(
        parse(&["baseline", "compare", "x"]).command_name(),
        "baseline_compare"
    );
}

#[test]
fn baseline_argv_shapes() {
    let compare = parse(&[
        "baseline",
        "compare",
        "x",
        "--json",
        "--all",
        "--fail-on-regression",
    ]);
    let shape = compare.argv_shape();
    for expected in ["json", "all", "fail_on_regression"] {
        assert!(
            shape.contains(expected),
            "shape missing {expected}: {shape}"
        );
    }
    let list = parse(&["baseline", "list", "--json"]);
    assert_eq!(list.argv_shape().trim(), "baseline_list|json");
    let create = parse(&["baseline", "create", "x"]);
    assert_eq!(create.argv_shape().trim(), "baseline_create");
}

#[test]
fn baseline_requires_subcommand() {
    assert!(Cli::try_parse_from(["ledgerful", "baseline"]).is_err());
}

#[test]
fn baseline_help_states_immutability_limits_and_exit_contract() {
    use clap::CommandFactory;
    let mut cmd = Cli::command();
    let help = cmd
        .find_subcommand_mut("baseline")
        .expect("baseline subcommand")
        .render_long_help()
        .to_string();
    for needle in [
        "refuse-overwrite",
        "not tamper-evident",
        "--include-ledger",
        "not a pass",
    ] {
        assert!(
            help.contains(needle),
            "baseline --help must state `{needle}`: {help}"
        );
    }
}

/// 0854: the log of a command that goes on running keeps the time.
#[test]
fn servers_and_watch_are_long_running() {
    let is_long_running = |args: &[&str]| parse(args).is_long_running();
    assert!(is_long_running(&["watch"]));
    #[cfg(feature = "mcp")]
    assert!(is_long_running(&["mcp"]));
    #[cfg(feature = "web")]
    assert!(is_long_running(&["web", "start"]));
    #[cfg(feature = "viz-server")]
    assert!(is_long_running(&["viz-server"]));
    assert!(!is_long_running(&["impact"]));
    assert!(!is_long_running(&["change-context"]));
}
