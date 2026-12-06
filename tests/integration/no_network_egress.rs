//! Track 0614 PR-1 (D2): `LEDGERFUL_NO_NETWORK` is authoritative for model
//! network access, observed through the real `ledgerful` binary and the real
//! `ledgerful mcp` stdio server.
//!
//! Every "zero network" assertion counts accepted TCP connections on a
//! loopback [`ConnProbe`]. Cloud arms are pointed at loopback listeners through
//! the process environment (`OPENROUTER_BASE_URL`); no child gets a Gemini key,
//! so the built-in Gemini origin is never eligible.

use crate::common::conn_probe::ConnProbe;
use crate::common::{git_add_and_commit, isolate_cli_env, setup_git_repo};
use ledgerful::impact::packet::{ChangedFile, ImpactPacket};
use ledgerful::state::storage::StorageManager;
use std::process::{Command, Output};
use tempfile::TempDir;

const TOKEN: &str = "zorbleflux";
const FORBIDDEN: &str =
    "cloud_policy_forbidden: Model network access is disabled by LEDGERFUL_NO_NETWORK.";
const CONTEXT_HEADER: &str = "Retrieved context (synthesis skipped: Model network access is disabled by LEDGERFUL_NO_NETWORK.):";
/// A non-definition question, so the deterministic early routes do not answer it.
const QUESTION: &str = "explain why the zorbleflux marker returns 42";

struct Fixture {
    _tmp: TempDir,
    root: std::path::PathBuf,
    home: std::path::PathBuf,
}

/// Temp repo with one committed file holding [`TOKEN`] and a local model URL.
/// `local_url = None` writes an explicit empty `base_url` (no local model).
fn fixture(local_url: Option<&str>) -> Fixture {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("repo");
    let home = tmp.path().join("home");
    std::fs::create_dir_all(root.join("src")).expect("mkdir src");
    std::fs::create_dir_all(&home).expect("mkdir home");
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
            "[local_model]\nbase_url = \"{}\"\ngeneration_model = \"test-model\"\ntimeout_secs = 3\n",
            local_url.unwrap_or("")
        ),
    )
    .expect("write config");
    Fixture {
        _tmp: tmp,
        root,
        home,
    }
}

fn ledgerful(fx: &Fixture) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ledgerful"));
    isolate_cli_env(&mut cmd, &fx.home);
    cmd.current_dir(&fx.root)
        .env("LEDGERFUL_NON_INTERACTIVE", "1")
        .env_remove("LEDGERFUL_CLOUD_POLICY")
        .env_remove("LEDGERFUL_MCP_ALLOW_CLOUD_EGRESS");
    cmd
}

/// Build the lexical (Tantivy) index so `ask` retrieves the planted snippet
/// with embeddings off (R10 fixture).
fn build_lexical_index(fx: &Fixture) {
    let out = ledgerful(fx)
        .args(["search", TOKEN, "--index"])
        .env("LEDGERFUL_NO_NETWORK", "1")
        .output()
        .expect("spawn search --index");
    assert!(
        out.status.success(),
        "search --index failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn combined(out: &Output) -> String {
    format!(
        "status={:?}\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// DoD-6 (RED): flag set, retrieved context exists → context only, the reason
/// on stdout, exit 0, and neither the local nor the cloud listener is contacted.
#[test]
fn no_network_ask_context_only_names_reason() {
    let local = ConnProbe::serve_model();
    let cloud = ConnProbe::serve_model();
    let fx = fixture(Some(&local.url()));
    build_lexical_index(&fx);

    let out = ledgerful(&fx)
        .args(["ask", "--", QUESTION])
        .env("LEDGERFUL_NO_NETWORK", "1")
        .env("OPENROUTER_API_KEY", "sk-or-test-not-real")
        .env("OPENROUTER_BASE_URL", cloud.url())
        .output()
        .expect("spawn ask");
    let all = combined(&out);
    let stdout = String::from_utf8_lossy(&out.stdout);

    assert_eq!(cloud.accepts(), 0, "cloud listener contacted:\n{all}");
    assert_eq!(local.accepts(), 0, "local listener contacted:\n{all}");
    assert!(out.status.success(), "expected exit 0:\n{all}");
    assert!(stdout.contains(CONTEXT_HEADER), "missing header:\n{all}");
    assert!(stdout.contains(TOKEN), "missing planted snippet:\n{all}");
}

/// DoD-6 (RED): an explicit cloud backend fails with the D2 code + sentence
/// and zero connections.
#[test]
fn no_network_ask_explicit_openrouter_fails_zero_connections() {
    let local = ConnProbe::serve_model();
    let cloud = ConnProbe::serve_model();
    let fx = fixture(Some(&local.url()));
    build_lexical_index(&fx);

    let out = ledgerful(&fx)
        .args(["ask", "--backend", "open-router", "--", QUESTION])
        .env("LEDGERFUL_NO_NETWORK", "1")
        .env("OPENROUTER_API_KEY", "sk-or-test-not-real")
        .env("OPENROUTER_BASE_URL", cloud.url())
        .output()
        .expect("spawn ask");
    let all = combined(&out);

    assert_eq!(cloud.accepts(), 0, "OpenRouter listener contacted:\n{all}");
    assert_eq!(local.accepts(), 0, "local listener contacted:\n{all}");
    assert!(!out.status.success(), "expected failure:\n{all}");
    assert!(
        all.contains(FORBIDDEN),
        "missing D2 code + sentence:\n{all}"
    );
}

/// DoD-6 (CONTROL twin): flag unset, the explicit OpenRouter request reaches
/// its (loopback) listener. 0614 D1: a loopback gateway takes the dedicated
/// endpoint key paired with the process-env URL (a provider key is refused).
#[test]
fn flag_unset_ask_explicit_openrouter_reaches_listener() {
    let cloud = ConnProbe::serve_model();
    let fx = fixture(None);
    build_lexical_index(&fx);

    let out = ledgerful(&fx)
        .args(["ask", "--backend", "open-router", "--", QUESTION])
        .env_remove("LEDGERFUL_NO_NETWORK")
        .env("LEDGERFUL_OPENROUTER_ENDPOINT_KEY", "sk-or-test-not-real")
        .env("OPENROUTER_BASE_URL", cloud.url())
        .output()
        .expect("spawn ask");
    let all = combined(&out);
    assert!(
        cloud.accepts() >= 1,
        "OpenRouter listener not reached:\n{all}"
    );
}

/// DoD-6 (RED): explicit Gemini (no key anywhere) fails with the D2 sentence.
#[test]
fn no_network_ask_explicit_gemini_fails_with_sentence() {
    let local = ConnProbe::serve_model();
    let fx = fixture(Some(&local.url()));
    build_lexical_index(&fx);

    let out = ledgerful(&fx)
        .args(["ask", "--backend", "gemini", "--", QUESTION])
        .env("LEDGERFUL_NO_NETWORK", "1")
        .output()
        .expect("spawn ask");
    let all = combined(&out);

    assert_eq!(local.accepts(), 0, "local listener contacted:\n{all}");
    assert!(!out.status.success(), "expected failure:\n{all}");
    assert!(
        all.contains(FORBIDDEN),
        "missing D2 code + sentence:\n{all}"
    );
}

/// DoD-6 (RED): nothing retrieved on the change-focused (packet-only) path →
/// fails with the D2 sentence instead of attempting a model.
#[test]
fn no_network_ask_no_snippets_fails_with_sentence() {
    let local = ConnProbe::serve_model();
    let fx = fixture(Some(&local.url()));
    // A saved change packet makes the query change-focused (fixture shape of
    // `mcp_cloud_egress.rs`); no lexical index is built, so nothing is retrieved.
    std::fs::write(fx.root.join("dirty.rs"), "fn pending_change() {}\n").expect("write dirty.rs");
    let state_dir = fx.root.join(".ledgerful/state");
    std::fs::create_dir_all(&state_dir).expect("mkdir state");
    let storage = StorageManager::init(&state_dir.join("ledger.db")).expect("init storage");
    let mut packet = ImpactPacket::default();
    packet.changes.push(ChangedFile {
        path: std::path::PathBuf::from("dirty.rs"),
        status: "Added".to_string(),
        ..Default::default()
    });
    storage.save_packet(&packet).expect("save packet");
    storage.shutdown().expect("shutdown storage");

    let out = ledgerful(&fx)
        .args(["ask", "--", "summarize the risk of this change"])
        .env("LEDGERFUL_NO_NETWORK", "1")
        .output()
        .expect("spawn ask");
    let all = combined(&out);

    assert_eq!(local.accepts(), 0, "local listener contacted:\n{all}");
    assert!(!out.status.success(), "expected failure:\n{all}");
    assert!(
        all.contains(FORBIDDEN),
        "missing D2 code + sentence:\n{all}"
    );
}

#[cfg(feature = "mcp")]
mod mcp {
    use super::*;
    use serde_json::{Value, json};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::process::Stdio;

    const SENTENCE: &str = "Model network access is disabled by LEDGERFUL_NO_NETWORK.";

    /// One `tools/call ask` against a real `ledgerful mcp` stdio server.
    fn mcp_ask(fx: &Fixture, server_env: &[(&str, String)], remove: &[&str]) -> Value {
        let mut cmd = ledgerful(fx);
        cmd.arg("-C")
            .arg(&fx.root)
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for key in remove {
            cmd.env_remove(key);
        }
        for (key, value) in server_env {
            cmd.env(key, value);
        }
        let mut child = cmd.spawn().expect("spawn ledgerful mcp");
        let request = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": { "name": "ask", "arguments": { "query": QUESTION } }
        })
        .to_string();
        {
            let stdin = child.stdin.as_mut().expect("mcp stdin");
            stdin
                .write_all(format!("Content-Length: {}\r\n\r\n{request}", request.len()).as_bytes())
                .expect("write request");
            stdin.flush().expect("flush request");
        }
        let stdout = child.stdout.take().expect("mcp stdout");
        let mut reader = BufReader::new(stdout);
        let mut length = 0usize;
        loop {
            let mut line = String::new();
            let n = reader.read_line(&mut line).expect("read header");
            assert!(n > 0, "mcp server closed stdout before replying");
            let trimmed = line.trim();
            if trimmed.is_empty() {
                break;
            }
            if let Some(v) = trimmed.strip_prefix("Content-Length:") {
                length = v.trim().parse().expect("content length");
            }
        }
        let mut body = vec![0u8; length];
        reader.read_exact(&mut body).expect("read body");
        let _ = child.kill();
        let _ = child.wait();
        serde_json::from_slice(&body).expect("json reply")
    }

    fn ask_text(reply: &Value) -> (bool, String) {
        let result = &reply["result"];
        (
            // `text_response` omits `isError` on success; absent means false.
            result["isError"].as_bool().unwrap_or(false),
            result["content"][0]["text"]
                .as_str()
                .unwrap_or("")
                .to_string(),
        )
    }

    /// DoD-7 (RED): real MCP `tools/call ask`, server env flag set, with and
    /// without the host cloud opt-in → `isError:false`, the D2 sentence and the
    /// planted snippet in the text, and zero model connections.
    #[test]
    fn mcp_tools_call_ask_no_network_context_only() {
        for allow_cloud in [false, true] {
            let local = ConnProbe::serve_model();
            let cloud = ConnProbe::serve_model();
            let fx = fixture(Some(&local.url()));
            build_lexical_index(&fx);
            let mut env = vec![
                ("LEDGERFUL_NO_NETWORK", "1".to_string()),
                ("OPENROUTER_API_KEY", "sk-or-test-not-real".to_string()),
                ("OPENROUTER_BASE_URL", cloud.url()),
            ];
            if allow_cloud {
                env.push(("LEDGERFUL_MCP_ALLOW_CLOUD_EGRESS", "1".to_string()));
            }
            let reply = mcp_ask(&fx, &env, &[]);
            let (is_error, text) = ask_text(&reply);
            let ctx = format!("allow_cloud={allow_cloud} reply={reply}");
            assert_eq!(cloud.accepts(), 0, "cloud listener contacted: {ctx}");
            assert_eq!(local.accepts(), 0, "local listener contacted: {ctx}");
            assert!(!is_error, "expected isError:false: {ctx}");
            assert!(text.contains(SENTENCE), "missing D2 sentence: {ctx}");
            assert!(text.contains(TOKEN), "missing planted snippet: {ctx}");
        }
    }

    /// DoD-7 (CONTROL twin): flag unset → the local model is attempted.
    #[test]
    fn mcp_tools_call_ask_flag_unset_local_attempted() {
        let local = ConnProbe::serve_model();
        let fx = fixture(Some(&local.url()));
        build_lexical_index(&fx);
        let reply = mcp_ask(&fx, &[], &["LEDGERFUL_NO_NETWORK"]);
        let (is_error, _text) = ask_text(&reply);
        assert!(local.accepts() >= 1, "local model not attempted: {reply}");
        assert!(!is_error, "expected isError:false: {reply}");
    }
}

/// Fixture with an embedding endpoint configured at `url` (no `dimensions`,
/// so the index path depends on the embedding probe).
fn embed_fixture(url: &str) -> Fixture {
    let fx = fixture(None);
    std::fs::write(
        fx.root.join(".ledgerful/config.toml"),
        format!(
            "[local_model]\nbase_url = \"{url}\"\nembedding_model = \"test-embed\"\ngeneration_model = \"test-model\"\ntimeout_secs = 3\n"
        ),
    )
    .expect("write embed config");
    std::fs::create_dir_all(fx.root.join(".ledgerful/state")).expect("mkdir state");
    // Lexical index + ledger state (flag set: no model traffic during setup).
    let out = ledgerful(&fx)
        .args(["index"])
        .env("LEDGERFUL_NO_NETWORK", "1")
        .output()
        .expect("spawn index");
    assert!(
        out.status.success(),
        "setup index failed:\n{}",
        combined(&out)
    );
    fx
}

/// Review R2 (P2, RED): human `search --semantic` names the D2 reason
/// instead of "embedding endpoint unreachable".
#[test]
fn no_network_search_semantic_names_reason() {
    let embed = ConnProbe::serve_model();
    let fx = embed_fixture(&embed.url());
    let out = ledgerful(&fx)
        .args(["search", TOKEN, "--semantic"])
        .env("LEDGERFUL_NO_NETWORK", "1")
        .output()
        .expect("spawn search --semantic");
    let text = combined(&out);
    assert_eq!(embed.accepts(), 0, "search --semantic connected:\n{text}");
    assert!(text.contains(FORBIDDEN), "missing D2 reason:\n{text}");
}

/// Review R2 (P2, RED): JSON `semantic.error` carries the D2 reason; the
/// envelope shape is unchanged.
#[test]
fn no_network_search_semantic_json_error_names_reason() {
    let embed = ConnProbe::serve_model();
    let fx = embed_fixture(&embed.url());
    let out = ledgerful(&fx)
        .args(["search", TOKEN, "--semantic", "--json"])
        .env("LEDGERFUL_NO_NETWORK", "1")
        .output()
        .expect("spawn search --semantic --json");
    let text = combined(&out);
    assert_eq!(
        embed.accepts(),
        0,
        "search --semantic --json connected:\n{text}"
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let env: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("not a single JSON envelope ({e}):\n{text}"));
    assert_eq!(env["schemaVersion"], 1, "envelope shape changed:\n{text}");
    let error = env["semantic"]["error"].as_str().unwrap_or("");
    assert!(
        error.contains(FORBIDDEN),
        "semantic.error must carry the D2 reason, got {error:?}:\n{text}"
    );
}

/// Review R2 (P2, RED): `index --semantic` names the D2 reason instead of a
/// dimension error.
#[test]
fn no_network_index_semantic_names_reason() {
    let embed = ConnProbe::serve_model();
    let fx = embed_fixture(&embed.url());
    let out = ledgerful(&fx)
        .args(["index", "--semantic"])
        .env("LEDGERFUL_NO_NETWORK", "1")
        .output()
        .expect("spawn index --semantic");
    let text = combined(&out);
    assert_eq!(embed.accepts(), 0, "index --semantic connected:\n{text}");
    assert!(text.contains(FORBIDDEN), "missing D2 reason:\n{text}");
}
