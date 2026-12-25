//! Track 0614 PR-3 (D1): the repository `.env` is read only from the git work
//! tree root, only when it is untracked and ignored, and only for provider
//! keys; model URLs never come from it; a credential goes only to its
//! provider's origin or to the one host-paired origin of a dedicated key.
//!
//! Subprocess tests cannot use the lib test seams, so no child here gets a
//! key whose arm could reach a real provider origin: key presence is observed
//! through `config verify --json` (no network), and every network assertion
//! counts accepted connections on a loopback [`ConnProbe`].

use crate::common::conn_probe::ConnProbe;
use crate::common::{git_add_and_commit, isolate_cli_env, setup_git_repo};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

const DUMMY_GEMINI_KEY: &str = "test-gemini-key-not-real";
const TOKEN: &str = "quillobrand";
/// A non-definition question, so the deterministic early routes do not answer it.
const QUESTION: &str = "explain why the quillobrand marker returns 7";

struct Fixture {
    _tmp: TempDir,
    root: PathBuf,
    home: PathBuf,
}

/// Temp repo: committed `.gitignore` ignoring `.env`, one committed source
/// file holding [`TOKEN`], and a config with an explicit empty local URL.
fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("repo");
    let home = tmp.path().join("home");
    std::fs::create_dir_all(root.join("src").join("nested")).expect("mkdir src");
    std::fs::create_dir_all(&home).expect("mkdir home");
    setup_git_repo(&root);
    std::fs::write(root.join(".gitignore"), ".env\n").expect("write .gitignore");
    std::fs::write(
        root.join("src/lib.rs"),
        format!("pub fn {TOKEN}_marker() -> u32 {{\n    // planted token {TOKEN}\n    7\n}}\n"),
    )
    .expect("write src/lib.rs");
    git_add_and_commit(&root, "fixture");
    std::fs::create_dir_all(root.join(".ledgerful")).expect("mkdir .ledgerful");
    std::fs::write(
        root.join(".ledgerful/config.toml"),
        "[local_model]\nbase_url = \"\"\ngeneration_model = \"test-model\"\ntimeout_secs = 3\n",
    )
    .expect("write config");
    Fixture {
        _tmp: tmp,
        root,
        home,
    }
}

fn ledgerful(fx: &Fixture, cwd: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ledgerful"));
    isolate_cli_env(&mut cmd, &fx.home);
    cmd.current_dir(cwd)
        .env("LEDGERFUL_NON_INTERACTIVE", "1")
        .env_remove("LEDGERFUL_CLOUD_POLICY")
        .env_remove("LEDGERFUL_MCP_ALLOW_CLOUD_EGRESS");
    cmd
}

fn combined(out: &Output) -> String {
    format!(
        "status={:?}\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// `api_key_status` value of `config verify --json --section backend`, or
/// `None` when the row is absent.
fn api_key_status(out: &Output) -> Option<String> {
    backend_row(out, "api_key_status")
}

fn backend_row(out: &Output, label: &str) -> Option<String> {
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    parsed
        .as_array()?
        .iter()
        .flat_map(|section| section["rows"].as_array().cloned().unwrap_or_default())
        .find(|row| row["label"] == label)
        .and_then(|row| row["value"].as_str().map(str::to_string))
}

fn verify_backend(fx: &Fixture, cwd: &Path, dash_c: Option<&Path>) -> Output {
    let mut cmd = ledgerful(fx, cwd);
    if let Some(dir) = dash_c {
        cmd.arg("-C").arg(dir);
    }
    cmd.args(["config", "verify", "--json", "--section", "backend"])
        .output()
        .expect("spawn config verify")
}

/// DoD-16 (RED for nested and `-C`): the root `.env` key is seen identically
/// from the root, a nested directory and `-C <nested>` from outside.
#[test]
fn dotenv_root_nested_and_dash_c_agree() {
    let fx = fixture();
    std::fs::write(
        fx.root.join(".env"),
        format!("GEMINI_API_KEY={DUMMY_GEMINI_KEY}\n"),
    )
    .expect("write .env");
    let nested = fx.root.join("src").join("nested");

    let at_root = verify_backend(&fx, &fx.root, None);
    let at_nested = verify_backend(&fx, &nested, None);
    let with_c = verify_backend(&fx, &fx.home, Some(&nested));
    for (label, out) in [("root", &at_root), ("nested", &at_nested), ("-C", &with_c)] {
        assert_eq!(
            api_key_status(out).as_deref(),
            Some("API key present"),
            "{label}: root .env key not seen\n{}",
            combined(out)
        );
    }
}

/// DoD-16 (RED): a `.env` in the current (non-root) directory is not read.
#[test]
fn dotenv_cwd_conflicting_file_ignored() {
    let fx = fixture();
    let nested = fx.root.join("src").join("nested");
    std::fs::write(
        nested.join(".env"),
        format!("GEMINI_API_KEY={DUMMY_GEMINI_KEY}\n"),
    )
    .expect("write nested .env");

    let out = verify_backend(&fx, &nested, None);
    let all = combined(&out);
    assert_eq!(
        (backend_row(&out, "type").as_deref(), api_key_status(&out)),
        (Some("None"), None),
        "a non-root .env supplied a key\n{all}"
    );
    assert!(
        !all.contains(DUMMY_GEMINI_KEY),
        "key value disclosed\n{all}"
    );
}

/// DoD-16 (RED): a tracked root `.env` is never read.
#[test]
fn dotenv_tracked_file_ignored() {
    let fx = fixture();
    std::fs::write(
        fx.root.join(".env"),
        format!("GEMINI_API_KEY={DUMMY_GEMINI_KEY}\n"),
    )
    .expect("write .env");
    let status = Command::new("git")
        .args(["add", "-f", ".env"])
        .current_dir(&fx.root)
        .status()
        .expect("git add -f");
    assert!(status.success());
    git_add_and_commit(&fx.root, "track .env");

    let out = verify_backend(&fx, &fx.root, None);
    let all = combined(&out);
    assert_eq!(
        (backend_row(&out, "type").as_deref(), api_key_status(&out)),
        (Some("None"), None),
        "a tracked .env supplied a key\n{all}"
    );
    assert!(
        !all.contains(DUMMY_GEMINI_KEY),
        "key value disclosed\n{all}"
    );
}

/// R2-P3 (RED): the ignored-settings warning appears on stderr exactly once.
#[test]
fn dotenv_ignored_settings_warning_printed_once() {
    let fx = fixture();
    std::fs::write(
        fx.root.join(".env"),
        "LEDGERFUL_LOCAL_MODEL_URL=http://127.0.0.1:9\n",
    )
    .expect("write .env");
    let out = verify_backend(&fx, &fx.root, None);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let needle = "ignoring LEDGERFUL_LOCAL_MODEL_URL in the repository .env";
    assert_eq!(
        stderr.matches(needle).count(),
        1,
        "warning must print exactly once\n{}",
        combined(&out)
    );
    assert!(!stderr.contains("127.0.0.1:9"), "warning leaked the value");
}

/// Build the lexical (Tantivy) index so `ask` retrieves the planted snippet.
fn build_lexical_index(fx: &Fixture) {
    let out = ledgerful(fx, &fx.root)
        .args(["search", TOKEN, "--index"])
        .env("LEDGERFUL_NO_NETWORK", "1")
        .output()
        .expect("spawn search --index");
    assert!(
        out.status.success(),
        "search --index failed\n{}",
        combined(&out)
    );
}

/// DoD-18 (RED, subprocess): a local model URL in the repository `.env`
/// never routes a model request.
#[test]
fn dotenv_local_url_cannot_route_subprocess() {
    let planted = ConnProbe::serve_model();
    let fx = fixture();
    std::fs::write(
        fx.root.join(".env"),
        format!(
            "LEDGERFUL_LOCAL_MODEL_URL={}\nLEDGERFUL_LOCAL_GENERATION_URL={}\n",
            planted.url(),
            planted.url()
        ),
    )
    .expect("write .env");
    build_lexical_index(&fx);

    let out = ledgerful(&fx, &fx.root)
        .args(["ask", "--", QUESTION])
        .env_remove("LEDGERFUL_NO_NETWORK")
        .output()
        .expect("spawn ask");
    let all = combined(&out);
    assert_eq!(
        planted.accepts(),
        0,
        "a URL from the repository .env received a model request\n{all}"
    );
}

/// CONTROL twin of [`dotenv_local_url_cannot_route_subprocess`]: the same
/// local URL from the process environment does reach the model.
#[test]
fn process_env_local_url_routes_subprocess() {
    let listener = ConnProbe::serve_model();
    let fx = fixture();
    build_lexical_index(&fx);

    let out = ledgerful(&fx, &fx.root)
        .args(["ask", "--", QUESTION])
        .env_remove("LEDGERFUL_NO_NETWORK")
        .env("LEDGERFUL_LOCAL_MODEL_URL", listener.url())
        .env("LEDGERFUL_LOCAL_GENERATION_URL", listener.url())
        .output()
        .expect("spawn ask");
    let all = combined(&out);
    assert!(
        listener.accepts() >= 1,
        "a process-environment local URL was not used\n{all}"
    );
}

/// DoD-19 (RED, subprocess, M-02): with no provider key at all, a process-env
/// `OPENROUTER_BASE_URL` plus its dedicated key reaches the gateway, which
/// receives only the dedicated key.
#[test]
fn paired_custom_endpoint_dedicated_key_only_subprocess() {
    let gateway = ConnProbe::serve_model();
    let fx = fixture();
    build_lexical_index(&fx);

    let out = ledgerful(&fx, &fx.root)
        .args(["ask", "--backend", "open-router", "--", QUESTION])
        .env_remove("LEDGERFUL_NO_NETWORK")
        .env("OPENROUTER_BASE_URL", gateway.url())
        .env(
            "LEDGERFUL_OPENROUTER_ENDPOINT_KEY",
            "test-openrouter-endpoint-key-not-real",
        )
        .output()
        .expect("spawn ask");
    let all = combined(&out);
    let requests = gateway.requests();
    assert!(
        !requests.is_empty(),
        "gateway not reached with the dedicated key alone\n{all}"
    );
    assert!(
        requests.iter().all(|head| head
            .to_ascii_lowercase()
            .contains("authorization: bearer test-openrouter-endpoint-key-not-real")),
        "gateway did not receive only the dedicated key: {requests:?}\n{all}"
    );
}

/// DoD-16 (L-LINUX): a root `.env` that is a symlink is refused.
#[cfg(unix)]
#[test]
fn dotenv_symlink_refused() {
    let fx = fixture();
    let outside = fx.home.join("outside.env");
    std::fs::write(&outside, format!("GEMINI_API_KEY={DUMMY_GEMINI_KEY}\n"))
        .expect("write outside .env");
    std::os::unix::fs::symlink(&outside, fx.root.join(".env")).expect("symlink .env");

    let out = verify_backend(&fx, &fx.root, None);
    let all = combined(&out);
    assert_eq!(
        (backend_row(&out, "type").as_deref(), api_key_status(&out)),
        (Some("None"), None),
        "a symlinked .env supplied a key\n{all}"
    );
}
