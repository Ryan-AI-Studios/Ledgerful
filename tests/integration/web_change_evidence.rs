//! Native, real-daemon change-evidence transport qualification.
#![cfg(all(feature = "web", any(windows, target_os = "linux")))]

use crate::common::{isolated_command, nested_repo_root};
use ledgerful::commands::web::auth::generate_token;
use serde_json::{Value, json};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

pub(super) const BIN: &str = env!("CARGO_BIN_EXE_ledgerful");
pub(super) const UNKNOWN_SCOPE: &str = "00000000-0000-0000-0000-00000000002a";

pub(super) struct Checkout {
    _temp: tempfile::TempDir,
    pub(super) fixture: PathBuf,
    pub(super) root: PathBuf,
}

impl Checkout {
    pub(super) fn new() -> Self {
        let temp = tempfile::tempdir().expect("private fixture");
        // The Windows scope proof requires the native spelling of each component.
        #[cfg(windows)]
        let fixture = dunce::canonicalize(temp.path()).unwrap_or_else(|error| {
            panic!(
                "canonicalize private fixture (OS error {:?})",
                error.raw_os_error()
            )
        });
        #[cfg(not(windows))]
        let fixture = temp.path().to_path_buf();
        let root = nested_repo_root(&fixture);
        fs::create_dir(fixture.join("home")).expect("fixture home");
        fs::create_dir(fixture.join("template")).expect("empty Git template");
        fs::write(
            fixture.join("home/.gitconfig"),
            "[user]\nname = Evidence Fixture\nemail = fixture@example.invalid\n",
        )
        .expect("local synthetic Git home");
        let checkout = Self {
            _temp: temp,
            fixture,
            root,
        };
        let template = format!("--template={}", checkout.fixture.join("template").display());
        checkout.git(&[
            "init",
            "--quiet",
            "-b",
            "main",
            "--object-format=sha1",
            &template,
        ]);
        checkout.git(&["config", "core.autocrlf", "false"]);
        // An identity of the repository itself must not stop evidence (0888).
        checkout.git(&["config", "user.name", "Evidence Fixture"]);
        checkout.git(&["config", "user.email", "fixture@example.invalid"]);
        checkout.write(".gitignore", ".ledgerful/\n.ignore\n");
        checkout
    }

    pub(super) fn command(&self, program: &str) -> Command {
        let home = self.fixture.join("home");
        let mut command = isolated_command(program, &home);
        for (key, _) in std::env::vars_os() {
            let name = key.to_string_lossy().to_ascii_uppercase();
            if name.starts_with("GIT_") || name == "XDG_CONFIG_HOME" {
                command.env_remove(key);
            }
        }
        command
            .current_dir(&self.root)
            .env("LEDGERFUL_CONFIG_HOME", home.join("ledgerful-config"))
            .env("LEDGERFUL_NO_NETWORK", "1")
            .env("LEDGERFUL_NON_INTERACTIVE", "1")
            .env("GIT_AUTHOR_NAME", "Evidence Fixture")
            .env("GIT_COMMITTER_NAME", "Evidence Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid");
        command
    }

    pub(super) fn git(&self, args: &[&str]) -> String {
        Self::run(self.command("git"), args, 0)
    }

    pub(super) fn cli(&self, args: &[&str], exit: i32) -> String {
        Self::run(self.command(BIN), args, exit)
    }

    pub(super) fn cli_json(&self, args: &[&str], exit: i32) -> Value {
        serde_json::from_str(&self.cli(args, exit)).expect("CLI JSON")
    }

    pub(super) fn attest(&self, base: &str) -> Value {
        self.attest_named("parent", base)
    }

    pub(super) fn attest_named(&self, name: &str, base: &str) -> Value {
        let output = self
            .command(BIN)
            .args(["change-evidence", "attest-baseline", name, "--json"])
            .output()
            .expect("run baseline attestation");
        let attested: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
        let base_matches = attested["base"] == base;
        assert!(
            output.status.success() && attested["status"] == "attested" && base_matches,
            "fixture attestation failed (exit {:?}, status {}, reasons {}, base matches {}), {}",
            output.status.code(),
            attested["status"],
            attested["reasonCodes"],
            base_matches,
            self.attestation_fixture_details(),
        );
        attested
    }

    fn attestation_fixture_details(&self) -> String {
        let git = self.root.join(".git");
        let git_details = format!(
            "Git directory={}, files main ref={}",
            git.is_dir(),
            git.join("refs/heads/main").is_file(),
        );
        #[cfg(windows)]
        let git_details = {
            use std::os::windows::fs::MetadataExt;
            use std::path::{Component, Prefix};
            use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

            let disk_prefix = matches!(
                self.fixture.components().next(),
                Some(Component::Prefix(prefix))
                    if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
            );
            let mut reparse = false;
            let mut metadata_error = None;
            for path in std::iter::once(git.as_path()).chain(self.root.ancestors()) {
                match fs::symlink_metadata(path) {
                    Ok(meta) => {
                        reparse |= meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
                    }
                    Err(error) => metadata_error = metadata_error.or(error.raw_os_error()),
                }
            }
            let spelling_changed = self._temp.path().as_os_str() != self.fixture.as_os_str();
            format!(
                "{git_details}; temp spelling changed={spelling_changed}, disk prefix={disk_prefix}, \
                 reparse attribute={reparse}, path metadata OS error={metadata_error:?}"
            )
        };
        git_details
    }

    pub(super) fn run(mut command: Command, args: &[&str], expected: i32) -> String {
        let output = command.args(args).output().expect("run fixture command");
        assert_eq!(
            output.status.code(),
            Some(expected),
            "{args:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("fixture command emits UTF-8")
    }

    pub(super) fn write(&self, relative: &str, contents: &str) {
        let path = self.root.join(relative);
        fs::create_dir_all(path.parent().expect("fixture path parent"))
            .expect("fixture directories");
        fs::write(path, contents).expect("write fixture input");
    }

    pub(super) fn commit(&self, message: &str) -> String {
        self.git(&["add", "--", "."]);
        let hooks = format!("core.hooksPath={}", self.fixture.join("template").display());
        self.git(&[
            "-c",
            &hooks,
            "-c",
            "commit.gpgSign=false",
            // No detached auto-maintenance racing the daemon's .git reads (0626).
            // On the command line, not in .git/config: evidence admission refuses
            // a local config with a [maintenance] or [gc] section.
            "-c",
            "maintenance.auto=false",
            "-c",
            "gc.auto=0",
            "commit",
            "--quiet",
            "-m",
            message,
        ]);
        self.git(&["rev-parse", "HEAD"]).trim().to_owned()
    }
}

/// Use the public foreground startup so state origin and peer information come
/// from production. Port zero avoids a reserve-and-release loopback race.
pub(super) struct Daemon<'a> {
    child: Child,
    repo: &'a Path,
    stdout: Option<thread::JoinHandle<()>>,
    pub(super) addr: SocketAddr,
    pub(super) token: String,
    pub(super) http: ureq::Agent,
    pub(super) log: PathBuf,
}

pub(super) struct Packet {
    pub(super) status: u16,
    pub(super) cache_control: Option<String>,
    pub(super) body: String,
    /// The daemon's stderr file, so a status mismatch can show its tail.
    pub(super) log: PathBuf,
}

/// The last 4 KiB of the daemon log, lossy (0626 diagnostics).
fn log_tail(path: &Path) -> String {
    match fs::read(path) {
        Ok(bytes) => {
            let start = bytes.len().saturating_sub(4096);
            String::from_utf8_lossy(&bytes[start..]).into_owned()
        }
        Err(error) => format!("<daemon log unreadable: {error}>"),
    }
}

impl Daemon<'_> {
    pub(super) fn start(checkout: &Checkout, disabled: bool) -> Daemon<'_> {
        let token = generate_token();
        let mut command = checkout.command(BIN);
        command
            .args(["web", "start", "--bind", "127.0.0.1", "--port", "0"])
            .env("LEDGERFUL_WEB_TOKEN", &token)
            .stdout(Stdio::piped())
            .stderr(Stdio::from(
                File::create(checkout.fixture.join("daemon.stderr")).expect("daemon log"),
            ));
        if disabled {
            command.arg("--disable-change-evidence");
        }
        let mut daemon = Daemon {
            child: command.spawn().expect("spawn fixture daemon"),
            repo: &checkout.root,
            stdout: None,
            addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            token,
            http: ureq::AgentBuilder::new()
                .timeout(Duration::from_secs(5))
                .build(),
            log: checkout.fixture.join("daemon.stderr"),
        };
        let stdout = daemon.child.stdout.take().expect("daemon stdout");
        let (send, ready) = mpsc::channel();
        daemon.stdout = Some(thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(addr) = line.strip_prefix("ledgerful web listening on ") {
                    let _ = send.send(addr.parse::<SocketAddr>());
                }
            }
        }));
        daemon.addr = ready
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or_else(|error| {
                let log = fs::read_to_string(checkout.fixture.join("daemon.stderr"));
                panic!("fixture daemon failed to bind: {error}, {log:?}");
            })
            .expect("valid loopback address from daemon");
        assert_eq!(daemon.addr.ip(), std::net::Ipv4Addr::LOCALHOST);
        assert_ne!(daemon.addr.port(), 0);
        daemon
    }

    pub(super) fn get(&self, path: &str, authenticated: bool, origin: Option<&str>) -> Packet {
        let mut request = self.http.get(&format!("http://{}{path}", self.addr));
        if authenticated {
            request = request.set("Authorization", &format!("Bearer {}", self.token));
        }
        if let Some(origin) = origin {
            request = request.set("Origin", origin);
        }
        let response = match request.call() {
            Ok(response) | Err(ureq::Error::Status(_, response)) => response,
            Err(error) => panic!(
                "loopback request failed: {error}\n--- daemon.stderr tail ---\n{}",
                log_tail(&self.log)
            ),
        };
        Packet {
            status: response.status(),
            cache_control: response.header("Cache-Control").map(str::to_owned),
            body: response.into_string().expect("HTTP body"),
            log: self.log.clone(),
        }
    }
}

impl Drop for Daemon<'_> {
    fn drop(&mut self) {
        // The stop CLI can run its own startup against absent or old stores.
        // Terminate only this disposable child when observing route passivity.
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(stdout) = self.stdout.take() {
            let _ = stdout.join();
        }
        let _ = fs::remove_file(self.repo.join(".ledgerful/tmp/web.pid"));
    }
}

impl Packet {
    pub(super) fn evidence(&self, status: u16) -> Value {
        if self.status != status {
            // 0626: make a hosted mismatch (such as a 503 scope-unavailable)
            // attributable from its own panic text.
            let reason = serde_json::from_str::<Value>(&self.body)
                .ok()
                .and_then(|body| body.get("reasonCode").cloned());
            panic!(
                "expected status {status}, got {}; reasonCode={reason:?}; body={}\n--- daemon.stderr tail ---\n{}",
                self.status,
                self.body,
                log_tail(&self.log)
            );
        }
        assert_eq!(self.cache_control.as_deref(), Some("no-store"));
        assert!(self.body.len() <= 256 * 1024);
        serde_json::from_str(&self.body).expect("evidence JSON")
    }

    pub(super) fn problem(&self, status: u16, reason: &str) {
        let body = self.evidence(status);
        assert_eq!(body["reasonCode"], reason);
        assert!(body.get("repoScope").is_none());
        assert!(body.get("verification").is_none());
    }
}

pub(super) fn query(scope: &str, head: &str, base: &str) -> String {
    format!("/api/change-evidence?repoScope={scope}&head={head}&base={base}")
}

pub(super) fn git_row<'a>(packet: &'a Value, path: &str) -> &'a Value {
    packet["git"]["files"]
        .as_array()
        .expect("git rows")
        .iter()
        .find(|row| row["path"] == path)
        .unwrap_or_else(|| panic!("no git row for {path}"))
}

#[test]
fn protected_change_evidence_does_not_create_a_missing_store() {
    let checkout = Checkout::new();
    checkout.write("sample.rs", "pub fn sample() -> u32 { 1 }\n");
    let base = checkout.commit("parent");
    checkout.write("sample.rs", "pub fn sample() -> u32 { 2 }\n");
    let head = checkout.commit("head");
    let sqlite = checkout.root.join(".ledgerful/state");
    fs::create_dir_all(&sqlite).expect("empty local state path");
    let key = query(UNKNOWN_SCOPE, &head, &base);
    {
        let daemon = Daemon::start(&checkout, false);
        daemon.get(&key, false, None).evidence(403);
        daemon
            .get(&key, true, Some("https://foreign.invalid"))
            .evidence(403);
        let invalid = daemon.get("/api/change-evidence?private-query=hidden", true, None);
        invalid.problem(400, "invalid-query");
        assert!(!invalid.body.contains("private-query"));
        for _ in 0..2 {
            daemon.get(&key, true, None).problem(503, "uninitialized");
        }
        let legacy = daemon.get("/api/session", true, None);
        assert_eq!(legacy.status, 200);
    }
    assert_eq!(fs::read_dir(&sqlite).expect("state listing").count(), 0);
    {
        let daemon = Daemon::start(&checkout, true);
        daemon.get(&key, true, None).problem(503, "disabled");
    }
    assert_eq!(fs::read_dir(&sqlite).expect("state listing").count(), 0);
}

#[test]
#[allow(non_snake_case)]
fn ordinary_prepared_pair_transitions_from_incomparable_to_comparable__slow() {
    let checkout = Checkout::new();
    checkout.write("src/lib.rs", "mod target;\nmod calls;\nmod remove;\n");
    checkout.write("src/target.rs", "pub fn evidence_target() {}\n");
    checkout.write(
        "src/calls.rs",
        "pub fn evidence_first() { crate::target::evidence_target(); }\n",
    );
    checkout.write(
        "src/remove.rs",
        "pub fn evidence_removed() { crate::target::evidence_target(); }\n",
    );
    checkout.cli(&["init"], 0);
    let base = checkout.commit("baseline");
    checkout.cli(&["index", "--full"], 0);
    checkout.cli_json(&["baseline", "create", "parent", "--json"], 0);
    let attested = checkout.attest(&base);
    let scope = attested["repoScope"].as_str().expect("attested scope");
    let digest = attested["baselineDigest"]
        .as_str()
        .expect("attested digest");

    checkout.write("src/lib.rs", "mod target;\nmod calls;\nmod add;\n");
    checkout.write(
        "src/calls.rs",
        "pub fn evidence_first() { crate::target::evidence_target(); crate::target::evidence_target(); }\n",
    );
    checkout.write(
        "src/add.rs",
        "pub fn evidence_added() { crate::target::evidence_target(); }\n",
    );
    fs::remove_file(checkout.root.join("src/remove.rs")).expect("fixture removes a tracked edge");
    let head = checkout.commit("changed graph");
    let bare = query(scope, &head, &base);
    let selected = format!("{bare}&baselineName=parent&baselineDigest={digest}");
    let negative = checkout.cli_json(&["change-evidence", "prepare", "parent", "--json"], 1);
    assert_eq!(negative["status"], "incomparable");
    {
        let daemon = Daemon::start(&checkout, false);
        let packet = daemon.get(&selected, true, None).evidence(200);
        let comparison = &packet["comparison"];
        assert_eq!(comparison["status"], "incomparable");
        assert!(
            comparison["incomparableReasons"]
                .as_array()
                .unwrap()
                .contains(&json!("CURRENT_INCOMPLETE"))
        );
        assert!(comparison.get("counts").is_none());
        assert!(comparison.get("items").is_none());
        assert_eq!(packet["verification"]["status"], "not-recorded");
    }
    checkout.cli(&["index", "--full"], 0);
    let prepared = checkout.cli_json(&["change-evidence", "prepare", "parent", "--json"], 0);
    assert_eq!(prepared["status"], "prepared");
    let captured = checkout.cli_json(
        &[
            "verify",
            "--capture-change-evidence",
            "--scope",
            "full",
            "--json",
            "git --version",
        ],
        0,
    );
    let ack = &captured["changeEvidenceCapture"];
    assert_eq!(ack["status"], "recorded");
    let daemon = Daemon::start(&checkout, false);
    let packet = daemon.get(&selected, true, None).evidence(200);
    let row = git_row(&packet, "src/lib.rs");
    assert_eq!(row["additions"], 1);
    assert_eq!(row["deletions"], 1);
    assert_eq!(row["isBinary"], false);
    let row = git_row(&packet, "src/calls.rs");
    assert_eq!(row["additions"], 1);
    assert_eq!(row["deletions"], 1);
    assert_eq!(row["isBinary"], false);
    let row = git_row(&packet, "src/add.rs");
    assert_eq!(row["additions"], 1);
    assert_eq!(row["deletions"], 0);
    assert_eq!(row["isBinary"], false);
    let row = git_row(&packet, "src/remove.rs");
    assert_eq!(row["additions"], 0);
    assert_eq!(row["deletions"], 1);
    assert_eq!(row["isBinary"], false);
    assert_eq!(packet["head"], head);
    assert_eq!(packet["base"], base);
    assert_eq!(packet["repoScope"], scope);
    assert_eq!(packet["comparison"]["status"], "comparable");
    assert_eq!(
        packet["comparison"]["counts"],
        json!({
            "added": 1, "removed": 1, "worsened": 1, "improved": 0, "unchanged": 0,
        })
    );
    assert!(
        packet["comparison"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| {
                item["edgeKey"] == json!({"srcPath": "src/calls.rs", "dstPath": "src/target.rs"})
                    && item["class"] == "worsened"
                    && item["baselineWeight"] == 1
                    && item["currentWeight"] == 2
            })
    );
    assert!(
        packet["verification"]["attempts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|attempt| {
                attempt["attemptId"] == ack["attemptId"] && attempt["runId"] == ack["runId"]
            })
    );
    let no_baseline = daemon.get(&bare, true, None).evidence(200);
    assert_eq!(no_baseline["comparison"]["status"], "selection-required");
    assert_eq!(no_baseline["git"], packet["git"]);
    let wrong_digest = format!(
        "{bare}&baselineName=parent&baselineDigest=blake3:{}",
        "0".repeat(64)
    );
    let refused = daemon.get(&wrong_digest, true, None).evidence(200);
    assert_eq!(
        refused["comparison"],
        json!({"status": "unavailable", "reasonCode": "baseline-digest-mismatch"})
    );
    assert_eq!(refused["git"], packet["git"]);
    let foreign = daemon.get(&query(UNKNOWN_SCOPE, &head, &base), true, None);
    let wrong_parent = daemon.get(&query(scope, &head, &"1".repeat(40)), true, None);
    foreign.problem(404, "pair-not-found");
    wrong_parent.problem(404, "pair-not-found");
    assert_eq!(foreign.body, wrong_parent.body);
    let replacement = if head.ends_with('0') { '1' } else { '0' };
    let unknown_head = format!("{}{replacement}", &head[..head.len() - 1]);
    assert_eq!(&unknown_head[..8], &head[..8]);
    let same_prefix = daemon.get(&query(scope, &unknown_head, &base), true, None);
    same_prefix.problem(404, "pair-not-found");
    assert_eq!(foreign.body, same_prefix.body);

    let snapshot = daemon.get("/api/snapshot", true, None);
    assert_eq!(snapshot.status, 200, "{}", snapshot.body);
    let snapshot: Value = serde_json::from_str(&snapshot.body).expect("legacy snapshot");
    assert!(
        snapshot["recent_changes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|change| { change.get("evidenceKey").is_none() })
    );

    drop(daemon);
    let db = checkout.root.join(".ledgerful/state/ledger.db");
    let conn =
        rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
            .expect("fixture index database already exists");
    let updated = conn
        .execute(
            "UPDATE project_files SET content_hash = ?1 WHERE file_path = 'src/calls.rs'",
            ["0".repeat(64)],
        )
        .expect("replace a fixture index hash while leaving the verified Git bytes in place");
    assert_eq!(updated, 1);
    drop(conn);
    let failed = checkout.cli_json(&["change-evidence", "prepare", "parent", "--json"], 1);
    assert_eq!(failed["status"], "unavailable");
    assert_eq!(failed["reasonCodes"], json!(["index-input-hash-mismatch"]));
    let daemon = Daemon::start(&checkout, false);
    let refused = daemon.get(&selected, true, None).evidence(200);
    assert_eq!(
        refused["comparison"],
        json!({"status": "unavailable", "reasonCode": "index-input-hash-mismatch"})
    );
}

#[test]
#[allow(non_snake_case)]
fn prepared_head_with_an_unsupported_name_preserves_safe_git_rows__slow() {
    let checkout = Checkout::new();
    checkout.write(
        "src/lib.rs",
        "mod other;\npub fn caller() { other::target(); }\n",
    );
    checkout.write("src/other.rs", "pub fn target() {}\n");
    checkout.cli(&["init"], 0);
    let base = checkout.commit("baseline");
    checkout.cli(&["index", "--full"], 0);
    checkout.cli_json(&["baseline", "create", "parent", "--json"], 0);
    let attestation = checkout.attest(&base);
    let scope = attestation["repoScope"].as_str().unwrap();
    checkout.write(
        "docs/working notes.md",
        "fixture for a path outside the evidence grammar\n",
    );
    checkout.write("docs/summary.md", "safe changed path\n");
    let head = checkout.commit("add two documents");
    let preparation = checkout.cli_json(&["change-evidence", "prepare", "parent", "--json"], 1);
    assert_eq!(preparation["status"], "unavailable");
    assert_eq!(preparation["reasonCodes"], json!(["unsupported-tree-path"]));
    assert_eq!(preparation["head"], head);
    assert_eq!(preparation["base"], base);

    let daemon = Daemon::start(&checkout, false);
    let body = daemon
        .get(&query(scope, &head, &base), true, None)
        .evidence(200);
    let git = &body["git"];
    assert_eq!(git["status"], "partial");
    assert_eq!(git["reasonCode"], "unsupported-tree-path");
    assert_eq!(git["total"], 2);
    assert_eq!(git["omitted"], 1);
    let rows = git["files"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["path"], "docs/summary.md");
    assert_eq!(rows[0]["additions"], 1);
    assert_eq!(rows[0]["deletions"], 0);
    assert_eq!(rows[0]["isBinary"], false);
    assert_ne!(body["comparison"]["status"], "comparable");
}
