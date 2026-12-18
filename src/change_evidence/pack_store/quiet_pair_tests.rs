use super::capture_budget::CaptureBudget;
use super::quiet_pair_fixture::{self as fx, QuietFixture, observe, quiet_fixture};
use rusqlite::{Connection, config::DbConfig};
use std::fs::OpenOptions;
use std::time::{Duration, Instant};

fn observe_pair(f: &QuietFixture, verified: bool) -> (Option<(i64, i64)>, bool) {
    let budget = CaptureBudget::new();
    observe(&f.layout, budget.phase().unwrap(), verified)
}

fn set_len(f: &QuietFixture, name: &str, len: u64) {
    OpenOptions::new()
        .write(true)
        .open(f.path(name))
        .unwrap()
        .set_len(len)
        .unwrap();
}

fn open_uncheckpointed_writer(f: &QuietFixture) -> Connection {
    let connection = Connection::open(f.path(fx::DB)).unwrap();
    connection
        .set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
        .unwrap();
    connection
        .pragma_update(None, "wal_autocheckpoint", 0)
        .unwrap();
    connection
        .execute("INSERT INTO observed VALUES (2)", [])
        .unwrap();
    connection
}

fn row(
    name: &str,
    prepare: impl FnOnce(&QuietFixture) -> Box<dyn std::any::Any>,
    bad: &mut Vec<String>,
) {
    let f = quiet_fixture();
    assert!(f.premise.is_empty(), "{name}: {:?}", f.premise);
    let kept = prepare(&f);
    let mut failed = false;
    for verified in [true, false] {
        if observe_pair(&f, verified) != (None, false) {
            failed = true;
        }
    }
    drop(kept);
    if failed {
        bad.push(name.to_string());
    }
}

#[test]
fn quiet_pair_cause_probe() {
    use super::capture_db::sqlite_open::{ArchitectureWalGuard, open_architecture_input};
    use crate::change_evidence::contained::{ContainedRoot, ReadBudget};
    use std::sync::atomic::AtomicBool;

    let f = quiet_fixture();
    let mut report = Vec::new();
    report.push(format!("premise={:?}", f.premise));
    let state_path = f.state();
    for name in [fx::DB, fx::WAL, fx::SHM] {
        let length = match std::fs::metadata(state_path.join(name)) {
            Ok(metadata) => metadata.len().to_string(),
            Err(error) => format!("error:{error}"),
        };
        report.push(format!("len {name}={length}"));
    }
    let shm_bytes = std::fs::read(f.path(fx::SHM)).unwrap_or_default();
    match shm_bytes.get(..136) {
        Some(bytes) => report.push(format!("shm136={}", hex::encode(bytes))),
        None => report.push("shm136=short".to_string()),
    }
    let main_bytes = std::fs::read(f.path(fx::DB)).unwrap_or_default();
    let main_len = std::fs::metadata(state_path.join(fx::DB))
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    match (shm_bytes.get(..136), main_bytes.get(..100)) {
        (Some(shm136), Some(main100)) => {
            let encoded = u16::from_be_bytes([main100[16], main100[17]]);
            let expected_page_size = if encoded == 1 {
                65_536
            } else {
                u32::from(encoded)
            };
            let verified = super::published_snapshot::verify_empty(
                shm136,
                main100,
                main_len,
                0,
                expected_page_size,
                64 * 1024 * 1024,
            );
            report.push(format!("verify_empty={verified:?}"));
        }
        _ => report.push("verify_empty=short".to_string()),
    }

    let interrupted = AtomicBool::new(false);
    let io = ReadBudget::new(
        1 << 20,
        Instant::now() + Duration::from_secs(30),
        &interrupted,
    );
    let root = match ContainedRoot::open(&state_path, &io) {
        Ok(root) => {
            report.push("root=ok".to_string());
            Some(root)
        }
        Err(error) => {
            report.push(format!("root={error:?}"));
            None
        }
    };
    let shm_identity = match &root {
        Some(root) => match root.observe_database_entry(fx::SHM, &io) {
            Ok(identity) => {
                report.push(format!("shm_identity={identity:?}"));
                Some(identity)
            }
            Err(error) => {
                report.push(format!("shm_identity={error:?}"));
                None
            }
        },
        None => {
            report.push("shm_identity=skipped".to_string());
            None
        }
    };
    let guard = match shm_identity {
        Some(identity) => open_architecture_input(&state_path.join(fx::SHM), identity)
            .and_then(ArchitectureWalGuard::acquire),
        None => None,
    };
    match guard {
        Some(guard) => {
            report.push("guard=Some".to_string());
            let released = guard.release();
            report.push(format!("guard_release={released}"));
        }
        None => report.push("guard=None".to_string()),
    }
    let mut leases = Vec::new();
    if let Some(root) = &root {
        for name in [fx::DB, fx::WAL, fx::SHM] {
            match root.retain_database_read_excluding_writers(name, &io) {
                Ok(lease) => {
                    report.push(format!("exclusive_{name}=ok"));
                    leases.push(lease);
                }
                Err(error) => report.push(format!("exclusive_{name}={error:?}")),
            }
        }
    } else {
        report.push("exclusive=skipped".to_string());
    }

    let budget = CaptureBudget::new();
    let phase = budget.phase().unwrap();
    let before = phase.remaining_read_bytes();
    let check = observe(&f.layout, phase, true);
    let after = phase.remaining_read_bytes();
    let debit = before.saturating_sub(after);
    report.push(format!(
        "observe_check={check:?} base_refusal_debit={debit}"
    ));
    eprintln!("EVIDENCE-0707 base_refusal_debit={debit}");
    let proposal_budget = CaptureBudget::new();
    let proposal_phase = proposal_budget.phase().unwrap();
    let proposal = observe(&f.layout, proposal_phase, false);
    report.push(format!("observe_proposal={proposal:?}"));
    drop(leases);
    panic!("PROBE-0707 {report:?}");
}

#[test]
fn quiet_pair_is_read_for_check_and_proposal() {
    let f = quiet_fixture();
    assert!(f.premise.is_empty(), "{:?}", f.premise);
    let first = observe_pair(&f, true);
    if first != (Some((1, 2)), true) {
        if first == (None, false) {
            eprintln!("RED-0707 U1 reason=refused");
        } else {
            eprintln!("RED-0707 U1 reason=UNEXPECTED");
        }
        assert_eq!(first, (Some((1, 2)), true), "quiet pair was not admitted");
    }
    for verified in [true, false] {
        assert_eq!(observe_pair(&f, verified), (Some((1, 2)), true));
    }
    OpenOptions::new()
        .write(true)
        .open(f.path(fx::SHM))
        .unwrap()
        .set_len(524_288)
        .unwrap();
    for verified in [true, false] {
        assert_eq!(observe_pair(&f, verified), (Some((1, 2)), true));
    }
    let wal = f.path(fx::WAL);
    let handle = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&wal)
        .unwrap();
    for verified in [true, false] {
        assert_eq!(observe_pair(&f, verified), (None, false));
    }
    drop(handle);
    for verified in [true, false] {
        assert_eq!(observe_pair(&f, verified), (Some((1, 2)), true));
    }
}

#[test]
fn quiet_pair_refusal_table() {
    let mut bad = Vec::new();
    let mut rows = 0usize;

    rows += 1;
    row(
        "shm-all-zero",
        |f| {
            let path = f.path(fx::SHM);
            let len = usize::try_from(std::fs::metadata(&path).unwrap().len()).unwrap();
            std::fs::write(&path, vec![0u8; len]).unwrap();
            Box::new(()) as Box<dyn std::any::Any>
        },
        &mut bad,
    );
    rows += 1;
    row(
        "shm-header-copy-56",
        |f| {
            let path = f.path(fx::SHM);
            let bytes = std::fs::read(&path).unwrap();
            let changed = bytes[56] ^ 0xFF;
            fx::patch(&path, 56, &[changed]);
            Box::new(()) as Box<dyn std::any::Any>
        },
        &mut bad,
    );
    rows += 1;
    row(
        "shm-both-copies-32-80",
        |f| {
            let path = f.path(fx::SHM);
            let bytes = std::fs::read(&path).unwrap();
            let changed = bytes[32] ^ 0xFF;
            fx::patch(&path, 32, &[changed]);
            fx::patch(&path, 80, &[changed]);
            Box::new(()) as Box<dyn std::any::Any>
        },
        &mut bad,
    );
    rows += 1;
    row(
        "shm-len-32767",
        |f| {
            set_len(f, fx::SHM, 32_767);
            Box::new(()) as Box<dyn std::any::Any>
        },
        &mut bad,
    );
    rows += 1;
    row(
        "shm-len-32769",
        |f| {
            set_len(f, fx::SHM, 32_769);
            Box::new(()) as Box<dyn std::any::Any>
        },
        &mut bad,
    );
    rows += 1;
    row(
        "shm-len-557056",
        |f| {
            set_len(f, fx::SHM, 557_056);
            Box::new(()) as Box<dyn std::any::Any>
        },
        &mut bad,
    );
    rows += 1;
    row(
        "shm-byte-96",
        |f| {
            fx::patch(&f.path(fx::SHM), 96, &[1]);
            Box::new(()) as Box<dyn std::any::Any>
        },
        &mut bad,
    );
    rows += 1;
    row(
        "shm-byte-128",
        |f| {
            fx::patch(&f.path(fx::SHM), 128, &[1]);
            Box::new(()) as Box<dyn std::any::Any>
        },
        &mut bad,
    );
    rows += 1;
    row(
        "wal-len-1",
        |f| {
            set_len(f, fx::WAL, 1);
            Box::new(()) as Box<dyn std::any::Any>
        },
        &mut bad,
    );
    rows += 1;
    row(
        "wal-len-32",
        |f| {
            set_len(f, fx::WAL, 32);
            Box::new(()) as Box<dyn std::any::Any>
        },
        &mut bad,
    );
    rows += 1;
    row(
        "committed-nonempty-wal",
        |f| {
            let connection = open_uncheckpointed_writer(f);
            connection.close().unwrap();
            let wal_len = std::fs::metadata(f.path(fx::WAL)).unwrap().len();
            assert!(wal_len > 32, "PREMISE-FAIL wal_len={wal_len}");
            Box::new(()) as Box<dyn std::any::Any>
        },
        &mut bad,
    );
    rows += 1;
    row(
        "truncated-wal-frame-index",
        |f| {
            let connection = open_uncheckpointed_writer(f);
            connection.close().unwrap();
            let wal_len = std::fs::metadata(f.path(fx::WAL)).unwrap().len();
            assert!(wal_len > 32, "PREMISE-FAIL wal_len={wal_len}");
            set_len(f, fx::WAL, 0);
            Box::new(()) as Box<dyn std::any::Any>
        },
        &mut bad,
    );
    rows += 1;
    row(
        "rollback-main",
        |f| {
            fx::patch(&f.path(fx::DB), 18, &[1, 1]);
            Box::new(()) as Box<dyn std::any::Any>
        },
        &mut bad,
    );
    rows += 1;
    row(
        "main-counter-mismatch",
        |f| {
            fx::patch(&f.path(fx::DB), 24, &[0xFF; 4]);
            Box::new(()) as Box<dyn std::any::Any>
        },
        &mut bad,
    );
    rows += 1;
    row(
        "main-one-byte-too-long",
        |f| {
            let len = std::fs::metadata(f.path(fx::DB)).unwrap().len();
            set_len(f, fx::DB, len + 1);
            Box::new(()) as Box<dyn std::any::Any>
        },
        &mut bad,
    );
    rows += 1;
    row(
        "main-one-byte-too-short",
        |f| {
            let len = std::fs::metadata(f.path(fx::DB)).unwrap().len();
            set_len(f, fx::DB, len - 1);
            Box::new(()) as Box<dyn std::any::Any>
        },
        &mut bad,
    );
    rows += 1;
    row(
        "journal-one-byte",
        |f| {
            std::fs::write(f.path(fx::JOURNAL), [0u8]).unwrap();
            Box::new(()) as Box<dyn std::any::Any>
        },
        &mut bad,
    );
    rows += 1;
    row(
        "hard-link-wal",
        |f| {
            std::fs::hard_link(f.path(fx::WAL), f.path("ledger.db-wal-link")).unwrap();
            Box::new(()) as Box<dyn std::any::Any>
        },
        &mut bad,
    );
    rows += 1;
    row(
        "wal-without-shm",
        |f| {
            std::fs::remove_file(f.path(fx::SHM)).unwrap();
            Box::new(()) as Box<dyn std::any::Any>
        },
        &mut bad,
    );
    rows += 1;
    row(
        "shm-without-wal",
        |f| {
            std::fs::remove_file(f.path(fx::WAL)).unwrap();
            Box::new(()) as Box<dyn std::any::Any>
        },
        &mut bad,
    );
    rows += 1;
    row(
        "write-handle-main",
        |f| {
            let handle = OpenOptions::new().write(true).open(f.path(fx::DB)).unwrap();
            Box::new(handle) as Box<dyn std::any::Any>
        },
        &mut bad,
    );
    rows += 1;
    row(
        "write-handle-wal",
        |f| {
            let handle = OpenOptions::new()
                .write(true)
                .open(f.path(fx::WAL))
                .unwrap();
            Box::new(handle) as Box<dyn std::any::Any>
        },
        &mut bad,
    );
    rows += 1;
    row(
        "write-handle-shm",
        |f| {
            let handle = OpenOptions::new()
                .write(true)
                .open(f.path(fx::SHM))
                .unwrap();
            Box::new(handle) as Box<dyn std::any::Any>
        },
        &mut bad,
    );
    rows += 1;
    {
        let f = quiet_fixture();
        assert!(f.premise.is_empty(), "{:?}", f.premise);
        let keeper = open_uncheckpointed_writer(&f);
        let wal_len = std::fs::metadata(f.path(fx::WAL)).unwrap().len();
        assert!(wal_len > 32, "PREMISE-FAIL wal_len={wal_len}");
        let observed = observe_pair(&f, false);
        drop(keeper);
        if observed != (None, false) {
            bad.push("committed-nonempty-wal-with-open-keeper".to_string());
        }
    }
    eprintln!(
        "EVIDENCE-0707 test=quiet_pair_refusal_table rows={rows} refused={}",
        rows - bad.len()
    );
    assert!(bad.is_empty(), "{bad:?}");
}

#[test]
fn quiet_pair_read_charges_the_certificate() {
    const CERT: usize = 136;
    let f = quiet_fixture();
    assert!(f.premise.is_empty(), "{:?}", f.premise);
    for verified in [true, false] {
        let budget = CaptureBudget::at(Instant::now(), Duration::from_secs(30), 2 * CERT);
        let phase = budget.phase().unwrap();
        let seen = observe(&f.layout, phase, verified);
        let remaining = phase.remaining_read_bytes();
        if seen != (Some((1, 2)), true) || remaining != 0 {
            if seen == (None, false) {
                eprintln!("RED-0707 U3 reason=refused");
            } else {
                eprintln!("RED-0707 U3 reason=UNEXPECTED");
            }
            assert_eq!(seen, (Some((1, 2)), true));
            assert_eq!(remaining, 0);
        }
    }
    for verified in [true, false] {
        let budget = CaptureBudget::at(Instant::now(), Duration::from_secs(30), 2 * CERT - 1);
        let phase = budget.phase().unwrap();
        assert_eq!(observe(&f.layout, phase, verified), (None, true));
    }
    for verified in [true, false] {
        let budget = CaptureBudget::at(Instant::now(), Duration::from_secs(30), CERT - 1);
        let phase = budget.phase().unwrap();
        assert_eq!(observe(&f.layout, phase, verified), (None, false));
    }
}
