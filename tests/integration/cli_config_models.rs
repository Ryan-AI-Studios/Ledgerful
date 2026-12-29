//! Track 0747: the model choice of the machine (`machine.toml`), observed
//! through the real binary. The config directory is always a temporary one
//! outside the fixture repository.

use crate::common::conn_probe::ConnProbe;
use crate::common::{git_add_and_commit, isolate_cli_env, nested_repo_root, setup_git_repo};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

const TOKEN: &str = "zorbleflux";
const QUESTION: &str = "explain why the zorbleflux marker returns 42";
const OFF_HEADER: &str = "Retrieved context (synthesis skipped: answers are off on this machine):";

struct Fixture {
    /// Keeps the fixture alive (read by the unix link test).
    #[cfg_attr(not(unix), allow(dead_code))]
    tmp: TempDir,
    root: PathBuf,
    home: PathBuf,
    /// The user config directory, outside the repository.
    machine: PathBuf,
}

/// A committed file holding [`TOKEN`] and a project config naming `local_url`.
fn fixture(local_url: &str) -> Fixture {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = nested_repo_root(tmp.path());
    let home = tmp.path().join("home");
    let machine = tmp.path().join("machine");
    std::fs::create_dir_all(root.join("src")).expect("mkdir src");
    std::fs::create_dir_all(&home).expect("mkdir home");
    std::fs::create_dir_all(&machine).expect("mkdir machine");
    setup_git_repo(&root);
    std::fs::write(
        root.join("src/lib.rs"),
        format!("pub fn {TOKEN}_marker() -> u32 {{\n    // planted token {TOKEN}\n    42\n}}\n"),
    )
    .expect("write src/lib.rs");
    git_add_and_commit(&root, "fixture: planted token");
    std::fs::create_dir_all(root.join(".ledgerful")).expect("mkdir .ledgerful");
    std::fs::write(
        root.join(".ledgerful/config.toml"),
        format!(
            "[local_model]\nbase_url = \"{local_url}\"\ngeneration_model = \"my-model\"\nembedding_model = \"my-model\"\ntimeout_secs = 3\n"
        ),
    )
    .expect("write config");
    Fixture {
        tmp,
        root,
        home,
        machine,
    }
}

fn ledgerful(fx: &Fixture) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ledgerful"));
    isolate_cli_env(&mut cmd, &fx.home);
    cmd.current_dir(&fx.root)
        .env("LEDGERFUL_CONFIG_HOME", &fx.machine)
        .env("LEDGERFUL_NON_INTERACTIVE", "1")
        .env_remove("LEDGERFUL_CLOUD_POLICY")
        .env_remove("LEDGERFUL_MCP_ALLOW_CLOUD_EGRESS");
    cmd
}

fn run(fx: &Fixture, args: &[&str]) -> Output {
    ledgerful(fx).args(args).output().expect("spawn ledgerful")
}

fn combined(out: &Output) -> String {
    format!(
        "status={:?}\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn build_lexical_index(fx: &Fixture) {
    let out = ledgerful(fx)
        .args(["search", TOKEN, "--index"])
        .env("LEDGERFUL_NO_NETWORK", "1")
        .output()
        .expect("spawn search --index");
    assert!(out.status.success(), "{}", combined(&out));
}

/// Every environment variable that could name a model server points at
/// `probe`, with dummy keys that would be accepted there.
fn with_model_env<'a>(cmd: &'a mut Command, probe: &ConnProbe) -> &'a mut Command {
    cmd.env("LEDGERFUL_LOCAL_MODEL_URL", probe.url())
        .env("LEDGERFUL_LOCAL_GENERATION_URL", probe.url())
        .env("LEDGERFUL_LOCAL_EMBEDDING_URL", probe.url())
        .env("LEDGERFUL_EMBEDDING_MODEL", "my-model")
        .env("LEDGERFUL_GENERATION_MODEL", "my-model")
        .env("OPENROUTER_BASE_URL", probe.url())
        .env("LEDGERFUL_OPENROUTER_ENDPOINT_KEY", "test-key-not-real")
        .env("OLLAMA_CLOUD_URL", probe.url())
        .env("OLLAMA_CLOUD_MODEL", "my-model")
        .env("LEDGERFUL_OLLAMA_CLOUD_ENDPOINT_KEY", "test-key-not-real")
}

#[test]
fn machine_off_makes_no_request() {
    let probe = ConnProbe::serve_model();
    let fx = fixture(&probe.url());
    build_lexical_index(&fx);
    let out = run(
        &fx,
        &[
            "config",
            "models",
            "--answers",
            "off",
            "--embeddings",
            "off",
        ],
    );
    assert!(out.status.success(), "{}", combined(&out));
    // A change, so `scan --impact` has something to enrich.
    std::fs::write(fx.root.join("src/extra.rs"), "pub fn extra() {}\n").expect("change");

    let commands: [&[&str]; 4] = [
        &["ask", "--", QUESTION],
        &["doctor"],
        &["search", "--semantic", TOKEN],
        &["scan", "--impact"],
    ];
    for args in commands {
        let out = with_model_env(&mut ledgerful(&fx), &probe)
            .args(args)
            .output()
            .expect("spawn ledgerful");
        assert_eq!(
            probe.accepts(),
            0,
            "{args:?} connected:\n{}",
            combined(&out)
        );
        if args[0] == "ask" {
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success(), "{}", combined(&out));
            assert!(stdout.contains(OFF_HEADER), "{}", combined(&out));
            assert!(stdout.contains(TOKEN), "{}", combined(&out));
        }
    }
}

#[test]
fn config_models_round_trip_keeps_the_other_side() {
    let fx = fixture("");
    for args in [
        &[
            "config",
            "models",
            "--answers",
            "local",
            "--url",
            "http://127.0.0.1:9000",
            "--model",
            "my-model",
        ][..],
        &["config", "models", "--embeddings", "off"][..],
    ] {
        let out = run(&fx, args);
        assert!(out.status.success(), "{}", combined(&out));
    }
    let out = run(&fx, &["config", "models", "--json"]);
    assert!(out.status.success(), "{}", combined(&out));
    let view: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(view["answers"]["use"], "local");
    assert_eq!(view["answers"]["url"], "http://127.0.0.1:9000");
    assert_eq!(view["answers"]["model"], "my-model");
    assert_eq!(view["embeddings"]["use"], "off");
    assert_eq!(view["embeddings"]["url"], serde_json::Value::Null);

    let out = run(&fx, &["config", "verify"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("answers.url"), "{}", combined(&out));
    assert!(stdout.contains("explicit (machine)"), "{}", combined(&out));
    assert!(stdout.contains("embeddings.use"), "{}", combined(&out));

    let out = run(&fx, &["config", "models", "--url", "http://127.0.0.1:9000"]);
    assert!(!out.status.success(), "a value needs a side");
}

#[test]
fn config_home_inside_the_repository_is_refused() {
    let fx = fixture("");
    let inside = fx.root.join("machine");
    let write = |dir: &Path| {
        ledgerful(&fx)
            .env("LEDGERFUL_CONFIG_HOME", dir)
            .args(["config", "models", "--answers", "off"])
            .output()
            .expect("spawn ledgerful")
    };
    let out = write(&inside);
    assert!(!out.status.success(), "{}", combined(&out));
    assert!(!inside.exists(), "a refused write leaves no folder behind");

    // Planted by the repository: refused, so both sides are off.
    std::fs::create_dir_all(&inside).expect("repository folder");
    std::fs::write(
        inside.join("machine.toml"),
        "[answers]\nuse = \"local\"\nurl = \"http://127.0.0.1:9000\"\n",
    )
    .expect("plant");
    let out = ledgerful(&fx)
        .env("LEDGERFUL_CONFIG_HOME", &inside)
        .args(["config", "models", "--json"])
        .output()
        .expect("spawn ledgerful");
    let view: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(view["answers"]["use"], "off", "{}", combined(&out));
    assert!(view["problem"].is_string(), "{}", combined(&out));
}

#[cfg(unix)]
#[test]
fn linked_machine_file_is_refused() {
    let fx = fixture("");
    let target = fx.tmp.path().join("elsewhere.toml");
    std::fs::write(&target, "[answers]\nuse = \"off\"\n").expect("target");
    std::os::unix::fs::symlink(&target, fx.machine.join("machine.toml")).expect("link");
    let out = run(&fx, &["config", "verify"]);
    assert!(!out.status.success(), "{}", combined(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("is refused"),
        "{}",
        combined(&out)
    );
}

/// `ask` with a failed local model and a configured cloud provider.
fn ask_with_dead_local(extra: &[&str]) -> (Output, usize) {
    let local = ConnProbe::start();
    let cloud = ConnProbe::serve_model();
    let fx = fixture(&local.url());
    build_lexical_index(&fx);

    let out = ledgerful(&fx)
        .arg("ask")
        .args(extra)
        .args(["--", QUESTION])
        .env("OPENROUTER_BASE_URL", cloud.url())
        .env("LEDGERFUL_OPENROUTER_ENDPOINT_KEY", "test-key-not-real")
        .output()
        .expect("spawn ask");
    let accepts = cloud.accepts();
    (out, accepts)
}

/// Without a machine file a failed local model stops there and says how to
/// allow the cloud.
#[test]
fn failed_local_model_sends_nothing_to_the_cloud() {
    let (out, accepts) = ask_with_dead_local(&[]);
    let all = combined(&out);
    assert_eq!(accepts, 0, "{all}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    for command in [
        "ledgerful config models --answers cloud --provider openrouter",
        "ledgerful ask --backend open-router",
    ] {
        assert!(stderr.contains(command), "{all}");
    }
}

#[test]
fn cloud_backend_on_the_command_line_reaches_the_cloud() {
    let (out, accepts) = ask_with_dead_local(&["--backend", "open-router"]);
    let all = combined(&out);
    assert!(accepts >= 1, "{all}");
    assert!(all.contains("provider=openrouter"), "{all}");
    assert!(!all.contains("Local Model Response"), "{all}");
}

/// 0751: one command sets, shows and removes the backup.
#[test]
fn config_models_backup_is_set_shown_and_dropped_when_it_no_longer_fits() {
    let fx = fixture("");
    let models = |args: &[&str]| {
        let mut all = vec!["config", "models"];
        all.extend_from_slice(args);
        run(&fx, &all)
    };
    let view = || -> serde_json::Value {
        serde_json::from_slice(&models(&["--json"]).stdout).expect("json")
    };
    let out = models(&["--backup", "cloud", "--backup-provider", "openrouter"]);
    assert!(!out.status.success(), "a backup needs a default");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("--answers"),
        "{}",
        combined(&out)
    );

    let local = ["--answers", "local", "--url", "http://127.0.0.1:9000"];
    assert!(models(&local).status.success());
    for wrong in [
        &["--backup", "local", "--backup-url", "http://127.0.0.1:9000"][..],
        &["--backup", "cloud"][..],
        &["--backup-model", "my-model"][..],
    ] {
        assert!(!models(wrong).status.success(), "{wrong:?}");
    }
    let out = models(&["--backup", "cloud", "--backup-provider", "openrouter"]);
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(view()["answers"]["backup"]["use"], "cloud");
    assert_eq!(view()["answers"]["backup"]["provider"], "openrouter");

    let out = run(&fx, &["config", "verify", "--json"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("answers.backup.key"), "{}", combined(&out));
    assert!(
        stdout.contains("missing: this model cannot answer"),
        "{}",
        combined(&out)
    );

    let out = models(&["--answers", "cloud", "--provider", "openrouter"]);
    assert!(out.status.success(), "{}", combined(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("Removed the backup"),
        "{}",
        combined(&out)
    );
    assert!(view()["answers"]["backup"].is_null());

    let out = models(&[
        "--backup",
        "local",
        "--backup-url",
        "http://127.0.0.1:9000/v1?token=zzsecretzz",
        "--json",
    ]);
    assert!(out.status.success(), "{}", combined(&out));
    assert!(
        !String::from_utf8_lossy(&out.stdout).contains("zzsecretzz"),
        "{}",
        combined(&out)
    );
    assert_eq!(view()["answers"]["url"], serde_json::Value::Null);
    assert_eq!(view()["answers"]["backup"]["use"], "local");

    assert!(models(&["--backup", "none"]).status.success());
    assert!(view()["answers"]["backup"].is_null());
    assert_eq!(view()["answers"]["use"], "cloud");
}

/// 0757: a server without a model name is one that `ask` uses, so `doctor`
/// names it, also when a broken project config leaves the environment alone.
#[test]
fn doctor_names_a_server_without_a_model_name() {
    let project = "[local_model]\ntimeout_secs = 3\n";
    let fx = fixture("");
    let config = fx.root.join(".ledgerful/config.toml");
    std::fs::write(&config, project).expect("write config");
    let none = combined(&run(&fx, &["doctor"]));
    assert!(
        none.contains("Completion Model:    Not configured"),
        "{none}"
    );

    for text in [project, "not = [ toml"] {
        std::fs::write(&config, text).expect("write config");
        let out = ledgerful(&fx)
            .arg("doctor")
            .env("LEDGERFUL_LOCAL_MODEL_URL", "http://127.0.0.1:9")
            .output()
            .expect("spawn doctor");
        let shown = combined(&out);
        let line = shown
            .lines()
            .find(|line| line.starts_with("Completion Model:"))
            .unwrap_or_default();
        assert!(!line.contains("Not configured"), "{text}: {shown}");
    }

    // With a provider list `ask` uses the local server before any cloud entry.
    std::fs::write(
        &config,
        "[local_model]\nbase_url = \"http://127.0.0.1:9\"\n\n[[ask.providers.priority]]\nbackend = \"gemini\"\n",
    )
    .expect("write config");
    let out = ledgerful(&fx)
        .arg("doctor")
        .env("GEMINI_API_KEY", "test-key-not-real")
        .output()
        .expect("spawn doctor");
    let shown = combined(&out);
    assert!(
        !shown.contains("Completion Model:    Not configured"),
        "{shown}"
    );

    // A server named only in the provider list is named and probed.
    std::fs::write(
        &config,
        "[[ask.providers.priority]]\nbackend = \"local\"\nbase_url = \"http://127.0.0.1:9\"\n",
    )
    .expect("write config");
    let shown = combined(&run(&fx, &["doctor"]));
    assert!(
        !shown.contains("Completion Model:    Not configured"),
        "{shown}"
    );
    let shown = combined(&run(&fx, &["doctor", "--json"]));
    assert!(!shown.contains("completion-not-configured"), "{shown}");

    // With only a Gemini key `ask` does not use that server.
    let probe = ConnProbe::start();
    std::fs::write(
        &config,
        format!("[local_model]\nbase_url = \"{}\"\n", probe.url()),
    )
    .expect("write config");
    let out = ledgerful(&fx)
        .arg("doctor")
        .env("GEMINI_API_KEY", "test-key-not-real")
        .env("LEDGERFUL_LOCAL_EMBEDDING_URL", "http://127.0.0.1:9")
        .output()
        .expect("spawn doctor");
    let shown = combined(&out);
    assert!(
        shown.contains("Completion Model:    Gemini (Cloud, not probed)"),
        "{shown}"
    );
}

/// 0830: this machine's choice replaces the project's list, so a server that
/// only the list names is not configured then.
#[test]
fn doctor_counts_a_listed_local_server_until_the_machine_decides() {
    let fx = fixture("");
    std::fs::write(
        fx.root.join(".ledgerful/config.toml"),
        "[[ask.providers.priority]]\nbackend = \"local\"\nbase_url = \"http://127.0.0.1:9\"\n",
    )
    .expect("write config");
    let shown = combined(&run(&fx, &["doctor", "--json"]));
    assert!(shown.contains("\"findings\""), "{shown}");
    assert!(!shown.contains("completion-not-configured"), "{shown}");
    let out = run(&fx, &["config", "models", "--answers", "off"]);
    assert!(out.status.success(), "{}", combined(&out));
    let shown = combined(&run(&fx, &["doctor", "--json"]));
    assert!(shown.contains("completion-not-configured"), "{shown}");
}

/// 0830: a cloud service that may not be asked is said to be so, and by what.
#[test]
fn doctor_says_why_the_chosen_cloud_is_not_asked() {
    let fx = fixture("");
    let config = fx.root.join(".ledgerful/config.toml");
    let gemini: &[(&str, &str)] = &[("GEMINI_API_KEY", "test-key-not-real")];
    let openrouter: &[(&str, &str)] = &[
        ("OPENROUTER_API_KEY", "test-key-not-real"),
        ("OPENROUTER_MODEL", "my-model"),
    ];
    let listed = "[[ask.providers.priority]]\nbackend = \"gemini\"\n";
    for (project, keys, service) in [
        ("", gemini, "Gemini (Cloud, not asked here: "),
        ("", openrouter, "OpenRouter (Cloud, not asked here: "),
        (listed, gemini, "(cloud not asked here: "),
    ] {
        std::fs::write(&config, project).expect("write config");
        for (name, value, by) in [
            (
                "LEDGERFUL_CLOUD_POLICY",
                "forbidden",
                "LEDGERFUL_CLOUD_POLICY=forbidden",
            ),
            ("LEDGERFUL_NO_NETWORK", "1", "LEDGERFUL_NO_NETWORK"),
        ] {
            let out = ledgerful(&fx)
                .arg("doctor")
                .envs(keys.iter().copied())
                .env(name, value)
                .output()
                .expect("spawn doctor");
            let shown = combined(&out);
            assert!(shown.contains(&format!("{service}{by})")), "{shown}");
            assert!(
                shown.contains("Completion Model:    Not configured"),
                "{shown}"
            );
        }
    }
}

/// 0757: without any model, the advice is not another `--backend` that fails.
#[test]
fn ask_without_a_model_names_the_command_that_sets_one() {
    let fx = fixture("");
    build_lexical_index(&fx);
    let local: &[&str] = &["ask", "--backend", "local", "--", QUESTION];
    for args in [&["ask", "--", QUESTION][..], local] {
        let shown = combined(&run(&fx, args));
        assert!(
            shown.contains("ledgerful config models"),
            "{args:?}: {shown}"
        );
        assert!(!shown.contains("--backend gemini"), "{args:?}: {shown}");
        assert!(!shown.contains("--backend local"), "{args:?}: {shown}");
    }

    // A machine set to a cloud provider lacks its key, not a local model.
    let out = run(
        &fx,
        &[
            "config",
            "models",
            "--answers",
            "cloud",
            "--provider",
            "openrouter",
        ],
    );
    assert!(out.status.success(), "{}", combined(&out));
    let shown = combined(&run(&fx, &["ask", "--", QUESTION]));
    assert!(
        shown.contains("This machine is set to OpenRouter"),
        "{shown}"
    );
}
