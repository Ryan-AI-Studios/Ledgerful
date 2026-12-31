#![allow(non_snake_case)]

use ledgerful::config::model::Config;
use ledgerful::ledger::*;
use ledgerful::state::storage::StorageManager;
use std::fs;
use tempfile::tempdir;

#[test]
fn test_ledger_adr_export() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("ledger.db");
    let repo_root = dir.path().to_path_buf();

    // Create files so canonicalize works
    fs::create_dir_all(repo_root.join("docs")).unwrap();
    fs::write(repo_root.join("docs/arch.md"), "").unwrap();
    fs::create_dir_all(repo_root.join("src")).unwrap();
    fs::write(repo_root.join("src/api.rs"), "").unwrap();

    let mut storage = StorageManager::init(&db_path).unwrap();
    let mut manager = TransactionManager::new(&mut storage, repo_root.clone(), Config::default());

    // 1. Create an ARCHITECTURE entry
    let tx_id = manager
        .start_change(TransactionRequest {
            category: Category::Architecture,
            entity: "docs/arch.md".to_string(),
            ..Default::default()
        })
        .unwrap();

    manager
        .commit_change(
            tx_id,
            CommitRequest {
                summary: "New system architecture".to_string(),
                reason: "Scalability requirements".to_string(),
                ..Default::default()
            },
            false,
        )
        .unwrap();

    // 2. Create a breaking FEATURE entry
    let tx_id2 = manager
        .start_change(TransactionRequest {
            category: Category::Feature,
            entity: "src/api.rs".to_string(),
            ..Default::default()
        })
        .unwrap();

    manager
        .commit_change(
            tx_id2,
            CommitRequest {
                summary: "Breaking API change".to_string(),
                reason: "Refactoring for clarity".to_string(),
                is_breaking: true,
                ..Default::default()
            },
            false,
        )
        .unwrap();

    // 3. Export ADRs
    let output_dir = repo_root.join("docs/adr");

    let entries = manager.get_adr_entries(None).unwrap();
    assert_eq!(entries.len(), 2);

    fs::create_dir_all(&output_dir).unwrap();
    for entry in &entries {
        let slug = ledgerful::ledger::adr::slugify_summary(&entry.summary);
        let filename = format!("{:04}-{}.md", entry.id, slug);
        let file_path = output_dir.join(filename);
        let content = ledgerful::ledger::adr::generate_madr_content(
            entry,
            ledgerful::ledger::types::AdrStatus::Proposed,
        );
        fs::write(&file_path, content).unwrap();
    }

    // 4. Verify files exist and content
    let files: Vec<_> = fs::read_dir(&output_dir)
        .unwrap()
        .map(|r| r.unwrap().file_name())
        .collect();
    println!("Exported files: {:?}", files);
    assert_eq!(files.len(), 2);

    let arch_entry = entries
        .iter()
        .find(|e| e.category == Category::Architecture)
        .expect("Architecture entry not found");
    let breaking_entry = entries
        .iter()
        .find(|e| e.is_breaking)
        .expect("Breaking entry not found");

    let arch_slug = ledgerful::ledger::adr::slugify_summary(&arch_entry.summary);
    let arch_filename = format!("{:04}-{}.md", arch_entry.id, arch_slug);
    let arch_file = output_dir.join(&arch_filename);

    assert!(
        arch_file.exists(),
        "Architecture file {} does not exist",
        arch_filename
    );
    let content = fs::read_to_string(arch_file).unwrap();
    assert!(content.contains("# 1. New system architecture"));
    assert!(content.contains("- **Status**: proposed"));
    assert!(content.contains("- **Change type**:"));
    assert!(content.contains("- **Category**: Architecture"));

    let breaking_slug = ledgerful::ledger::adr::slugify_summary(&breaking_entry.summary);
    let breaking_filename = format!("{:04}-{}.md", breaking_entry.id, breaking_slug);
    let breaking_file = output_dir.join(&breaking_filename);
    assert!(
        breaking_file.exists(),
        "Breaking file {} does not exist",
        breaking_filename
    );
}

use crate::common::{DirGuard, TempEnv, non_interactive, setup_git_repo};
use camino::Utf8Path;
use ledgerful::cli::AdrSubcommands;
use ledgerful::commands::init::execute_init;
use ledgerful::commands::ledger_adr::execute_ledger_adr;
use ledgerful::export::soc2::generate_soc2_export;
use ledgerful::ledger::types::AdrStatus;
use ledgerful::state::layout::Layout;
use serial_test::serial;
use std::io::Read;
use std::process::Command;

fn adr_bin() -> &'static str {
    option_env!("CARGO_BIN_EXE_ledgerful").unwrap_or("target/debug/ledgerful")
}

fn setup_adr_cli_repo() -> (
    tempfile::TempDir,
    camino::Utf8PathBuf,
    DirGuard,
    TempEnv,
    TempEnv,
) {
    let dir = tempdir().unwrap();
    setup_git_repo(dir.path());
    let root = Utf8Path::from_path(dir.path()).unwrap().to_path_buf();
    let cwd = DirGuard::from_utf8(&root);
    let home = TempEnv::set("HOME", dir.path().to_str().unwrap());
    let profile = TempEnv::set("USERPROFILE", dir.path().to_str().unwrap());
    execute_init(false, false).unwrap();
    (dir, root, cwd, home, profile)
}

fn commit_architecture_entry(root: &camino::Utf8Path) -> String {
    fs::create_dir_all(root.join("docs").as_std_path()).unwrap();
    fs::write(root.join("docs/arch.md").as_std_path(), "adr").unwrap();
    let db_path = root
        .join(".ledgerful")
        .join("state")
        .join("ledger.db")
        .into_std_path_buf();
    let mut storage = StorageManager::init(&db_path).unwrap();
    let mut manager = TransactionManager::new(
        &mut storage,
        root.as_std_path().to_path_buf(),
        Config::default(),
    );
    let tx_id = manager
        .start_change(TransactionRequest {
            category: Category::Architecture,
            entity: "docs/arch.md".to_string(),
            ..Default::default()
        })
        .unwrap();
    manager
        .commit_change(
            tx_id.clone(),
            CommitRequest {
                summary: "New system architecture".to_string(),
                reason: "Scalability requirements".to_string(),
                ..Default::default()
            },
            false,
        )
        .unwrap();
    tx_id
}

#[test]
#[serial(cwd, env)]
fn ledger_adr_export__update_status_accepted__disk_lifecycle() {
    let _ni = non_interactive();
    let (_dir, root, _cwd, _home, _profile) = setup_adr_cli_repo();
    let tx_id = commit_architecture_entry(&root);

    let first_out = root.join("adr-out-1");
    fs::create_dir_all(first_out.as_std_path()).unwrap();
    execute_ledger_adr(AdrSubcommands::Export {
        output: first_out.to_string(),
        days: None,
    })
    .expect("first export");
    let first = read_first_madr(first_out.as_std_path());
    assert!(
        first.contains("- **Status**: proposed"),
        "absent metadata defaults proposed: {first}"
    );
    assert!(first.contains("- **Change type**:"));

    execute_ledger_adr(AdrSubcommands::UpdateStatus {
        adr_id: tx_id,
        status: AdrStatus::Accepted,
    })
    .expect("update-status accepted");

    let second_out = root.join("adr-out-2");
    fs::create_dir_all(second_out.as_std_path()).unwrap();
    execute_ledger_adr(AdrSubcommands::Export {
        output: second_out.to_string(),
        days: None,
    })
    .expect("second export");
    let second = read_first_madr(second_out.as_std_path());
    assert!(
        second.contains("- **Status**: accepted"),
        "export must read update-status: {second}"
    );
    assert!(
        second.contains("- **Change type**:"),
        "change type line required: {second}"
    );
    assert!(
        !second.contains("- **Status**: MODIFY"),
        "change type must not occupy Status: {second}"
    );

    let list = Command::new(adr_bin())
        .args(["ledger", "adr", "list", "--json"])
        .current_dir(root.as_std_path())
        .output()
        .expect("adr list --json");
    assert!(list.status.success());
    let list_json = String::from_utf8_lossy(&list.stdout);
    assert!(
        list_json.contains("\"kind\":\"ledgerAdr\"")
            || list_json.contains("\"kind\": \"ledgerAdr\""),
        "0320 list keep-green: {list_json}"
    );
    assert!(list_json.contains("schemaVersion") || list_json.contains("\"schema_version\""));
}

#[test]
#[serial(cwd, env)]
fn ledger_adr_export__empty_set__banner_and_no_files() {
    let _ni = non_interactive();
    let (_dir, root, _cwd, _home, _profile) = setup_adr_cli_repo();
    let out = root.join("adr-empty");
    fs::create_dir_all(out.as_std_path()).unwrap();
    execute_ledger_adr(AdrSubcommands::Export {
        output: out.to_string(),
        days: None,
    })
    .expect("empty export succeeds");
    let leftover: Vec<_> = fs::read_dir(out.as_std_path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(
        leftover.is_empty(),
        "empty export must write no files: {leftover:?}"
    );
}

#[test]
#[serial(cwd, env)]
fn ledger_adr_export__linked_project__own_decisions_only() {
    let _ni = non_interactive();
    let (_dir, root, _cwd, _home, _profile) = setup_adr_cli_repo();
    commit_architecture_entry(&root);
    crate::common::insert_sibling_entry(
        root.join(".ledgerful/state/ledger.db").as_std_path(),
        "00000000-0000-4000-8000-0000000000a1",
        "ARCHITECTURE",
        "2099-01-01T00:00:00Z",
    );
    let out = root.join("adr-own");
    fs::create_dir_all(out.as_std_path()).unwrap();
    execute_ledger_adr(AdrSubcommands::Export {
        output: out.to_string(),
        days: None,
    })
    .expect("export");
    let names: Vec<String> = fs::read_dir(out.as_std_path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(names.len(), 1, "{names:?}");
    assert!(
        names[0].ends_with("new-system-architecture.md"),
        "{names:?}"
    );
}

#[test]
#[serial(cwd, env)]
fn ledger_adr_export__bogus_metadata_status__fails_closed() {
    let _ni = non_interactive();
    let (_dir, root, _cwd, _home, _profile) = setup_adr_cli_repo();
    let tx_id = commit_architecture_entry(&root);
    execute_ledger_adr(AdrSubcommands::UpdateStatus {
        adr_id: tx_id.clone(),
        status: AdrStatus::Accepted,
    })
    .expect("seed metadata row");

    let db_path = root
        .join(".ledgerful")
        .join("state")
        .join("ledger.db")
        .into_std_path_buf();
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    conn.execute(
        "UPDATE adr_metadata SET status = 'not-a-status' WHERE adr_id = ?1",
        [&tx_id],
    )
    .unwrap();
    drop(conn);

    let out = root.join("adr-bogus");
    fs::create_dir_all(out.as_std_path()).unwrap();
    let result = execute_ledger_adr(AdrSubcommands::Export {
        output: out.to_string(),
        days: None,
    });
    assert!(result.is_err(), "unknown stored status must fail export");
    let leftover: Vec<_> = fs::read_dir(out.as_std_path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(
        leftover.is_empty(),
        "fail-closed export must write nothing: {leftover:?}"
    );
}

#[test]
#[serial(cwd, env)]
fn soc2_zip_adr_md__uses_lifecycle_status() {
    let _ni = non_interactive();
    let (_dir, root, _cwd, _home, _profile) = setup_adr_cli_repo();
    let tx_id = commit_architecture_entry(&root);
    execute_ledger_adr(AdrSubcommands::UpdateStatus {
        adr_id: tx_id,
        status: AdrStatus::Accepted,
    })
    .expect("update-status");

    let layout = Layout::new(root.clone());
    let zip_bytes = generate_soc2_export(&layout).expect("soc2 zip");
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zip_bytes)).unwrap();
    let mut found = false;
    for i in 0..archive.len() {
        let mut file = archive.by_index(i).unwrap();
        let name = file.name().unwrap().to_string();
        if name.starts_with("adr/") && name.ends_with(".md") {
            let mut body = String::new();
            file.read_to_string(&mut body).unwrap();
            assert!(
                body.contains("- **Status**: accepted"),
                "{name} Status: {body}"
            );
            assert!(
                body.contains("- **Change type**:"),
                "{name} missing Change type: {body}"
            );
            found = true;
        }
    }
    assert!(found, "expected at least one adr/*.md in SOC2 zip");
}

fn read_first_madr(dir: &std::path::Path) -> String {
    let mut files: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "md"))
        .collect();
    files.sort();
    let path = files.first().expect("expected a MADR file");
    fs::read_to_string(path).unwrap()
}

fn adr_cli_db(root: &camino::Utf8Path) -> std::path::PathBuf {
    root.join(".ledgerful/state/ledger.db").into_std_path_buf()
}

fn commit_chore_entry(root: &camino::Utf8Path) -> String {
    fs::write(root.join("chore.md").as_std_path(), "chore").unwrap();
    let mut storage = StorageManager::init(&adr_cli_db(root)).unwrap();
    let mut manager = TransactionManager::new(
        &mut storage,
        root.as_std_path().to_path_buf(),
        Config::default(),
    );
    let tx_id = manager
        .start_change(TransactionRequest {
            category: Category::Chore,
            entity: "chore.md".to_string(),
            ..Default::default()
        })
        .unwrap();
    manager
        .commit_change(
            tx_id.clone(),
            CommitRequest {
                summary: "Tidy up".to_string(),
                reason: "Housekeeping".to_string(),
                ..Default::default()
            },
            false,
        )
        .unwrap();
    tx_id
}

fn adr_metadata_rows(root: &camino::Utf8Path) -> i64 {
    rusqlite::Connection::open(adr_cli_db(root))
        .unwrap()
        .query_row("SELECT COUNT(*) FROM adr_metadata", [], |row| row.get(0))
        .unwrap()
}

#[test]
#[serial(cwd, env)]
fn ledger_adr_commands__entry_that_is_no_decision__refused_and_unchanged() {
    let _ni = non_interactive();
    let (_dir, root, _cwd, _home, _profile) = setup_adr_cli_repo();
    let decision = commit_architecture_entry(&root);
    let chore = commit_chore_entry(&root);

    let refused = [
        AdrSubcommands::UpdateStatus {
            adr_id: chore.clone(),
            status: AdrStatus::Rejected,
        },
        AdrSubcommands::Review {
            adr_id: chore.clone(),
            message: None,
        },
        AdrSubcommands::Link {
            adr_id: decision.clone(),
            supersedes: chore.clone(),
        },
        AdrSubcommands::Link {
            adr_id: chore,
            supersedes: decision.clone(),
        },
        // A row number of the older list.
        AdrSubcommands::UpdateStatus {
            adr_id: "1".to_string(),
            status: AdrStatus::Rejected,
        },
    ];
    for command in refused {
        let error = execute_ledger_adr(command).expect_err("not a decision");
        let error = error.to_string();
        assert!(error.contains("ledger adr list"), "{error}");
    }
    assert_eq!(adr_metadata_rows(&root), 0);

    // Control: the ID as the list shows it.
    execute_ledger_adr(AdrSubcommands::UpdateStatus {
        adr_id: decision[..8].to_string(),
        status: AdrStatus::Accepted,
    })
    .expect("a decision");
    assert_eq!(adr_metadata_rows(&root), 1);
}

/// The list shows decisions of linked projects and synced devices too, so the
/// commands take them, by the ID that it shows.
#[test]
#[serial(cwd, env)]
fn ledger_adr_commands__linked_and_synced_decisions__accepted_as_listed() {
    let _ni = non_interactive();
    let (_dir, root, _cwd, _home, _profile) = setup_adr_cli_repo();
    let own = commit_architecture_entry(&root);
    let db = adr_cli_db(&root);
    let at = "2099-01-01T00:00:00Z";
    let linked = "00000000-0000-4000-8000-0000000000a1";
    let synced = "bbbbbbbb-0000-4000-8000-0000000000b2";
    let linked_chore = "cccccccc-0000-4000-8000-0000000000c3";
    crate::common::insert_sibling_entry(&db, linked, "ARCHITECTURE", at);
    crate::common::insert_synced_entry(&db, synced, "ARCHITECTURE", at);
    crate::common::insert_sibling_entry(&db, linked_chore, "IMPLEMENTATION", at);

    for (done, id) in [linked, synced].into_iter().enumerate() {
        execute_ledger_adr(AdrSubcommands::UpdateStatus {
            adr_id: id[..8].to_string(),
            status: AdrStatus::Accepted,
        })
        .expect("a listed decision");
        execute_ledger_adr(AdrSubcommands::Review {
            adr_id: id[..8].to_string(),
            message: None,
        })
        .expect("a listed decision");
        assert_eq!(adr_metadata_rows(&root), done as i64 + 1);
    }
    // Controls: an entry of the linked project that is no decision, alone and
    // as the second ID of a link.
    let refused = [
        AdrSubcommands::Review {
            adr_id: linked_chore[..8].to_string(),
            message: None,
        },
        AdrSubcommands::Link {
            adr_id: own,
            supersedes: linked_chore.to_string(),
        },
    ];
    for command in refused {
        let error = execute_ledger_adr(command).expect_err("not a decision");
        assert!(error.to_string().contains("ledger adr list"), "{error}");
    }
    assert_eq!(adr_metadata_rows(&root), 2);
}

#[test]
#[serial(cwd, env)]
fn graph_build__decision_without_metadata__is_proposed_and_has_its_transaction_node() {
    let _ni = non_interactive();
    let (_dir, root, _cwd, _home, _profile) = setup_adr_cli_repo();
    let decision = commit_architecture_entry(&root);
    // One of another device of this project counts as its own.
    let synced = "bbbbbbbb-0000-4000-8000-0000000000b2";
    crate::common::insert_synced_entry(
        &adr_cli_db(&root),
        synced,
        "ARCHITECTURE",
        "2099-01-01T00:00:00Z",
    );
    // Controls: no decision, and a decision of a linked project.
    commit_chore_entry(&root);
    crate::common::insert_sibling_entry(
        &adr_cli_db(&root),
        "00000000-0000-4000-8000-0000000000a1",
        "ARCHITECTURE",
        "2099-01-01T00:00:00Z",
    );

    let storage = StorageManager::init(&adr_cli_db(&root)).unwrap();
    let cozo = storage.cozo().expect("graph store");
    let adr = format!("urn:ledgerful:adr:{decision}");
    let tx_node = format!("urn:ledgerful:ledger_transaction:{decision}");
    let old_target = format!("urn:ledgerful:transaction:{decision}");
    // A store that was made again lacks the node of the commit, and an older
    // build left an edge to an id that no node has.
    cozo.run_script(&format!("?[id] <- [['{tx_node}']] :rm node {{id}}"))
        .unwrap();
    cozo.run_script(&format!(
        "?[source, target, relation, confidence, provenance_id] <- \
         [['{adr}', '{old_target}', 'governs', 1.0, 'full']] :put edge"
    ))
    .unwrap();

    ledgerful::index::graph_loader::build_native_graph(&storage, cozo, "full", &Config::default())
        .unwrap();

    let column = |script: &str| -> Vec<cozo::DataValue> {
        let rows = cozo.run_script(script).unwrap().rows;
        rows.into_iter().map(|mut row| row.remove(0)).collect()
    };
    let text = |value: &str| cozo::DataValue::Str(value.into());
    let mut expected = vec![text(&adr), text(&format!("urn:ledgerful:adr:{synced}"))];
    expected.sort();
    let mut found = column("?[id] := *node{id, category: 'adr'}");
    found.sort();
    assert_eq!(found, expected);
    let metadata = column(&format!(
        "?[metadata] := *node{{id, metadata}}, id = '{adr}'"
    ));
    assert!(format!("{metadata:?}").contains("proposed"), "{metadata:?}");
    assert_eq!(
        column(&format!(
            "?[target] := *edge{{source, target}}, source = '{adr}'"
        )),
        vec![text(&tx_node)]
    );
    assert_eq!(
        column(&format!("?[id] := *node{{id}}, id = '{tx_node}'")),
        vec![text(&tx_node)]
    );
}
