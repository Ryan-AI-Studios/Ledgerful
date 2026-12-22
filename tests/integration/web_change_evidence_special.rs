//! Special tree-entry change evidence through the real CLI and daemon.
#![cfg(all(feature = "web", any(windows, target_os = "linux")))]

use super::web_change_evidence::{Checkout, Daemon, UNKNOWN_SCOPE, query};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

#[derive(Clone)]
struct RawEntry {
    mode: &'static str,
    name: Vec<u8>,
    oid: String,
}

impl RawEntry {
    fn new(mode: &'static str, name: &[u8], oid: &str) -> Self {
        Self {
            mode,
            name: name.to_vec(),
            oid: oid.to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AttestationRow {
    repo_scope: String,
    base: String,
    baseline_name: String,
    baseline_digest: String,
    version: i64,
    input_identity_json: String,
    digest: String,
    observed_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PreparedRow {
    repo_scope: String,
    head: String,
    base: String,
    baseline_name: String,
    baseline_digest: String,
    generation: i64,
    payload_version: i64,
    payload_json: String,
    payload_digest: String,
    captured_at: String,
}

fn decode_oid(hex: &str) -> [u8; 20] {
    assert_eq!(hex.len(), 40, "raw oid length");
    let mut oid = [0u8; 20];
    for (index, byte) in oid.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).expect("hex oid");
    }
    oid
}

fn raw_entry_cmp(left: &RawEntry, right: &RawEntry) -> Ordering {
    let common = left.name.len().min(right.name.len());
    match left.name[..common].cmp(&right.name[..common]) {
        Ordering::Equal => {
            let left_next = left.name[common..]
                .first()
                .copied()
                .unwrap_or(if left.mode == "40000" { b'/' } else { 0 });
            let right_next = right.name[common..]
                .first()
                .copied()
                .unwrap_or(if right.mode == "40000" { b'/' } else { 0 });
            left_next.cmp(&right_next)
        }
        other => other,
    }
}

#[allow(clippy::permissions_set_readonly_false)]
fn clear_readonly(path: &Path) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.is_dir() {
        let Ok(entries) = fs::read_dir(path) else {
            return;
        };
        for entry in entries.flatten() {
            clear_readonly(&entry.path());
        }
    } else if meta.permissions().readonly() {
        let mut permissions = meta.permissions();
        permissions.set_readonly(false);
        let _ = fs::set_permissions(path, permissions);
    }
}

fn remove_fixture_tree(path: &Path) {
    if fs::symlink_metadata(path).is_err() {
        return;
    }
    clear_readonly(path);
    fs::remove_dir_all(path).expect("remove fixture-owned directory");
}

fn remove_fixture_entry(path: &Path) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.is_dir() {
        remove_fixture_tree(path);
    } else {
        fs::remove_file(path).expect("remove fixture entry");
    }
}

impl Checkout {
    fn git_stdin(&self, args: &[&str], input: &[u8]) -> String {
        let mut child = self
            .command("git")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn git fixture command");
        child
            .stdin
            .take()
            .expect("git fixture stdin")
            .write_all(input)
            .expect("write git fixture stdin");
        let output = child.wait_with_output().expect("wait git fixture command");
        assert!(
            output.status.success(),
            "{args:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .expect("git fixture stdout UTF-8")
            .trim()
            .to_owned()
    }

    fn git_try(&self, args: &[&str]) -> std::result::Result<String, String> {
        let output = self
            .command("git")
            .args(args)
            .output()
            .expect("run git fixture command");
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).into_owned())
        }
    }

    fn git_in(&self, dir: &Path, args: &[&str]) -> String {
        let mut command = self.command("git");
        command.current_dir(dir);
        Self::run(command, args, 0)
    }

    fn write_in(&self, dir: &Path, relative: &str, contents: &str) {
        let path = dir.join(relative);
        fs::create_dir_all(path.parent().expect("fixture path parent"))
            .expect("fixture directories");
        fs::write(path, contents).expect("write fixture input");
    }

    fn write_bytes(&self, relative: &str, bytes: &[u8]) {
        let path = self.root.join(relative);
        fs::create_dir_all(path.parent().expect("fixture path parent"))
            .expect("fixture directories");
        fs::write(path, bytes).expect("write fixture bytes");
    }

    fn commit_staged(&self, message: &str) -> String {
        let hooks = format!("core.hooksPath={}", self.fixture.join("template").display());
        self.git(&[
            "-c",
            &hooks,
            "-c",
            "commit.gpgSign=false",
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

    fn assert_tree_entry(&self, commit: &str, path: &str, mode: &str, oid: &str) {
        let listing = self.git(&["ls-tree", "-r", commit]);
        let entry_type = if mode == "160000" { "commit" } else { "blob" };
        let expected = format!("{mode} {entry_type} {oid}\t{path}");
        assert!(
            listing.lines().any(|line| line == expected),
            "{commit} {path}: expected {expected:?} in {listing}"
        );
    }

    fn set_core_symlinks(&self, value: &str) {
        self.git(&["config", "core.symlinks", value]);
    }

    #[cfg(windows)]
    fn unset_core_symlinks(&self) {
        let _ = self.git_try(&["config", "--unset", "core.symlinks"]);
    }

    fn hash_blob(&self, bytes: &[u8]) -> String {
        self.git_stdin(&["hash-object", "-w", "--stdin"], bytes)
    }

    fn hash_missing_blob(&self, bytes: &[u8]) -> String {
        let oid = self.git_stdin(&["hash-object", "--stdin"], bytes);
        self.assert_object_absent(&oid);
        oid
    }

    fn object_exists(&self, oid: &str) -> bool {
        self.git_try(&["cat-file", "-e", oid]).is_ok()
    }

    fn loose_object_path(&self, oid: &str) -> PathBuf {
        self.root
            .join(".git/objects")
            .join(&oid[..2])
            .join(&oid[2..])
    }

    fn assert_object_absent(&self, oid: &str) {
        assert!(!self.object_exists(oid), "object {oid} unexpectedly exists");
        assert!(
            !self.loose_object_path(oid).exists(),
            "loose object {oid} unexpectedly exists"
        );
        assert!(
            self.git_try(&["cat-file", "-e", oid]).is_err(),
            "cat-file positive control must fail for {oid}"
        );
    }

    fn write_raw_tree(&self, entries: &[RawEntry]) -> String {
        let mut sorted = entries.to_vec();
        sorted.sort_by(raw_entry_cmp);
        let mut raw = Vec::new();
        for entry in &sorted {
            assert!(
                !entry.name.contains(&b'/'),
                "raw tree entry names cannot contain a slash"
            );
            raw.extend_from_slice(entry.mode.as_bytes());
            raw.push(b' ');
            raw.extend_from_slice(&entry.name);
            raw.push(0);
            raw.extend_from_slice(&decode_oid(&entry.oid));
        }
        self.git_stdin(
            &["hash-object", "--literally", "-t", "tree", "-w", "--stdin"],
            &raw,
        )
    }

    fn write_raw_path_tree(&self, entries: &[RawEntry]) -> String {
        let mut direct = Vec::new();
        let mut directories: BTreeMap<Vec<u8>, Vec<RawEntry>> = BTreeMap::new();
        for entry in entries {
            match entry.name.iter().position(|byte| *byte == b'/') {
                Some(at) => directories
                    .entry(entry.name[..at].to_vec())
                    .or_default()
                    .push(RawEntry {
                        mode: entry.mode,
                        name: entry.name[at + 1..].to_vec(),
                        oid: entry.oid.clone(),
                    }),
                None => direct.push(entry.clone()),
            }
        }
        for (name, children) in directories {
            let tree = self.write_raw_path_tree(&children);
            direct.push(RawEntry {
                mode: "40000",
                name,
                oid: tree,
            });
        }
        self.write_raw_tree(&direct)
    }

    fn commit_tree(&self, tree: &str, parent: Option<&str>, message: &str) -> String {
        let mut args = vec!["commit-tree", tree];
        if let Some(parent) = parent {
            args.push("-p");
            args.push(parent);
        }
        args.extend(["-m", message]);
        self.git_stdin(&args, b"")
    }

    fn write_raw_commit(&self, tree: &str, parent: Option<&str>, message: &str) -> String {
        let mut body = format!("tree {tree}\n");
        if let Some(parent) = parent {
            body.push_str(&format!("parent {parent}\n"));
        }
        body.push_str(
            "author Evidence Fixture <fixture@example.invalid> 0 +0000\n\
             committer Evidence Fixture <fixture@example.invalid> 0 +0000\n\n",
        );
        body.push_str(message);
        body.push('\n');
        self.git_stdin(
            &[
                "hash-object",
                "--literally",
                "-t",
                "commit",
                "-w",
                "--stdin",
            ],
            body.as_bytes(),
        )
    }

    fn point_main(&self, commit: &str) {
        self.git(&["update-ref", "refs/heads/main", commit]);
        self.git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
    }

    fn reset_index_to(&self, commit: &str) {
        self.git(&[
            "-c",
            "maintenance.auto=false",
            "-c",
            "gc.auto=0",
            "reset",
            "--mixed",
            commit,
        ]);
    }

    fn place_link(&self, path: &str, target: &str) {
        let full = self.root.join(path);
        fs::create_dir_all(full.parent().expect("fixture link parent"))
            .expect("fixture link parent");
        remove_fixture_entry(&full);
        #[cfg(target_os = "linux")]
        std::os::unix::fs::symlink(target, &full).expect("create fixture symlink");
        #[cfg(windows)]
        fs::write(&full, target.as_bytes()).expect("write Windows link surrogate");
    }

    fn stage_link(&self, path: &str, target: &str) -> String {
        let oid = self.hash_blob(target.as_bytes());
        self.place_link(path, target);
        let cache = format!("120000,{oid},{path}");
        self.git(&["update-index", "--add", "--cacheinfo", &cache]);
        oid
    }

    fn stage_missing_link(&self, path: &str, target: &str) -> String {
        let oid = self.hash_missing_blob(target.as_bytes());
        self.place_link(path, target);
        let cache = format!("120000,{oid},{path}");
        if self
            .git_try(&["update-index", "--add", "--cacheinfo", &cache])
            .is_err()
        {
            self.rewrite_index_with_entry(path, "120000", &oid);
        }
        self.assert_object_absent(&oid);
        oid
    }

    fn rewrite_index_with_entry(&self, path: &str, mode: &str, oid: &str) {
        let listing = self.git(&["ls-files", "--stage", "-z"]);
        let mut entries: Vec<(String, String, String, String)> = Vec::new();
        for record in listing.split('\0').filter(|record| !record.is_empty()) {
            let (meta, name) = record.split_once('\t').expect("ls-files record");
            let mut parts = meta.split_whitespace();
            let entry_mode = parts.next().expect("index mode");
            let entry_oid = parts.next().expect("index oid");
            let stage = parts.next().expect("index stage");
            if name == path {
                continue;
            }
            entries.push((
                entry_mode.to_owned(),
                entry_oid.to_owned(),
                stage.to_owned(),
                name.to_owned(),
            ));
        }
        entries.push((
            mode.to_owned(),
            oid.to_owned(),
            "0".to_owned(),
            path.to_owned(),
        ));
        entries.sort_by(|left, right| left.3.as_bytes().cmp(right.3.as_bytes()));
        let mut raw = Vec::new();
        raw.extend_from_slice(b"DIRC");
        raw.extend_from_slice(&2u32.to_be_bytes());
        raw.extend_from_slice(&(entries.len() as u32).to_be_bytes());
        for (entry_mode, entry_oid, stage, name) in entries {
            let start = raw.len();
            for _ in 0..6 {
                raw.extend_from_slice(&0u32.to_be_bytes());
            }
            let mode_value = u32::from_str_radix(&entry_mode, 8).expect("octal index mode");
            raw.extend_from_slice(&mode_value.to_be_bytes());
            for _ in 0..3 {
                raw.extend_from_slice(&0u32.to_be_bytes());
            }
            raw.extend_from_slice(&decode_oid(&entry_oid));
            let stage_value: u16 = stage.parse().expect("index stage");
            let flags = (stage_value << 12) | u16::try_from(name.len().min(0xfff)).expect("flags");
            raw.extend_from_slice(&flags.to_be_bytes());
            raw.extend_from_slice(name.as_bytes());
            raw.push(0);
            while ((raw.len() - start) & 7) != 0 {
                raw.push(0);
            }
        }
        let mut hasher = gix::hash::hasher(gix::hash::Kind::Sha1);
        hasher.update(&raw);
        let checksum = hasher.try_finalize().expect("fixture index checksum");
        raw.extend_from_slice(checksum.as_bytes());
        fs::write(self.root.join(".git/index"), raw).expect("write fixture index");
    }

    fn create_nested_repo(&self, path: &str, file_name: &str, contents: &str) -> String {
        let full = self.root.join(path);
        remove_fixture_entry(&full);
        fs::create_dir_all(&full).expect("nested repo directory");
        let template = format!("--template={}", self.fixture.join("template").display());
        self.git_in(
            &full,
            &[
                "init",
                "--quiet",
                "-b",
                "main",
                "--object-format=sha1",
                &template,
            ],
        );
        self.git_in(&full, &["config", "core.autocrlf", "false"]);
        self.write_in(&full, file_name, contents);
        self.git_in(&full, &["add", "--", file_name]);
        let hooks = format!("core.hooksPath={}", self.fixture.join("template").display());
        self.git_in(
            &full,
            &[
                "-c",
                &hooks,
                "-c",
                "commit.gpgSign=false",
                "-c",
                "maintenance.auto=false",
                "-c",
                "gc.auto=0",
                "commit",
                "--quiet",
                "-m",
                "nested fixture",
            ],
        );
        let oid = self.git_in(&full, &["rev-parse", "HEAD"]).trim().to_owned();
        assert!(!self.object_exists(&oid), "nested commit must be foreign");
        oid
    }

    fn foreign_gitlink_oid(&self, tag: &str) -> String {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let number = NEXT.fetch_add(1, AtomicOrdering::Relaxed);
        let dir = self.fixture.join(format!("foreign-{tag}-{number}"));
        fs::create_dir_all(&dir).expect("foreign repo directory");
        let template = format!("--template={}", self.fixture.join("template").display());
        self.git_in(
            &dir,
            &[
                "init",
                "--quiet",
                "-b",
                "main",
                "--object-format=sha1",
                &template,
            ],
        );
        self.write_in(&dir, "foreign.txt", tag);
        self.git_in(&dir, &["add", "--", "foreign.txt"]);
        let hooks = format!("core.hooksPath={}", self.fixture.join("template").display());
        self.git_in(
            &dir,
            &[
                "-c",
                &hooks,
                "-c",
                "commit.gpgSign=false",
                "-c",
                "maintenance.auto=false",
                "-c",
                "gc.auto=0",
                "commit",
                "--quiet",
                "-m",
                "foreign fixture",
            ],
        );
        let oid = self.git_in(&dir, &["rev-parse", "HEAD"]).trim().to_owned();
        remove_fixture_tree(&dir);
        assert!(!self.object_exists(&oid), "foreign commit must be absent");
        oid
    }

    fn stage_gitlink(&self, path: &str, oid: &str) {
        let full = self.root.join(path);
        fs::create_dir_all(&full).expect("fixture gitlink directory");
        let cache = format!("160000,{oid},{path}");
        self.git(&["update-index", "--add", "--cacheinfo", &cache]);
    }

    fn db_path(&self) -> PathBuf {
        self.root.join(".ledgerful/state/ledger.db")
    }

    fn read_db(&self) -> Connection {
        Connection::open_with_flags(
            self.db_path(),
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .expect("read fixture database")
    }

    fn attestations(&self) -> Vec<AttestationRow> {
        let conn = self.read_db();
        let mut statement = conn
            .prepare(
                "SELECT repo_scope,base,baseline_name,baseline_digest,attestation_version,
                        input_identity_json,attestation_digest,observed_at
                 FROM change_evidence_attestations
                 ORDER BY base,baseline_name,baseline_digest",
            )
            .expect("prepare attestation read");
        let rows = statement
            .query_map([], |row| {
                Ok(AttestationRow {
                    repo_scope: row.get(0)?,
                    base: row.get(1)?,
                    baseline_name: row.get(2)?,
                    baseline_digest: row.get(3)?,
                    version: row.get(4)?,
                    input_identity_json: row.get(5)?,
                    digest: row.get(6)?,
                    observed_at: row.get(7)?,
                })
            })
            .expect("query attestations");
        rows.map(|row| row.expect("attestation row")).collect()
    }

    fn prepared_rows(&self) -> Vec<PreparedRow> {
        let conn = self.read_db();
        let mut statement = conn
            .prepare(
                "SELECT repo_scope,head,base,baseline_name,baseline_digest,generation,
                        payload_version,payload_json,payload_digest,captured_at
                 FROM change_evidence_prepared
                 ORDER BY head,base,baseline_name",
            )
            .expect("prepare prepared read");
        let rows = statement
            .query_map([], |row| {
                Ok(PreparedRow {
                    repo_scope: row.get(0)?,
                    head: row.get(1)?,
                    base: row.get(2)?,
                    baseline_name: row.get(3)?,
                    baseline_digest: row.get(4)?,
                    generation: row.get(5)?,
                    payload_version: row.get(6)?,
                    payload_json: row.get(7)?,
                    payload_digest: row.get(8)?,
                    captured_at: row.get(9)?,
                })
            })
            .expect("query prepared rows");
        rows.map(|row| row.expect("prepared row")).collect()
    }

    fn evidence_snapshot(&self) -> Vec<String> {
        let conn = self.read_db();
        let mut out = Vec::new();
        for table in [
            "change_evidence_scopes",
            "change_evidence_names",
            "change_evidence_attestations",
            "change_evidence_prepared",
            "change_evidence_attempts",
            "change_evidence_samples",
        ] {
            let mut statement = conn
                .prepare(&format!("SELECT * FROM {table}"))
                .expect("prepare evidence snapshot");
            let columns = statement.column_count();
            let mut rows = statement.query([]).expect("snapshot query");
            let mut entries = Vec::new();
            while let Some(row) = rows.next().expect("snapshot row") {
                let mut fields = Vec::new();
                for index in 0..columns {
                    let value: rusqlite::types::Value =
                        row.get(index).expect("snapshot column value");
                    fields.push(format!("{value:?}"));
                }
                entries.push(fields.join("|"));
            }
            entries.sort();
            out.push(format!("{table}:{}", entries.join(";")));
        }
        out
    }

    fn db_text(&self) -> String {
        let state = self.root.join(".ledgerful/state");
        let mut text = String::new();
        for name in ["ledger.db", "ledger.db-wal"] {
            if let Ok(bytes) = fs::read(state.join(name)) {
                text.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
        text
    }

    fn analysis_identity(&self, name: &str) -> (String, String) {
        let conn = self.read_db();
        conn.query_row(
            "SELECT identity_json,payload_digest FROM analysis_baselines WHERE name=?1",
            [name],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("baseline row")
    }

    fn scope_row(&self) -> (String, Vec<u8>) {
        let conn = self.read_db();
        conn.query_row(
            "SELECT repo_scope,scope_guard FROM change_evidence_scopes LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("scope row")
    }

    fn seed_v1_attestation(
        &self,
        scope: &str,
        base: &str,
        name: &str,
        digest: &str,
        identity_json: &str,
        observed_at: &str,
    ) {
        let conn = Connection::open(self.db_path()).expect("open fixture db for seeding");
        conn.execute(
            "INSERT OR IGNORE INTO change_evidence_names(repo_scope,baseline_name)
             VALUES (?1,?2)",
            params![scope, name],
        )
        .expect("seed evidence name");
        let attestation_digest =
            format!("blake3:{}", blake3::hash(identity_json.as_bytes()).to_hex());
        conn.execute(
            "INSERT INTO change_evidence_attestations
             (repo_scope,base,baseline_name,baseline_digest,attestation_version,
              input_identity_json,attestation_digest,observed_at)
             VALUES (?1,?2,?3,?4,1,?5,?6,?7)",
            params![
                scope,
                base,
                name,
                digest,
                identity_json,
                attestation_digest,
                observed_at
            ],
        )
        .expect("seed v1 attestation");
    }

    fn write_base_sources(&self) {
        self.write("src/lib.rs", "mod target;\nmod calls;\n");
        self.write("src/target.rs", "pub fn evidence_target() {}\n");
        self.write(
            "src/calls.rs",
            "pub fn evidence_first() { crate::target::evidence_target(); }\n",
        );
    }

    /// Puts the base sources back with the times the index recorded, so a later
    /// refusal is about the entry under test and not about a stale index.
    #[cfg(windows)]
    fn restore_base_sources(&self, times: &[(&str, std::time::SystemTime)]) {
        self.write_base_sources();
        for (path, time) in times {
            fs::File::options()
                .write(true)
                .open(self.root.join(path))
                .and_then(|file| file.set_modified(*time))
                .expect("restore fixture time");
        }
    }

    fn write_changed_sources(&self) {
        self.write_bytes(
            "src/calls.rs",
            b"pub fn evidence_first() { crate::target::evidence_target(); crate::target::evidence_target(); }\n",
        );
    }

    fn stage_base_sources_and_gitignore(&self) {
        self.git(&["add", "--", ".gitignore", "src"]);
    }

    fn stage_changed_sources(&self) {
        self.git(&["add", "--", "src/calls.rs"]);
    }
}

fn assert_no_canary(canaries: &[&str], text: &str, what: &str) {
    for canary in canaries {
        assert!(
            !text.contains(*canary),
            "canary {canary:?} leaked into {what}"
        );
    }
}

fn assert_packet_shape(packet: &Value) {
    let git = &packet["git"];
    let files = git.get("files").and_then(Value::as_array);
    match git["status"].as_str() {
        Some("ready") => {
            let files = files.expect("ready git files");
            assert_eq!(git["omitted"], 0, "{packet}");
            assert_eq!(
                git["total"].as_u64().expect("ready total") as usize,
                files.len(),
                "{packet}"
            );
            assert!(files.len() <= 100, "{packet}");
        }
        Some("partial") => {
            let files = files.expect("partial git files");
            if let Some(reason) = git.get("reasonCode") {
                assert_eq!(reason.as_str(), Some("unsupported-tree-path"), "{packet}");
            }
            assert!(files.len() <= 100, "{packet}");
            match (git.get("total"), git.get("omitted")) {
                (Some(total), Some(omitted)) => {
                    assert_eq!(
                        total.as_u64().expect("partial total") as usize,
                        files.len() + omitted.as_u64().expect("partial omitted") as usize,
                        "{packet}"
                    );
                }
                (None, None) => {}
                _ => panic!("partial counts must be both present or both absent: {packet}"),
            }
        }
        Some("unavailable") => {
            assert!(git.get("reasonCode").is_some(), "{packet}");
        }
        other => panic!("unexpected git status {other:?}: {packet}"),
    }
    let comparison = packet["comparison"]["status"]
        .as_str()
        .expect("comparison status");
    assert!(
        [
            "comparable",
            "incomparable",
            "selection-required",
            "unavailable"
        ]
        .contains(&comparison),
        "{packet}"
    );
}

fn assert_restricted_history(packet: &Value, attempt_id: &str, selected: Option<(&str, &str)>) {
    assert_eq!(packet["schemaVersion"], 1, "{packet}");
    assert_eq!(packet["git"]["status"], "unavailable", "{packet}");
    assert_eq!(
        packet["git"]["reasonCode"], "git-files-unavailable",
        "{packet}"
    );
    assert_eq!(
        packet["baselineCandidates"]["status"], "unavailable",
        "{packet}"
    );
    assert_eq!(
        packet["baselineCandidates"]["reasonCode"], "candidates-unavailable",
        "{packet}"
    );
    assert_eq!(packet["comparison"]["status"], "unavailable", "{packet}");
    assert_eq!(
        packet["comparison"]["reasonCode"], "live-proof-unavailable",
        "{packet}"
    );
    assert_eq!(packet["verification"]["status"], "recorded", "{packet}");
    let attempts = packet["verification"]["attempts"]
        .as_array()
        .expect("verification attempts");
    assert_eq!(attempts.len(), 1, "{packet}");
    assert_eq!(attempts[0]["attemptId"], attempt_id, "{packet}");
    assert_eq!(attempts[0]["attemptKind"], "executed", "{packet}");
    assert_eq!(attempts[0]["state"], "recorded", "{packet}");
    match selected {
        Some((name, digest)) => {
            assert_eq!(packet["baselineName"], name, "{packet}");
            assert_eq!(packet["baselineDigest"], digest, "{packet}");
        }
        None => {
            assert!(packet.get("baselineName").is_none(), "{packet}");
            assert!(packet.get("baselineDigest").is_none(), "{packet}");
        }
    }
}

fn capture_attempt(checkout: &Checkout) -> (String, Value) {
    let output = checkout
        .command(super::web_change_evidence::BIN)
        .args([
            "verify",
            "--capture-change-evidence",
            "--scope",
            "full",
            "--json",
            "git --version",
        ])
        .output()
        .expect("run fixture verify capture");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    assert!(
        output.status.success(),
        "fixture capture failed (exit {:?}): {} stderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(report["ok"], true, "{report}");
    let capture = report["changeEvidenceCapture"].clone();
    assert_eq!(capture["status"], "recorded", "{report}");
    assert_eq!(capture["attemptKind"], "executed", "{report}");
    let attempt_id = capture["attemptId"]
        .as_str()
        .expect("captured attempt id")
        .to_owned();
    (attempt_id, report)
}

fn run_prepare_selected(_daemon: &Daemon<'_>, bare: &str, name: &str, digest: &str) -> String {
    format!("{bare}&baselineName={name}&baselineDigest={digest}")
}

#[test]
#[allow(non_snake_case)]
fn unchanged_special_entries_attest_prepare_and_serve_without_comparison__slow() {
    let checkout = Checkout::new();
    #[cfg(windows)]
    checkout.set_core_symlinks("false");
    let canary = "CANARY-0709-TEST1-INITIALIZED-SUBMODULE";
    let root_link_target = "targets/test1-root-link-canary";
    let nested_link_target = "targets/test1-nested-link-canary";
    checkout.write_base_sources();
    let root_link = checkout.stage_link("root-link", root_link_target);
    let empty_sub = checkout.foreign_gitlink_oid("test1-empty");
    checkout.stage_gitlink("sub", &empty_sub);
    let nested_link = checkout.stage_link("nested/deep-link", nested_link_target);
    let vendor_sub = checkout.create_nested_repo("nested/vendor", "canary.txt", canary);
    checkout.stage_gitlink("nested/vendor", &vendor_sub);
    checkout.stage_base_sources_and_gitignore();
    let base = checkout.commit_staged("baseline");
    checkout.assert_tree_entry(&base, "root-link", "120000", &root_link);
    checkout.assert_tree_entry(&base, "sub", "160000", &empty_sub);
    checkout.assert_tree_entry(&base, "nested/deep-link", "120000", &nested_link);
    checkout.assert_tree_entry(&base, "nested/vendor", "160000", &vendor_sub);

    let mut cli_outputs = Vec::new();
    cli_outputs.push(checkout.cli(&["init"], 0));
    cli_outputs.push(checkout.cli(&["index", "--full"], 0));
    let created = checkout.cli_json(&["baseline", "create", "parent", "--json"], 0);
    assert_eq!(created["kind"], "analysisBaselineCreate", "{created}");
    cli_outputs.push(created.to_string());
    let attested = checkout.attest(&base);
    cli_outputs.push(attested.to_string());
    let scope = attested["repoScope"].as_str().expect("scope").to_owned();
    let digest = attested["baselineDigest"]
        .as_str()
        .expect("digest")
        .to_owned();

    let rows = checkout.attestations();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.version, 2);
    assert_eq!(row.repo_scope, scope);
    assert_eq!(row.base, base);
    assert_eq!(row.baseline_name, "parent");
    assert_eq!(row.baseline_digest, digest);
    assert!(!row.observed_at.is_empty());
    let envelope: Value = serde_json::from_str(&row.input_identity_json).expect("v2 envelope");
    assert_eq!(envelope["envelopeVersion"], 2);
    assert_eq!(envelope["policyVersion"], 1);
    assert_eq!(envelope["base"], base);
    let base_tree = checkout
        .git(&["rev-parse", &format!("{base}^{{tree}}")])
        .trim()
        .to_owned();
    assert_eq!(envelope["tree"], base_tree);
    assert_eq!(envelope["entryCount"], 4);
    let commitment = envelope["entryCommitment"].as_str().expect("commitment");
    assert!(commitment.starts_with("blake3:") && commitment.len() == 71);
    assert!(row.digest.starts_with("blake3:") && row.digest.len() == 71);
    let content_digest = format!(
        "blake3:{}",
        blake3::hash(row.input_identity_json.as_bytes()).to_hex()
    );
    assert_ne!(row.digest, content_digest);
    let row_text = format!("{row:?}\n{}", row.input_identity_json);
    for canary in [canary, root_link_target, nested_link_target] {
        assert_no_canary(&[canary], &row_text, "attestation row");
    }
    for name in ["root-link", "nested/deep-link", "nested/vendor"] {
        assert!(
            !row.input_identity_json.contains(name),
            "{name} in envelope"
        );
    }

    let repeated = checkout.attest(&base);
    cli_outputs.push(repeated.to_string());
    assert_eq!(repeated["observedAt"], attested["observedAt"]);
    assert_eq!(checkout.attestations(), rows);

    checkout.write_changed_sources();
    checkout.stage_changed_sources();
    let head = checkout.commit_staged("head");
    let preparation = checkout.cli_json(&["change-evidence", "prepare", "parent", "--json"], 1);
    cli_outputs.push(preparation.to_string());
    assert_eq!(preparation["status"], "unavailable");
    assert_eq!(preparation["reasonCodes"], json!(["unsupported-tree-path"]));
    assert_eq!(preparation["head"], head);
    assert_eq!(preparation["base"], base);

    let prepared = checkout.prepared_rows();
    assert_eq!(prepared.len(), 1);
    let record = &prepared[0];
    assert_eq!(record.repo_scope, scope);
    assert_eq!(record.head, head);
    assert_eq!(record.base, base);
    assert_eq!(record.baseline_name, "parent");
    assert_eq!(record.baseline_digest, digest);
    assert_eq!(record.generation, 1);
    assert_eq!(record.payload_version, 1);
    assert!(record.payload_digest.starts_with("blake3:"));
    assert!(!record.captured_at.is_empty());
    let payload: Value = serde_json::from_str(&record.payload_json).expect("prepared payload");
    assert_eq!(
        payload["comparison"],
        json!({"status": "unavailable", "reasonCode": "unsupported-tree-path"})
    );
    assert!(payload.get("indexMarker").is_none());
    assert_eq!(payload["git"]["status"], "ready");
    let stored_rows = payload["git"]["files"].as_array().expect("stored rows");
    assert_eq!(stored_rows.len(), 1);
    assert_eq!(stored_rows[0]["path"], "src/calls.rs");
    assert_eq!(payload["git"]["total"], 1);
    assert_eq!(payload["git"]["omitted"], 0);
    for canary in [canary, root_link_target, nested_link_target] {
        assert_no_canary(&[canary], &record.payload_json, "prepared payload");
    }
    for name in ["root-link", "nested/deep-link", "nested/vendor"] {
        assert!(!record.payload_json.contains(name), "{name} in payload");
    }

    let daemon = Daemon::start(&checkout, false);
    let selected = run_prepare_selected(&daemon, &query(&scope, &head, &base), "parent", &digest);
    let packet = daemon.get(&selected, true, None).evidence(200);
    drop(daemon);
    assert_packet_shape(&packet);
    assert_eq!(packet["repoScope"], scope);
    assert_eq!(packet["head"], head);
    assert_eq!(packet["base"], base);
    assert_eq!(packet["comparison"]["status"], "unavailable");
    assert_eq!(packet["comparison"]["reasonCode"], "unsupported-tree-path");
    assert_eq!(packet["git"]["status"], "ready");
    assert_eq!(packet["git"]["total"], 1);
    assert_eq!(packet["git"]["omitted"], 0);
    let packet_rows = packet["git"]["files"].as_array().expect("packet rows");
    assert_eq!(packet_rows.len(), 1);
    assert_eq!(packet_rows[0]["path"], "src/calls.rs");

    let packet_text = packet.to_string();
    let db_text = checkout.db_text();
    let cli_text = cli_outputs.join("\n");
    for canary in [canary, root_link_target, nested_link_target] {
        assert_no_canary(&[canary], &packet_text, "daemon packet");
        assert_no_canary(&[canary], &db_text, "database text");
        assert_no_canary(&[canary], &cli_text, "CLI output");
    }
    for name in ["root-link", "nested/deep-link", "nested/vendor"] {
        assert!(!packet_text.contains(name), "{name} in packet");
        assert!(!db_text.contains(name), "{name} in database");
    }
}

#[test]
#[allow(non_snake_case)]
fn changed_added_removed_special_entries_keep_partial_git_rows__slow() {
    let checkout = Checkout::new();
    #[cfg(windows)]
    checkout.set_core_symlinks("false");
    checkout.write_base_sources();
    let link_old = checkout.stage_link("links/current", "targets/test2-old");
    let removed_sub = checkout.foreign_gitlink_oid("test2-removed");
    checkout.stage_gitlink("modules/sub", &removed_sub);
    let flip_link = checkout.stage_link("flip/kind", "targets/test2-flip");
    checkout.stage_base_sources_and_gitignore();
    let base = checkout.commit_staged("baseline");
    checkout.assert_tree_entry(&base, "links/current", "120000", &link_old);
    checkout.assert_tree_entry(&base, "modules/sub", "160000", &removed_sub);
    checkout.assert_tree_entry(&base, "flip/kind", "120000", &flip_link);

    checkout.cli(&["init"], 0);
    checkout.cli(&["index", "--full"], 0);
    checkout.cli_json(&["baseline", "create", "parent", "--json"], 0);
    let attested = checkout.attest(&base);
    let scope = attested["repoScope"].as_str().expect("scope").to_owned();
    let digest = attested["baselineDigest"]
        .as_str()
        .expect("digest")
        .to_owned();
    let rows = checkout.attestations();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].version, 2);
    let envelope: Value = serde_json::from_str(&rows[0].input_identity_json).expect("envelope");
    assert_eq!(envelope["entryCount"], 3);

    let link_new = checkout.stage_link("links/current", "targets/test2-new");
    checkout.git(&["update-index", "--force-remove", "modules/sub"]);
    remove_fixture_tree(&checkout.root.join("modules"));
    checkout.git(&["update-index", "--force-remove", "flip/kind"]);
    remove_fixture_entry(&checkout.root.join("flip/kind"));
    let flip_gitlink = checkout.foreign_gitlink_oid("test2-flip");
    checkout.stage_gitlink("flip/kind", &flip_gitlink);
    let added_link = checkout.stage_link("nested/added-link", "targets/test2-nested");
    checkout.write_changed_sources();
    checkout.stage_changed_sources();
    let head = checkout.commit_staged("head");
    checkout.assert_tree_entry(&head, "links/current", "120000", &link_new);
    checkout.assert_tree_entry(&head, "flip/kind", "160000", &flip_gitlink);
    checkout.assert_tree_entry(&head, "nested/added-link", "120000", &added_link);
    assert!(
        !checkout
            .git(&["ls-tree", "-r", &head])
            .contains("modules/sub")
    );

    let first = checkout.cli_json(&["change-evidence", "prepare", "parent", "--json"], 1);
    assert_eq!(first["status"], "unavailable");
    assert_eq!(first["reasonCodes"], json!(["unsupported-tree-path"]));
    assert_eq!(first["head"], head);
    assert_eq!(first["base"], base);
    let prepared = checkout.prepared_rows();
    assert_eq!(prepared.len(), 1);
    let record = &prepared[0];
    assert_eq!(record.generation, 1);
    assert_eq!(record.payload_version, 1);
    let payload: Value = serde_json::from_str(&record.payload_json).expect("payload");
    assert_eq!(
        payload["comparison"],
        json!({"status": "unavailable", "reasonCode": "unsupported-tree-path"})
    );
    assert!(payload.get("indexMarker").is_none());
    assert_eq!(payload["git"]["status"], "partial");
    assert_eq!(payload["git"]["reasonCode"], "unsupported-tree-path");
    let stored_rows = payload["git"]["files"].as_array().expect("rows");
    assert_eq!(stored_rows.len(), 1);
    assert_eq!(stored_rows[0]["path"], "src/calls.rs");
    assert_eq!(payload["git"]["total"], 5);
    assert_eq!(payload["git"]["omitted"], 4);
    assert_eq!(
        payload["git"]["total"].as_u64().unwrap() as usize,
        stored_rows.len() + payload["git"]["omitted"].as_u64().unwrap() as usize
    );
    let omitted = [
        "links/current",
        "modules/sub",
        "flip/kind",
        "nested/added-link",
    ];
    for name in omitted {
        assert!(!record.payload_json.contains(name), "{name} in payload");
    }
    for target in [
        "targets/test2-old",
        "targets/test2-new",
        "targets/test2-flip",
        "targets/test2-nested",
    ] {
        assert!(!record.payload_json.contains(target), "{target} in payload");
    }

    let second = checkout.cli_json(&["change-evidence", "prepare", "parent", "--json"], 1);
    assert_eq!(second["status"], "unavailable");
    assert_eq!(second["reasonCodes"], json!(["unsupported-tree-path"]));
    let repeated = checkout.prepared_rows();
    assert_eq!(repeated.len(), 1);
    assert_eq!(repeated[0].payload_json, record.payload_json);
    assert_eq!(repeated[0].payload_digest, record.payload_digest);
    assert_eq!(repeated[0].generation, 2);

    let daemon = Daemon::start(&checkout, false);
    let selected = run_prepare_selected(&daemon, &query(&scope, &head, &base), "parent", &digest);
    let packet = daemon.get(&selected, true, None).evidence(200);
    drop(daemon);
    assert_packet_shape(&packet);
    assert_eq!(packet["comparison"]["status"], "unavailable");
    assert_eq!(packet["comparison"]["reasonCode"], "unsupported-tree-path");
    assert_eq!(packet["git"]["status"], "partial");
    assert_eq!(packet["git"]["reasonCode"], "unsupported-tree-path");
    assert_eq!(packet["git"]["total"], 5);
    assert_eq!(packet["git"]["omitted"], 4);
    let packet_rows = packet["git"]["files"].as_array().expect("packet rows");
    assert_eq!(packet_rows.len(), 1);
    assert_eq!(packet_rows[0]["path"], "src/calls.rs");
    let packet_text = packet.to_string();
    for name in omitted {
        assert!(!packet_text.contains(name), "{name} in packet");
    }
    for target in [
        "targets/test2-old",
        "targets/test2-new",
        "targets/test2-flip",
        "targets/test2-nested",
    ] {
        assert!(!packet_text.contains(target), "{target} in packet");
    }
}

fn directory_to_link_transition(link_at_base: bool) {
    let checkout = Checkout::new();
    #[cfg(windows)]
    checkout.set_core_symlinks("false");
    checkout.write_base_sources();
    let (base, digest, scope, head) = if link_at_base {
        let link_oid = checkout.stage_link("docs", "targets/test3-docs");
        checkout.stage_base_sources_and_gitignore();
        let base = checkout.commit_staged("baseline");
        checkout.assert_tree_entry(&base, "docs", "120000", &link_oid);
        checkout.cli(&["init"], 0);
        checkout.cli(&["index", "--full"], 0);
        checkout.cli_json(&["baseline", "create", "parent", "--json"], 0);
        let attested = checkout.attest(&base);
        let scope = attested["repoScope"].as_str().expect("scope").to_owned();
        let digest = attested["baselineDigest"]
            .as_str()
            .expect("digest")
            .to_owned();
        assert_eq!(checkout.attestations()[0].version, 2);
        checkout.git(&["update-index", "--force-remove", "docs"]);
        remove_fixture_entry(&checkout.root.join("docs"));
        checkout.write("docs/new.rs", "pub fn docs_added() {}\n");
        checkout.git(&["add", "--", "docs/new.rs"]);
        let head = checkout.commit_staged("head");
        (base, digest, scope, head)
    } else {
        checkout.write("docs/new.rs", "pub fn docs_added() {}\n");
        checkout.stage_base_sources_and_gitignore();
        checkout.git(&["add", "--", "docs/new.rs"]);
        let base = checkout.commit_staged("baseline");
        checkout.cli(&["init"], 0);
        checkout.cli(&["index", "--full"], 0);
        checkout.cli_json(&["baseline", "create", "parent", "--json"], 0);
        let attested = checkout.attest(&base);
        let scope = attested["repoScope"].as_str().expect("scope").to_owned();
        let digest = attested["baselineDigest"]
            .as_str()
            .expect("digest")
            .to_owned();
        assert_eq!(checkout.attestations()[0].version, 1);
        checkout.git(&["update-index", "--force-remove", "docs/new.rs"]);
        fs::remove_file(checkout.root.join("docs/new.rs")).expect("remove docs/new.rs");
        fs::remove_dir(checkout.root.join("docs")).expect("remove empty docs directory");
        let link_oid = checkout.stage_link("docs", "targets/test3-docs");
        let head = checkout.commit_staged("head");
        checkout.assert_tree_entry(&head, "docs", "120000", &link_oid);
        (base, digest, scope, head)
    };
    let preparation = checkout.cli_json(&["change-evidence", "prepare", "parent", "--json"], 1);
    assert_eq!(preparation["status"], "unavailable");
    assert_eq!(preparation["reasonCodes"], json!(["unsupported-tree-path"]));
    assert_eq!(preparation["head"], head);
    assert_eq!(preparation["base"], base);
    let prepared = checkout.prepared_rows();
    assert_eq!(prepared.len(), 1);
    let record = &prepared[0];
    assert_eq!(record.payload_version, 1);
    let payload: Value = serde_json::from_str(&record.payload_json).expect("payload");
    assert_eq!(
        payload["comparison"],
        json!({"status": "unavailable", "reasonCode": "unsupported-tree-path"})
    );
    assert!(payload.get("indexMarker").is_none());
    assert_eq!(payload["git"]["status"], "partial");
    assert_eq!(payload["git"]["reasonCode"], "unsupported-tree-path");
    let stored_rows = payload["git"]["files"].as_array().expect("stored rows");
    assert_eq!(stored_rows.len(), 1);
    assert_eq!(stored_rows[0]["path"], "docs/new.rs");
    assert_eq!(
        stored_rows[0]["kind"],
        if link_at_base { "added" } else { "deleted" }
    );
    assert_eq!(payload["git"]["total"], 2);
    assert_eq!(payload["git"]["omitted"], 1);
    assert!(
        stored_rows
            .iter()
            .all(|row| row["path"] != json!("docs") && row.get("oldPath").is_none())
    );
    assert!(!record.payload_json.contains("\"path\":\"docs\""));

    let daemon = Daemon::start(&checkout, false);
    let selected = run_prepare_selected(&daemon, &query(&scope, &head, &base), "parent", &digest);
    let packet = daemon.get(&selected, true, None).evidence(200);
    drop(daemon);
    assert_packet_shape(&packet);
    assert_eq!(packet["comparison"]["status"], "unavailable");
    assert_eq!(packet["comparison"]["reasonCode"], "unsupported-tree-path");
    assert_eq!(packet["git"]["status"], "partial");
    assert_eq!(packet["git"]["reasonCode"], "unsupported-tree-path");
    assert_eq!(packet["git"]["total"], 2);
    assert_eq!(packet["git"]["omitted"], 1);
    let packet_rows = packet["git"]["files"].as_array().expect("packet rows");
    assert_eq!(packet_rows.len(), 1);
    assert_eq!(packet_rows[0]["path"], "docs/new.rs");
    assert_eq!(
        packet_rows[0]["kind"],
        if link_at_base { "added" } else { "deleted" }
    );
}

#[test]
#[allow(non_snake_case)]
fn special_directory_transitions_enumerate_descendants__slow() {
    directory_to_link_transition(true);
    directory_to_link_transition(false);
}

#[cfg(windows)]
#[test]
#[allow(non_snake_case)]
fn windows_core_symlinks_false_surrogate_is_opaque_and_never_read__slow() {
    let checkout = Checkout::new();
    checkout.set_core_symlinks("false");
    let canary = "CANARY-0709-TEST4-SURROGATE";
    let old_target = format!("targets/{canary}-old");
    let new_target = format!("targets/{canary}-new");
    checkout.write_base_sources();
    let link_old = checkout.stage_link("links/surrogate", &old_target);
    checkout.stage_base_sources_and_gitignore();
    let base = checkout.commit_staged("baseline");
    checkout.assert_tree_entry(&base, "links/surrogate", "120000", &link_old);

    let base_times = ["src/lib.rs", "src/target.rs", "src/calls.rs"].map(|path| {
        let time = fs::metadata(checkout.root.join(path)).and_then(|meta| meta.modified());
        (path, time.expect("fixture time"))
    });
    let mut cli_outputs = Vec::new();
    cli_outputs.push(checkout.cli(&["init"], 0));
    cli_outputs.push(checkout.cli(&["index", "--full"], 0));
    cli_outputs.push(
        checkout
            .cli_json(&["baseline", "create", "parent", "--json"], 0)
            .to_string(),
    );
    let attested = checkout.attest(&base);
    cli_outputs.push(attested.to_string());
    let scope = attested["repoScope"].as_str().expect("scope").to_owned();
    let digest = attested["baselineDigest"]
        .as_str()
        .expect("digest")
        .to_owned();
    let original_rows = checkout.attestations();
    assert_eq!(original_rows.len(), 1);
    assert_eq!(original_rows[0].version, 2);

    let link_new = checkout.stage_link("links/surrogate", &new_target);
    checkout.write_changed_sources();
    checkout.stage_changed_sources();
    let head = checkout.commit_staged("head");
    checkout.assert_tree_entry(&head, "links/surrogate", "120000", &link_new);
    let preparation = checkout.cli_json(&["change-evidence", "prepare", "parent", "--json"], 1);
    cli_outputs.push(preparation.to_string());
    assert_eq!(preparation["status"], "unavailable");
    assert_eq!(preparation["reasonCodes"], json!(["unsupported-tree-path"]));
    let prepared = checkout.prepared_rows();
    assert_eq!(prepared.len(), 1);
    let record = &prepared[0];
    let payload: Value = serde_json::from_str(&record.payload_json).expect("payload");
    assert_eq!(
        payload["comparison"],
        json!({"status": "unavailable", "reasonCode": "unsupported-tree-path"})
    );
    assert!(payload.get("indexMarker").is_none());
    assert_eq!(payload["git"]["status"], "partial");
    assert_eq!(payload["git"]["reasonCode"], "unsupported-tree-path");
    assert_eq!(payload["git"]["total"], 2);
    assert_eq!(payload["git"]["omitted"], 1);
    let stored_rows = payload["git"]["files"].as_array().expect("rows");
    assert_eq!(stored_rows.len(), 1);
    assert_eq!(stored_rows[0]["path"], "src/calls.rs");
    assert!(!record.payload_json.contains("links/surrogate"));
    let daemon = Daemon::start(&checkout, false);
    let selected = run_prepare_selected(&daemon, &query(&scope, &head, &base), "parent", &digest);
    let packet = daemon.get(&selected, true, None).evidence(200);
    drop(daemon);
    assert_packet_shape(&packet);
    assert_eq!(packet["comparison"]["status"], "unavailable");
    assert_eq!(packet["comparison"]["reasonCode"], "unsupported-tree-path");
    assert_eq!(packet["git"]["status"], "partial");
    assert_eq!(packet["git"]["total"], 2);
    assert_eq!(packet["git"]["omitted"], 1);
    let packet_rows = packet["git"]["files"].as_array().expect("packet rows");
    assert_eq!(packet_rows.len(), 1);
    assert_eq!(packet_rows[0]["path"], "src/calls.rs");
    let packet_text = packet.to_string();
    let db_text = checkout.db_text();
    let cli_text = cli_outputs.join("\n");
    assert_no_canary(&[canary], &packet_text, "daemon packet");
    assert_no_canary(&[canary], &db_text, "database text");
    assert_no_canary(&[canary], &cli_text, "CLI output");
    assert!(!packet_text.contains("links/surrogate"));

    checkout.reset_index_to(&base);
    checkout.restore_base_sources(&base_times);
    checkout.place_link("links/surrogate", &old_target);
    checkout.set_core_symlinks("true");
    let refused = checkout.cli_json(
        &["change-evidence", "attest-baseline", "parent", "--json"],
        1,
    );
    assert_eq!(refused["status"], "unavailable", "{refused}");
    assert_eq!(
        refused["reasonCodes"],
        json!(["index-discovery-unavailable"])
    );
    assert_eq!(checkout.attestations(), original_rows);
    checkout.unset_core_symlinks();
    let refused = checkout.cli_json(
        &["change-evidence", "attest-baseline", "parent", "--json"],
        1,
    );
    assert_eq!(refused["status"], "unavailable", "{refused}");
    assert_eq!(
        refused["reasonCodes"],
        json!(["index-discovery-unavailable"])
    );
    assert_eq!(checkout.attestations(), original_rows);

    checkout.set_core_symlinks("false");
    let cache = format!("100644,{link_old},links/surrogate");
    checkout.git(&["update-index", "--add", "--cacheinfo", &cache]);
    let refused = checkout.cli_json(
        &["change-evidence", "attest-baseline", "parent", "--json"],
        1,
    );
    assert_eq!(refused["status"], "unavailable", "{refused}");
    assert_eq!(refused["reasonCodes"], json!(["index-input-unavailable"]));
    assert_eq!(checkout.attestations(), original_rows);
}

#[cfg(windows)]
#[test]
#[allow(non_snake_case)]
fn windows_core_symlinks_unset_refuses_plain_surrogate__slow() {
    let checkout = Checkout::new();
    checkout.unset_core_symlinks();
    let canary = "CANARY-0709-TEST5-SURROGATE";
    let target = format!("targets/{canary}");
    checkout.write_base_sources();
    let link_oid = checkout.stage_link("links/surrogate", &target);
    checkout.stage_base_sources_and_gitignore();
    let base = checkout.commit_staged("baseline");
    checkout.assert_tree_entry(&base, "links/surrogate", "120000", &link_oid);
    let output = checkout.cli(&["init"], 0);
    let index_output = checkout.cli(&["index", "--full"], 0);
    let created = checkout.cli_json(&["baseline", "create", "parent", "--json"], 0);
    let refused = checkout.cli_json(
        &["change-evidence", "attest-baseline", "parent", "--json"],
        1,
    );
    assert_eq!(refused["status"], "unavailable", "{refused}");
    assert_eq!(
        refused["reasonCodes"],
        json!(["index-discovery-unavailable"])
    );
    assert!(checkout.attestations().is_empty());
    let cli_text = format!("{output}\n{index_output}\n{created}\n{refused}");
    assert_no_canary(&[canary], &cli_text, "CLI output");
    assert_no_canary(&[canary], &checkout.db_text(), "database text");
}

#[cfg(target_os = "linux")]
#[test]
#[allow(non_snake_case)]
fn linux_real_symlink_escape_and_initialized_submodule_canary_are_never_read__slow() {
    let checkout = Checkout::new();
    let outside_canary = "CANARY-0709-TEST6-OUTSIDE-LINK-TARGET";
    let sub_canary = "CANARY-0709-TEST6-SUBMODULE-CONTENT";
    fs::write(
        checkout.fixture.join("outside-canary"),
        format!("{outside_canary}\n"),
    )
    .expect("outside canary fixture");
    let target = "../../outside-canary";
    checkout.write_base_sources();
    let link_oid = checkout.stage_link("links/escape", target);
    let sub_oid = checkout.create_nested_repo("modules/nested", "canary.txt", sub_canary);
    checkout.stage_gitlink("modules/nested", &sub_oid);
    checkout.stage_base_sources_and_gitignore();
    let base = checkout.commit_staged("baseline");
    checkout.assert_tree_entry(&base, "links/escape", "120000", &link_oid);
    checkout.assert_tree_entry(&base, "modules/nested", "160000", &sub_oid);

    let mut cli_outputs = Vec::new();
    cli_outputs.push(checkout.cli(&["init"], 0));
    cli_outputs.push(checkout.cli(&["index", "--full"], 0));
    cli_outputs.push(
        checkout
            .cli_json(&["baseline", "create", "parent", "--json"], 0)
            .to_string(),
    );
    let attested = checkout.attest(&base);
    cli_outputs.push(attested.to_string());
    let scope = attested["repoScope"].as_str().expect("scope").to_owned();
    let digest = attested["baselineDigest"]
        .as_str()
        .expect("digest")
        .to_owned();
    let original_rows = checkout.attestations();
    assert_eq!(original_rows.len(), 1);
    assert_eq!(original_rows[0].version, 2);
    let envelope: Value =
        serde_json::from_str(&original_rows[0].input_identity_json).expect("envelope");
    assert_eq!(envelope["entryCount"], 2);

    // A refused repeat leaves the stored row alone. HEAD still equals the base here.
    let link_path = checkout.root.join("links/escape");
    remove_fixture_entry(&link_path);
    fs::create_dir_all(&link_path).expect("wrong-kind link directory");
    let refused = checkout.cli_json(
        &["change-evidence", "attest-baseline", "parent", "--json"],
        1,
    );
    assert_eq!(refused["status"], "unavailable", "{refused}");
    assert_eq!(
        refused["reasonCodes"],
        json!(["index-discovery-unavailable"])
    );
    assert_eq!(checkout.attestations(), original_rows);
    remove_fixture_tree(&link_path);
    checkout.place_link("links/escape", target);

    checkout.write_changed_sources();
    checkout.stage_changed_sources();
    let head = checkout.commit_staged("head");
    let preparation = checkout.cli_json(&["change-evidence", "prepare", "parent", "--json"], 1);
    cli_outputs.push(preparation.to_string());
    assert_eq!(preparation["status"], "unavailable");
    assert_eq!(preparation["reasonCodes"], json!(["unsupported-tree-path"]));
    let prepared = checkout.prepared_rows();
    assert_eq!(prepared.len(), 1);
    let record = &prepared[0];
    let payload: Value = serde_json::from_str(&record.payload_json).expect("payload");
    assert_eq!(
        payload["comparison"],
        json!({"status": "unavailable", "reasonCode": "unsupported-tree-path"})
    );
    assert!(payload.get("indexMarker").is_none());
    assert_eq!(payload["git"]["status"], "ready");
    assert_eq!(payload["git"]["total"], 1);
    assert_eq!(payload["git"]["omitted"], 0);
    let daemon = Daemon::start(&checkout, false);
    let selected = run_prepare_selected(&daemon, &query(&scope, &head, &base), "parent", &digest);
    let packet = daemon.get(&selected, true, None).evidence(200);
    drop(daemon);
    assert_packet_shape(&packet);
    assert_eq!(packet["comparison"]["status"], "unavailable");
    assert_eq!(packet["comparison"]["reasonCode"], "unsupported-tree-path");
    assert_eq!(packet["git"]["status"], "ready");
    let packet_text = packet.to_string();
    let db_text = checkout.db_text();
    let cli_text = cli_outputs.join("\n");
    for canary in [outside_canary, sub_canary, target] {
        assert_no_canary(&[canary], &packet_text, "daemon packet");
        assert_no_canary(&[canary], &db_text, "database text");
        assert_no_canary(&[canary], &cli_text, "CLI output");
    }
    assert!(!packet_text.contains("links/escape"));
    assert!(!packet_text.contains("modules/nested"));
    // The wrong-kind test covers a folder, file or outside link at these paths.
}

fn policy_input_special_refused(entry_name: &str) {
    let checkout = Checkout::new();
    #[cfg(windows)]
    checkout.set_core_symlinks("false");
    checkout.write_base_sources();
    let target = format!("{}-target", entry_name.trim_start_matches('.'));
    if entry_name == ".gitignore" {
        checkout.write(&target, ".ledgerful/\n.ignore\n");
    }
    let oid = checkout.stage_link(entry_name, &target);
    if entry_name == ".gitignore" {
        checkout.git(&["add", "--", "src"]);
    } else {
        checkout.git(&["add", "--", ".gitignore", "src"]);
    }
    let base = checkout.commit_staged("baseline");
    checkout.assert_tree_entry(&base, entry_name, "120000", &oid);
    let init_output = checkout.cli(&["init"], 0);
    let index_output = checkout.cli(&["index", "--full"], 0);
    let created = checkout.cli_json(&["baseline", "create", "parent", "--json"], 0);
    let refused = checkout.cli_json(
        &["change-evidence", "attest-baseline", "parent", "--json"],
        1,
    );
    assert_eq!(refused["status"], "unavailable", "{refused}");
    assert_eq!(
        refused["reasonCodes"],
        json!(["index-discovery-unavailable"])
    );
    assert!(checkout.attestations().is_empty());
    assert!(checkout.prepared_rows().is_empty());
    let cli_text = format!("{init_output}\n{index_output}\n{created}\n{refused}");
    assert!(!cli_text.contains(target.as_str()));
    assert!(!checkout.db_text().contains(target.as_str()));
}

#[test]
#[allow(non_snake_case)]
fn special_policy_and_config_inputs_are_refused__slow() {
    policy_input_special_refused(".gitignore");
    policy_input_special_refused(".gitattributes");

    let checkout = Checkout::new();
    #[cfg(windows)]
    checkout.set_core_symlinks("false");
    checkout.write_base_sources();
    checkout.stage_base_sources_and_gitignore();
    let base = checkout.commit_staged("baseline");
    checkout.cli(&["init"], 0);
    checkout.cli(&["index", "--full"], 0);
    checkout.cli_json(&["baseline", "create", "parent", "--json"], 0);
    checkout.attest(&base);
    assert_eq!(checkout.attestations()[0].version, 1);
    checkout.git(&["update-index", "--force-remove", ".gitignore"]);
    checkout.stage_link(".gitignore", "ignore-target");
    checkout.write_changed_sources();
    checkout.stage_changed_sources();
    let head = checkout.commit_staged("head");
    let before = checkout.evidence_snapshot();
    let refused = checkout.cli_json(&["change-evidence", "prepare", "parent", "--json"], 1);
    assert_eq!(refused["status"], "unavailable", "{refused}");
    assert_eq!(refused["reasonCodes"], json!(["scope-unavailable"]));
    assert_eq!(refused["head"], head);
    assert_eq!(refused["base"], base);
    assert_eq!(checkout.evidence_snapshot(), before);
    assert!(checkout.prepared_rows().is_empty());

    let control = Checkout::new();
    #[cfg(windows)]
    control.set_core_symlinks("false");
    control.write_base_sources();
    control.write(".gitattributes", "*.rs text eol=lf\n");
    control.git(&["add", "--", ".gitignore", ".gitattributes", "src"]);
    let control_base = control.commit_staged("baseline");
    control.cli(&["init"], 0);
    control.cli(&["index", "--full"], 0);
    control.cli_json(&["baseline", "create", "parent", "--json"], 0);
    control.attest(&control_base);
    let rows = control.attestations();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].version, 1);

    let config_case = Checkout::new();
    config_case.write_base_sources();
    config_case.stage_base_sources_and_gitignore();
    let config_base = config_case.commit_staged("baseline");
    config_case.cli(&["init"], 0);
    config_case.cli(&["index", "--full"], 0);
    config_case.cli_json(&["baseline", "create", "parent", "--json"], 0);
    config_case.attest(&config_base);
    let config_link = config_case.hash_blob(b"config-target");
    config_case.write_changed_sources();
    let changed_calls = config_case.hash_blob(
        b"pub fn evidence_first() { crate::target::evidence_target(); crate::target::evidence_target(); }\n",
    );
    let blob = |path: &str| {
        config_case
            .git(&["rev-parse", &format!("{config_base}:{path}")])
            .trim()
            .to_owned()
    };
    let entries = vec![
        RawEntry::new("100644", b".gitignore", &blob(".gitignore")),
        RawEntry::new("100644", b"src/lib.rs", &blob("src/lib.rs")),
        RawEntry::new("100644", b"src/target.rs", &blob("src/target.rs")),
        RawEntry::new("100644", b"src/calls.rs", &changed_calls),
        RawEntry::new("120000", b".ledgerful/config.toml", &config_link),
    ];
    let config_tree = config_case.write_raw_path_tree(&entries);
    let config_head =
        config_case.write_raw_commit(&config_tree, Some(config_base.as_str()), "bad config head");
    config_case.point_main(&config_head);
    let before = config_case.evidence_snapshot();
    let refused = config_case.cli_json(&["change-evidence", "prepare", "parent", "--json"], 1);
    assert_eq!(refused["status"], "unavailable", "{refused}");
    assert_eq!(refused["reasonCodes"], json!(["index-input-unavailable"]));
    assert_eq!(config_case.evidence_snapshot(), before);
    assert!(config_case.prepared_rows().is_empty());
    assert!(!config_case.db_text().contains("config-target"));
}

fn attest_wrong_kind_refused(label: &str, mutation: &str) {
    let checkout = Checkout::new();
    #[cfg(windows)]
    checkout.set_core_symlinks("false");
    checkout.write_base_sources();
    checkout.stage_link("links/current", "targets/test8-wrong");
    let sub_oid = checkout.foreign_gitlink_oid("test8-wrong");
    checkout.stage_gitlink("modules/sub", &sub_oid);
    checkout.stage_base_sources_and_gitignore();
    checkout.commit_staged("wrong-kind");
    checkout.cli(&["init"], 0);
    checkout.cli(&["index", "--full"], 0);
    checkout.cli_json(&["baseline", "create", "parent", "--json"], 0);
    let link_path = checkout.root.join("links/current");
    let gitlink_path = checkout.root.join("modules/sub");
    match mutation {
        "link-directory" => {
            remove_fixture_entry(&link_path);
            fs::create_dir_all(&link_path).expect("wrong-kind link directory");
        }
        "link-plain-file" => {
            checkout.set_core_symlinks("true");
            remove_fixture_entry(&link_path);
            fs::write(&link_path, b"plain file at link path").expect("wrong-kind plain link file");
        }
        "gitlink-file" => {
            remove_fixture_tree(&gitlink_path);
            fs::write(&gitlink_path, b"file at gitlink path").expect("wrong-kind gitlink file");
        }
        "gitlink-removed" => {
            remove_fixture_tree(&gitlink_path);
        }
        #[cfg(target_os = "linux")]
        "gitlink-symlink-directory" => {
            remove_fixture_tree(&gitlink_path);
            let outside = checkout.fixture.join("outside-dir");
            fs::create_dir_all(&outside).expect("outside directory");
            std::os::unix::fs::symlink(&outside, &gitlink_path)
                .expect("symlink directory at gitlink path");
        }
        other => panic!("unknown wrong-kind mutation {other}"),
    }
    let before = checkout.evidence_snapshot();
    let refused = checkout.cli_json(
        &["change-evidence", "attest-baseline", "parent", "--json"],
        1,
    );
    assert_eq!(refused["status"], "unavailable", "{label}: {refused}");
    assert_eq!(
        refused["reasonCodes"],
        json!(["index-discovery-unavailable"]),
        "{label}: {refused}"
    );
    assert!(checkout.attestations().is_empty(), "{label}");
    assert_eq!(checkout.evidence_snapshot(), before, "{label}");
}

#[test]
#[allow(non_snake_case)]
fn ambiguous_special_observations_and_mutation_are_refused__slow() {
    attest_wrong_kind_refused("link directory", "link-directory");
    attest_wrong_kind_refused("link plain file", "link-plain-file");
    attest_wrong_kind_refused("gitlink file", "gitlink-file");
    attest_wrong_kind_refused("gitlink removed", "gitlink-removed");
    #[cfg(target_os = "linux")]
    attest_wrong_kind_refused("gitlink symlink directory", "gitlink-symlink-directory");

    let checkout = Checkout::new();
    #[cfg(windows)]
    checkout.set_core_symlinks("false");
    checkout.write_base_sources();
    let link_oid = checkout.stage_link("links/current", "targets/test8-link");
    let sub_oid = checkout.foreign_gitlink_oid("test8-sub");
    checkout.stage_gitlink("modules/sub", &sub_oid);
    checkout.stage_base_sources_and_gitignore();
    let base = checkout.commit_staged("baseline");
    checkout.assert_tree_entry(&base, "links/current", "120000", &link_oid);
    checkout.cli(&["init"], 0);
    checkout.cli(&["index", "--full"], 0);
    checkout.cli_json(&["baseline", "create", "parent", "--json"], 0);
    let attested = checkout.attest(&base);
    let scope = attested["repoScope"].as_str().expect("scope").to_owned();
    let digest = attested["baselineDigest"]
        .as_str()
        .expect("digest")
        .to_owned();
    assert_eq!(checkout.attestations()[0].version, 2);

    checkout.write_changed_sources();
    checkout.stage_changed_sources();
    let head = checkout.commit_staged("head");
    let preparation = checkout.cli_json(&["change-evidence", "prepare", "parent", "--json"], 1);
    assert_eq!(preparation["status"], "unavailable");
    assert_eq!(preparation["reasonCodes"], json!(["unsupported-tree-path"]));
    let prepared = checkout.prepared_rows();
    assert_eq!(prepared.len(), 1);
    let payload: Value = serde_json::from_str(&prepared[0].payload_json).expect("payload");
    assert!(payload.get("indexMarker").is_none());
    assert_eq!(payload["git"]["status"], "ready");
    assert_eq!(
        payload["comparison"],
        json!({"status": "unavailable", "reasonCode": "unsupported-tree-path"})
    );

    let daemon = Daemon::start(&checkout, false);
    let selected = run_prepare_selected(&daemon, &query(&scope, &head, &base), "parent", &digest);
    let packet = daemon.get(&selected, true, None).evidence(200);
    assert_packet_shape(&packet);
    assert_eq!(packet["comparison"]["status"], "unavailable");
    assert_eq!(packet["comparison"]["reasonCode"], "unsupported-tree-path");
    assert_eq!(packet["git"]["status"], "ready");

    let link_path = checkout.root.join("links/current");
    remove_fixture_entry(&link_path);
    fs::create_dir_all(&link_path).expect("mutated link directory");
    let packet = daemon.get(&selected, true, None).evidence(200);
    assert_packet_shape(&packet);
    assert_eq!(packet["comparison"]["status"], "unavailable");
    assert_eq!(packet["comparison"]["reasonCode"], "live-proof-unavailable");
    assert_ne!(packet["comparison"]["status"], "comparable");
    remove_fixture_tree(&link_path);
    checkout.place_link("links/current", "targets/test8-link");

    let cache = format!("100644,{link_oid},links/current");
    checkout.git(&["update-index", "--add", "--cacheinfo", &cache]);
    let packet = daemon.get(&selected, true, None).evidence(200);
    assert_packet_shape(&packet);
    assert_eq!(packet["comparison"]["status"], "unavailable");
    assert!(
        matches!(
            packet["comparison"]["reasonCode"].as_str(),
            Some("live-proof-unavailable" | "dirty-worktree")
        ),
        "{packet}"
    );
    checkout.reset_index_to(&head);
    remove_fixture_entry(&link_path);
    checkout.place_link("links/current", "targets/test8-link");

    let other_oid = checkout.hash_blob(b"targets/test8-other");
    let cache = format!("120000,{other_oid},links/current");
    checkout.git(&["update-index", "--add", "--cacheinfo", &cache]);
    let packet = daemon.get(&selected, true, None).evidence(200);
    assert_packet_shape(&packet);
    assert_eq!(packet["comparison"]["status"], "unavailable");
    assert!(
        matches!(
            packet["comparison"]["reasonCode"].as_str(),
            Some("live-proof-unavailable" | "dirty-worktree")
        ),
        "{packet}"
    );
    checkout.reset_index_to(&head);
    remove_fixture_entry(&link_path);
    checkout.place_link("links/current", "targets/test8-link");

    checkout.git(&["update-index", "--force-remove", "links/current"]);
    let cache = format!("120000,{link_oid},links/renamed");
    checkout.git(&["update-index", "--add", "--cacheinfo", &cache]);
    let packet = daemon.get(&selected, true, None).evidence(200);
    assert_packet_shape(&packet);
    assert_eq!(packet["comparison"]["status"], "unavailable");
    assert!(
        matches!(
            packet["comparison"]["reasonCode"].as_str(),
            Some("live-proof-unavailable" | "dirty-worktree")
        ),
        "{packet}"
    );
    drop(daemon);
    checkout.reset_index_to(&head);
    remove_fixture_entry(&link_path);
    checkout.place_link("links/current", "targets/test8-link");

    checkout.git(&["update-index", "--force-remove", "links/current"]);
    checkout.git(&["update-index", "--add", "--cacheinfo", &cache]);
    let preparation = checkout.cli_json(&["change-evidence", "prepare", "parent", "--json"], 1);
    assert_eq!(preparation["status"], "unavailable");
    assert_eq!(preparation["reasonCodes"], json!(["unsupported-tree-path"]));
    let prepared = checkout.prepared_rows();
    assert_eq!(prepared.len(), 1);
    let payload: Value = serde_json::from_str(&prepared[0].payload_json).expect("payload");
    assert_eq!(
        payload["comparison"],
        json!({"status": "unavailable", "reasonCode": "unsupported-tree-path"})
    );
    assert!(payload.get("indexMarker").is_none());
    assert_eq!(prepared[0].generation, 2);
}

#[test]
#[allow(non_snake_case)]
fn indexed_submodule_witness_and_indexed_surrogate_are_refused__slow() {
    let checkout = Checkout::new();
    checkout.write_base_sources();
    let sub_oid = checkout.create_nested_repo("sub", "lib.rs", "pub fn sub_witness() {}\n");
    checkout.stage_gitlink("sub", &sub_oid);
    checkout.stage_base_sources_and_gitignore();
    let base = checkout.commit_staged("baseline");
    checkout.assert_tree_entry(&base, "sub", "160000", &sub_oid);
    let init_output = checkout.cli(&["init"], 0);
    let index_output = checkout.cli(&["index", "--full"], 0);
    let indexed: i64 = checkout
        .read_db()
        .query_row(
            "SELECT COUNT(*) FROM project_files WHERE file_path='sub/lib.rs'",
            [],
            |row| row.get(0),
        )
        .expect("count submodule witness");
    assert_eq!(indexed, 1, "submodule source witness was not indexed");
    let created = checkout.cli_json(&["baseline", "create", "parent", "--json"], 0);
    let before = checkout.evidence_snapshot();
    let refused = checkout.cli_json(
        &["change-evidence", "attest-baseline", "parent", "--json"],
        1,
    );
    assert_eq!(refused["status"], "unavailable", "{refused}");
    assert_eq!(refused["reasonCodes"], json!(["index-input-unavailable"]));
    assert!(checkout.attestations().is_empty());
    assert_eq!(checkout.evidence_snapshot(), before);
    let cli_text = format!("{init_output}\n{index_output}\n{created}\n{refused}");
    assert!(!cli_text.contains("sub_witness"));

    #[cfg(windows)]
    {
        let canary = "CANARY-0709-TEST9-SURROGATE";
        let checkout = Checkout::new();
        checkout.set_core_symlinks("false");
        let target = format!("pub fn surrogate_canary() {{ /* {canary} */ }}");
        checkout.write_base_sources();
        let link_oid = checkout.stage_link("links/surrogate.rs", &target);
        checkout.stage_base_sources_and_gitignore();
        let base = checkout.commit_staged("baseline");
        checkout.assert_tree_entry(&base, "links/surrogate.rs", "120000", &link_oid);
        let init_output = checkout.cli(&["init"], 0);
        let index_output = checkout.cli(&["index", "--full"], 0);
        let indexed: i64 = checkout
            .read_db()
            .query_row(
                "SELECT COUNT(*) FROM project_files WHERE file_path='links/surrogate.rs'",
                [],
                |row| row.get(0),
            )
            .expect("count surrogate witness");
        assert_eq!(indexed, 1, "surrogate source witness was not indexed");
        let created = checkout.cli_json(&["baseline", "create", "parent", "--json"], 0);
        let refused = checkout.cli_json(
            &["change-evidence", "attest-baseline", "parent", "--json"],
            1,
        );
        assert_eq!(refused["status"], "unavailable", "{refused}");
        assert_eq!(refused["reasonCodes"], json!(["index-input-unavailable"]));
        assert!(checkout.attestations().is_empty());
        let cli_text = format!("{init_output}\n{index_output}\n{created}\n{refused}");
        assert_no_canary(&[canary], &cli_text, "CLI output");
        assert_no_canary(&[canary], &checkout.db_text(), "database text");
    }
}

#[test]
#[allow(non_snake_case)]
fn ordinary_fixture_keeps_v1_attestation_and_payload_version__slow() {
    let checkout = Checkout::new();
    checkout.write_base_sources();
    checkout.cli(&["init"], 0);
    let base = checkout.commit("baseline");
    checkout.cli(&["index", "--full"], 0);
    checkout.cli_json(&["baseline", "create", "parent", "--json"], 0);
    let attested = checkout.attest(&base);
    let scope = attested["repoScope"].as_str().expect("scope").to_owned();
    let digest = attested["baselineDigest"]
        .as_str()
        .expect("digest")
        .to_owned();
    let rows = checkout.attestations();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.version, 1);
    assert_eq!(row.base, base);
    assert_eq!(row.repo_scope, scope);
    assert_eq!(row.baseline_digest, digest);
    let (identity_json, baseline_digest) = checkout.analysis_identity("parent");
    assert_eq!(row.input_identity_json, identity_json);
    assert_eq!(row.baseline_digest, baseline_digest);
    let expected_digest = format!("blake3:{}", blake3::hash(identity_json.as_bytes()).to_hex());
    assert_eq!(row.digest, expected_digest);
    assert!(!row.input_identity_json.contains("envelopeVersion"));
    assert!(!row.input_identity_json.contains("entryCommitment"));

    checkout.write_changed_sources();
    let head = checkout.commit("changed graph");
    checkout.cli(&["index", "--full"], 0);
    let preparation = checkout.cli_json(&["change-evidence", "prepare", "parent", "--json"], 0);
    assert_eq!(preparation["status"], "prepared", "{preparation}");
    assert_eq!(preparation["head"], head);
    assert_eq!(preparation["base"], base);
    let prepared = checkout.prepared_rows();
    assert_eq!(prepared.len(), 1);
    let record = &prepared[0];
    assert_eq!(record.payload_version, 1);
    assert_eq!(record.generation, 1);
    let payload: Value = serde_json::from_str(&record.payload_json).expect("payload");
    assert_eq!(payload["comparison"]["status"], "comparable");
    assert!(payload.get("indexMarker").is_some());
    assert_eq!(payload["git"]["status"], "ready");
    assert_eq!(payload["git"]["total"], 1);
    assert_eq!(payload["git"]["omitted"], 0);
    for marker in ["envelopeVersion", "entryCommitment", "attestationVersion"] {
        assert!(!record.payload_json.contains(marker));
    }

    let daemon = Daemon::start(&checkout, false);
    let selected = run_prepare_selected(&daemon, &query(&scope, &head, &base), "parent", &digest);
    let packet = daemon.get(&selected, true, None).evidence(200);
    drop(daemon);
    assert_packet_shape(&packet);
    assert_eq!(packet["comparison"]["status"], "comparable");
    assert_eq!(packet["git"]["status"], "ready");
    let packet_rows = packet["git"]["files"].as_array().expect("rows");
    assert_eq!(packet_rows.len(), 1);
    assert_eq!(packet_rows[0]["path"], "src/calls.rs");
    assert_eq!(packet_rows[0]["additions"], 1);
    assert_eq!(packet_rows[0]["deletions"], 1);
    assert_eq!(packet_rows[0]["isBinary"], false);
    assert_eq!(checkout.attestations(), rows);
    for marker in ["envelopeVersion", "entryCommitment", "attestationVersion"] {
        assert!(!packet.to_string().contains(marker));
    }
}

fn missing_link_fixture(parent_only: bool) {
    let checkout = Checkout::new();
    #[cfg(windows)]
    checkout.set_core_symlinks("false");
    let lib = checkout.hash_blob(b"mod target;\nmod calls;\n");
    let target = checkout.hash_blob(b"pub fn evidence_target() {}\n");
    let old_calls =
        checkout.hash_blob(b"pub fn evidence_first() { crate::target::evidence_target(); }\n");
    let new_calls = checkout.hash_blob(
        b"pub fn evidence_first() { crate::target::evidence_target(); crate::target::evidence_target(); }\n",
    );
    let gitignore = checkout.hash_blob(b".ledgerful/\n.ignore\n");
    let canary = if parent_only {
        "CANARY-0709-TEST11-PARENT-MISSING"
    } else {
        "CANARY-0709-TEST11-HEAD-MISSING"
    };
    let missing_target = format!("targets/{canary}");
    let missing_oid = checkout.hash_missing_blob(missing_target.as_bytes());
    let stable_target = "targets/test11-stable";
    let stable_oid = checkout.hash_blob(stable_target.as_bytes());

    let base_entries = if parent_only {
        vec![
            RawEntry::new("100644", b".gitignore", &gitignore),
            RawEntry::new("100644", b"src/lib.rs", &lib),
            RawEntry::new("100644", b"src/target.rs", &target),
            RawEntry::new("100644", b"src/calls.rs", &old_calls),
            RawEntry::new("120000", b"links/missing", &missing_oid),
        ]
    } else {
        vec![
            RawEntry::new("100644", b".gitignore", &gitignore),
            RawEntry::new("100644", b"src/lib.rs", &lib),
            RawEntry::new("100644", b"src/target.rs", &target),
            RawEntry::new("100644", b"src/calls.rs", &old_calls),
            RawEntry::new("120000", b"links/stable", &stable_oid),
        ]
    };
    let base_tree = checkout.write_raw_path_tree(&base_entries);
    let base = checkout.write_raw_commit(&base_tree, None, "missing link base");
    checkout.point_main(&base);
    checkout.git(&["read-tree", "--reset", &base]);
    checkout.write_base_sources();
    checkout.write(".gitignore", ".ledgerful/\n.ignore\n");
    if parent_only {
        let staged = checkout.stage_missing_link("links/missing", &missing_target);
        assert_eq!(staged, missing_oid);
    } else {
        checkout.place_link("links/stable", stable_target);
    }
    let mut cli_outputs = Vec::new();
    cli_outputs.push(checkout.cli(&["init"], 0));
    cli_outputs.push(checkout.cli(&["index", "--full"], 0));
    cli_outputs.push(
        checkout
            .cli_json(&["baseline", "create", "parent", "--json"], 0)
            .to_string(),
    );
    let attested = checkout.attest(&base);
    cli_outputs.push(attested.to_string());
    let scope = attested["repoScope"].as_str().expect("scope").to_owned();
    let digest = attested["baselineDigest"]
        .as_str()
        .expect("digest")
        .to_owned();
    let rows = checkout.attestations();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].version, 2);
    let envelope: Value = serde_json::from_str(&rows[0].input_identity_json).expect("envelope");
    assert_eq!(envelope["entryCount"], 1);
    assert!(!rows[0].input_identity_json.contains(missing_oid.as_str()));
    checkout.assert_object_absent(&missing_oid);

    let head_entries = if parent_only {
        vec![
            RawEntry::new("100644", b".gitignore", &gitignore),
            RawEntry::new("100644", b"src/lib.rs", &lib),
            RawEntry::new("100644", b"src/target.rs", &target),
            RawEntry::new("100644", b"src/calls.rs", &new_calls),
        ]
    } else {
        vec![
            RawEntry::new("100644", b".gitignore", &gitignore),
            RawEntry::new("100644", b"src/lib.rs", &lib),
            RawEntry::new("100644", b"src/target.rs", &target),
            RawEntry::new("100644", b"src/calls.rs", &new_calls),
            RawEntry::new("120000", b"links/stable", &stable_oid),
            RawEntry::new("120000", b"links/missing", &missing_oid),
        ]
    };
    let head_tree = checkout.write_raw_path_tree(&head_entries);
    let head = checkout.write_raw_commit(&head_tree, Some(base.as_str()), "missing link head");
    checkout.point_main(&head);
    checkout.git(&["read-tree", "--reset", &head]);
    checkout.write_changed_sources();
    if parent_only {
        remove_fixture_entry(&checkout.root.join("links/missing"));
        let _ = fs::remove_dir(checkout.root.join("links"));
    } else {
        let staged = checkout.stage_missing_link("links/missing", &missing_target);
        assert_eq!(staged, missing_oid);
    }
    cli_outputs.push(checkout.cli(&["index", "--full"], 0));
    checkout.assert_object_absent(&missing_oid);

    let preparation = checkout.cli_json(&["change-evidence", "prepare", "parent", "--json"], 1);
    cli_outputs.push(preparation.to_string());
    assert_eq!(preparation["status"], "unavailable");
    assert_eq!(preparation["reasonCodes"], json!(["unsupported-tree-path"]));
    assert_eq!(preparation["head"], head);
    assert_eq!(preparation["base"], base);
    let prepared = checkout.prepared_rows();
    assert_eq!(prepared.len(), 1);
    let record = &prepared[0];
    assert_eq!(record.payload_version, 1);
    let payload: Value = serde_json::from_str(&record.payload_json).expect("payload");
    assert_eq!(
        payload["comparison"],
        json!({"status": "unavailable", "reasonCode": "unsupported-tree-path"})
    );
    assert!(payload.get("indexMarker").is_none());
    assert_eq!(payload["git"]["status"], "partial");
    assert_eq!(payload["git"]["reasonCode"], "unsupported-tree-path");
    let stored_rows = payload["git"]["files"].as_array().expect("stored rows");
    assert_eq!(stored_rows.len(), 1);
    assert_eq!(stored_rows[0]["path"], "src/calls.rs");
    assert_eq!(payload["git"]["total"], 2);
    assert_eq!(payload["git"]["omitted"], 1);
    assert_eq!(
        payload["git"]["total"].as_u64().unwrap() as usize,
        stored_rows.len() + payload["git"]["omitted"].as_u64().unwrap() as usize
    );
    for forbidden in [
        "links/missing",
        missing_oid.as_str(),
        missing_target.as_str(),
        canary,
    ] {
        assert!(
            !record.payload_json.contains(forbidden),
            "{forbidden} in payload"
        );
    }

    let daemon = Daemon::start(&checkout, false);
    let selected = run_prepare_selected(&daemon, &query(&scope, &head, &base), "parent", &digest);
    let packet = daemon.get(&selected, true, None).evidence(200);
    drop(daemon);
    assert_packet_shape(&packet);
    assert_eq!(packet["comparison"]["status"], "unavailable");
    assert_eq!(packet["comparison"]["reasonCode"], "unsupported-tree-path");
    assert_eq!(packet["git"]["status"], "partial");
    assert_eq!(packet["git"]["reasonCode"], "unsupported-tree-path");
    assert_eq!(packet["git"]["total"], 2);
    assert_eq!(packet["git"]["omitted"], 1);
    let packet_rows = packet["git"]["files"].as_array().expect("packet rows");
    assert_eq!(packet_rows.len(), 1);
    assert_eq!(packet_rows[0]["path"], "src/calls.rs");
    checkout.assert_object_absent(&missing_oid);
    let packet_text = packet.to_string();
    let db_text = checkout.db_text();
    let cli_text = cli_outputs.join("\n");
    for forbidden in [
        "links/missing",
        missing_oid.as_str(),
        missing_target.as_str(),
        canary,
    ] {
        assert!(!packet_text.contains(forbidden), "{forbidden} in packet");
        assert!(!db_text.contains(forbidden), "{forbidden} in database");
    }
    for forbidden in [missing_oid.as_str(), missing_target.as_str(), canary] {
        assert!(!cli_text.contains(forbidden), "{forbidden} in CLI output");
    }
}

#[test]
#[allow(non_snake_case)]
fn missing_link_blob_parent_only_and_child_only_attest_prepare_serve_without_object_read__slow() {
    missing_link_fixture(true);
    missing_link_fixture(false);
}

fn bad_special_entries(category: &str, oid: &str) -> Vec<RawEntry> {
    match category {
        "overlong-component" => {
            vec![RawEntry::new("120000", &vec![b'a'; 256], oid)]
        }
        "overlong-total" => {
            let directory = vec![b'd'; 255];
            let leaf = vec![b'l'; 255];
            let mut path = Vec::new();
            for _ in 0..16 {
                path.extend_from_slice(&directory);
                path.push(b'/');
            }
            path.extend_from_slice(&leaf);
            vec![RawEntry::new("120000", &path, oid)]
        }
        "unsafe" => vec![
            RawEntry::new("120000", b".ledgerful", oid),
            RawEntry::new("120000", b"bad\\name", oid),
            RawEntry::new("120000", &[0xff, b'x'], oid),
        ],
        other => panic!("unknown bad special category {other}"),
    }
}

fn assert_bad_names_absent(category: &str, text: &str, what: &str) {
    let long_a = "a".repeat(256);
    let long_d = "d".repeat(255);
    match category {
        "overlong-component" => {
            assert!(!text.contains(long_a.as_str()), "{what} contains bad name")
        }
        "overlong-total" => assert!(!text.contains(long_d.as_str()), "{what} contains bad name"),
        "unsafe" => {
            assert!(!text.contains("bad\\name"), "{what} contains bad name");
        }
        other => panic!("unknown bad special category {other}"),
    }
}

fn bad_special_paths_parent_only(category: &str) {
    let checkout = Checkout::new();
    let lib = checkout.hash_blob(b"mod target;\nmod calls;\n");
    let target = checkout.hash_blob(b"pub fn evidence_target() {}\n");
    let old_calls =
        checkout.hash_blob(b"pub fn evidence_first() { crate::target::evidence_target(); }\n");
    let new_calls = checkout.hash_blob(
        b"pub fn evidence_first() { crate::target::evidence_target(); crate::target::evidence_target(); }\n",
    );
    let gitignore = checkout.hash_blob(b".ledgerful/\n.ignore\n");
    let bad_oid = checkout.hash_missing_blob(b"targets/CANARY-0709-TEST12-BAD-LINK");
    let bad_entries = bad_special_entries(category, &bad_oid);
    let mut cli_outputs = Vec::new();

    checkout.write_base_sources();
    checkout.stage_base_sources_and_gitignore();
    checkout.commit_staged("seed base");
    cli_outputs.push(checkout.cli(&["init"], 0));
    cli_outputs.push(checkout.cli(&["index", "--full"], 0));
    cli_outputs.push(
        checkout
            .cli_json(&["baseline", "create", "seed", "--json"], 0)
            .to_string(),
    );
    let seed_head = checkout.git(&["rev-parse", "HEAD"]).trim().to_owned();
    let seed_attested = checkout.attest_named("seed", &seed_head);
    cli_outputs.push(seed_attested.to_string());

    let mut base_entries = vec![
        RawEntry::new("100644", b".gitignore", &gitignore),
        RawEntry::new("100644", b"src/lib.rs", &lib),
        RawEntry::new("100644", b"src/target.rs", &target),
        RawEntry::new("100644", b"src/calls.rs", &old_calls),
    ];
    base_entries.extend(bad_entries);
    let base_tree = checkout.write_raw_path_tree(&base_entries);
    let base = checkout.write_raw_commit(&base_tree, None, "bad parent base");
    let head_tree = checkout.write_raw_path_tree(&[
        RawEntry::new("100644", b".gitignore", &gitignore),
        RawEntry::new("100644", b"src/lib.rs", &lib),
        RawEntry::new("100644", b"src/target.rs", &target),
        RawEntry::new("100644", b"src/calls.rs", &new_calls),
    ]);
    let head = checkout.commit_tree(&head_tree, Some(base.as_str()), "child of bad parent");
    checkout.point_main(&base);
    checkout.write_base_sources();
    cli_outputs.push(checkout.cli(&["index", "--full"], 0));
    cli_outputs.push(
        checkout
            .cli_json(&["baseline", "create", "bad", "--json"], 0)
            .to_string(),
    );
    let (scope, _guard) = checkout.scope_row();
    let (identity_json, digest) = checkout.analysis_identity("bad");
    checkout.seed_v1_attestation(
        &scope,
        &base,
        "bad",
        &digest,
        &identity_json,
        "2020-01-01T00:00:00Z",
    );
    let seeded_rows = checkout.attestations();
    let seeded_row = seeded_rows
        .iter()
        .find(|row| row.baseline_name == "bad")
        .expect("seeded bad row");
    assert_eq!(seeded_row.version, 1);
    let before = checkout.evidence_snapshot();
    let refused = checkout.cli_json(&["change-evidence", "attest-baseline", "bad", "--json"], 1);
    cli_outputs.push(refused.to_string());
    assert_eq!(refused["status"], "unavailable", "{category}: {refused}");
    assert_eq!(
        refused["reasonCodes"],
        json!(["index-input-unavailable"]),
        "{category}: {refused}"
    );
    assert_eq!(checkout.evidence_snapshot(), before);
    assert_eq!(checkout.attestations(), seeded_rows);

    checkout.point_main(&head);
    checkout.git(&["read-tree", "--reset", &head]);
    checkout.write_changed_sources();
    let prepare_before = checkout.evidence_snapshot();
    let preparation = checkout.cli_json(&["change-evidence", "prepare", "parent", "--json"], 1);
    cli_outputs.push(preparation.to_string());
    assert_eq!(
        preparation["status"], "unavailable",
        "{category}: {preparation}"
    );
    assert_eq!(
        preparation["reasonCodes"],
        json!(["pair-unavailable"]),
        "{category}: {preparation}"
    );
    assert_eq!(checkout.evidence_snapshot(), prepare_before);
    assert!(checkout.prepared_rows().is_empty());

    let daemon = Daemon::start(&checkout, false);
    let packet = daemon
        .get(&query(&scope, &head, &base), true, None)
        .evidence(200);
    drop(daemon);
    assert_packet_shape(&packet);
    assert_eq!(packet["git"]["status"], "unavailable");
    assert_eq!(packet["git"]["reasonCode"], "git-files-unavailable");
    assert_eq!(packet["baselineCandidates"]["status"], "unavailable");
    assert_eq!(
        packet["baselineCandidates"]["reasonCode"],
        "candidates-unavailable"
    );
    assert_eq!(packet["comparison"]["status"], "unavailable");
    assert_eq!(packet["comparison"]["reasonCode"], "live-proof-unavailable");
    assert_eq!(checkout.evidence_snapshot(), prepare_before);
    let packet_text = packet.to_string();
    for text in [&packet_text, &checkout.db_text()] {
        assert_bad_names_absent(category, text, "output");
    }
    let cli_text = cli_outputs.join("\n");
    assert_bad_names_absent(category, &cli_text, "CLI output");
    checkout.assert_object_absent(&bad_oid);
}

fn bad_special_paths_head_only(category: &str) {
    let checkout = Checkout::new();
    let lib = checkout.hash_blob(b"mod target;\nmod calls;\n");
    let target = checkout.hash_blob(b"pub fn evidence_target() {}\n");
    let new_calls = checkout.hash_blob(
        b"pub fn evidence_first() { crate::target::evidence_target(); crate::target::evidence_target(); }\n",
    );
    let gitignore = checkout.hash_blob(b".ledgerful/\n.ignore\n");
    let bad_oid = checkout.hash_missing_blob(b"targets/CANARY-0709-TEST12-BAD-LINK");
    let bad_entries = bad_special_entries(category, &bad_oid);
    let mut cli_outputs = Vec::new();

    checkout.write_base_sources();
    checkout.stage_base_sources_and_gitignore();
    let base = checkout.commit_staged("ordinary base");
    cli_outputs.push(checkout.cli(&["init"], 0));
    cli_outputs.push(checkout.cli(&["index", "--full"], 0));
    cli_outputs.push(
        checkout
            .cli_json(&["baseline", "create", "parent", "--json"], 0)
            .to_string(),
    );
    let attested = checkout.attest(&base);
    cli_outputs.push(attested.to_string());
    let scope = attested["repoScope"].as_str().expect("scope").to_owned();
    let digest = attested["baselineDigest"]
        .as_str()
        .expect("digest")
        .to_owned();
    let seeded_rows = checkout.attestations();
    assert_eq!(seeded_rows.len(), 1);
    assert_eq!(seeded_rows[0].version, 1);

    let mut head_entries = vec![
        RawEntry::new("100644", b".gitignore", &gitignore),
        RawEntry::new("100644", b"src/lib.rs", &lib),
        RawEntry::new("100644", b"src/target.rs", &target),
        RawEntry::new("100644", b"src/calls.rs", &new_calls),
    ];
    head_entries.extend(bad_entries);
    let head_tree = checkout.write_raw_path_tree(&head_entries);
    let head = checkout.commit_tree(&head_tree, Some(base.as_str()), "bad head");
    checkout.point_main(&head);
    checkout.write_changed_sources();
    cli_outputs.push(checkout.cli(&["index", "--full"], 0));
    cli_outputs.push(
        checkout
            .cli_json(&["baseline", "create", "bad", "--json"], 0)
            .to_string(),
    );
    let before = checkout.evidence_snapshot();
    let refused = checkout.cli_json(&["change-evidence", "attest-baseline", "bad", "--json"], 1);
    cli_outputs.push(refused.to_string());
    assert_eq!(refused["status"], "unavailable", "{category}: {refused}");
    assert_eq!(
        refused["reasonCodes"],
        json!(["index-input-unavailable"]),
        "{category}: {refused}"
    );
    assert_eq!(checkout.evidence_snapshot(), before);
    assert_eq!(checkout.attestations(), seeded_rows);

    let preparation = checkout.cli_json(&["change-evidence", "prepare", "parent", "--json"], 1);
    cli_outputs.push(preparation.to_string());
    assert_eq!(
        preparation["status"], "unavailable",
        "{category}: {preparation}"
    );
    // The first check reads only the root of the head tree. A path that gets too
    // long further down is refused by the full checkout proof instead.
    let expected = if category == "overlong-total" {
        "index-input-unavailable"
    } else {
        "pair-unavailable"
    };
    assert_eq!(
        preparation["reasonCodes"],
        json!([expected]),
        "{category}: {preparation}"
    );
    assert_eq!(checkout.evidence_snapshot(), before);
    assert!(checkout.prepared_rows().is_empty());

    let daemon = Daemon::start(&checkout, false);
    let selected = run_prepare_selected(&daemon, &query(&scope, &head, &base), "parent", &digest);
    let packet = daemon.get(&selected, true, None).evidence(200);
    drop(daemon);
    assert_packet_shape(&packet);
    assert_eq!(packet["comparison"]["status"], "unavailable");
    assert_ne!(packet["comparison"]["status"], "comparable");
    assert_eq!(packet["git"]["status"], "unavailable");
    assert_eq!(checkout.evidence_snapshot(), before);
    let packet_text = packet.to_string();
    for text in [&packet_text, &checkout.db_text()] {
        assert_bad_names_absent(category, text, "output");
    }
    let cli_text = cli_outputs.join("\n");
    assert_bad_names_absent(category, &cli_text, "CLI output");
    checkout.assert_object_absent(&bad_oid);
}

#[test]
#[allow(non_snake_case)]
fn overlong_and_unsafe_special_paths_parent_only_and_child_only_store_no_record__slow() {
    for category in ["overlong-component", "overlong-total", "unsafe"] {
        bad_special_paths_parent_only(category);
        bad_special_paths_head_only(category);
    }
}

#[test]
#[allow(non_snake_case)]
fn unattestable_parent_context_refuses_before_store_lookup__slow() {
    let checkout = Checkout::new();
    checkout.write_base_sources();
    checkout.cli(&["init"], 0);
    let seed_base = checkout.commit("seed baseline");
    checkout.cli(&["index", "--full"], 0);
    checkout.cli_json(&["baseline", "create", "seed", "--json"], 0);
    let seed_attested = checkout.attest_named("seed", &seed_base);
    let scope = seed_attested["repoScope"]
        .as_str()
        .expect("scope")
        .to_owned();
    let seed_digest = seed_attested["baselineDigest"]
        .as_str()
        .expect("digest")
        .to_owned();
    checkout.write_changed_sources();
    let seed_head = checkout.commit("seed head");
    checkout.cli(&["index", "--full"], 0);
    let seed_prepare = checkout.cli_json(&["change-evidence", "prepare", "seed", "--json"], 0);
    assert_eq!(seed_prepare["status"], "prepared", "{seed_prepare}");
    let seed_attestations = checkout.attestations();
    let seed_prepared = checkout.prepared_rows();
    assert_eq!(seed_attestations.len(), 1);
    assert_eq!(seed_attestations[0].version, 1);
    assert_eq!(seed_prepared.len(), 1);
    assert_eq!(seed_prepared[0].payload_version, 1);
    let head_tree = checkout
        .git(&["rev-parse", &format!("{seed_head}^{{tree}}")])
        .trim()
        .to_owned();

    let missing_link_oid = checkout.hash_missing_blob(b"targets/CANARY-0709-TEST13-BAD-LINK");
    let present_blob = checkout.hash_blob(b"unsupported mode content\n");
    let missing_tree = "5555555555555555555555555555555555555555".to_owned();
    assert!(!checkout.object_exists(&missing_tree));
    let malformed_tree =
        checkout.write_raw_path_tree(&[RawEntry::new("120000", b"bad\\link", &missing_link_oid)]);
    let overlong_tree = checkout.write_raw_path_tree(&[RawEntry::new(
        "120000",
        &vec![b'a'; 256],
        &missing_link_oid,
    )]);
    let unsupported_tree =
        checkout.write_raw_path_tree(&[RawEntry::new("100664", b"badmode.txt", &present_blob)]);
    let bad_bases = [
        ("malformed", malformed_tree),
        ("overlong", overlong_tree),
        ("unsupported-mode", unsupported_tree),
        ("missing-tree", missing_tree),
    ];

    let mut pairs = Vec::new();
    for (kind, bad_tree) in bad_bases {
        let bad_base = checkout.write_raw_commit(&bad_tree, None, &format!("bad base {kind}"));
        let head = checkout.write_raw_commit(
            &head_tree,
            Some(bad_base.as_str()),
            &format!("child {kind}"),
        );
        checkout.point_main(&head);
        checkout.git(&["read-tree", "--reset", &head]);
        checkout.write_changed_sources();
        let (attempt_id, report) = capture_attempt(&checkout);
        assert_eq!(report["changeEvidenceCapture"]["status"], "recorded");
        let before = checkout.evidence_snapshot();
        let preparation = checkout.cli_json(&["change-evidence", "prepare", "parent", "--json"], 1);
        assert_eq!(
            preparation["status"], "unavailable",
            "{kind}: {preparation}"
        );
        let reasons = preparation["reasonCodes"].as_array().expect("reason codes");
        assert!(
            reasons
                .iter()
                .any(|reason| reason == "pair-unavailable" || reason == "capture-budget"),
            "{kind}: {preparation}"
        );
        assert_eq!(
            checkout.evidence_snapshot(),
            before,
            "{kind} prepare wrote rows"
        );
        assert_eq!(checkout.attestations(), seed_attestations, "{kind}");
        assert_eq!(checkout.prepared_rows(), seed_prepared, "{kind}");
        pairs.push((kind, head, bad_base, attempt_id));
    }
    let before_daemon = checkout.evidence_snapshot();

    let daemon = Daemon::start(&checkout, false);
    for (kind, head, base, attempt_id) in &pairs {
        let bare = daemon.get(&query(&scope, head, base), true, None);
        let packet = bare.evidence(200);
        assert_restricted_history(&packet, attempt_id, None);
        let selected_query =
            run_prepare_selected(&daemon, &query(&scope, head, base), "seed", &seed_digest);
        let selected_packet = daemon.get(&selected_query, true, None).evidence(200);
        assert_restricted_history(
            &selected_packet,
            attempt_id,
            Some(("seed", seed_digest.as_str())),
        );
        assert_ne!(
            selected_packet["comparison"]["status"], "comparable",
            "{kind}"
        );
        let text = format!("{packet}{selected_packet}");
        let overlong = "a".repeat(256);
        assert!(
            !text.contains("bad\\link"),
            "{kind}: packet leaked bad link"
        );
        assert!(
            !text.contains(overlong.as_str()),
            "{kind}: packet leaked overlong name"
        );
        assert!(
            !text.contains("badmode.txt"),
            "{kind}: packet leaked bad mode name"
        );
    }
    drop(daemon);
    assert_eq!(checkout.evidence_snapshot(), before_daemon);
    assert_eq!(checkout.attestations(), seed_attestations);
    assert_eq!(checkout.prepared_rows(), seed_prepared);
    let db_text = checkout.db_text();
    let overlong = "a".repeat(256);
    assert!(!db_text.contains("bad\\link"));
    assert!(!db_text.contains(overlong.as_str()));
    assert!(!db_text.contains("badmode.txt"));
    checkout.assert_object_absent(&missing_link_oid);
}

#[test]
#[allow(non_snake_case)]
fn restricted_reads_keep_history_through_the_daemon__slow() {
    let ordinary = Checkout::new();
    ordinary.write_base_sources();
    ordinary.cli(&["init"], 0);
    let ordinary_base = ordinary.commit("ordinary baseline");
    ordinary.cli(&["index", "--full"], 0);
    ordinary.cli_json(&["baseline", "create", "parent", "--json"], 0);
    let ordinary_attested = ordinary.attest(&ordinary_base);
    let ordinary_scope = ordinary_attested["repoScope"]
        .as_str()
        .expect("ordinary scope")
        .to_owned();
    let ordinary_digest = ordinary_attested["baselineDigest"]
        .as_str()
        .expect("ordinary digest")
        .to_owned();
    ordinary.write_changed_sources();
    let ordinary_head = ordinary.commit("ordinary head");
    ordinary.cli(&["index", "--full"], 0);
    let ordinary_prepare =
        ordinary.cli_json(&["change-evidence", "prepare", "parent", "--json"], 0);
    assert_eq!(ordinary_prepare["status"], "prepared", "{ordinary_prepare}");
    let (ordinary_attempt, _) = capture_attempt(&ordinary);
    let ordinary_daemon = Daemon::start(&ordinary, false);
    let ordinary_selected = run_prepare_selected(
        &ordinary_daemon,
        &query(&ordinary_scope, &ordinary_head, &ordinary_base),
        "parent",
        &ordinary_digest,
    );
    let ordinary_packet = ordinary_daemon
        .get(&ordinary_selected, true, None)
        .evidence(200);
    assert_packet_shape(&ordinary_packet);
    assert_eq!(ordinary_packet["comparison"]["status"], "comparable");
    assert_eq!(ordinary_packet["git"]["status"], "ready");
    assert_eq!(ordinary_packet["baselineCandidates"]["status"], "ready");
    assert_eq!(ordinary_packet["verification"]["status"], "recorded");
    let ordinary_attempts = ordinary_packet["verification"]["attempts"]
        .as_array()
        .expect("ordinary attempts");
    assert!(
        ordinary_attempts
            .iter()
            .any(|attempt| attempt["attemptId"].as_str() == Some(ordinary_attempt.as_str()))
    );
    let ordinary_foreign = ordinary_daemon.get(
        &query(UNKNOWN_SCOPE, &ordinary_head, &ordinary_base),
        true,
        None,
    );
    ordinary_foreign.problem(404, "pair-not-found");
    let ordinary_foreign_body = ordinary_foreign.body.clone();
    drop(ordinary_daemon);

    let checkout = Checkout::new();
    checkout.write_base_sources();
    checkout.stage_base_sources_and_gitignore();
    let seed_base = checkout.commit_staged("seed base");
    checkout.cli(&["init"], 0);
    checkout.cli(&["index", "--full"], 0);
    checkout.cli_json(&["baseline", "create", "seed", "--json"], 0);
    let seeded = checkout.attest_named("seed", &seed_base);
    let scope = seeded["repoScope"].as_str().expect("scope").to_owned();
    let seed_digest = seeded["baselineDigest"]
        .as_str()
        .expect("seed digest")
        .to_owned();
    let seed_attestations = checkout.attestations();
    let seed_prepared = checkout.prepared_rows();

    let lib = checkout.hash_blob(b"mod target;\nmod calls;\n");
    let target = checkout.hash_blob(b"pub fn evidence_target() {}\n");
    let changed_calls = checkout.hash_blob(
        b"pub fn evidence_first() { crate::target::evidence_target(); crate::target::evidence_target(); }\n",
    );
    let gitignore = checkout.hash_blob(b".ledgerful/\n.ignore\n");
    let head_tree = checkout.write_raw_path_tree(&[
        RawEntry::new("100644", b".gitignore", &gitignore),
        RawEntry::new("100644", b"src/lib.rs", &lib),
        RawEntry::new("100644", b"src/target.rs", &target),
        RawEntry::new("100644", b"src/calls.rs", &changed_calls),
    ]);
    let spaced_blob = checkout.hash_blob(b"spaced content\n");
    let alias_upper = checkout.hash_blob(b"upper alias\n");
    let alias_lower = checkout.hash_blob(b"lower alias\n");
    let missing_link_oid = checkout.hash_missing_blob(b"targets/CANARY-0709-TEST14-BAD-LINK");
    let spaced_tree =
        checkout.write_raw_path_tree(&[RawEntry::new("100644", b"with space.txt", &spaced_blob)]);
    let alias_tree = checkout.write_raw_path_tree(&[
        RawEntry::new("100644", b"Docs.txt", &alias_upper),
        RawEntry::new("100644", b"docs.txt", &alias_lower),
    ]);
    let malformed_tree =
        checkout.write_raw_path_tree(&[RawEntry::new("120000", b"bad\\link", &missing_link_oid)]);
    let bad_parents = [
        ("spaced", spaced_tree),
        ("alias", alias_tree),
        ("malformed-link", malformed_tree),
    ];

    let mut pairs = Vec::new();
    for (label, bad_tree) in bad_parents {
        let base = checkout.write_raw_commit(&bad_tree, None, &format!("bad base {label}"));
        let head =
            checkout.write_raw_commit(&head_tree, Some(base.as_str()), &format!("head {label}"));
        checkout.point_main(&head);
        checkout.git(&["read-tree", "--reset", &head]);
        checkout.write_base_sources();
        checkout.write_changed_sources();
        let (attempt_id, report) = capture_attempt(&checkout);
        assert_no_canary(
            &["CANARY-0709-TEST14-BAD-LINK"],
            &report.to_string(),
            "capture output",
        );
        pairs.push((label, head, base, attempt_id));
    }
    let before_daemon = checkout.evidence_snapshot();
    let daemon = Daemon::start(&checkout, false);
    let mut first_sections: Option<(Value, Value, Value)> = None;
    for (label, head, base, attempt_id) in &pairs {
        let bare_query = query(&scope, head, base);
        let packet = daemon.get(&bare_query, true, None).evidence(200);
        assert_restricted_history(&packet, attempt_id, None);
        let selected_query = run_prepare_selected(&daemon, &bare_query, "seed", &seed_digest);
        let selected_packet = daemon.get(&selected_query, true, None).evidence(200);
        assert_restricted_history(
            &selected_packet,
            attempt_id,
            Some(("seed", seed_digest.as_str())),
        );
        let sections = (
            packet["git"].clone(),
            packet["baselineCandidates"].clone(),
            packet["comparison"].clone(),
        );
        match &first_sections {
            Some(first) => {
                assert_eq!(&sections, first, "{label} differs from restricted shape");
            }
            None => first_sections = Some(sections),
        }
        let foreign = daemon.get(&query(UNKNOWN_SCOPE, head, base), true, None);
        foreign.problem(404, "pair-not-found");
        assert_eq!(
            foreign.body, ordinary_foreign_body,
            "{label} foreign refusal"
        );
        for text in [packet.to_string(), selected_packet.to_string()] {
            assert_no_canary(
                &["CANARY-0709-TEST14-BAD-LINK", "bad\\link"],
                &text,
                "packet",
            );
        }
    }
    drop(daemon);
    assert_eq!(checkout.evidence_snapshot(), before_daemon);
    assert_eq!(checkout.attestations(), seed_attestations);
    assert_eq!(checkout.prepared_rows(), seed_prepared);
    assert_no_canary(
        &["CANARY-0709-TEST14-BAD-LINK"],
        &checkout.db_text(),
        "database text",
    );
    checkout.assert_object_absent(&missing_link_oid);
}
