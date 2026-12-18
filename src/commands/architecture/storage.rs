//! Keep the 0601 reads in one transaction on the guarded native connection.
use chrono::Utc;
use miette::{IntoDiagnostic, Result};
use std::time::{Duration, Instant};

use crate::change_evidence::pack_store::with_architecture_reader;
use crate::commands::baseline::{BaselineError, FileEdgeSet, extract::ArchitectureSnapshot};
use crate::config::model::Config;
use crate::state::storage::StorageManager;
use crate::state::{StateError, layout::Layout, migrations::get_migrations_count};

use super::{BaselineInput, read_baseline};

pub(super) fn read_snapshots(
    layout: &Layout,
    config: &Config,
    baseline: Option<String>,
    verified_binary_startup: bool,
) -> Result<(FileEdgeSet, Option<BaselineInput>)> {
    let (captured, baseline) = with_architecture_reader(
        layout,
        verified_binary_startup,
        |mut connection, deadline| {
            if let Err(error) = bind_read_budget(&mut connection, deadline).into_diagnostic() {
                return (connection, Err(error));
            }
            StorageManager::with_architecture_reader(connection, layout, |storage| {
                let connection = storage.get_connection();
                connection
                    .pragma_update(None, "query_only", true)
                    .into_diagnostic()?;
                let transaction = connection.unchecked_transaction().into_diagnostic()?;
                let found: i64 = transaction
                    .pragma_query_value(None, "user_version", |row| row.get(0))
                    .into_diagnostic()?;
                let supported = i64::try_from(get_migrations_count()).into_diagnostic()?;
                if found < supported {
                    return Err(StateError::SchemaMismatch.into());
                }
                if found > supported {
                    return Err(BaselineError::SchemaTooNew { found, supported }.into());
                }
                let current = ArchitectureSnapshot::capture(storage, config, Utc::now())?;
                let baseline = baseline
                    .map(|name| read_baseline(storage, name))
                    .transpose()?;
                transaction.commit().into_diagnostic()?;
                Ok((current, baseline))
            })
        },
    )?;
    // The native reader closed and released custody before filesystem discovery.
    let current = captured.evaluate(&layout.root)?;
    let baseline = baseline.map(|baseline| baseline.evaluate(&current));
    Ok((current, baseline))
}

fn bind_read_budget(
    connection: &mut rusqlite::Connection,
    deadline: Instant,
) -> rusqlite::Result<()> {
    connection.busy_timeout(Duration::from_millis(100))?;
    connection.progress_handler(1_000, Some(move || Instant::now() >= deadline))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn architecture_sql_deadline_releases_the_read_transaction() {
        let mut connection = rusqlite::Connection::open_in_memory().unwrap();
        bind_read_budget(&mut connection, Instant::now()).unwrap();
        let transaction = connection.transaction().unwrap();
        let result: rusqlite::Result<i64> = transaction.query_row(
            "WITH RECURSIVE n(i) AS (
                VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<1000000
             )
             SELECT SUM(i) FROM n",
            [],
            |row| row.get(0),
        );
        assert_eq!(
            result.unwrap_err().sqlite_error_code(),
            Some(rusqlite::ErrorCode::OperationInterrupted)
        );
        transaction.rollback().unwrap();
        connection.close().unwrap();
    }
}

#[cfg(all(windows, test))]
mod native_tests {
    use super::*;
    use crate::change_evidence::pack_store::{
        capture_budget::CaptureBudget, quiet_pair_fixture as fx,
        with_architecture_reader_for_native_test, with_proposal_reader,
    };
    use rusqlite::{Connection, ErrorCode, OpenFlags};
    use std::{
        cell::Cell,
        io::{BufRead, BufReader, Write},
        path::Path,
        process::{Command, Stdio},
        sync::mpsc,
        thread,
    };

    const WRITER_FIXTURE: &str = "LEDGERFUL_TEST_ARCHITECTURE_DEADLINE_WRITER";
    const WAIT: Duration = Duration::from_secs(10);
    const WRITE: &str = "BEGIN IMMEDIATE; INSERT INTO observed VALUES (2); COMMIT";

    fn independent_writer(path: &Path) {
        let connection = Connection::open(path).unwrap();
        connection.busy_timeout(Duration::ZERO).unwrap();
        connection
            .execute_batch(
                "PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;
                 CREATE TABLE observed(value INTEGER NOT NULL);
                 INSERT INTO observed VALUES (1);",
            )
            .unwrap();
        let mut commands = std::io::stdin().lock().lines();
        eprintln!("architecture-writer: ready");
        assert_eq!(commands.next().unwrap().unwrap(), "during");
        let blocked = connection.execute_batch(WRITE).unwrap_err();
        assert_eq!(blocked.sqlite_error_code(), Some(ErrorCode::DatabaseBusy));
        eprintln!("architecture-writer: busy");
        assert_eq!(commands.next().unwrap().unwrap(), "after");
        connection.execute_batch(WRITE).unwrap();
        let count: i64 = connection
            .query_row("SELECT count(*) FROM observed", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 2);
        connection.close().unwrap();
        eprintln!("architecture-writer: committed");
    }

    #[test]
    #[allow(non_snake_case)]
    fn architecture_native_sql_deadline_releases_writer_custody__slow() {
        if let Some(path) = std::env::var_os(WRITER_FIXTURE) {
            independent_writer(Path::new(&path));
            return;
        }

        let directory = tempfile::tempdir().unwrap();
        // The reader verifies exact component spelling; avoid 8.3 temp aliases.
        let canonical = dunce::canonicalize(directory.path()).unwrap();
        let layout = Layout::new(camino::Utf8Path::from_path(&canonical).unwrap());
        std::fs::create_dir_all(layout.state_subdir()).unwrap();
        let db = layout.state_subdir().join("ledger.db");
        let test_name = format!(
            "{}::architecture_native_sql_deadline_releases_writer_custody__slow",
            module_path!().split_once("::").unwrap().1
        );
        // Test-only fixture: re-enter this harness as the independent writer. No trust
        // or security decision depends on the reported executable path.
        // nosemgrep: rust.lang.security.current-exe.current-exe
        let mut writer = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test_name, "--nocapture"])
            .env(WRITER_FIXTURE, db.as_std_path())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut commands = writer.stdin.take().unwrap();
        let responses = writer.stderr.take().unwrap();
        let (send, receive) = mpsc::channel();
        let read_responses = thread::spawn(move || {
            for line in BufReader::new(responses).lines() {
                if send.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        let expect = |answer| assert_eq!(receive.recv_timeout(WAIT).unwrap(), answer);
        expect("architecture-writer: ready");

        let mut interrupted = false;
        let refusal = with_architecture_reader_for_native_test(
            &layout,
            Duration::from_secs(2),
            |mut connection, deadline| {
                bind_read_budget(&mut connection, deadline).unwrap();
                let transaction = connection.transaction().unwrap();
                let value: i64 = transaction
                    .query_row("SELECT value FROM observed", [], |row| row.get(0))
                    .unwrap();
                assert_eq!(value, 1, "the native reader must see the WAL row");
                writeln!(commands, "during").unwrap();
                expect("architecture-writer: busy");

                let query: rusqlite::Result<i64> = transaction.query_row(
                    "WITH RECURSIVE n(i) AS (
                        VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<1000000000
                     )
                     SELECT SUM(i) FROM n",
                    [],
                    |row| row.get(0),
                );
                let error = query.unwrap_err();
                assert_eq!(
                    error.sqlite_error_code(),
                    Some(ErrorCode::OperationInterrupted)
                );
                assert!(Instant::now() >= deadline);
                interrupted = true;
                drop(transaction);
                (connection, Err::<(), _>(miette::miette!("{error}")))
            },
        );
        assert!(
            interrupted,
            "the real guarded callback must run to its deadline"
        );
        assert!(
            refusal
                .unwrap_err()
                .to_string()
                .contains("ARCHITECTURE_STORAGE_UNAVAILABLE")
        );
        writeln!(commands, "after").unwrap();
        expect("architecture-writer: committed");
        drop(commands);
        assert!(writer.wait().unwrap().success());
        read_responses.join().unwrap();
        println!(
            "native SQLite deadline: WAL row read; independent writer busy during custody; SQL interrupted; checked reader returned unavailable; independent writer committed without waiting"
        );
    }

    const QUIET_CHILD: &str = "LEDGERFUL_TEST_QUIET_CHILD";
    const QUIET_MODE: &str = "LEDGERFUL_TEST_QUIET_MODE";
    const QUIET_NONCE: &str = "LEDGERFUL_TEST_QUIET_NONCE";

    struct Child {
        process: std::process::Child,
        commands: Option<std::process::ChildStdin>,
        receive: mpsc::Receiver<String>,
        reader: Option<thread::JoinHandle<()>>,
        details: std::cell::RefCell<std::collections::BTreeMap<String, String>>,
    }

    impl Child {
        fn spawn(test: &str, dir: &Path, mode: &str, nonce: &str) -> Child {
            // Test-only fixture: re-enter this harness as the independent writer. No trust
            // or security decision depends on the reported executable path.
            // nosemgrep: rust.lang.security.current-exe.current-exe
            let mut process = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", test, "--nocapture"])
                .env(QUIET_CHILD, dir)
                .env(QUIET_MODE, mode)
                .env(QUIET_NONCE, nonce)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let commands = process.stdin.take().unwrap();
            let responses = process.stderr.take().unwrap();
            let (send, receive) = mpsc::channel();
            let reader = thread::spawn(move || {
                for line in BufReader::new(responses).lines() {
                    let Ok(line) = line else {
                        break;
                    };
                    if send.send(line).is_err() {
                        break;
                    }
                }
            });
            let child = Child {
                process,
                commands: Some(commands),
                receive,
                reader: Some(reader),
                details: std::cell::RefCell::new(std::collections::BTreeMap::new()),
            };
            let startup = match mode {
                "writer" => "ready",
                "mapper" => "mapped",
                "keeper" => "keeper-ready",
                other => panic!("unknown quiet child mode {other}"),
            };
            let _ = child.expect(startup);
            child
        }

        fn say(&mut self, command: &str) {
            let commands = self.commands.as_mut().expect("child stdin");
            writeln!(commands, "{command}").unwrap();
            commands.flush().unwrap();
        }

        fn expect(&self, command: &str) -> String {
            let line = self
                .receive
                .recv_timeout(WAIT)
                .unwrap_or_else(|error| panic!("child did not acknowledge {command}: {error:?}"));
            let mut fields = line.split_whitespace();
            let first = fields.next().unwrap_or("");
            assert_eq!(first, "ack", "unexpected child line {line:?}");
            let second = fields.next().unwrap_or("");
            assert_eq!(second, command, "unexpected child ack {line:?}");
            let detail = fields.collect::<Vec<_>>().join(" ");
            self.details
                .borrow_mut()
                .insert(command.to_string(), detail.clone());
            detail
        }

        fn detail(&self, command: &str) -> String {
            self.details
                .borrow()
                .get(command)
                .cloned()
                .unwrap_or_default()
        }

        fn finish(mut self) {
            let _ = self.commands.take();
            let status = reap(&mut self.process, WAIT).expect("quiet child did not exit");
            assert!(status.success(), "quiet child exited with {status:?}");
            if let Some(reader) = self.reader.take() {
                let deadline = Instant::now() + Duration::from_secs(5);
                while !reader.is_finished() && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(10));
                }
                assert!(reader.is_finished(), "quiet child reader did not finish");
                reader.join().expect("quiet child reader");
            }
        }
    }

    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.commands.take();
            if reap(&mut self.process, Duration::from_secs(5)).is_none() {
                let _ = self.process.kill();
                let _ = reap(&mut self.process, Duration::from_secs(5));
            }
            if let Some(reader) = self.reader.take() {
                let deadline = Instant::now() + Duration::from_secs(5);
                while !reader.is_finished() && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(10));
                }
                if reader.is_finished() {
                    let _ = reader.join();
                }
            }
        }
    }

    fn reap(
        process: &mut std::process::Child,
        limit: Duration,
    ) -> Option<std::process::ExitStatus> {
        let deadline = Instant::now() + limit;
        loop {
            match process.try_wait() {
                Ok(Some(status)) => return Some(status),
                Ok(None) => {
                    if Instant::now() >= deadline {
                        return None;
                    }
                    thread::sleep(Duration::from_millis(50));
                }
                Err(_) => return None,
            }
        }
    }

    fn current_test_name(name: &str) -> String {
        format!("{}::{name}", module_path!().split_once("::").unwrap().1)
    }

    fn quiet_child_main(dir: &Path, mode: &str) {
        match mode {
            "writer" => quiet_child_writer(dir),
            "keeper" => quiet_child_keeper(dir),
            "mapper" => quiet_child_mapper(dir),
            other => panic!("unknown quiet child mode {other}"),
        }
    }

    fn quiet_child_writer(dir: &Path) {
        eprintln!("ack ready");
        for line in std::io::stdin().lock().lines() {
            let line = line.unwrap();
            let command = line.trim();
            let detail = match command {
                "entry-open" | "mid-open" | "after-open" => fx::write_open_codes(dir),
                "entry-rename" | "mid-rename" => {
                    let nonce = std::env::var(QUIET_NONCE).unwrap();
                    if !fx::marker_ok(dir, &nonce) {
                        panic!("quiet fixture marker mismatch before {command}");
                    }
                    fx::rename_codes(dir)
                }
                "entry-remove" | "mid-remove" => {
                    let nonce = std::env::var(QUIET_NONCE).unwrap();
                    if !fx::marker_ok(dir, &nonce) {
                        panic!("quiet fixture marker mismatch before {command}");
                    }
                    fx::remove_codes(dir)
                }
                "entry-sql" | "mid-sql" | "after-sql" => fx::sql_attempt(&dir.join(fx::DB)),
                other => panic!("unknown writer command {other}"),
            };
            eprintln!("ack {command} {detail}");
        }
    }

    fn quiet_child_keeper(dir: &Path) {
        let connection =
            Connection::open_with_flags(dir.join(fx::DB), OpenFlags::SQLITE_OPEN_READ_WRITE)
                .unwrap();
        let _version: i64 = connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        eprintln!("ack keeper-ready");
        let mut lines = std::io::stdin().lock().lines();
        match lines.next() {
            Some(Ok(command)) if command.trim() == "write" => {}
            Some(Ok(other)) => panic!("unknown keeper command {other}"),
            _ => panic!("keeper stdin closed"),
        }
        connection
            .execute_batch("BEGIN IMMEDIATE; INSERT INTO observed VALUES (2); COMMIT")
            .unwrap();
        eprintln!("ack committed");
    }

    fn quiet_child_mapper(dir: &Path) {
        let guard = fx::hold_writable_mapping(&dir.join(fx::SHM));
        eprintln!("ack mapped");
        let mut lines = std::io::stdin().lock().lines();
        match lines.next() {
            Some(Ok(command)) if command.trim() == "release" => {}
            Some(Ok(other)) => panic!("unknown mapper command {other}"),
            _ => panic!("mapper stdin closed"),
        }
        drop(guard);
        eprintln!("ack released");
    }

    fn exclusion_body(
        mut connection: Connection,
        ran: &Cell<bool>,
        child: &mut Child,
    ) -> (Connection, i64) {
        ran.set(true);
        let tx = connection.transaction().unwrap();
        child.say("entry-open");
        let _ = child.expect("entry-open");
        child.say("entry-rename");
        let _ = child.expect("entry-rename");
        child.say("entry-remove");
        let _ = child.expect("entry-remove");
        child.say("entry-sql");
        let _ = child.expect("entry-sql");
        let value: i64 = tx
            .query_row("SELECT value FROM observed", [], |r| r.get(0))
            .unwrap();
        child.say("mid-open");
        let _ = child.expect("mid-open");
        child.say("mid-rename");
        let _ = child.expect("mid-rename");
        child.say("mid-remove");
        let _ = child.expect("mid-remove");
        child.say("mid-sql");
        let _ = child.expect("mid-sql");
        drop(tx);
        (connection, value)
    }

    fn run_check_admission(
        f: &fx::QuietFixture,
        duration: Duration,
        ran: &Cell<bool>,
    ) -> miette::Result<i64> {
        with_architecture_reader_for_native_test(&f.layout, duration, |connection, _deadline| {
            ran.set(true);
            let value: i64 = connection
                .query_row("SELECT value FROM observed", [], |row| row.get(0))
                .unwrap_or(-1);
            (connection, Ok(value))
        })
    }

    fn run_proposal_admission(f: &fx::QuietFixture, ran: &Cell<bool>) -> Option<i64> {
        let budget = CaptureBudget::at(Instant::now(), Duration::from_secs(20), 256 << 20);
        let phase = budget.phase().unwrap();
        with_proposal_reader(&f.layout, phase, |connection, _deadline| {
            ran.set(true);
            let value: i64 = connection
                .query_row("SELECT value FROM observed", [], |row| row.get(0))
                .unwrap_or(-1);
            (connection, value)
        })
    }

    fn send_after_checks(child: &mut Child) {
        child.say("after-open");
        let after_open = child.expect("after-open");
        assert_eq!(after_open, "main=ok wal=ok shm=ok", "{after_open}");
        child.say("after-sql");
        let after_sql = child.expect("after-sql");
        assert_eq!(after_sql, "stage=none", "{after_sql}");
    }

    fn run_exclusion(proposal: bool) {
        let f = fx::quiet_fixture();
        assert!(f.premise.is_empty(), "{:?}", f.premise);
        let state = f.state();
        let test_name = if proposal {
            current_test_name("architecture_quiet_pair_excludes_each_writer_for_proposal__slow")
        } else {
            current_test_name("architecture_quiet_pair_excludes_each_writer_for_check__slow")
        };
        let mut child = Child::spawn(&test_name, &state, "writer", &f.nonce);
        let before = fx::stamps(&state);
        let watcher = fx::PairWatcher::start(state.clone());
        let started = Instant::now();
        let ran = Cell::new(false);
        let outcome: Option<i64> = if proposal {
            let budget = CaptureBudget::at(Instant::now(), Duration::from_secs(20), 256 << 20);
            let phase = budget.phase().unwrap();
            with_proposal_reader(&f.layout, phase, |connection, _deadline| {
                exclusion_body(connection, &ran, &mut child)
            })
        } else {
            let result: miette::Result<i64> = with_architecture_reader_for_native_test(
                &f.layout,
                Duration::from_secs(20),
                |connection, _deadline| {
                    let (connection, value) = exclusion_body(connection, &ran, &mut child);
                    (connection, Ok(value))
                },
            );
            result.ok()
        };
        let reader_ms = started.elapsed().as_millis();
        let id = if proposal { "D2p" } else { "D2c" };
        if !ran.get() {
            eprintln!("RED-0707 {id} reason=callback-not-run");
            assert!(ran.get(), "{id} reader callback did not run");
        }
        if outcome != Some(1) {
            eprintln!("RED-0707 {id} reason=UNEXPECTED");
            assert_eq!(outcome, Some(1), "{id} reader result");
        }
        let seen = watcher.finish();
        assert!(seen.len() == 1 && seen.contains(&before), "{seen:?}");
        assert_eq!(fx::stamps(&state), before);

        let entry_open = child.detail("entry-open");
        let entry_rename = child.detail("entry-rename");
        let entry_remove = child.detail("entry-remove");
        let entry_sql = child.detail("entry-sql");
        let mid_open = child.detail("mid-open");
        let mid_rename = child.detail("mid-rename");
        let mid_remove = child.detail("mid-remove");
        let mid_sql = child.detail("mid-sql");

        child.say("after-open");
        let after_open = child.expect("after-open");
        assert_eq!(after_open, "main=ok wal=ok shm=ok", "{after_open}");
        child.say("after-sql");
        let after_sql = child.expect("after-sql");
        assert_eq!(after_sql, "stage=none", "{after_sql}");
        let count: i64 = {
            let check_db =
                Connection::open_with_flags(state.join(fx::DB), OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .unwrap();
            let count = check_db
                .query_row("SELECT count(*) FROM observed", [], |row| row.get(0))
                .unwrap();
            check_db.close().unwrap();
            count
        };
        assert_eq!(count, 2);
        assert_ne!(fx::stamps(&state), before);
        child.finish();

        let policy = if proposal { "proposal" } else { "check" };
        let test = if proposal {
            "architecture_quiet_pair_excludes_each_writer_for_proposal"
        } else {
            "architecture_quiet_pair_excludes_each_writer_for_check"
        };
        eprintln!(
            "EVIDENCE-0707 test={test} policy={policy} reader_call_ms_upper_bound={reader_ms} entry_open={entry_open} entry_rename={entry_rename} entry_remove={entry_remove} entry_sql={entry_sql} mid_open={mid_open} mid_rename={mid_rename} mid_remove={mid_remove} mid_sql={mid_sql}"
        );
        assert_eq!(entry_open, "main=32 wal=32 shm=32", "{entry_open}");
        assert_eq!(mid_open, "main=32 wal=32 shm=32", "{mid_open}");
        let none_ok = |codes: &str| !codes.split_whitespace().any(|field| field.ends_with("=ok"));
        assert!(none_ok(&entry_rename), "{entry_rename}");
        assert!(none_ok(&entry_remove), "{entry_remove}");
        assert!(none_ok(&mid_rename), "{mid_rename}");
        assert!(none_ok(&mid_remove), "{mid_remove}");
        assert_ne!(entry_sql, "stage=none", "{entry_sql}");
        assert_ne!(mid_sql, "stage=none", "{mid_sql}");
    }

    #[test]
    #[allow(non_snake_case)]
    fn architecture_quiet_pair_excludes_each_writer_for_check__slow() {
        if let Some(dir) = std::env::var_os(QUIET_CHILD) {
            quiet_child_main(Path::new(&dir), &std::env::var(QUIET_MODE).unwrap());
            return;
        }
        run_exclusion(false);
    }

    #[test]
    #[allow(non_snake_case)]
    fn architecture_quiet_pair_excludes_each_writer_for_proposal__slow() {
        if let Some(dir) = std::env::var_os(QUIET_CHILD) {
            quiet_child_main(Path::new(&dir), &std::env::var(QUIET_MODE).unwrap());
            return;
        }
        run_exclusion(true);
    }

    #[test]
    #[allow(non_snake_case)]
    fn architecture_quiet_pair_excludes_a_mapped_writer__slow() {
        if let Some(dir) = std::env::var_os(QUIET_CHILD) {
            quiet_child_main(Path::new(&dir), &std::env::var(QUIET_MODE).unwrap());
            return;
        }
        let f = fx::quiet_fixture();
        assert!(f.premise.is_empty(), "{:?}", f.premise);
        let state = f.state();
        let test_name = current_test_name("architecture_quiet_pair_excludes_a_mapped_writer__slow");
        let mut child = Child::spawn(&test_name, &state, "mapper", &f.nonce);
        let before = fx::stamps(&state);

        let ran_check = Cell::new(false);
        let check_result = run_check_admission(&f, Duration::from_secs(20), &ran_check);
        assert!(!ran_check.get());
        let error = match check_result {
            Err(error) => error,
            Ok(value) => panic!("mapped check unexpectedly read {value}"),
        };
        assert!(
            error
                .to_string()
                .contains("ARCHITECTURE_STORAGE_UNAVAILABLE"),
            "{error}"
        );
        let ran_proposal = Cell::new(false);
        let proposal_result = run_proposal_admission(&f, &ran_proposal);
        assert!(!ran_proposal.get());
        assert!(proposal_result.is_none());
        assert_eq!(fx::stamps(&state), before);

        child.say("release");
        child.expect("released");

        let ran_check = Cell::new(false);
        let check_result = run_check_admission(&f, Duration::from_secs(20), &ran_check);
        if !ran_check.get() {
            eprintln!("RED-0707 D2m reason=callback-not-run");
        }
        assert!(ran_check.get(), "check callback did not run after release");
        match check_result {
            Ok(1) => {}
            Ok(value) => {
                eprintln!("RED-0707 D2m reason=UNEXPECTED");
                panic!("check read value {value}");
            }
            Err(error) => {
                eprintln!("RED-0707 D2m reason=UNEXPECTED");
                panic!("check failed after release: {error}");
            }
        }
        let ran_proposal = Cell::new(false);
        let proposal_result = run_proposal_admission(&f, &ran_proposal);
        if !ran_proposal.get() {
            eprintln!("RED-0707 D2m reason=callback-not-run");
        }
        assert!(
            ran_proposal.get(),
            "proposal callback did not run after release"
        );
        if proposal_result != Some(1) {
            eprintln!("RED-0707 D2m reason=UNEXPECTED");
        }
        assert_eq!(proposal_result, Some(1));
        assert_eq!(fx::stamps(&state), before);
        child.finish();
    }

    #[test]
    #[allow(non_snake_case)]
    fn architecture_quiet_pair_releases_after_error_and_deadline__slow() {
        if let Some(dir) = std::env::var_os(QUIET_CHILD) {
            quiet_child_main(Path::new(&dir), &std::env::var(QUIET_MODE).unwrap());
            return;
        }
        let test_name =
            current_test_name("architecture_quiet_pair_releases_after_error_and_deadline__slow");
        {
            let f = fx::quiet_fixture();
            assert!(f.premise.is_empty(), "{:?}", f.premise);
            let state = f.state();
            let mut child = Child::spawn(&test_name, &state, "writer", &f.nonce);
            let mut callback_ran = false;
            let result: miette::Result<()> = with_architecture_reader_for_native_test(
                &f.layout,
                Duration::from_secs(20),
                |connection, _deadline| {
                    callback_ran = true;
                    (connection, Err::<(), _>(miette::miette!("injected")))
                },
            );
            if !callback_ran {
                eprintln!("RED-0707 D2r reason=callback-not-run");
            }
            assert!(callback_ran, "case (i) callback did not run");
            let error = match result {
                Err(error) => error,
                Ok(()) => {
                    eprintln!("RED-0707 D2r reason=UNEXPECTED");
                    panic!("case (i) succeeded unexpectedly");
                }
            };
            if error.to_string() != "injected" {
                eprintln!("RED-0707 D2r reason=UNEXPECTED");
            }
            assert_eq!(error.to_string(), "injected");
            send_after_checks(&mut child);
            child.finish();
        }
        {
            let f = fx::quiet_fixture();
            assert!(f.premise.is_empty(), "{:?}", f.premise);
            let state = f.state();
            let mut child = Child::spawn(&test_name, &state, "writer", &f.nonce);
            let mut callback_ran = false;
            let result: miette::Result<()> = with_architecture_reader_for_native_test(
                &f.layout,
                Duration::from_secs(2),
                |mut connection, deadline| {
                    callback_ran = true;
                    bind_read_budget(&mut connection, deadline).unwrap();
                    let query: rusqlite::Result<i64> = connection.query_row(
                        "WITH RECURSIVE n(i) AS (
                            VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<1000000000
                         )
                         SELECT SUM(i) FROM n",
                        [],
                        |row| row.get(0),
                    );
                    let error = match query {
                        Err(error) => error,
                        Ok(value) => panic!("deadline query returned {value}"),
                    };
                    assert_eq!(
                        error.sqlite_error_code(),
                        Some(ErrorCode::OperationInterrupted)
                    );
                    assert!(Instant::now() >= deadline);
                    (connection, Err::<(), _>(miette::miette!("{error}")))
                },
            );
            if !callback_ran {
                eprintln!("RED-0707 D2r reason=callback-not-run");
            }
            assert!(callback_ran, "case (ii) callback did not run");
            let error = match result {
                Err(error) => error,
                Ok(()) => {
                    eprintln!("RED-0707 D2r reason=UNEXPECTED");
                    panic!("case (ii) succeeded unexpectedly");
                }
            };
            if !error
                .to_string()
                .contains("ARCHITECTURE_STORAGE_UNAVAILABLE")
            {
                eprintln!("RED-0707 D2r reason=UNEXPECTED");
            }
            assert!(
                error
                    .to_string()
                    .contains("ARCHITECTURE_STORAGE_UNAVAILABLE"),
                "{error}"
            );
            send_after_checks(&mut child);
            child.finish();
        }
    }

    #[test]
    #[allow(non_snake_case)]
    fn architecture_quiet_pair_refuses_a_connected_writer__slow() {
        if let Some(dir) = std::env::var_os(QUIET_CHILD) {
            quiet_child_main(Path::new(&dir), &std::env::var(QUIET_MODE).unwrap());
            return;
        }
        let f = fx::quiet_fixture();
        assert!(f.premise.is_empty(), "{:?}", f.premise);
        let state = f.state();
        let test_name =
            current_test_name("architecture_quiet_pair_refuses_a_connected_writer__slow");
        let mut child = Child::spawn(&test_name, &state, "keeper", &f.nonce);
        let wal_len = std::fs::metadata(state.join(fx::WAL)).unwrap().len();
        let shm_present = state.join(fx::SHM).is_file();
        assert_eq!(wal_len, 0);
        assert!(shm_present);

        let ran_check = Cell::new(false);
        let check_result = run_check_admission(&f, Duration::from_secs(20), &ran_check);
        assert!(!ran_check.get());
        let error = match check_result {
            Err(error) => error,
            Ok(value) => panic!("connected writer check admitted value {value}"),
        };
        assert!(
            error
                .to_string()
                .contains("ARCHITECTURE_STORAGE_UNAVAILABLE"),
            "{error}"
        );
        let ran_proposal = Cell::new(false);
        let proposal_result = run_proposal_admission(&f, &ran_proposal);
        assert!(!ran_proposal.get());
        assert!(proposal_result.is_none());
        eprintln!(
            "EVIDENCE-0707 test=architecture_quiet_pair_refuses_a_connected_writer refusals=2 wal_len={wal_len} shm={}",
            if shm_present { "present" } else { "absent" }
        );

        child.say("write");
        child.expect("committed");
        child.finish();
    }
}
