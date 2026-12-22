//! Track 0614 PR-2 (D3): the commit-msg hook drafts intent only with a
//! verified loopback model, inside one absolute 2 s deadline, and otherwise
//! falls back to the commit message.
//!
//! Every child runs isolated from host keys and templates. Cloud arms are made
//! eligible only towards loopback [`ConnProbe`] listeners: OpenRouter through
//! the process environment (`OPENROUTER_BASE_URL` + a dummy key), Ollama Cloud
//! through repo config (`ollama_cloud_url` + dummy key + model). Every
//! "never reached" assertion counts accepted TCP connections.

use crate::common::conn_probe::ConnProbe;
use crate::common::{git_add_and_commit, isolate_cli_env, setup_git_repo};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;
use tempfile::TempDir;

const ATTEMPT_LINE: &str = "[Ledgerful] Drafting intent with the local model...";
const OLD_ATTEMPT_LINE: &str = "Drafting change intent via local LLM";
const FALLBACK_PREFIX: &str = "[Ledgerful] Local intent draft unavailable (";
const FALLBACK_SUFFIX: &str = "); using the commit message.";
/// Non-conventional, non-trivial subject: only the model can draft it.
const SUBJECT: &str = "Rework the widget pipeline";
const COMMIT_MSG: &str = "Rework the widget pipeline\n\nThe old pipeline dropped late widgets.";
const DRAFTED_WHAT: &str = "Loopback drafted summary zq7";

struct CloudProbes {
    ollama: ConnProbe,
    openrouter: ConnProbe,
}

impl CloudProbes {
    /// Listeners that read the request and close without answering, so a
    /// cascade that reaches one keeps going to the next.
    fn start() -> Self {
        Self {
            ollama: ConnProbe::start(),
            openrouter: ConnProbe::start(),
        }
    }

    fn assert_untouched(&self, all: &str) {
        assert_eq!(
            self.ollama.accepts(),
            0,
            "Ollama Cloud listener contacted by the hook:\n{all}"
        );
        assert_eq!(
            self.openrouter.accepts(),
            0,
            "OpenRouter listener contacted by the hook:\n{all}"
        );
    }
}

struct HookRepo {
    _tmp: TempDir,
    root: PathBuf,
    home: PathBuf,
    cloud: CloudProbes,
}

fn ledgerful(home: &Path, root: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ledgerful"));
    isolate_cli_env(&mut cmd, home);
    cmd.current_dir(root)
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

/// Temp repo, `ledgerful init`, then `[local_model]` pointed at `local_url`
/// with an eligible Ollama Cloud arm aimed at a loopback listener.
fn hook_repo(local_url: &str) -> HookRepo {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("repo");
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&root).expect("mkdir repo");
    std::fs::create_dir_all(&home).expect("mkdir home");
    setup_git_repo(&root);
    std::fs::write(root.join("README.md"), "fixture\n").expect("write README");
    git_add_and_commit(&root, "initial commit");

    let init = ledgerful(&home, &root)
        .arg("init")
        .output()
        .expect("spawn init");
    assert!(init.status.success(), "init failed:\n{}", combined(&init));

    let cloud = CloudProbes::start();
    let config_path = root.join(".ledgerful").join("config.toml");
    let config = std::fs::read_to_string(&config_path).expect("read config");
    let default_line = "base_url = \"http://127.0.0.1:8081\"";
    assert!(
        config.contains(default_line),
        "init config has no default local base_url line:\n{config}"
    );
    let local_block = format!(
        "base_url = \"{local_url}\"\ngeneration_model = \"test-model\"\nollama_cloud_url = \"{}\"\nollama_cloud_api_key = \"test-ollama-key-not-real\"\nollama_cloud_model = \"test-cloud-model\"",
        cloud.ollama.url()
    );
    std::fs::write(&config_path, config.replacen(default_line, &local_block, 1))
        .expect("write config");

    HookRepo {
        _tmp: tmp,
        root,
        home,
        cloud,
    }
}

impl HookRepo {
    fn command(&self) -> Command {
        ledgerful(&self.home, &self.root)
    }

    /// Stage one source file and run the commit-msg hook on `msg`, with the
    /// OpenRouter arm eligible towards its loopback listener.
    fn run_hook(&self, msg: &str, extra_env: &[(&str, &str)]) -> Output {
        self.run_hook_with(msg, extra_env, false)
    }

    /// [`HookRepo::run_hook`] with the most verbose logging the binary offers
    /// (`--verbose` and `RUST_LOG=debug`), for no-disclosure assertions.
    fn run_hook_debug(&self, msg: &str) -> Output {
        self.run_hook_with(msg, &[], true)
    }

    fn run_hook_with(&self, msg: &str, extra_env: &[(&str, &str)], debug: bool) -> Output {
        std::fs::create_dir_all(self.root.join("src")).expect("mkdir src");
        std::fs::write(
            self.root.join("src").join("widget.rs"),
            "pub fn widget() -> u32 {\n    7\n}\n",
        )
        .expect("write widget.rs");
        let add = Command::new("git")
            .args(["add", "src/widget.rs"])
            .current_dir(&self.root)
            .output()
            .expect("git add");
        assert!(add.status.success(), "git add failed");

        let msg_file = self.root.join(".git").join("COMMIT_EDITMSG");
        std::fs::write(&msg_file, msg).expect("write COMMIT_EDITMSG");
        let mut cmd = self.command();
        if debug {
            cmd.arg("--verbose");
        }
        cmd.args([
            "internal",
            "hook-commit-msg",
            msg_file.to_str().expect("utf-8 path"),
        ])
        .env("RUST_LOG", if debug { "debug" } else { "info" })
        .env("OPENROUTER_API_KEY", "sk-or-test-not-real")
        .env("OPENROUTER_BASE_URL", self.cloud.openrouter.url());
        for (key, value) in extra_env {
            cmd.env(key, value);
        }
        cmd.output().expect("spawn hook-commit-msg")
    }

    fn db(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.root.join(".ledgerful").join("state").join("ledger.db"))
            .expect("open ledger.db")
    }

    /// `planned_action` of every hook-created PENDING transaction.
    fn pending_actions(&self) -> Vec<String> {
        let db = self.db();
        let mut stmt = db
            .prepare(
                "SELECT COALESCE(planned_action, '') FROM transactions \
                 WHERE status = 'PENDING' AND entity != 'ledgerful/gate-mode' ORDER BY rowid",
            )
            .expect("prepare");
        stmt.query_map([], |row| row.get::<_, String>(0))
            .expect("query")
            .map(|row| row.expect("row"))
            .collect()
    }

    fn sidecar_exists(&self) -> bool {
        self.root
            .join(".ledgerful")
            .join("state")
            .join("pending_hook_tx")
            .exists()
    }

    /// Open a pending agent transaction; returns its id.
    fn ledger_start(&self) -> String {
        let start = self
            .command()
            .args([
                "ledger",
                "start",
                "agent-entity-0614",
                "--category",
                "FEATURE",
                "--message",
                "agent pending work",
            ])
            .output()
            .expect("spawn ledger start");
        assert!(
            start.status.success(),
            "ledger start:\n{}",
            combined(&start)
        );
        let status = self
            .command()
            .args(["ledger", "status", "--json"])
            .output()
            .expect("spawn ledger status");
        let json: serde_json::Value =
            serde_json::from_slice(&status.stdout).expect("ledger status json");
        json["pendingTxIds"][0]
            .as_str()
            .expect("pending tx id")
            .to_string()
    }
}

fn model_reply(content: &str) -> String {
    serde_json::json!({
        "choices": [{"message": {"content": content}, "finish_reason": "stop"}]
    })
    .to_string()
}

fn intent_json() -> String {
    serde_json::json!({
        "what": DRAFTED_WHAT,
        "why": "The loopback model explains why the pipeline changed.",
        "risk": "LOW",
        "related": [],
        "confidence": 0.95
    })
    .to_string()
}

/// Exactly one fallback line, and its reason.
/// Fixed reason for a reply that reached the parser but is not an intent draft.
const INVALID_DRAFT_REASON: &str = "model reply was not a valid intent draft";

fn fallback_reason(all: &str) -> Option<String> {
    let start = all.find(FALLBACK_PREFIX)? + FALLBACK_PREFIX.len();
    let end = all[start..].find(FALLBACK_SUFFIX)?;
    Some(all[start..start + end].to_string())
}

fn assert_no_attempt_line(all: &str) {
    assert!(
        !all.contains(ATTEMPT_LINE) && !all.contains(OLD_ATTEMPT_LINE),
        "a draft attempt was announced although none may be made:\n{all}"
    );
}

/// The fallback keeps today's provenance: exit 0, one hook PENDING TX whose
/// summary is the commit subject, and a sidecar.
fn assert_commit_message_fallback(repo: &HookRepo, out: &Output, all: &str) {
    assert!(out.status.success(), "hook must exit 0:\n{all}");
    assert_eq!(
        repo.pending_actions(),
        vec![SUBJECT.to_string()],
        "fallback must record the commit subject:\n{all}"
    );
    assert!(repo.sidecar_exists(), "fallback must write the sidecar");
}

/// DoD-10 (CONTROL): a loopback model is still used and its draft recorded.
#[test]
fn hook_draft_uses_loopback_local_model() {
    let local = ConnProbe::serve(&model_reply(&intent_json()));
    let repo = hook_repo(&local.url());
    let out = repo.run_hook(COMMIT_MSG, &[]);
    let all = combined(&out);

    repo.cloud.assert_untouched(&all);
    assert!(out.status.success(), "hook must exit 0:\n{all}");
    assert!(local.accepts() >= 1, "loopback model not contacted:\n{all}");
    assert_eq!(
        local.requests().len(),
        1,
        "exactly one draft request expected:\n{all}"
    );
    assert_eq!(
        repo.pending_actions(),
        vec![DRAFTED_WHAT.to_string()],
        "drafted what must be recorded in the pending TX:\n{all}"
    );
    assert!(
        fallback_reason(&all).is_none(),
        "no fallback line on success:\n{all}"
    );
}

/// DoD-11 (RED): local model unreachable → no cloud arm is tried.
#[test]
fn hook_draft_local_unreachable_zero_cloud_connections() {
    let closed_port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.local_addr().expect("addr").port()
    };
    let repo = hook_repo(&format!("http://127.0.0.1:{closed_port}"));
    let out = repo.run_hook(COMMIT_MSG, &[]);
    let all = combined(&out);

    repo.cloud.assert_untouched(&all);
    assert!(
        fallback_reason(&all).is_some(),
        "missing fallback line:\n{all}"
    );
    assert_commit_message_fallback(&repo, &out, &all);
}

/// DoD-11 (RED): a redirect from the local model is never followed.
#[test]
fn hook_draft_redirect_refused() {
    let target = ConnProbe::serve(&model_reply(&intent_json()));
    let local = ConnProbe::serve_raw(&format!(
        "HTTP/1.1 302 Found\r\nLocation: {}/v1/chat/completions\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        target.url()
    ));
    let repo = hook_repo(&local.url());
    let out = repo.run_hook(COMMIT_MSG, &[]);
    let all = combined(&out);

    assert_eq!(target.accepts(), 0, "redirect target contacted:\n{all}");
    repo.cloud.assert_untouched(&all);
    assert_eq!(
        local.requests().len(),
        1,
        "exactly one request to the local model expected:\n{all}"
    );
    assert_eq!(
        local.accepts(),
        1,
        "exactly one connection to the local model expected:\n{all}"
    );
    assert!(all.contains(ATTEMPT_LINE), "missing attempt line:\n{all}");
    let reason = fallback_reason(&all).unwrap_or_default();
    assert!(
        reason.contains("redirect refused"),
        "fallback must name the refused redirect, got {reason:?}:\n{all}"
    );
    assert_commit_message_fallback(&repo, &out, &all);
}

/// DoD-11 (RED on wording): a non-loopback model URL is not attempted.
///
/// Deviation (evidence-pr2.md): the spec's `http://192.0.2.1:9` would make the
/// unfixed binary send a SYN off-host. The IPv4-mapped loopback literal is
/// classified "not loopback" by the same rule (spec §3.2.1) and can only ever
/// reach this host, so the RED run stays on-host and remains observable.
#[test]
fn hook_draft_remote_url_not_attempted() {
    let local = ConnProbe::serve(&model_reply(&intent_json()));
    let repo = hook_repo(&format!("http://[::ffff:127.0.0.1]:{}", local.port()));
    let out = repo.run_hook(COMMIT_MSG, &[]);
    let all = combined(&out);

    let reason = fallback_reason(&all).unwrap_or_default();
    assert!(
        reason.contains("not loopback"),
        "fallback must say the URL is not loopback, got {reason:?}:\n{all}"
    );
    assert_no_attempt_line(&all);
    assert_eq!(local.accepts(), 0, "non-loopback URL was contacted:\n{all}");
    repo.cloud.assert_untouched(&all);
    assert_commit_message_fallback(&repo, &out, &all);
}

/// DoD-11 (RED on wording): under `LEDGERFUL_NO_NETWORK` nothing is attempted.
#[test]
fn hook_draft_no_network_not_attempted() {
    let local = ConnProbe::serve(&model_reply(&intent_json()));
    let repo = hook_repo(&local.url());
    let out = repo.run_hook(COMMIT_MSG, &[("LEDGERFUL_NO_NETWORK", "1")]);
    let all = combined(&out);

    let reason = fallback_reason(&all).unwrap_or_default();
    assert!(
        reason.contains("LEDGERFUL_NO_NETWORK"),
        "fallback must name the offline flag, got {reason:?}:\n{all}"
    );
    assert_no_attempt_line(&all);
    assert_eq!(local.accepts(), 0, "local model contacted offline:\n{all}");
    repo.cloud.assert_untouched(&all);
    assert_commit_message_fallback(&repo, &out, &all);
}

/// DoD-12 (RED): a stalled local model never cascades, and the hook closes
/// its connection within the 2 s budget (measured at the listener).
#[test]
fn hook_draft_slow_local_never_cascades() {
    let local = ConnProbe::hold();
    let repo = hook_repo(&local.url());
    let out = repo.run_hook(COMMIT_MSG, &[]);
    let all = combined(&out);

    repo.cloud.assert_untouched(&all);
    assert_eq!(
        local.requests().len(),
        1,
        "exactly one request to the local model expected:\n{all}"
    );
    let delays = local.peer_close_delays(Duration::from_secs(3));
    assert_eq!(
        delays.len(),
        1,
        "exactly one connection to the local model expected:\n{all}"
    );
    for delay in &delays {
        let delay = delay.unwrap_or_else(|| panic!("client never closed:\n{all}"));
        assert!(
            delay <= Duration::from_millis(2_500),
            "client held the connection {delay:?} (> 2 s + 0.5 s):\n{all}"
        );
    }
    assert!(all.contains(ATTEMPT_LINE), "missing attempt line:\n{all}");
    let reason = fallback_reason(&all).unwrap_or_default();
    assert!(
        reason.contains("timed out"),
        "fallback must say the draft timed out, got {reason:?}:\n{all}"
    );
    assert_commit_message_fallback(&repo, &out, &all);
}

/// 0717: a model that misses the budget twice is not asked a third time.
#[test]
#[allow(non_snake_case)]
fn hook_draft_pauses_after_two_timeouts__slow() {
    let local = ConnProbe::hold();
    let repo = hook_repo(&local.url());
    for subject in ["Rework the first widget", "Rework the second widget"] {
        let all = combined(&repo.run_hook(subject, &[]));
        assert!(all.contains(ATTEMPT_LINE), "missing attempt line:\n{all}");
        let reason = fallback_reason(&all).unwrap_or_default();
        assert!(reason.contains("timed out"), "{reason:?}:\n{all}");
    }
    assert_eq!(local.accepts(), 2);

    let third = "Rework the third widget";
    let out = repo.run_hook(third, &[]);
    let all = combined(&out);
    assert!(out.status.success(), "hook must exit 0:\n{all}");
    assert_no_attempt_line(&all);
    assert!(
        all.contains("[Ledgerful] Local intent draft paused until "),
        "the pause must be reported:\n{all}"
    );
    assert_eq!(local.accepts(), 2, "the model was asked again:\n{all}");
    assert_eq!(repo.pending_actions(), vec![third.to_string()], "{all}");
    repo.cloud.assert_untouched(&all);
}

/// DoD-13 (CONTROL): a well-formed Conventional Commit skips drafting.
#[test]
fn hook_draft_skipped_conventional_zero_model_connections() {
    let local = ConnProbe::serve(&model_reply(&intent_json()));
    let repo = hook_repo(&local.url());
    let out = repo.run_hook(
        "feat: add the widget pipeline\n\nBody with enough intent for the conventional bypass.",
        &[],
    );
    let all = combined(&out);

    assert!(out.status.success(), "hook must exit 0:\n{all}");
    assert_eq!(local.accepts(), 0, "local model contacted:\n{all}");
    repo.cloud.assert_untouched(&all);
    assert_no_attempt_line(&all);
}

/// DoD-13 (CONTROL): linking an open pending transaction skips drafting.
#[test]
fn hook_draft_skipped_linked_pending_zero_model_connections() {
    let local = ConnProbe::serve(&model_reply(&intent_json()));
    let repo = hook_repo(&local.url());
    let tx_id = repo.ledger_start();
    let out = repo.run_hook(COMMIT_MSG, &[]);
    let all = combined(&out);

    assert!(out.status.success(), "hook must exit 0:\n{all}");
    assert!(
        all.contains("linking open ledger TX") && all.contains(&tx_id),
        "expected the LinkPending line:\n{all}"
    );
    assert_eq!(local.accepts(), 0, "local model contacted:\n{all}");
    repo.cloud.assert_untouched(&all);
    assert_no_attempt_line(&all);
}

/// DoD-13 (CONTROL): an already committed ledger transaction skips drafting.
#[test]
fn hook_draft_skipped_already_committed_zero_model_connections() {
    let local = ConnProbe::serve(&model_reply(&intent_json()));
    let repo = hook_repo(&local.url());
    let tx_id = repo.ledger_start();
    let commit = repo
        .command()
        .args([
            "ledger",
            "commit",
            &tx_id,
            "--summary",
            "agent committed summary",
            "--reason",
            "agent intentional reason",
        ])
        .output()
        .expect("spawn ledger commit");
    assert!(
        commit.status.success(),
        "ledger commit:\n{}",
        combined(&commit)
    );
    let out = repo.run_hook(&format!("{COMMIT_MSG}\n\nLedger: {tx_id}"), &[]);
    let all = combined(&out);

    assert!(out.status.success(), "hook must exit 0:\n{all}");
    assert!(
        all.contains("already committed"),
        "expected the AlreadyCommitted line:\n{all}"
    );
    assert_eq!(local.accepts(), 0, "local model contacted:\n{all}");
    repo.cloud.assert_untouched(&all);
    assert_no_attempt_line(&all);
}

// ---------------------------------------------------------------------------
// Review round 1 (review.codex.pr2.md)
// ---------------------------------------------------------------------------

const SECRET_MARKER: &str = "zqx-secret-marker-0614";

fn assert_marker_absent(all: &str) {
    assert!(
        !all.contains(SECRET_MARKER),
        "hook output disclosed model or URL content:\n{all}"
    );
}

/// Round 2 (P4, final tree): a successful draft makes exactly one connection
/// (no reachability probe first) and announces the attempt.
#[test]
fn hook_draft_success_exactly_one_accept() {
    let local = ConnProbe::serve(&model_reply(&intent_json()));
    let repo = hook_repo(&local.url());
    let out = repo.run_hook(COMMIT_MSG, &[]);
    let all = combined(&out);

    assert!(out.status.success(), "hook must exit 0:\n{all}");
    assert_eq!(
        local.accepts(),
        1,
        "exactly one connection expected:\n{all}"
    );
    assert!(all.contains(ATTEMPT_LINE), "missing attempt line:\n{all}");
    assert_eq!(
        repo.pending_actions(),
        vec![DRAFTED_WHAT.to_string()],
        "drafted what must be recorded:\n{all}"
    );
    repo.cloud.assert_untouched(&all);
}

/// Round 2 (P1, RED on the round-1 tree): an `https://` loopback URL is
/// refused before any connection (plain http on loopback only).
#[test]
fn hook_draft_https_loopback_refused() {
    let local = ConnProbe::serve_model();
    let repo = hook_repo(&format!("https://127.0.0.1:{}", local.port()));
    let out = repo.run_hook(COMMIT_MSG, &[]);
    let all = combined(&out);

    assert_eq!(
        local.accepts(),
        0,
        "https loopback URL was contacted:\n{all}"
    );
    let reason = fallback_reason(&all).unwrap_or_default();
    assert!(
        reason.contains("not plain http"),
        "fallback must say the URL is not plain http, got {reason:?}:\n{all}"
    );
    assert_no_attempt_line(&all);
    repo.cloud.assert_untouched(&all);
    assert_commit_message_fallback(&repo, &out, &all);
}

/// Round 2 (P2, RED on the round-1 tree): an error response body is never
/// shown, even with debug logging, and a 503 is not retried.
#[test]
fn hook_draft_error_body_not_disclosed() {
    let body = format!("overloaded {SECRET_MARKER}");
    let local = ConnProbe::serve_raw(&format!(
        "HTTP/1.1 503 Service Unavailable\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    ));
    let repo = hook_repo(&local.url());
    let out = repo.run_hook_debug(COMMIT_MSG);
    let all = combined(&out);

    assert_marker_absent(&all);
    assert_eq!(local.accepts(), 1, "one connection, no 503 retry:\n{all}");
    assert!(
        fallback_reason(&all).is_some(),
        "missing fallback line:\n{all}"
    );
    assert_commit_message_fallback(&repo, &out, &all);
}

/// Round 2 (P2, RED on the round-1 tree): a transport error never prints the
/// configured URL (here carrying a token in its query), even with debug logging.
/// The listener reads the request and closes without answering, so the error
/// arrives well inside the budget (a refused connect on Windows can instead
/// run into the deadline and never format the URL).
#[test]
fn hook_draft_transport_error_url_not_disclosed() {
    let local = ConnProbe::start();
    let repo = hook_repo(&format!("{}/?token={SECRET_MARKER}", local.url()));
    let out = repo.run_hook_debug(COMMIT_MSG);
    let all = combined(&out);

    assert_marker_absent(&all);
    assert_eq!(
        local.accepts(),
        1,
        "exactly one connection expected:\n{all}"
    );
    assert!(
        fallback_reason(&all).is_some(),
        "missing fallback line:\n{all}"
    );
    repo.cloud.assert_untouched(&all);
    assert_commit_message_fallback(&repo, &out, &all);
}

/// Round 2 (P2, RED on the round-1 tree): an unusable model reply is never
/// echoed, even with debug logging.
#[test]
fn hook_draft_invalid_reply_not_disclosed() {
    let local = ConnProbe::serve(&model_reply(&format!("not an intent {SECRET_MARKER}")));
    let repo = hook_repo(&local.url());
    let out = repo.run_hook_debug(COMMIT_MSG);
    let all = combined(&out);

    assert_marker_absent(&all);
    assert_eq!(local.accepts(), 1, "exactly one connection:\n{all}");
    assert_eq!(
        fallback_reason(&all).as_deref(),
        Some(INVALID_DRAFT_REASON),
        "the reply must reach the parser and fail there:\n{all}"
    );
    assert_commit_message_fallback(&repo, &out, &all);
}

/// Round 2 (P2, RED on the round-1 tree): a fenced reply whose last `}`
/// precedes its first `{` falls back instead of aborting the hook.
#[test]
fn hook_draft_malformed_fence_falls_back() {
    let local = ConnProbe::serve(&model_reply("```json\n} broken {\n```"));
    let repo = hook_repo(&local.url());
    let out = repo.run_hook(COMMIT_MSG, &[]);
    let all = combined(&out);

    assert_eq!(local.accepts(), 1, "exactly one connection:\n{all}");
    assert_eq!(
        fallback_reason(&all).as_deref(),
        Some(INVALID_DRAFT_REASON),
        "the reply must reach the parser and fail there:\n{all}"
    );
    assert_commit_message_fallback(&repo, &out, &all);
}

/// Round 3 (P2, RED on the round-2 tree): an over-long configured URL is
/// refused before connecting, with the fixed reason and no attempt line.
#[test]
fn hook_draft_overlong_url_refused() {
    let local = ConnProbe::serve_model();
    let repo = hook_repo(&format!("{}/?q={}", local.url(), "a".repeat(40 * 1024)));
    let out = repo.run_hook(COMMIT_MSG, &[]);
    let all = combined(&out);

    assert_eq!(local.accepts(), 0, "over-long URL was contacted:\n{all}");
    assert_eq!(
        fallback_reason(&all).as_deref(),
        Some("draft request too large"),
        "fallback must give the fixed size reason:\n{all}"
    );
    assert_no_attempt_line(&all);
    repo.cloud.assert_untouched(&all);
    assert_commit_message_fallback(&repo, &out, &all);
}
