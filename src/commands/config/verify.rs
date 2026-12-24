use crate::commands::config_verify::ProvenanceContext;
use crate::commands::helpers::get_layout;
use crate::policy::load as policy_load;
use miette::{IntoDiagnostic, Result};

pub fn execute_config_verify(json: bool, section: Option<&str>, verbose: bool) -> Result<()> {
    let layout = get_layout()?;

    let mut success = true;
    let mut errors = Vec::new();

    if !json {
        println!("Verifying Ledgerful configuration...");
    }

    // Verify config.toml
    let config = match crate::config::load_config(&layout) {
        Ok(cfg) => {
            if !json {
                println!("  ✅ config.toml is valid");
            }
            Some(cfg)
        }
        Err(e) => {
            if !json {
                println!("  ❌ config.toml is invalid:\n    {e}");
            }
            errors.push(format!("config.toml is invalid: {e}"));
            success = false;
            None
        }
    };

    // This machine's model file: an unusable one turns both sides off.
    if let Some(problem) = crate::config::machine::read_machine(&layout).problem {
        if !json {
            println!("  ❌ {problem}");
        }
        errors.push(problem);
        success = false;
    }

    // Verify rules.toml
    match policy_load::load_rules_with_warnings(&layout) {
        Ok((_, warnings)) => {
            if json {
                // JSON stdout stays unchanged; warnings go to stderr.
                policy_load::emit_rules_warnings(layout.rules_file(), &warnings);
            } else {
                println!("  ✅ rules.toml is valid");
                for warning in &warnings {
                    println!("  ⚠️  {warning}");
                }
            }
        }
        Err(e) => {
            if !json {
                println!("  ❌ rules.toml is invalid:\n    {e}");
            }
            errors.push(format!("rules.toml is invalid: {e}"));
            success = false;
        }
    }

    // TA14 R5: Validate provider priority list
    if let Some(cfg) = &config {
        let providers = &cfg.ask.providers.priority;
        if !providers.is_empty() {
            for (idx, entry) in providers.iter().enumerate() {
                if entry.timeout_secs.is_some_and(|t| t == 0) {
                    let msg = format!("ask.providers.priority[{}]: timeout_secs must be > 0", idx);
                    if !json {
                        println!("  ❌ {msg}");
                    }
                    errors.push(msg);
                    success = false;
                }
            }
            if !json && success {
                println!(
                    "  ✅ ask.providers.priority is valid ({} provider(s))",
                    providers.len()
                );
            }
        }
    }

    // Report config sections
    if let (true, Some(cfg)) = (success, &config) {
        match crate::commands::config_verify::render_verify_report_with(
            cfg,
            json,
            section,
            verbose,
            &ProvenanceContext::from_layout(&layout),
        ) {
            Ok(report) => {
                if json {
                    println!("{report}");
                } else {
                    println!("\nResolved Settings:");
                    println!("{report}");
                }
            }
            Err(e) => {
                errors.push(e.to_string());
                success = false;
            }
        }
    }

    if success {
        if !json {
            if section.is_none() {
                println!("{}", crate::commands::config_verify::health_catalog_line());
            }
            println!("\nAll configurations are valid.");
            print_verify_next(section, verbose);
        }
        Ok(())
    } else {
        if json {
            let err_json = serde_json::json!({
                "success": false,
                "errors": errors,
                "schemaVersion": 1,
                "kind": "configVerify",
                "ok": false,
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&err_json).into_diagnostic()?
            );
        }
        Err(miette::miette!("Configuration verification failed."))
    }
}

fn print_verify_next(section: Option<&str>, verbose: bool) {
    match (section, verbose) {
        (None, false) => {
            println!("Next: ledgerful config verify --verbose");
            println!("      ledgerful config view --section SECTION");
        }
        (None, true) => {
            println!("Next: ledgerful config view --section SECTION");
        }
        (Some(sec), false) => {
            println!("Next: ledgerful config verify --section {sec} --verbose");
        }
        (Some(_), true) => {}
    }
}
