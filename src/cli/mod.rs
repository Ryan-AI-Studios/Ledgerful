pub mod args;
pub mod category_parser;
pub mod dispatch;
pub mod free_text;

pub use args::*;
pub use category_parser::{CATEGORY_LONG_HELP, CategoryValueParser};
pub use dispatch::run_with;

/// `true` when `--quiet`/`-q` or `LEDGERFUL_QUIET=1` (or `true`) is set.
///
/// Shared by logging (`main`) and doctor human progressive disclosure (0174-G)
/// so the env var is not logging-only.
pub fn resolve_quiet(cli_quiet: bool) -> bool {
    if cli_quiet {
        return true;
    }
    std::env::var("LEDGERFUL_QUIET")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

#[cfg(test)]
mod resolve_quiet_tests {
    use super::resolve_quiet;

    #[test]
    fn resolve_quiet_cli_flag_wins() {
        assert!(resolve_quiet(true));
    }

    #[test]
    fn resolve_quiet_without_flag_respects_env_absence() {
        // When LEDGERFUL_QUIET is unset, cli_quiet=false → false.
        // Do not force-unset env (may be set by agent harness); only assert
        // flag path and that false is returned when env is empty-ish.
        let from_env = std::env::var("LEDGERFUL_QUIET").ok();
        if from_env
            .as_ref()
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false)
        {
            assert!(resolve_quiet(false));
        } else {
            assert!(!resolve_quiet(false));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::bridge::BridgeCommands;
    use crate::gemini::modes::GeminiMode;
    use clap::{CommandFactory, Parser};

    /// Run clap Command-tree work on a 32 MiB stack thread.
    /// Windows PE default stack overflows on `Cli::command().debug_assert()`
    /// after 0043 expanded Timings + argv_shape matching (independent of
    /// RUST_MIN_STACK, which does not always resize the main thread).
    fn on_large_stack<F, R>(f: F) -> R
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        std::thread::Builder::new()
            .stack_size(32 * 1024 * 1024)
            .name("clap-large-stack".into())
            .spawn(f)
            .expect("spawn clap test thread")
            .join()
            .expect("clap test thread panicked")
    }

    #[test]
    fn command_debug_assert() {
        // clap baseline contract test: ensures no struct/enum definition issues
        on_large_stack(|| {
            Cli::command().debug_assert();
        });
    }

    #[test]
    fn global_help_contains_ledgerful() {
        on_large_stack(|| {
            let mut cmd = Cli::command();
            let mut buf = Vec::new();
            cmd.write_help(&mut buf).unwrap();
            let help = String::from_utf8(buf).unwrap();
            assert!(
                help.contains("Ledgerful"),
                "global help must mention Ledgerful"
            );
            assert!(
                help.contains("scan"),
                "global help must list scan subcommand"
            );
            assert!(
                help.contains("ledger"),
                "global help must list ledger subcommand"
            );
        });
    }

    fn root_help_commands_block(help: &str) -> &str {
        let start = help
            .find("Commands:")
            .unwrap_or_else(|| panic!("root help must contain Commands:; got {help}"));
        let rest = &help[start..];
        let options = rest.find("Options:").unwrap_or_else(|| {
            panic!("root help must contain Options: after Commands:; got {help}")
        });
        &rest[..options]
    }

    fn root_help_command_row_name(line: &str) -> Option<&str> {
        line.split_whitespace().next()
    }

    fn assert_gated_surfaces_omitted_from_commands(help: &str) {
        let commands = root_help_commands_block(help);
        for hidden in ["services", "deploy", "observability"] {
            let listed = commands
                .lines()
                .any(|line| root_help_command_row_name(line) == Some(hidden));
            assert!(
                !listed,
                "Commands block must omit {hidden}; commands={commands:?}"
            );
        }
        for visible in [
            "surfaces",
            "security",
            "data-models",
            "status",
            "doctor",
            "search",
        ] {
            let listed = commands
                .lines()
                .any(|line| root_help_command_row_name(line) == Some(visible));
            assert!(
                listed,
                "Commands block must still list {visible}; commands={commands:?}"
            );
        }
        const MARKER: &str = "Gated or empty:";
        let options_start = help
            .find("Options:")
            .unwrap_or_else(|| panic!("root help must have Options:; got {help}"));
        let marker_pos = help
            .find(MARKER)
            .unwrap_or_else(|| panic!("root after_help must contain {MARKER:?}; got {help}"));
        assert!(
            marker_pos > options_start,
            "{MARKER} must follow Options:; got {help}"
        );
        let after = &help[marker_pos..];
        for name in ["services", "deploy", "observability"] {
            assert!(
                after.contains(name),
                "after_help must name {name}; after={after:?}"
            );
        }
        assert!(
            after.contains("ledgerful surfaces"),
            "after_help must point at ledgerful surfaces; after={after:?}"
        );
    }

    #[test]
    fn gated_surfaces_hidden_from_root_help() {
        on_large_stack(|| {
            let err = Cli::try_parse_from(["ledgerful", "--help"])
                .expect_err("--help should trigger clap DisplayHelp")
                .to_string();
            assert_gated_surfaces_omitted_from_commands(&err);

            let cmd = Cli::command();
            for (name, hidden) in [
                ("services", true),
                ("deploy", true),
                ("observability", true),
                ("surfaces", false),
                ("security", false),
                ("data-models", false),
                ("status", false),
            ] {
                let sub = cmd
                    .get_subcommands()
                    .find(|c| c.get_name() == name)
                    .unwrap_or_else(|| panic!("missing subcommand {name}"));
                assert_eq!(
                    sub.is_hide_set(),
                    hidden,
                    "is_hide_set({name}) expected {hidden}"
                );
            }
        });
    }

    #[test]
    fn gated_surfaces_hidden_from_root_help_short() {
        on_large_stack(|| {
            let err = Cli::try_parse_from(["ledgerful", "-h"])
                .expect_err("-h should trigger clap DisplayHelp")
                .to_string();
            assert!(
                err.contains("Gated or empty:"),
                "short help must include after_help marker; got {err}"
            );
            assert_gated_surfaces_omitted_from_commands(&err);
        });
    }

    #[test]
    fn scan_help_is_valid() {
        let result = Cli::try_parse_from(["ledgerful", "scan", "--help"]);
        assert!(
            result.is_err(),
            "--help should trigger clap's special error (success path)"
        );
        let err = result.unwrap_err().to_string();
        assert!(err.contains("scan"), "scan help must mention scan");
        assert!(err.contains("--impact"), "scan help must mention --impact");
    }

    #[test]
    fn ledger_status_help_is_valid() {
        let result = Cli::try_parse_from(["ledgerful", "ledger", "status", "--help"]);
        assert!(
            result.is_err(),
            "--help should trigger clap's special error"
        );
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("status"),
            "ledger status help must mention status"
        );
        assert!(
            err.contains("--compact"),
            "ledger status help must mention --compact"
        );
    }

    #[test]
    fn alias_out_for_viz_output() {
        let cli = Cli::try_parse_from(["ledgerful", "viz", "--out", "output.html"]).unwrap();
        match cli.command {
            Commands::Viz(VizArgs { output, .. }) => {
                assert_eq!(output.as_deref(), Some("output.html"));
            }
            _ => panic!("expected Viz command"),
        }
    }

    #[test]
    fn alias_output_dir_for_adr_export() {
        let cli = Cli::try_parse_from([
            "ledgerful",
            "ledger",
            "adr",
            "export",
            "--output-dir",
            "docs/decisions",
        ])
        .unwrap();
        match cli.command {
            Commands::Ledger { command } => match command {
                LedgerCommands::Adr { command } => match command {
                    AdrSubcommands::Export { output, .. } => {
                        assert_eq!(output, "docs/decisions");
                    }
                    _ => panic!("expected Export subcommand"),
                },
                _ => panic!("expected Adr subcommand"),
            },
            _ => panic!("expected Ledger command"),
        }
    }

    #[test]
    fn update_visible_alias_upgrade() {
        let cli = Cli::try_parse_from(["ledgerful", "upgrade", "--dry-run"]).unwrap();
        match cli.command {
            Commands::Update(UpdateArgs { dry_run, .. }) => {
                assert!(
                    dry_run,
                    "upgrade alias must map to Update with dry_run true"
                );
            }
            _ => panic!("expected Update command via upgrade alias"),
        }
    }

    #[test]
    fn alias_config_show_parses_as_view() {
        let cli = Cli::try_parse_from(["ledgerful", "config", "show"]).unwrap();
        match cli.command {
            Commands::Config { command } => match command {
                ConfigCommands::View { .. } => {}
                other => panic!("expected ConfigCommands::View, got {other:?}"),
            },
            _ => panic!("expected Config command"),
        }
    }

    #[test]
    fn primary_config_view_still_parses() {
        let cli = Cli::try_parse_from(["ledgerful", "config", "view"]).unwrap();
        match cli.command {
            Commands::Config { command } => match command {
                ConfigCommands::View { .. } => {}
                other => panic!("expected ConfigCommands::View, got {other:?}"),
            },
            _ => panic!("expected Config command"),
        }
    }

    #[test]
    fn alias_policy_evaluate_parses_as_check() {
        let cli = Cli::try_parse_from(["ledgerful", "policy", "evaluate"]).unwrap();
        match cli.command {
            Commands::Policy { command } => {
                let Some(PolicyCommands::Check { .. }) = command else {
                    panic!("expected Some(PolicyCommands::Check), got {command:?}");
                };
            }
            _ => panic!("expected Policy command"),
        }
    }

    #[test]
    fn primary_policy_check_still_parses() {
        let cli = Cli::try_parse_from(["ledgerful", "policy", "check"]).unwrap();
        match cli.command {
            Commands::Policy { command } => {
                let Some(PolicyCommands::Check { .. }) = command else {
                    panic!("expected Some(PolicyCommands::Check), got {command:?}");
                };
            }
            _ => panic!("expected Policy command"),
        }
    }

    #[test]
    fn alias_gate_status_parses_as_mode_not_top_level_status() {
        let cli = Cli::try_parse_from(["ledgerful", "gate", "status"]).unwrap();
        match cli.command {
            Commands::Gate { command } => {
                let Some(GateCommands::Mode { mode, .. }) = command else {
                    panic!("expected Some(GateCommands::Mode), got {command:?}");
                };
                assert!(mode.is_none(), "bare gate status should not set mode");
            }
            Commands::Status(StatusArgs { .. }) => {
                panic!("gate status must not parse as top-level Status")
            }
            _ => panic!("expected Gate command"),
        }
    }

    #[test]
    fn primary_gate_mode_still_parses() {
        let cli = Cli::try_parse_from(["ledgerful", "gate", "mode"]).unwrap();
        match cli.command {
            Commands::Gate { command } => {
                let Some(GateCommands::Mode { .. }) = command else {
                    panic!("expected Some(GateCommands::Mode), got {command:?}");
                };
            }
            _ => panic!("expected Gate command"),
        }
    }

    // --- 0179: bare parent default subcommands (safe read-only) ---

    #[test]
    fn bare_parent_defaults_parse_ok() {
        for parent in [
            "dependencies",
            "policy",
            "gate",
            "ci",
            "deploy",
            "federate",
            "services",
            "release",
        ] {
            let cli = Cli::try_parse_from(["ledgerful", parent]).unwrap_or_else(|e| {
                panic!("bare `{parent}` must parse without missing-subcommand: {e}")
            });
            // Sanity: parsed command group matches parent name prefix.
            let name = cli.command.command_name();
            assert!(
                name.starts_with(parent) || name == parent || name.contains(parent),
                "bare `{parent}` command_name={name}"
            );
        }
        #[cfg(feature = "mcp")]
        {
            let cli = Cli::try_parse_from(["ledgerful", "mcp"]).unwrap_or_else(|e| {
                panic!("bare `mcp` must parse without missing-subcommand: {e}")
            });
            let name = cli.command.command_name();
            assert!(
                name.starts_with("mcp") || name == "mcp" || name.contains("mcp"),
                "bare `mcp` command_name={name}"
            );
        }
    }

    #[test]
    fn bare_gate_defaults_to_mode_show_never_set() {
        let cli = Cli::try_parse_from(["ledgerful", "gate"]).expect("bare gate parses");
        match cli.command {
            Commands::Gate { command: None } => {
                // Outer None is the bare default; resolve path uses Mode { mode: None }.
            }
            Commands::Gate {
                command: Some(GateCommands::Mode { mode: Some(_) }),
            } => panic!("bare gate must never parse as mode-set"),
            other => panic!("expected Gate {{ command: None }}, got {other:?}"),
        }
        assert_eq!(
            Cli::try_parse_from(["ledgerful", "gate"])
                .expect("parse")
                .command
                .command_name(),
            "gate_mode_show"
        );
        // Explicit set still works.
        let set = Cli::try_parse_from(["ledgerful", "gate", "mode", "enforce"]).expect("set");
        assert_eq!(set.command.command_name(), "gate_mode_set");
    }

    #[test]
    fn bare_federate_defaults_to_status_not_export() {
        let cli = Cli::try_parse_from(["ledgerful", "federate"]).expect("bare federate");
        assert_eq!(cli.command.command_name(), "federate_status");
        match &cli.command {
            Commands::Federate { command: None } => {}
            Commands::Federate {
                command: Some(FederateCommands::Export { .. }),
            } => panic!("bare federate must not default to Export (writes)"),
            other => panic!("expected Federate {{ command: None }}, got {other:?}"),
        }
        // Explicit export still available.
        let exp = Cli::try_parse_from(["ledgerful", "federate", "export"]).expect("export");
        assert_eq!(exp.command.command_name(), "federate_export");
    }

    #[test]
    fn federate_export_preview_flags_parse_and_conflict_with_out() {
        let json = Cli::try_parse_from(["ledgerful", "federate", "export", "--json"])
            .expect("export --json");
        match json.command {
            Commands::Federate {
                command:
                    Some(FederateCommands::Export {
                        json: true, limit, ..
                    }),
            } => assert_eq!(limit, 200),
            other => panic!("expected Export json, got {other:?}"),
        }
        assert!(
            Cli::try_parse_from(["ledgerful", "federate", "export", "--dry-run", "--out", "x"])
                .is_err()
        );
        assert!(
            Cli::try_parse_from(["ledgerful", "federate", "export", "--json", "--out", "x"])
                .is_err()
        );
        assert!(Cli::try_parse_from(["ledgerful", "federate", "export", "--limit", "0"]).is_err());
        assert!(
            Cli::try_parse_from(["ledgerful", "federate", "export", "--limit", "5001"]).is_err()
        );
        let limited = Cli::try_parse_from(["ledgerful", "federate", "export", "--limit", "3"])
            .expect("limit 3");
        match limited.command {
            Commands::Federate {
                command:
                    Some(FederateCommands::Export {
                        limit,
                        json,
                        dry_run,
                        ..
                    }),
            } => {
                assert_eq!(limit, 3);
                assert!(!json);
                assert!(!dry_run);
            }
            other => panic!("expected Export limit, got {other:?}"),
        }
    }

    #[test]
    fn bare_dependencies_defaults_to_list_flags() {
        use crate::commands::dependencies::DependencySubcommands;
        let cli = Cli::try_parse_from(["ledgerful", "dependencies"]).expect("bare deps");
        match cli.command {
            Commands::Dependencies(args) => {
                assert!(args.command.is_none(), "bare dependencies is Option None");
                match args.command_or_default() {
                    DependencySubcommands::List {
                        json: false,
                        verbose: false,
                        all: false,
                    } => {}
                    other => panic!("expected List defaults, got {other:?}"),
                }
            }
            other => panic!("expected Dependencies, got {other:?}"),
        }
    }

    #[test]
    fn bare_policy_ci_deploy_command_names() {
        assert_eq!(
            Cli::try_parse_from(["ledgerful", "policy"])
                .expect("policy")
                .command
                .command_name(),
            "policy_check"
        );
        assert_eq!(
            Cli::try_parse_from(["ledgerful", "ci"])
                .expect("ci")
                .command
                .command_name(),
            "ci"
        );
        assert_eq!(
            Cli::try_parse_from(["ledgerful", "deploy"])
                .expect("deploy")
                .command
                .command_name(),
            "deploy"
        );
    }

    #[test]
    fn parent_flag_passthrough_still_fails_b5() {
        // B5: no parent-level flag passthrough — agents use explicit subcommand.
        assert!(
            Cli::try_parse_from(["ledgerful", "dependencies", "--json"]).is_err(),
            "dependencies --json must remain a clap error (use `dependencies list --json`)"
        );
    }

    #[test]
    fn bare_services_soft_default_to_diff() {
        let cli = Cli::try_parse_from(["ledgerful", "services"]).expect("bare services");
        match cli.command {
            Commands::Services { command: None } => {}
            other => panic!("expected Services {{ command: None }}, got {other:?}"),
        }
        assert_eq!(cli.command.command_name(), "services_diff");
    }

    #[test]
    fn ci_list_and_diff_parse_as_diff_variant() {
        for argv in [["ledgerful", "ci", "list"], ["ledgerful", "ci", "diff"]] {
            let cli = Cli::try_parse_from(argv)
                .unwrap_or_else(|e| panic!("ci {} must parse: {e}", argv[2]));
            match cli.command {
                Commands::Ci(args) => match args.command {
                    Some(crate::commands::deploy::CiSubcommands::Diff { .. }) => {}
                    other => panic!("expected Some(Diff) for ci {}, got {other:?}", argv[2]),
                },
                other => panic!("expected Ci for ci {}, got {other:?}", argv[2]),
            }
        }
    }

    #[test]
    fn services_list_and_diff_parse_as_diff_variant() {
        for argv in [
            ["ledgerful", "services", "list"],
            ["ledgerful", "services", "diff"],
        ] {
            let cli = Cli::try_parse_from(argv)
                .unwrap_or_else(|e| panic!("services {} must parse: {e}", argv[2]));
            match cli.command {
                Commands::Services {
                    command: Some(ServiceSubcommands::Diff(_)),
                } => {}
                other => panic!(
                    "expected Services {{ Some(Diff) }} for services {}, got {other:?}",
                    argv[2]
                ),
            }
        }
    }

    fn write_subcommand_help(name: &str) -> String {
        on_large_stack({
            let name = name.to_string();
            move || {
                let mut cmd = Cli::command();
                let sub = cmd
                    .find_subcommand_mut(&name)
                    .unwrap_or_else(|| panic!("missing subcommand {name}"));
                let mut buf = Vec::new();
                sub.write_help(&mut buf).unwrap();
                String::from_utf8(buf).unwrap()
            }
        })
    }

    fn first_listed_subcommand(help: &str) -> &str {
        let block = root_help_commands_block(help);
        for line in block.lines() {
            let Some(name) = root_help_command_row_name(line) else {
                continue;
            };
            if name.ends_with(':') {
                continue;
            }
            return name;
        }
        panic!("no subcommand row in Commands block; help={help}")
    }

    #[test]
    fn ci_list_help_leads_with_list_alias_diff() {
        let help = write_subcommand_help("ci");
        assert_eq!(
            first_listed_subcommand(&help),
            "list",
            "ci --help Commands row must be list; got {help}"
        );
        let commands = root_help_commands_block(&help);
        assert!(
            commands.contains("diff"),
            "ci --help must show visible alias diff; commands={commands:?}"
        );
        on_large_stack(|| {
            let list_help = Cli::try_parse_from(["ledgerful", "ci", "list", "--help"])
                .expect_err("ci list --help should DisplayHelp")
                .to_string();
            let usage = list_help
                .lines()
                .find(|line| line.starts_with("Usage:"))
                .unwrap_or_else(|| panic!("ci list --help must have Usage:; got {list_help}"));
            assert!(
                usage.contains("list"),
                "canonical Usage must name list; got {usage}"
            );
            assert!(
                !usage.contains("diff"),
                "canonical Usage must not name diff; got {usage}"
            );
        });
    }

    #[test]
    fn services_list_preview_and_full_parse() {
        let preview = Cli::try_parse_from(["ledgerful", "services", "list", "--preview"])
            .expect("list --preview");
        match preview.command {
            Commands::Services {
                command: Some(ServiceSubcommands::Diff(args)),
            } => {
                assert!(args.preview);
                assert!(!args.json);
                assert!(!args.full);
            }
            other => panic!("expected Diff, got {other:?}"),
        }
        let combo = Cli::try_parse_from([
            "ledgerful",
            "services",
            "diff",
            "--full",
            "--preview",
            "--json",
        ])
        .expect("diff --full --preview --json");
        match combo.command {
            Commands::Services {
                command: Some(ServiceSubcommands::Diff(args)),
            } => {
                assert!(args.preview && args.full && args.json);
            }
            other => panic!("expected Diff, got {other:?}"),
        }
    }

    #[test]
    fn services_list_help_is_inventory_not_changes() {
        let help = write_subcommand_help("services");
        assert_eq!(
            first_listed_subcommand(&help),
            "list",
            "services --help Commands row must be list; got {help}"
        );
        let commands = root_help_commands_block(&help);
        assert!(
            commands.contains("diff"),
            "services --help must show visible alias diff; commands={commands:?}"
        );
        assert!(
            !help.contains("boundary changes"),
            "services --help must not claim boundary changes; got {help}"
        );
        assert!(
            help.contains("inventory"),
            "services --help must say inventory; got {help}"
        );
    }

    #[test]
    fn clap_release_defaults_to_pins() {
        let cli = Cli::try_parse_from(["ledgerful", "release"]).expect("bare release parses");
        match &cli.command {
            Commands::Release {
                json: false,
                command: None,
            } => {}
            other => panic!("expected Release {{ json: false, command: None }}, got {other:?}"),
        }
        assert_eq!(cli.command.command_name(), "release_pins");
        assert!(!cli.command.is_machine_output());
    }

    #[test]
    fn clap_release_json_on_parent_and_subcommand() {
        let parent = Cli::try_parse_from(["ledgerful", "release", "--json"])
            .expect("release --json must parse");
        match &parent.command {
            Commands::Release {
                json: true,
                command: None,
            } => {}
            other => panic!("release --json: {other:?}"),
        }
        assert!(parent.command.is_machine_output());

        let sub = Cli::try_parse_from(["ledgerful", "release", "pins", "--json"])
            .expect("release pins --json must parse");
        match &sub.command {
            Commands::Release {
                json: true,
                command: Some(ReleaseCommands::Pins),
            } => {}
            other => panic!("release pins --json: {other:?}"),
        }
        assert!(sub.command.is_machine_output());
    }

    #[test]
    fn argv_shape_release_json_eq_release_pins_json() {
        let parent = Cli::try_parse_from(["ledgerful", "release", "--json"]).expect("parent json");
        let sub =
            Cli::try_parse_from(["ledgerful", "release", "pins", "--json"]).expect("sub json");
        assert_eq!(parent.command.argv_shape(), "release_pins|json");
        assert_eq!(parent.command.argv_shape(), sub.command.argv_shape());
    }

    #[test]
    fn clap_release_pins_help_mentions_json() {
        let result = Cli::try_parse_from(["ledgerful", "release", "--help"]);
        assert!(
            result.is_err(),
            "--help should trigger clap's special error"
        );
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("pins"),
            "release help must mention pins: {err}"
        );
        assert!(
            err.contains("--json"),
            "release help must mention --json: {err}"
        );
    }

    #[test]
    fn alias_ledger_list_parses_as_status() {
        let cli = Cli::try_parse_from(["ledgerful", "ledger", "list"]).unwrap();
        match cli.command {
            Commands::Ledger { command } => match command {
                LedgerCommands::Status { .. } => {}
                other => panic!("expected LedgerCommands::Status, got {other:?}"),
            },
            _ => panic!("expected Ledger command"),
        }
    }

    #[test]
    fn primary_ledger_status_still_parses() {
        let cli = Cli::try_parse_from(["ledgerful", "ledger", "status"]).unwrap();
        match cli.command {
            Commands::Ledger { command } => match command {
                LedgerCommands::Status { .. } => {}
                other => panic!("expected LedgerCommands::Status, got {other:?}"),
            },
            _ => panic!("expected Ledger command"),
        }
    }

    #[test]
    fn alias_ledger_history_parses_as_search() {
        let cli = Cli::try_parse_from(["ledgerful", "ledger", "history", "q"]).unwrap();
        match cli.command {
            Commands::Ledger { command } => match command {
                LedgerCommands::Search {
                    query,
                    include_rollback,
                    ..
                } => {
                    assert_eq!(query, "q");
                    assert!(
                        !include_rollback,
                        "omitted --include-rollback must default false"
                    );
                }
                other => panic!("expected LedgerCommands::Search, got {other:?}"),
            },
            _ => panic!("expected Ledger command"),
        }

        let cli =
            Cli::try_parse_from(["ledgerful", "ledger", "history", "q", "--include-rollback"])
                .unwrap();
        match cli.command {
            Commands::Ledger { command } => match command {
                LedgerCommands::Search {
                    query,
                    include_rollback,
                    ..
                } => {
                    assert_eq!(query, "q");
                    assert!(include_rollback);
                }
                other => panic!("expected LedgerCommands::Search, got {other:?}"),
            },
            _ => panic!("expected Ledger command"),
        }
    }

    #[test]
    fn primary_ledger_search_still_parses() {
        let cli = Cli::try_parse_from(["ledgerful", "ledger", "search", "q"]).unwrap();
        match cli.command {
            Commands::Ledger { command } => match command {
                LedgerCommands::Search {
                    query,
                    include_rollback,
                    ..
                } => {
                    assert_eq!(query, "q");
                    assert!(
                        !include_rollback,
                        "omitted --include-rollback must default false"
                    );
                }
                other => panic!("expected LedgerCommands::Search, got {other:?}"),
            },
            _ => panic!("expected Ledger command"),
        }

        let cli = Cli::try_parse_from(["ledgerful", "ledger", "search", "q", "--include-rollback"])
            .unwrap();
        match cli.command {
            Commands::Ledger { command } => match command {
                LedgerCommands::Search {
                    query,
                    include_rollback,
                    ..
                } => {
                    assert_eq!(query, "q");
                    assert!(include_rollback);
                }
                other => panic!("expected LedgerCommands::Search, got {other:?}"),
            },
            _ => panic!("expected Ledger command"),
        }
    }

    #[test]
    fn search_multi_token_unquoted_joins_query() {
        let cli = Cli::try_parse_from(["ledgerful", "search", "foo", "bar"]).unwrap();
        match cli.command {
            Commands::Search(SearchCliArgs { query, json, .. }) => {
                assert_eq!(query, vec!["foo", "bar"]);
                assert_eq!(query.join(" "), "foo bar");
                assert!(!json);
            }
            _ => panic!("expected Search command"),
        }
    }

    #[test]
    fn search_json_flag_before_tokens() {
        let cli = Cli::try_parse_from(["ledgerful", "search", "--json", "foo", "bar"]).unwrap();
        match cli.command {
            Commands::Search(SearchCliArgs { query, json, .. }) => {
                assert!(json);
                assert_eq!(query, vec!["foo", "bar"]);
                assert_eq!(query.join(" "), "foo bar");
            }
            _ => panic!("expected Search command"),
        }
    }

    #[test]
    fn search_json_flag_after_tokens() {
        let cli = Cli::try_parse_from(["ledgerful", "search", "foo", "bar", "--json"]).unwrap();
        match cli.command {
            Commands::Search(SearchCliArgs { query, json, .. }) => {
                assert!(json);
                assert_eq!(query, vec!["foo", "bar"]);
                assert_eq!(query.join(" "), "foo bar");
            }
            _ => panic!("expected Search command"),
        }
    }

    #[test]
    fn search_json_flag_between_tokens() {
        let cli = Cli::try_parse_from(["ledgerful", "search", "foo", "--json", "bar"]).unwrap();
        match cli.command {
            Commands::Search(SearchCliArgs { query, json, .. }) => {
                assert!(json);
                assert_eq!(query, vec!["foo", "bar"]);
                assert_eq!(query.join(" "), "foo bar");
            }
            _ => panic!("expected Search command"),
        }
    }

    #[test]
    fn search_limit_flag_between_tokens() {
        let cli =
            Cli::try_parse_from(["ledgerful", "search", "foo", "--limit", "5", "bar"]).unwrap();
        match cli.command {
            Commands::Search(SearchCliArgs {
                query, limit, json, ..
            }) => {
                assert_eq!(query, vec!["foo", "bar"]);
                assert_eq!(query.join(" "), "foo bar");
                assert_eq!(limit, 5);
                assert!(!json);
            }
            _ => panic!("expected Search command"),
        }
    }

    #[test]
    fn search_quoted_two_word_single_token() {
        let cli = Cli::try_parse_from(["ledgerful", "search", "--json", "foo bar"]).unwrap();
        match cli.command {
            Commands::Search(SearchCliArgs { query, json, .. }) => {
                assert!(json);
                assert_eq!(query, vec!["foo bar"]);
                assert_eq!(query.join(" "), "foo bar");
            }
            _ => panic!("expected Search command"),
        }
    }

    #[test]
    fn search_missing_query_is_required() {
        let err = Cli::try_parse_from(["ledgerful", "search"]).unwrap_err();
        assert_eq!(
            err.kind(),
            clap::error::ErrorKind::MissingRequiredArgument,
            "empty search must fail closed via required=true: {err}"
        );
        let rendered = err.to_string();
        assert!(
            rendered.contains("<QUERY>") || rendered.contains("QUERY"),
            "missing query usage should name QUERY: {rendered}"
        );
    }

    #[test]
    fn search_unknown_flag_is_error() {
        let err = Cli::try_parse_from(["ledgerful", "search", "foo", "--nope"]).unwrap_err();
        assert_eq!(
            err.kind(),
            clap::error::ErrorKind::UnknownArgument,
            "unknown flag must stay fail-closed: {err}"
        );
    }

    #[test]
    fn search_hyphen_leading_without_separator_is_error() {
        let err = Cli::try_parse_from(["ledgerful", "search", "--not-a-search-flag"]).unwrap_err();
        assert_eq!(
            err.kind(),
            clap::error::ErrorKind::UnknownArgument,
            "hyphen-leading token without -- must not become query text: {err}"
        );
    }

    #[test]
    fn search_end_of_options_keeps_hyphen_token() {
        let cli = Cli::try_parse_from(["ledgerful", "search", "--", "--json"]).unwrap();
        match cli.command {
            Commands::Search(SearchCliArgs { query, json, .. }) => {
                assert_eq!(query, vec!["--json"]);
                assert_eq!(query.join(" "), "--json");
                assert!(!json, "token after -- must not select json mode");
            }
            _ => panic!("expected Search command"),
        }
    }

    fn parse_bridge_query(args: &[&str]) -> (Vec<String>, bool) {
        let mut full = vec!["ledgerful"];
        full.extend_from_slice(args);
        match Cli::try_parse_from(full).unwrap().command {
            Commands::Bridge {
                subcommand: BridgeCommands::Query { query, json },
            } => (query, json),
            other => panic!("expected Bridge Query, got {other:?}"),
        }
    }

    #[test]
    fn bridge_query_multi_token_unquoted_joins_query() {
        let (query, json) = parse_bridge_query(&["bridge", "query", "configuration", "provenance"]);
        assert_eq!(query, vec!["configuration", "provenance"]);
        assert_eq!(query.join(" "), "configuration provenance");
        assert!(!json);
    }

    #[test]
    fn bridge_query_json_flag_before_tokens() {
        let (query, json) =
            parse_bridge_query(&["bridge", "query", "--json", "configuration", "provenance"]);
        assert!(json);
        assert_eq!(query, vec!["configuration", "provenance"]);
        assert_eq!(query.join(" "), "configuration provenance");
    }

    #[test]
    fn bridge_query_json_flag_after_tokens() {
        let (query, json) =
            parse_bridge_query(&["bridge", "query", "configuration", "provenance", "--json"]);
        assert!(json);
        assert_eq!(query, vec!["configuration", "provenance"]);
        assert_eq!(query.join(" "), "configuration provenance");
    }

    #[test]
    fn bridge_query_json_flag_between_tokens() {
        let (query, json) =
            parse_bridge_query(&["bridge", "query", "configuration", "--json", "provenance"]);
        assert!(json);
        assert_eq!(query, vec!["configuration", "provenance"]);
        assert_eq!(query.join(" "), "configuration provenance");
    }

    #[test]
    fn bridge_query_quoted_two_word_single_token() {
        let (query, json) =
            parse_bridge_query(&["bridge", "query", "--json", "configuration provenance"]);
        assert!(json);
        assert_eq!(query, vec!["configuration provenance"]);
        assert_eq!(query.join(" "), "configuration provenance");
    }

    #[test]
    fn bridge_query_missing_query_is_required() {
        let err = Cli::try_parse_from(["ledgerful", "bridge", "query"]).unwrap_err();
        assert_eq!(
            err.kind(),
            clap::error::ErrorKind::MissingRequiredArgument,
            "empty bridge query must fail closed via required=true: {err}"
        );
    }

    #[test]
    fn bridge_query_unknown_flag_is_error() {
        let err =
            Cli::try_parse_from(["ledgerful", "bridge", "query", "foo", "--nope"]).unwrap_err();
        assert_eq!(
            err.kind(),
            clap::error::ErrorKind::UnknownArgument,
            "unknown flag must stay fail-closed: {err}"
        );
    }

    #[test]
    fn bridge_query_hyphen_leading_without_separator_is_error() {
        let err = Cli::try_parse_from(["ledgerful", "bridge", "query", "--not-a-query-flag"])
            .unwrap_err();
        assert_eq!(
            err.kind(),
            clap::error::ErrorKind::UnknownArgument,
            "hyphen-leading token without -- must not become query text: {err}"
        );
    }

    #[test]
    fn bridge_query_end_of_options_keeps_hyphen_token() {
        let (query, json) = parse_bridge_query(&["bridge", "query", "--", "--json"]);
        assert_eq!(query, vec!["--json"]);
        assert_eq!(query.join(" "), "--json");
        assert!(!json, "token after -- must not select json mode");
    }

    #[test]
    fn search_identifier_token_stays_out_of_argv_shape() {
        let cli = Cli::try_parse_from(["ledgerful", "search", "verify_step_key"]).unwrap();
        match &cli.command {
            Commands::Search(SearchCliArgs { query, .. }) => {
                assert_eq!(query, &vec!["verify_step_key".to_string()]);
            }
            _ => panic!("expected Search command"),
        }
        assert_eq!(
            cli.command.argv_shape(),
            "search",
            "query text must not enter present_flag_names: {}",
            cli.command.argv_shape()
        );
    }

    #[test]
    fn ask_multi_word_unquoted_joins_query() {
        let cli =
            Cli::try_parse_from(["ledgerful", "ask", "what", "is", "change-context"]).unwrap();
        match cli.command {
            Commands::Ask(AskArgs {
                query, semantic, ..
            }) => {
                assert_eq!(query, vec!["what", "is", "change-context"]);
                assert_eq!(query.join(" "), "what is change-context");
                assert!(!semantic);
            }
            _ => panic!("expected Ask command"),
        }
    }

    #[test]
    fn ask_empty_query_vec() {
        let cli = Cli::try_parse_from(["ledgerful", "ask"]).unwrap();
        match cli.command {
            Commands::Ask(AskArgs { query, .. }) => {
                assert!(query.is_empty(), "bare ask must leave query empty");
                let joined = if query.is_empty() {
                    None
                } else {
                    Some(query.join(" "))
                };
                assert_eq!(joined, None);
            }
            _ => panic!("expected Ask command"),
        }
    }

    #[test]
    fn ask_semantic_flags_first() {
        let cli =
            Cli::try_parse_from(["ledgerful", "ask", "--semantic", "what", "is", "X"]).unwrap();
        match cli.command {
            Commands::Ask(AskArgs {
                query, semantic, ..
            }) => {
                assert!(semantic, "flags-first must set semantic=true");
                assert_eq!(query, vec!["what", "is", "X"]);
                assert!(!query.iter().any(|w| w == "--semantic"));
            }
            _ => panic!("expected Ask command"),
        }
    }

    #[test]
    fn ask_semantic_flags_after_swallowed_as_query() {
        let cli =
            Cli::try_parse_from(["ledgerful", "ask", "what", "is", "X", "--semantic"]).unwrap();
        match cli.command {
            Commands::Ask(AskArgs {
                query, semantic, ..
            }) => {
                assert!(
                    !semantic,
                    "post-query --semantic must be swallowed as query text"
                );
                assert_eq!(query, vec!["what", "is", "X", "--semantic"]);
            }
            _ => panic!("expected Ask command"),
        }
    }

    #[test]
    fn ask_mode_review_patch_parses() {
        let cli = Cli::try_parse_from(["ledgerful", "ask", "--mode", "review-patch", "q"]).unwrap();
        match cli.command {
            Commands::Ask(AskArgs {
                mode, narrative, ..
            }) => {
                assert_eq!(mode, GeminiMode::ReviewPatch);
                assert!(!narrative);
            }
            _ => panic!("expected Ask command"),
        }
    }

    #[test]
    fn ask_mode_review_alias_parses() {
        let cli = Cli::try_parse_from(["ledgerful", "ask", "--mode", "review", "q"]).unwrap();
        match cli.command {
            Commands::Ask(AskArgs { mode, .. }) => {
                assert_eq!(mode, GeminiMode::ReviewPatch);
            }
            _ => panic!("expected Ask command"),
        }
    }

    #[test]
    fn ask_mode_short_m_review_parses() {
        let cli = Cli::try_parse_from(["ledgerful", "ask", "-m", "review", "q"]).unwrap();
        match cli.command {
            Commands::Ask(AskArgs { mode, .. }) => {
                assert_eq!(mode, GeminiMode::ReviewPatch);
            }
            _ => panic!("expected Ask command"),
        }
    }

    #[test]
    fn ask_mode_narrative_parses() {
        let cli = Cli::try_parse_from(["ledgerful", "ask", "--mode", "narrative", "q"]).unwrap();
        match cli.command {
            Commands::Ask(AskArgs {
                mode, narrative, ..
            }) => {
                assert_eq!(mode, GeminiMode::Narrative);
                assert!(!narrative, "--mode narrative must not set --narrative");
            }
            _ => panic!("expected Ask command"),
        }
    }

    #[test]
    fn ask_mode_unknown_is_clap_rejected() {
        let err = Cli::try_parse_from(["ledgerful", "ask", "--mode", "leftover", "q"]);
        assert!(err.is_err(), "unknown --mode must be clap-rejected");
    }

    #[test]
    fn ask_mode_narrative_flag_does_not_mutate_mode() {
        let cli = Cli::try_parse_from(["ledgerful", "ask", "--narrative", "q"]).unwrap();
        match cli.command {
            Commands::Ask(AskArgs {
                mode, narrative, ..
            }) => {
                assert_eq!(mode, GeminiMode::Analyze);
                assert!(narrative);
            }
            _ => panic!("expected Ask command"),
        }
    }

    #[test]
    fn ask_mode_help_lists_review_patch() {
        let help = on_large_stack(|| {
            Cli::command()
                .find_subcommand("ask")
                .expect("ask")
                .clone()
                .render_long_help()
                .to_string()
        });
        assert!(
            help.contains("review-patch"),
            "canonical help value stays review-patch:\n{help}"
        );
    }

    #[test]
    fn ask_mode_top_level_review_is_commands_review() {
        let cli = Cli::try_parse_from(["ledgerful", "review", "HEAD~1..HEAD"]).unwrap();
        match cli.command {
            Commands::Review(_) => {}
            other => panic!("ledgerful review must stay Commands::Review, got {other:?}"),
        }
    }

    /// 0158 M7: argv fingerprint marks `timeout` only when the flag is present
    /// (not via a hardcoded default of 15).
    #[test]
    fn hotspots_timeout_is_machine_flag() {
        let without = Cli::try_parse_from(["ledgerful", "hotspots", "--json"]).unwrap();
        match &without.command {
            Commands::Hotspots { args } => {
                assert_eq!(args.timeout, None, "omitted --timeout must be None");
            }
            _ => panic!("expected Hotspots"),
        }
        assert!(
            !without.command.argv_shape().contains("timeout"),
            "omitted timeout must not appear in argv shape: {}",
            without.command.argv_shape()
        );
        let with = Cli::try_parse_from(["ledgerful", "hotspots", "--timeout", "45"]).unwrap();
        match &with.command {
            Commands::Hotspots { args } => {
                assert_eq!(args.timeout, Some(45));
            }
            _ => panic!("expected Hotspots"),
        }
        assert!(
            with.command.argv_shape().contains("timeout"),
            "explicit --timeout must appear in argv shape: {}",
            with.command.argv_shape()
        );
        let help = Cli::command()
            .find_subcommand("hotspots")
            .expect("hotspots")
            .clone()
            .render_help()
            .to_string();
        assert!(help.contains("Overall list/explain emit budget"), "{help}");
        assert!(
            !help.contains("History-walk wall-clock"),
            "hotspots --timeout is overall emit:\n{help}"
        );
    }

    #[test]
    fn change_context_timeout_is_machine_flag() {
        let without = Cli::try_parse_from(["ledgerful", "change-context", "--json"]).unwrap();
        match &without.command {
            Commands::ChangeContext(args) => {
                assert_eq!(args.timeout, None, "omitted --timeout must be None");
            }
            _ => panic!("expected ChangeContext"),
        }
        assert!(
            !without.command.argv_shape().contains("timeout"),
            "omitted timeout must not appear in argv shape: {}",
            without.command.argv_shape()
        );
        let with =
            Cli::try_parse_from(["ledgerful", "change-context", "--json", "--timeout", "25"])
                .unwrap();
        match &with.command {
            Commands::ChangeContext(args) => {
                assert_eq!(args.timeout, Some(25));
            }
            _ => panic!("expected ChangeContext"),
        }
        assert!(
            with.command.argv_shape().contains("timeout"),
            "explicit --timeout must appear in argv shape: {}",
            with.command.argv_shape()
        );
    }

    #[test]
    fn impact_and_scan_timeout_are_machine_flags() {
        let impact = Cli::try_parse_from(["ledgerful", "impact", "--timeout", "10"]).unwrap();
        match &impact.command {
            Commands::Impact(args) => assert_eq!(args.timeout, Some(10)),
            _ => panic!("expected Impact"),
        }
        assert!(impact.command.argv_shape().contains("timeout"));
        let scan =
            Cli::try_parse_from(["ledgerful", "scan", "--impact", "--timeout", "10"]).unwrap();
        match &scan.command {
            Commands::Scan(args) => assert_eq!(args.timeout, Some(10)),
            _ => panic!("expected Scan"),
        }
        assert!(scan.command.argv_shape().contains("timeout"));
    }

    #[test]
    fn audit_timeout_is_machine_flag() {
        let without = Cli::try_parse_from(["ledgerful", "audit"]).unwrap();
        match &without.command {
            Commands::Audit(args) => {
                assert_eq!(args.timeout, None);
            }
            _ => panic!("expected Audit"),
        }
        assert!(
            !without.command.argv_shape().contains("timeout"),
            "{}",
            without.command.argv_shape()
        );
        let with = Cli::try_parse_from(["ledgerful", "audit", "--timeout", "10"]).unwrap();
        match &with.command {
            Commands::Audit(args) => {
                assert_eq!(args.timeout, Some(10));
            }
            _ => panic!("expected Audit"),
        }
        assert!(
            with.command.argv_shape().contains("timeout"),
            "{}",
            with.command.argv_shape()
        );
        let help = Cli::command()
            .find_subcommand("audit")
            .expect("audit")
            .clone()
            .render_help()
            .to_string();
        assert!(
            help.contains("Overall unscoped audit emit"),
            "audit --timeout is overall emit:\n{help}"
        );
        assert!(
            !help.contains("History-walk wall-clock"),
            "audit --timeout is overall emit:\n{help}"
        );
        let ledger_help = Cli::command()
            .find_subcommand("ledger")
            .expect("ledger")
            .clone()
            .find_subcommand("audit")
            .expect("ledger audit")
            .clone()
            .render_help()
            .to_string();
        assert!(
            ledger_help.contains("Overall unscoped audit emit"),
            "ledger audit --timeout is overall emit:\n{ledger_help}"
        );
        assert!(
            !ledger_help.contains("History-walk wall-clock"),
            "ledger audit --timeout is overall emit:\n{ledger_help}"
        );
    }

    #[test]
    fn review_timeout_is_machine_flag() {
        let without = Cli::try_parse_from(["ledgerful", "review", "HEAD~1..HEAD"]).unwrap();
        match &without.command {
            Commands::Review(args) => {
                assert_eq!(args.timeout, None);
            }
            _ => panic!("expected Review"),
        }
        assert!(
            !without.command.argv_shape().contains("timeout"),
            "{}",
            without.command.argv_shape()
        );
        let with =
            Cli::try_parse_from(["ledgerful", "review", "HEAD~1..HEAD", "--timeout", "8"]).unwrap();
        match &with.command {
            Commands::Review(args) => {
                assert_eq!(args.timeout, Some(8));
            }
            _ => panic!("expected Review"),
        }
        assert!(
            with.command.argv_shape().contains("timeout"),
            "{}",
            with.command.argv_shape()
        );
    }

    #[test]
    fn deploy_impact_timeout_is_machine_flag() {
        let without = Cli::try_parse_from(["ledgerful", "deploy", "impact", "--json"]).unwrap();
        match &without.command {
            Commands::Deploy(args) => match args.command.as_ref() {
                Some(crate::commands::deploy::DeploySubcommands::Impact { timeout, .. }) => {
                    assert_eq!(*timeout, None, "omitted --timeout must be None");
                }
                other => panic!("expected Deploy Impact, got {other:?}"),
            },
            _ => panic!("expected Deploy"),
        }
        assert!(
            !without.command.argv_shape().contains("timeout"),
            "omitted timeout must not appear in argv shape: {}",
            without.command.argv_shape()
        );
        let with =
            Cli::try_parse_from(["ledgerful", "deploy", "impact", "--timeout", "8", "--json"])
                .unwrap();
        match &with.command {
            Commands::Deploy(args) => match args.command.as_ref() {
                Some(crate::commands::deploy::DeploySubcommands::Impact { timeout, .. }) => {
                    assert_eq!(*timeout, Some(8));
                }
                other => panic!("expected Deploy Impact, got {other:?}"),
            },
            _ => panic!("expected Deploy"),
        }
        assert!(
            with.command.argv_shape().contains("timeout"),
            "explicit --timeout must appear in argv shape: {}",
            with.command.argv_shape()
        );
        let help = Cli::command()
            .find_subcommand("deploy")
            .expect("deploy")
            .find_subcommand("impact")
            .expect("impact")
            .clone()
            .render_help()
            .to_string();
        assert!(help.contains("Overall deploy impact emit budget"), "{help}");
        assert!(
            !help.contains("History-walk wall-clock"),
            "deploy impact --timeout is overall emit:\n{help}"
        );
        let parent_err = Cli::try_parse_from(["ledgerful", "deploy", "--timeout", "5"]);
        assert!(
            parent_err.is_err(),
            "bare deploy --timeout must be a clap error"
        );
    }

    #[test]
    fn ask_timeout_fingerprint_only_when_flag_present() {
        let without = Cli::try_parse_from(["ledgerful", "ask", "hello"]).unwrap();
        match &without.command {
            Commands::Ask(AskArgs { timeout, .. }) => {
                assert_eq!(*timeout, None, "omitted --timeout must be None");
            }
            _ => panic!("expected Ask"),
        }
        assert!(
            !without.command.argv_shape().contains("timeout"),
            "omitted timeout must not appear in argv shape: {}",
            without.command.argv_shape()
        );

        let with = Cli::try_parse_from(["ledgerful", "ask", "--timeout", "30", "hello"]).unwrap();
        match &with.command {
            Commands::Ask(AskArgs { timeout, .. }) => {
                assert_eq!(*timeout, Some(30));
            }
            _ => panic!("expected Ask"),
        }
        assert!(
            with.command.argv_shape().contains("timeout"),
            "explicit --timeout must appear in argv shape: {}",
            with.command.argv_shape()
        );
    }

    #[test]
    fn update_check_alias_with_binary_sets_dry_run() {
        let cli = Cli::try_parse_from(["ledgerful", "update", "--check", "--binary"]).unwrap();
        match cli.command {
            Commands::Update(UpdateArgs {
                dry_run,
                binary,
                migrate,
                repair_hooks,
                ..
            }) => {
                assert!(dry_run, "--check must alias to dry_run");
                assert!(binary);
                assert!(!migrate);
                assert!(!repair_hooks);
            }
            _ => panic!("expected Update command"),
        }
    }

    #[test]
    fn update_check_alone_sets_dry_run_no_action() {
        let cli = Cli::try_parse_from(["ledgerful", "update", "--check"]).unwrap();
        match cli.command {
            Commands::Update(UpdateArgs {
                dry_run,
                binary,
                migrate,
                repair_hooks,
                ..
            }) => {
                assert!(dry_run, "--check alone must set dry_run");
                assert!(!binary);
                assert!(!migrate);
                assert!(!repair_hooks);
            }
            _ => panic!("expected Update command"),
        }
    }

    #[test]
    fn verify_timeout_omitted_is_none_and_absent_from_argv_shape() {
        let without = Cli::try_parse_from(["ledgerful", "verify"]).unwrap();
        match &without.command {
            Commands::Verify(args) => assert_eq!(args.timeout, None),
            _ => panic!("expected Verify"),
        }
        assert!(
            !without.command.argv_shape().contains("timeout"),
            "{}",
            without.command.argv_shape()
        );
        let with = Cli::try_parse_from(["ledgerful", "verify", "--timeout", "25"]).unwrap();
        match &with.command {
            Commands::Verify(args) => assert_eq!(args.timeout, Some(25)),
            _ => panic!("expected Verify"),
        }
        let shape = with.command.argv_shape();
        assert!(shape.contains("timeout"), "{shape}");
        assert!(!shape.contains("25"), "{shape}");
    }

    #[test]
    fn verify_alias_dry_run() {
        let cli = Cli::try_parse_from(["ledgerful", "verify", "--dry-run"]).unwrap();
        match cli.command {
            Commands::Verify(VerifyArgs { dry_run, .. }) => {
                assert!(dry_run, "--dry-run must be parsed as dry_run = true");
            }
            _ => panic!("expected Verify command"),
        }
    }

    fn resolved_verify_scope(argv: &[&str]) -> crate::verify::plan::VerifyScope {
        let cli = Cli::try_parse_from(argv).unwrap();
        match cli.command {
            Commands::Verify(VerifyArgs { scope, dry_run, .. }) => {
                crate::verify::plan::resolve_verify_scope(scope, dry_run)
            }
            _ => panic!("expected Verify command"),
        }
    }

    #[test]
    fn verify_help_scope_split_default() {
        let result = Cli::try_parse_from(["ledgerful", "verify", "--help"]);
        assert!(
            result.is_err(),
            "--help should trigger clap's special error"
        );
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("Executed `verify` defaults to `full`")
                || err.contains("Executed verify defaults to `full`"),
            "help must name executed default full: {err}"
        );
        assert!(
            err.contains("`--dry-run` without `--scope`")
                || err.contains("--dry-run without --scope"),
            "help must name omitted dry-run fast: {err}"
        );
        assert!(
            !err.contains("[default: full]"),
            "clap must not show a single [default: full]: {err}"
        );
    }

    #[test]
    fn verify_dry_run_omitted_scope() {
        use crate::verify::plan::VerifyScope;
        assert_eq!(
            resolved_verify_scope(&["ledgerful", "verify", "--dry-run"]),
            VerifyScope::Fast,
            "omitted --scope on --dry-run resolves fast"
        );
        assert_eq!(
            resolved_verify_scope(&["ledgerful", "verify"]),
            VerifyScope::Full,
            "executed verify without --scope stays full"
        );
        assert_eq!(
            resolved_verify_scope(&["ledgerful", "verify", "--scope", "full", "--dry-run"]),
            VerifyScope::Full,
            "explicit --scope full --dry-run stays full"
        );
        assert_eq!(
            resolved_verify_scope(&["ledgerful", "verify", "--scope", "fast"]),
            VerifyScope::Fast,
            "explicit --scope fast stays fast"
        );
    }

    #[test]
    fn index_help_contains_fast() {
        let result = Cli::try_parse_from(["ledgerful", "index", "--help"]);
        assert!(
            result.is_err(),
            "--help should trigger clap's special error"
        );
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("--fast"),
            "index help must mention --fast flag"
        );
    }

    #[test]
    fn impact_rejects_base_ref_flag() {
        let result = Cli::try_parse_from(["ledgerful", "impact", "--base-ref", "HEAD"]);
        assert!(
            result.is_err(),
            "impact must clap-reject --base-ref (ScanArgs/ChangeContextArgs own the flag)"
        );
    }

    #[test]
    fn impact_help_does_not_advertise_base_ref() {
        let help = on_large_stack(|| {
            Cli::command()
                .find_subcommand("impact")
                .expect("impact")
                .clone()
                .render_long_help()
                .to_string()
        });
        assert!(
            !help.contains("--base-ref"),
            "impact help must not advertise --base-ref:\n{help}"
        );
    }

    #[test]
    fn symbols_help_enum_languages() {
        let help = on_large_stack(|| {
            Cli::command()
                .find_subcommand("symbols")
                .expect("symbols")
                .clone()
                .render_long_help()
                .to_string()
        });
        assert!(
            !help.contains("Enum is populated (Java).")
                && !help.contains("Enum is populated by Java."),
            "Java-only Enum help must be gone:\n{help}"
        );
        for needle in ["Java", "Rust", "C++", "TypeScript"] {
            assert!(
                help.contains(needle),
                "symbols help must name Enum language {needle}:\n{help}"
            );
        }
    }

    #[test]
    fn sync_run_about_is_one_cycle() {
        let help = on_large_stack(|| {
            Cli::command()
                .find_subcommand("sync")
                .expect("sync")
                .clone()
                .find_subcommand("run")
                .expect("run")
                .clone()
                .render_long_help()
                .to_string()
        });
        assert!(
            !help.contains("sync loop"),
            "sync run about must not claim a loop:\n{help}"
        );
    }

    #[test]
    fn directory_flag_last_wins() {
        let cli = Cli::try_parse_from(["ledgerful", "-C", "first", "-C", "second", "status"])
            .expect("repeated -C should parse");
        assert_eq!(
            cli.directory.as_deref(),
            Some("second"),
            "clap Option last-wins; do not stack relative -C like git"
        );
    }

    #[test]
    fn directory_long_form_parses() {
        let cli = Cli::try_parse_from(["ledgerful", "--directory", "C:\\dev\\web", "status"])
            .expect("--directory should parse");
        assert_eq!(cli.directory.as_deref(), Some("C:\\dev\\web"));
    }

    #[test]
    fn top_level_status_compact_parses() {
        let cli = Cli::try_parse_from(["ledgerful", "status", "--compact"]).unwrap();
        match cli.command {
            Commands::Status(StatusArgs { json, compact }) => {
                assert!(compact);
                assert!(!json);
            }
            other => panic!("expected Status, got {other:?}"),
        }
    }

    #[test]
    fn top_level_status_help_lists_compact_not_global() {
        let result = Cli::try_parse_from(["ledgerful", "status", "--help"]);
        assert!(
            result.is_err(),
            "--help should trigger clap's special error"
        );
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("--compact"),
            "status help must mention --compact; got {err}"
        );
        assert!(
            err.contains("--json"),
            "status help must mention --json; got {err}"
        );
        // Unique after_help marker (0282). Do not split on "not a full alias"
        // or "ledger status" — those already appear in about.
        const MARKER: &str = "Ledger-only flags:";
        let options_start = err
            .find("Options:")
            .unwrap_or_else(|| panic!("status help must have Options:; got {err}"));
        let marker_pos = err
            .find(MARKER)
            .unwrap_or_else(|| panic!("status after_help must contain {MARKER:?}; got {err}"));
        assert!(
            marker_pos > options_start,
            "Ledger-only flags: must follow Options:; got {err}"
        );
        let options = &err[options_start..marker_pos];
        let after = &err[marker_pos..];
        for flag in ["--exit-code", "--entity", "--global", "--all"] {
            assert!(
                !options.contains(flag),
                "Options must not own {flag}; options={options:?}"
            );
            assert!(
                after.contains(flag),
                "after_help must name {flag}; after={after:?}"
            );
        }
        assert!(
            after.contains("ledgerful ledger status"),
            "after_help must point at ledgerful ledger status; after={after:?}"
        );
        for flag in [
            "--strict-observe-signal",
            "--verify-signatures",
            "--repo",
            "--reindex",
            "--opt-in",
            "--opt-out",
        ] {
            assert!(
                after.contains(flag),
                "after_help must name {flag}; after={after:?}"
            );
        }
    }

    #[test]
    fn top_level_status_short_help_names_ledger_only_flags() {
        let result = Cli::try_parse_from(["ledgerful", "status", "-h"]);
        assert!(result.is_err(), "-h should trigger clap's special error");
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("Ledger-only flags:"),
            "short help must include after_help marker; got {err}"
        );
    }

    #[test]
    fn top_level_status_rejects_ledger_only_args() {
        let cases: &[&[&str]] = &[
            &["ledgerful", "status", "--exit-code"],
            &["ledgerful", "status", "--global"],
            &["ledgerful", "status", "--all"],
            &["ledgerful", "status", "--entity", "src/foo.rs"],
            &["ledgerful", "status", "--verify-signatures"],
            &["ledgerful", "status", "--strict-observe-signal"],
            &["ledgerful", "status", "--repo", "X"],
            &["ledgerful", "status", "--reindex"],
            &["ledgerful", "status", "--opt-in"],
            &["ledgerful", "status", "--opt-out"],
            &["ledgerful", "status", "-c"],
            &["ledgerful", "status", "foo"],
        ];
        for argv in cases {
            let result = Cli::try_parse_from(*argv);
            assert!(
                result.is_err(),
                "top-level status must reject {argv:?}; parsed {result:?}"
            );
        }
    }

    #[test]
    fn init_operator_pack_parses() {
        let cli = Cli::try_parse_from(["ledgerful", "init", "--operator-pack"]).unwrap();
        match cli.command {
            Commands::Init(InitArgs {
                force,
                enforce,
                operator_pack,
            }) => {
                assert!(!force);
                assert!(!enforce);
                assert!(operator_pack);
            }
            other => panic!("expected Init, got {other:?}"),
        }
        let bare = Cli::try_parse_from(["ledgerful", "init"]).unwrap();
        match bare.command {
            Commands::Init(InitArgs { operator_pack, .. }) => assert!(!operator_pack),
            other => panic!("expected Init, got {other:?}"),
        }
    }

    /// Compile-time/API contract test: prove all key facade exports remain public.
    #[test]
    fn facade_exports_reachable() {
        // If this test compiles, the facade re-exports are intact.
        let _: Cli = Cli {
            command: Commands::Init(InitArgs {
                force: false,
                enforce: false,
                operator_pack: false,
            }),
            verbose: false,
            quiet: false,
            directory: None,
        };
        let _: LedgerCommands = LedgerCommands::Status {
            entity: None,
            compact: false,
            exit_code: false,
            strict_observe_signal: false,
            verify_signatures: false,
            json: false,
            all: false,
            global: false,
            repo: None,
            reindex: false,
            opt_out: false,
            opt_in: false,
        };
        let _: ConfigCommands = ConfigCommands::Verify {
            json: false,
            section: None,
            verbose: false,
        };
        let _: FederateCommands = FederateCommands::Status { json: false };
        let _: ExportCommands = ExportCommands::Evidence {
            profile: "soc2".to_string(),
            out: None,
            force: false,
            control: Vec::new(),
        };
        let _: ExportCommands = ExportCommands::Head {
            out: None,
            force: false,
            stdout: false,
        };
        let _: Commands = Commands::Demo(DemoArgs {
            keep: false,
            output: None,
            force: false,
        });
        let _: IntentCommands = IntentCommands::Demo;
        let _: InternalCommands = InternalCommands::HookPostCommit;
        let _: ServiceSubcommands =
            ServiceSubcommands::Diff(crate::commands::services_diff::ServicesDiffArgs {
                full: false,
                json: false,
                preview: false,
                include: None,
            });
        let _: RegisterCommands = RegisterCommands::Rule {
            term: String::new(),
            category: crate::ledger::types::Category::Refactor,
            reason: String::new(),
        };
    }

    #[test]
    fn data_models_command_parses() {
        let result = Cli::try_parse_from(["ledgerful", "data-models", "--help"]);
        assert!(
            result.is_err(),
            "--help should trigger clap's special error"
        );
        let err = result.unwrap_err().to_string();
        assert!(err.contains("data-models"), "help must mention data-models");
    }

    #[test]
    fn verify_signatures_flag_parses() {
        let cli =
            Cli::try_parse_from(["ledgerful", "ledger", "status", "--verify-signatures"]).unwrap();
        match cli.command {
            Commands::Ledger { command } => match command {
                LedgerCommands::Status {
                    verify_signatures, ..
                } => {
                    assert!(
                        verify_signatures,
                        "--verify-signatures must set verify_signatures = true"
                    );
                }
                _ => panic!("expected Status subcommand"),
            },
            _ => panic!("expected Ledger command"),
        }
    }

    #[test]
    fn force_unlock_flag_parses() {
        let cli = Cli::try_parse_from(["ledgerful", "update", "--force-unlock"]).unwrap();
        match cli.command {
            Commands::Update(UpdateArgs { force_unlock, .. }) => {
                assert!(force_unlock, "--force-unlock must set force_unlock = true");
            }
            _ => panic!("expected Update command"),
        }
    }

    #[test]
    fn no_graph_sync_flag_parses() {
        let cli = Cli::try_parse_from(["ledgerful", "watch", "--no-graph-sync"]).unwrap();
        match cli.command {
            Commands::Watch(WatchArgs { no_graph_sync, .. }) => {
                assert!(
                    no_graph_sync,
                    "--no-graph-sync must set no_graph_sync = true"
                );
            }
            _ => panic!("expected Watch command"),
        }
    }

    #[test]
    fn internal_hook_commands_parse() {
        let cli = Cli::try_parse_from([
            "ledgerful",
            "internal",
            "hook-commit-msg",
            ".git/COMMIT_EDITMSG",
        ])
        .unwrap();
        match cli.command {
            Commands::Internal { command } => match command {
                InternalCommands::HookCommitMsg { msg_file } => {
                    assert_eq!(msg_file, std::path::PathBuf::from(".git/COMMIT_EDITMSG"));
                }
                _ => panic!("expected HookCommitMsg subcommand"),
            },
            _ => panic!("expected Internal command"),
        }

        let cli = Cli::try_parse_from(["ledgerful", "internal", "hook-post-commit"]).unwrap();
        match cli.command {
            Commands::Internal { command } => match command {
                InternalCommands::HookPostCommit => {}
                _ => panic!("expected HookPostCommit subcommand"),
            },
            _ => panic!("expected Internal command"),
        }
    }

    #[test]
    fn security_boundaries_verbose_long_sets_local_flag() {
        use crate::commands::security::{SecurityArgs, SecuritySubcommands};
        let cli = Cli::try_parse_from(["ledgerful", "security", "boundaries", "--verbose"])
            .expect("security boundaries --verbose");
        match cli.command {
            Commands::Security(SecurityArgs {
                command:
                    SecuritySubcommands::Boundaries {
                        json: false,
                        verbose: true,
                    },
            }) => {}
            other => panic!("expected Boundaries verbose, got {other:?}"),
        }
    }

    #[test]
    fn security_boundaries_short_v_is_not_local_verbose() {
        use crate::commands::security::{SecurityArgs, SecuritySubcommands};
        // Clap 4.6.6 same-id skip: local `--verbose` shares id with global
        // `--verbose`/`-v`. Trailing `-v` is UnknownArgument. Leading `-v`
        // copies onto the local field; execute keys the URN table off argv
        // `--verbose` after `boundaries` so that copy cannot leak URNs.
        let err = Cli::try_parse_from(["ledgerful", "security", "boundaries", "-v"])
            .expect_err("trailing -v is unexpected (local flag is long-only)");
        assert!(
            err.to_string().contains("-v"),
            "pin -v unexpected-argument text: {err}"
        );
        let cli = Cli::try_parse_from(["ledgerful", "security", "boundaries", "--verbose"])
            .expect("long --verbose parses");
        match cli.command {
            Commands::Security(SecurityArgs {
                command: SecuritySubcommands::Boundaries { verbose, .. },
            }) => assert!(verbose, "long --verbose sets the local flag"),
            other => panic!("expected Security, got {other:?}"),
        }
        let cli = Cli::try_parse_from(["ledgerful", "-v", "security", "boundaries"])
            .expect("global -v before subcommand");
        assert!(cli.verbose, "leading -v is global logging verbose");
        match cli.command {
            Commands::Security(SecurityArgs {
                command: SecuritySubcommands::Boundaries { verbose, .. },
            }) => assert!(
                verbose,
                "clap same-id skip copies -v onto local verbose; execute ignores via argv"
            ),
            other => panic!("expected Security, got {other:?}"),
        }
    }

    #[test]
    fn ledger_free_text_may_begin_with_a_dash() {
        on_large_stack(|| {
            for text in ["--paths y", "-1 is returned", "--paths", "-x"] {
                let cli = Cli::try_parse_from([
                    "ledgerful",
                    "ledger",
                    "start",
                    "x",
                    "--category",
                    "FEATURE",
                    "--message",
                    text,
                ])
                .expect(text);
                match cli.command {
                    Commands::Ledger {
                        command: LedgerCommands::Start { message, .. },
                    } => assert_eq!(message, text),
                    other => panic!("expected ledger start, got {other:?}"),
                }
            }
            let parsed = Cli::try_parse_from([
                "ledgerful",
                "ledger",
                "commit",
                "--summary",
                "--limit 0 works",
                "--reason",
                "--message is text",
            ]);
            assert!(parsed.is_ok(), "{parsed:?}");
        });
    }

    #[test]
    fn ledger_free_text_that_was_forgotten_is_an_error() {
        on_large_stack(|| {
            let cases: [&[&str]; 8] = [
                &["start", "x", "--message", "--category", "FEATURE"],
                &["commit", "--summary", "s", "--reason", "--breaking"],
                &["start", "x", "-c", "BUGFIX", "-m", "-cFEATURE"],
                &["commit", "--summary", "--reason", "r"],
                &["rollback", "--reason", "--"],
                &["reconcile", "--reason", "--all"],
                &["note", "x", "--message", "-m"],
                &["adr", "review", "x", "--message", "--help"],
            ];
            for case in cases {
                let args = ["ledgerful", "ledger"].iter().chain(case);
                assert!(Cli::try_parse_from(args).is_err(), "{case:?}");
            }
        });
    }
}
