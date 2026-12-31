use crate::config::model::{VerifyConfig, VerifyStep};
use crate::platform::repository::{NodePackageManager, RepositoryProfile};

pub fn build_auto_policy(
    profile: &RepositoryProfile,
    config: &VerifyConfig,
    repo_root: &std::path::Path,
    scope: crate::verify::plan::VerifyScope,
) -> Vec<VerifyStep> {
    let mut steps = Vec::new();

    // 0. Neutral checks
    steps.push(VerifyStep {
        description: "Check for whitespace errors in working tree".to_string(),
        command: "git diff --check".to_string(),
        timeout_secs: None,
        shell: false,
    });
    steps.push(VerifyStep {
        description: "Check for whitespace errors in staging area".to_string(),
        command: "git diff --cached --check".to_string(),
        timeout_secs: None,
        shell: false,
    });

    // 1. Rust
    if let Some(_rust) = &profile.rust {
        steps.push(VerifyStep {
            description: "Check formatting".to_string(),
            command: "cargo fmt --all -- --check".to_string(),
            timeout_secs: None,
            shell: false,
        });
        steps.push(VerifyStep {
            description: "Lint".to_string(),
            command: "cargo clippy --all-targets --all-features -- -D warnings".to_string(),
            timeout_secs: None,
            shell: false,
        });
        let use_nextest = match config.prefer_nextest {
            Some(false) => false,
            _ => crate::verify::engine::probe_nextest(),
        };
        if use_nextest {
            let nextest_config_content =
                std::fs::read_to_string(repo_root.join(".config/nextest.toml")).unwrap_or_default();

            // toml::from_str — str::parse fails under toml 1.x on multi-table configs
            // (same bug as plan.rs; would leave has_ci permanently false).
            let has_ci = match toml::from_str::<toml::Value>(&nextest_config_content) {
                Ok(parsed) => parsed.get("profile").and_then(|p| p.get("ci")).is_some(),
                Err(_) => false,
            };

            let command = if has_ci {
                "cargo nextest run --workspace --all-features --profile ci".to_string()
            } else {
                "cargo nextest run --workspace --all-features".to_string()
            };

            steps.push(VerifyStep {
                description: "Test".to_string(),
                command,
                timeout_secs: None,
                shell: false,
            });
        } else {
            steps.push(VerifyStep {
                description: "Test".to_string(),
                command: "cargo test --workspace --all-features".to_string(),
                timeout_secs: None,
                shell: false,
            });
        }

        // Doctests are only included in full scope (slow/expensive).
        if scope == crate::verify::plan::VerifyScope::Full {
            steps.push(VerifyStep {
                description: "Doc tests".to_string(),
                command: "cargo test --workspace --all-features --doc".to_string(),
                timeout_secs: None,
                shell: false,
            });
        }
    }

    // 2. Node
    if let Some(node) = &profile.node {
        // Ambiguous lockfiles: emit only neutral checks, no package manager commands
        if node.package_manager != NodePackageManager::Ambiguous {
            let runner = match node.package_manager {
                NodePackageManager::Npm => "npm run",
                NodePackageManager::Pnpm => "pnpm run",
                NodePackageManager::Yarn => "yarn run",
                NodePackageManager::Bun => "bun run",
                NodePackageManager::Ambiguous => "npm run", // never reached: guarded above
            };

            // Prefer predefined scripts in order: lint, test:ci or test, build
            let try_add = |target: &str, steps: &mut Vec<VerifyStep>| {
                if node.scripts.contains(target) {
                    steps.push(VerifyStep {
                        description: format!("Run {}", target),
                        command: format!("{} {}", runner, target),
                        timeout_secs: None,
                        shell: false,
                    });
                    return true;
                }
                false
            };

            try_add("lint", &mut steps);
            // 0878: without `test:ci`, the `test` script runs only in a form
            // that ends by itself. The manager treats `pretest` and `posttest`
            // as it does for any script.
            if !try_add("test:ci", &mut steps)
                && node.scripts.contains("test")
                && crate::verify::plan::test_script_ends_by_itself(repo_root)
            {
                try_add("test", &mut steps);
            }
            try_add("build", &mut steps);
        }
    }

    // 3. Deno
    if let Some(deno) = &profile.deno {
        // Format
        if deno.tasks.contains("fmt") {
            steps.push(VerifyStep {
                description: "Run fmt task".to_string(),
                command: "deno task fmt".to_string(),
                timeout_secs: None,
                shell: false,
            });
        } else if !deno.workspaces_declared {
            steps.push(VerifyStep {
                description: "Check formatting".to_string(),
                command: "deno fmt --check".to_string(),
                timeout_secs: None,
                shell: false,
            });
        }

        // Lint
        if deno.tasks.contains("lint") {
            steps.push(VerifyStep {
                description: "Run lint task".to_string(),
                command: "deno task lint".to_string(),
                timeout_secs: None,
                shell: false,
            });
        } else if !deno.workspaces_declared {
            steps.push(VerifyStep {
                description: "Lint".to_string(),
                command: "deno lint".to_string(),
                timeout_secs: None,
                shell: false,
            });
        }

        // Test
        if deno.tasks.contains("test:ci") {
            steps.push(VerifyStep {
                description: "Run test:ci task".to_string(),
                command: "deno task test:ci".to_string(),
                timeout_secs: None,
                shell: false,
            });
        } else if !deno.workspaces_declared {
            steps.push(VerifyStep {
                description: "Test".to_string(),
                command: "deno test --cached-only".to_string(),
                timeout_secs: None,
                shell: false,
            });
        }

        // Build
        if deno.tasks.contains("build") {
            steps.push(VerifyStep {
                description: "Run build task".to_string(),
                command: "deno task build".to_string(),
                timeout_secs: None,
                shell: false,
            });
        }
    }

    // 4. Python (0693): one whole-project pytest step, only for a Python-only
    // project that holds a test-named file.
    if let Some(step) = crate::verify::plan::python_full_step(profile, repo_root) {
        steps.push(step);
    }

    // 5. Go (0695): one whole-project `go test ./...` step, only for a Go-only
    // project that holds a `.go` file the test command could list.
    if let Some(step) = crate::verify::plan::go_full_step(profile, repo_root) {
        steps.push(step);
    }

    steps
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::{DenoProfile, NodeProfile, RustProfile};
    use std::collections::BTreeSet;

    fn empty_profile() -> RepositoryProfile {
        RepositoryProfile {
            rust: None,
            node: None,
            deno: None,
            evidence: vec![],
            warnings: vec![],
        }
    }

    fn default_config() -> VerifyConfig {
        VerifyConfig::default()
    }

    #[test]
    fn auto_policy_neutral_repo() {
        let profile = empty_profile();
        let plan = build_auto_policy(
            &profile,
            &default_config(),
            std::path::Path::new("."),
            crate::verify::plan::VerifyScope::Full,
        );
        assert_eq!(
            plan.len(),
            2,
            "Neutral repo should emit only git diff checks"
        );
        assert_eq!(plan[0].command, "git diff --check");
        assert_eq!(plan[1].command, "git diff --cached --check");
    }

    #[test]
    fn auto_policy_rust_repo() {
        let mut profile = empty_profile();
        profile.rust = Some(RustProfile {
            is_virtual_workspace: false,
        });

        // Use a temp directory so there is no .config/nextest.toml (no ci profile).
        let tmp = tempfile::tempdir().unwrap();
        let plan = build_auto_policy(
            &profile,
            &default_config(),
            tmp.path(),
            crate::verify::plan::VerifyScope::Full,
        );
        assert_eq!(plan.len(), 6);
        assert_eq!(plan[0].command, "git diff --check");
        assert_eq!(plan[1].command, "git diff --cached --check");
        assert_eq!(plan[2].command, "cargo fmt --all -- --check");
        assert_eq!(
            plan[3].command,
            "cargo clippy --all-targets --all-features -- -D warnings"
        );
        // H3: use_nextest is now determined by probe_nextest(); no nextest.toml in tmpdir.
        let expected_cmd = if crate::verify::engine::probe_nextest() {
            "cargo nextest run --workspace --all-features"
        } else {
            "cargo test --workspace --all-features"
        };
        assert_eq!(plan[4].command, expected_cmd);
        assert_eq!(
            plan[5].command,
            "cargo test --workspace --all-features --doc"
        );
    }

    #[test]
    fn auto_policy_rust_prefer_nextest_false() {
        let mut profile = empty_profile();
        profile.rust = Some(RustProfile {
            is_virtual_workspace: false,
        });

        let mut config = default_config();
        config.prefer_nextest = Some(false);

        let plan = build_auto_policy(
            &profile,
            &config,
            std::path::Path::new("."),
            crate::verify::plan::VerifyScope::Full,
        );
        assert_eq!(plan.len(), 6);
        assert_eq!(plan[2].command, "cargo fmt --all -- --check");
        assert_eq!(
            plan[3].command,
            "cargo clippy --all-targets --all-features -- -D warnings"
        );
        assert_eq!(plan[4].command, "cargo test --workspace --all-features");
        assert_eq!(
            plan[5].command,
            "cargo test --workspace --all-features --doc"
        );
    }

    #[test]
    fn auto_policy_node_repo() {
        let mut profile = empty_profile();
        let mut scripts = BTreeSet::new();
        scripts.insert("format".to_string()); // should be ignored
        scripts.insert("lint".to_string());
        scripts.insert("typecheck".to_string()); // should be ignored
        scripts.insert("test".to_string()); // should be ignored
        scripts.insert("test:ci".to_string());
        scripts.insert("build".to_string());

        profile.node = Some(NodeProfile {
            package_manager: NodePackageManager::Npm,
            scripts,
            workspaces_declared: false,
        });

        let plan = build_auto_policy(
            &profile,
            &default_config(),
            std::path::Path::new("."),
            crate::verify::plan::VerifyScope::Full,
        );
        assert_eq!(plan.len(), 5);
        // git checks (2) + lint, test:ci, build
        assert_eq!(plan[2].command, "npm run lint");
        assert_eq!(plan[3].command, "npm run test:ci");
        assert_eq!(plan[4].command, "npm run build");
    }

    fn node_full_commands(
        package_json: &str,
        scripts: &[&str],
        manager: NodePackageManager,
    ) -> Vec<String> {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("package.json"), package_json).unwrap();
        let mut profile = empty_profile();
        profile.node = Some(NodeProfile {
            package_manager: manager,
            scripts: scripts.iter().map(|name| name.to_string()).collect(),
            workspaces_declared: false,
        });
        build_auto_policy(
            &profile,
            &default_config(),
            tmp.path(),
            crate::verify::plan::VerifyScope::Full,
        )
        .into_iter()
        .skip(2)
        .map(|step| step.command)
        .collect()
    }

    #[test]
    fn auto_policy_node_runs_a_test_script_that_ends_by_itself() {
        for form in [
            "node --test",
            "vitest run",
            "jest",
            "mocha",
            "  node --test ",
        ] {
            let package = format!("{{\"scripts\":{{\"test\":\"{form}\"}}}}");
            for (manager, runner) in [
                (NodePackageManager::Npm, "npm"),
                (NodePackageManager::Pnpm, "pnpm"),
                (NodePackageManager::Yarn, "yarn"),
                (NodePackageManager::Bun, "bun"),
            ] {
                assert_eq!(
                    node_full_commands(&package, &["lint", "test", "build"], manager),
                    vec![
                        format!("{runner} run lint"),
                        format!("{runner} run test"),
                        format!("{runner} run build"),
                    ],
                    "{form}"
                );
            }
            assert!(
                node_full_commands(&package, &["test"], NodePackageManager::Ambiguous).is_empty(),
                "{form}"
            );
        }
    }

    #[test]
    fn auto_policy_node_leaves_every_other_test_script_out() {
        for form in [
            "vitest",
            "echo \\\"Error: no test specified\\\" && exit 1",
            "jest --watch",
            "jest --ci",
            "node --test test/",
            "tsc",
        ] {
            let package = format!("{{\"scripts\":{{\"test\":\"{form}\"}}}}");
            serde_json::from_str::<serde_json::Value>(&package).unwrap();
            assert!(
                node_full_commands(&package, &["test"], NodePackageManager::Npm).is_empty(),
                "{form}"
            );
        }
        // No `test` script, and a manifest that cannot be read.
        for package in ["{\"scripts\":{}}", "{"] {
            assert!(
                node_full_commands(package, &["test"], NodePackageManager::Npm).is_empty(),
                "{package}"
            );
        }
    }

    #[test]
    fn auto_policy_node_mocha_with_settings_is_not_run() {
        let commands = |package: &str, settings: Option<&str>| {
            let tmp = tempfile::tempdir().unwrap();
            std::fs::write(tmp.path().join("package.json"), package).unwrap();
            if let Some(name) = settings {
                std::fs::write(tmp.path().join(name), "{\"watch\": true}\n").unwrap();
            }
            let mut profile = empty_profile();
            profile.node = Some(NodeProfile {
                package_manager: NodePackageManager::Npm,
                scripts: BTreeSet::from(["test".to_string()]),
                workspaces_declared: false,
            });
            build_auto_policy(
                &profile,
                &default_config(),
                tmp.path(),
                crate::verify::plan::VerifyScope::Full,
            )
            .iter()
            .any(|step| step.command == "npm run test")
        };
        let plain = "{\"scripts\":{\"test\":\"mocha\"}}";
        assert!(commands(plain, None), "control");
        for name in [".mocharc.json", ".mocharc.yml", ".mocharc.cjs"] {
            assert!(!commands(plain, Some(name)), "{name}");
        }
        assert!(!commands(
            "{\"scripts\":{\"test\":\"mocha\"},\"mocha\":{\"watch\":true}}",
            None
        ));
    }

    #[test]
    fn auto_policy_node_test_ci_takes_the_place_of_test() {
        assert_eq!(
            node_full_commands(
                "{\"scripts\":{\"test\":\"jest\",\"test:ci\":\"x\"}}",
                &["test", "test:ci"],
                NodePackageManager::Npm
            ),
            vec!["npm run test:ci".to_string()]
        );
    }

    #[test]
    fn auto_policy_node_yarn() {
        let mut profile = empty_profile();
        let mut scripts = BTreeSet::new();
        scripts.insert("build".to_string());

        profile.node = Some(NodeProfile {
            package_manager: NodePackageManager::Yarn,
            scripts,
            workspaces_declared: false,
        });

        let plan = build_auto_policy(
            &profile,
            &default_config(),
            std::path::Path::new("."),
            crate::verify::plan::VerifyScope::Full,
        );
        assert_eq!(plan.len(), 3);
        assert_eq!(plan[2].command, "yarn run build");
    }

    #[test]
    fn auto_policy_deno_repo() {
        let mut profile = empty_profile();
        let mut tasks = BTreeSet::new();
        tasks.insert("test:ci".to_string());

        profile.deno = Some(DenoProfile {
            config_path: "deno.json".to_string(),
            tasks,
            workspaces_declared: false,
        });

        let plan = build_auto_policy(
            &profile,
            &default_config(),
            std::path::Path::new("."),
            crate::verify::plan::VerifyScope::Full,
        );
        assert_eq!(plan.len(), 5); // git checks (2) + fmt builtin + lint builtin + test:ci task
        assert_eq!(plan[2].command, "deno fmt --check");
        assert_eq!(plan[3].command, "deno lint");
        assert_eq!(plan[4].command, "deno task test:ci");
    }

    #[test]
    fn auto_policy_deno_workspace() {
        let mut profile = empty_profile();
        let tasks = BTreeSet::new();

        profile.deno = Some(DenoProfile {
            config_path: "deno.json".to_string(),
            tasks,
            workspaces_declared: true,
        });

        let plan = build_auto_policy(
            &profile,
            &default_config(),
            std::path::Path::new("."),
            crate::verify::plan::VerifyScope::Full,
        );
        assert_eq!(
            plan.len(),
            2,
            "Deno workspace without root tasks should run only git diff checks (avoid unsafe built-ins)"
        );
    }

    #[test]
    fn auto_policy_mixed_repo() {
        let mut profile = empty_profile();
        profile.rust = Some(RustProfile {
            is_virtual_workspace: false,
        });
        let mut scripts = BTreeSet::new();
        scripts.insert("test:ci".to_string());
        profile.node = Some(NodeProfile {
            package_manager: NodePackageManager::Pnpm,
            scripts,
            workspaces_declared: false,
        });

        let plan = build_auto_policy(
            &profile,
            &default_config(),
            std::path::Path::new("."),
            crate::verify::plan::VerifyScope::Full,
        );
        // Rust tests and Node tests
        assert!(
            plan.iter()
                .any(|s| s.command == "cargo test --workspace --all-features --doc")
        );
        assert!(plan.iter().any(|s| s.command == "pnpm run test:ci"));
    }

    #[test]
    fn auto_policy_deterministic_rendering() {
        let mut profile = empty_profile();
        let mut scripts = BTreeSet::new();
        scripts.insert("lint".to_string());
        scripts.insert("test:ci".to_string());
        profile.node = Some(NodeProfile {
            package_manager: NodePackageManager::Npm,
            scripts,
            workspaces_declared: false,
        });

        let plan1 = build_auto_policy(
            &profile,
            &default_config(),
            std::path::Path::new("."),
            crate::verify::plan::VerifyScope::Full,
        );
        let plan2 = build_auto_policy(
            &profile,
            &default_config(),
            std::path::Path::new("."),
            crate::verify::plan::VerifyScope::Full,
        );

        assert_eq!(plan1.len(), plan2.len());
        for (a, b) in plan1.iter().zip(plan2.iter()) {
            assert_eq!(a.command, b.command);
            assert_eq!(a.description, b.description);
        }
    }

    #[test]
    fn auto_policy_node_ambiguous_produces_only_neutral() {
        let mut profile = empty_profile();
        let mut scripts = BTreeSet::new();
        scripts.insert("lint".to_string());
        scripts.insert("test:ci".to_string());
        profile.node = Some(NodeProfile {
            package_manager: NodePackageManager::Ambiguous,
            scripts,
            workspaces_declared: false,
        });

        let plan = build_auto_policy(
            &profile,
            &default_config(),
            std::path::Path::new("."),
            crate::verify::plan::VerifyScope::Full,
        );
        assert_eq!(
            plan.len(),
            2,
            "Ambiguous package manager should produce only neutral git checks"
        );
        assert_eq!(plan[0].command, "git diff --check");
        assert_eq!(plan[1].command, "git diff --cached --check");
    }

    #[test]
    fn auto_policy_node_bun_uses_run_syntax() {
        let mut profile = empty_profile();
        let mut scripts = BTreeSet::new();
        scripts.insert("build".to_string());
        profile.node = Some(NodeProfile {
            package_manager: NodePackageManager::Bun,
            scripts,
            workspaces_declared: false,
        });

        let plan = build_auto_policy(
            &profile,
            &default_config(),
            std::path::Path::new("."),
            crate::verify::plan::VerifyScope::Full,
        );
        assert_eq!(plan.len(), 3);
        assert_eq!(plan[2].command, "bun run build");
    }
}
