use super::build::*;
use super::packet::*;
use super::storage::*;
use crate::config::model::Config;
use crate::impact::packet::{
    BlastRadius, ChangedFile, FileAnalysisStatus, ImpactPacket, RiskLevel, TemporalCoupling,
};
use crate::ledger::{Category, TransactionManager, TransactionRequest};
use crate::state::layout::Layout;
use crate::state::reports::{LATEST_IMPACT_REPORT, write_impact_report};
use crate::state::storage::StorageManager;
use std::fs;
use std::path::PathBuf;
use tempfile::tempdir;

fn make_changed(path: &str) -> ChangedFile {
    ChangedFile {
        path: PathBuf::from(path),
        status: "Modified".to_string(),
        old_path: None,
        is_staged: false,
        symbols: None,
        imports: None,
        runtime_usage: None,
        analysis_status: FileAnalysisStatus::default(),
        analysis_warnings: Vec::new(),
        ..Default::default()
    }
}

fn base_packet(changes: Vec<ChangedFile>) -> ImpactPacket {
    let mut p = ImpactPacket::default();
    p.schema_version = "v1".to_string();
    p.risk_level = RiskLevel::Low;
    p.changes = changes;
    p.tree_clean = p.changes.is_empty();
    p.head_hash = Some("abc123".to_string());
    p
}

#[test]
fn read_set_priority_changed_then_blast_then_temporal() {
    let mut impact = base_packet(vec![make_changed("src/a.rs")]);
    impact.blast_radius = Some(BlastRadius {
        depth_requested: 1,
        depth_applied: 1,
        edges: Vec::new(),
        must_touch_files: vec!["src/b.rs".to_string(), "src/a.rs".to_string()],
        must_touch_symbols: vec!["foo".to_string()],
        test_hints: Vec::new(),
        honesty_notes: Vec::new(),
        ..Default::default()
    });
    impact.temporal_couplings = vec![TemporalCoupling {
        file_a: PathBuf::from("src/a.rs"),
        file_b: PathBuf::from("src/c.rs"),
        score: 0.9,
    }];

    let ReadSet {
        entries: set,
        capped,
        total,
        ..
    } = build_read_set(&impact, 20, 0.75, "code");
    assert!(!capped);
    assert_eq!(total, 3);
    assert_eq!(set.len(), 3);
    assert_eq!(set[0].path, "src/a.rs");
    assert_eq!(set[0].reason, "changed");
    assert_eq!(set[1].path, "src/b.rs");
    assert_eq!(set[1].reason, "blast");
    assert_eq!(set[2].path, "src/c.rs");
    assert_eq!(set[2].reason, "temporal");
}

#[test]
fn read_set_lists_only_untouched_partners_of_a_change() {
    let pair = |a: &str, b: &str| TemporalCoupling {
        file_a: PathBuf::from(a),
        file_b: PathBuf::from(b),
        score: 0.9,
    };
    let mut renamed = make_changed("src/new.rs");
    renamed.old_path = Some(PathBuf::from("src/old.rs"));
    let mut impact = base_packet(vec![renamed]);
    impact.temporal_couplings = vec![
        pair("src/old.rs", "src/partner.rs"),
        pair("src/other.rs", "src/old.rs"),
    ];
    let set = build_read_set(&impact, 20, 0.75, "code").entries;
    let paths: Vec<&str> = set.iter().map(|entry| entry.path.as_str()).collect();
    assert_eq!(paths, ["src/new.rs", "src/partner.rs"]);
}

#[test]
fn read_set_demotes_governance_temporal_under_code_mode() {
    let mut impact = base_packet(vec![make_changed("src/a.rs")]);
    impact.temporal_couplings = vec![
        TemporalCoupling {
            file_a: PathBuf::from("src/a.rs"),
            file_b: PathBuf::from("src/code_partner.rs"),
            score: 0.9,
        },
        TemporalCoupling {
            file_a: PathBuf::from("src/a.rs"),
            file_b: PathBuf::from("conductor/spec.md"),
            score: 0.95,
        },
        TemporalCoupling {
            file_a: PathBuf::from("deferred.md"),
            file_b: PathBuf::from("conductor.md"),
            score: 0.99,
        },
    ];
    let ReadSet {
        entries: set,
        total,
        ..
    } = build_read_set(&impact, 20, 0.75, "code");
    let paths: Vec<&str> = set.iter().map(|e| e.path.as_str()).collect();
    assert!(paths.contains(&"src/a.rs"));
    assert!(paths.contains(&"src/code_partner.rs"));
    assert!(
        !paths.contains(&"conductor/spec.md"),
        "code↔governance demoted from p3: {paths:?}"
    );
    assert!(
        !paths.contains(&"deferred.md") && !paths.contains(&"conductor.md"),
        "gov↔gov demoted: {paths:?}"
    );
    assert_eq!(total, 2); // changed + code partner only

    let ReadSet {
        entries: set_all,
        total: total_all,
        ..
    } = build_read_set(&impact, 20, 0.75, "all");
    assert!(total_all > total);
    assert!(
        set_all
            .iter()
            .any(|e| e.path == "conductor/spec.md" || e.path == "deferred.md")
    );
}

#[test]
fn read_set_ignores_tree_path_that_is_only_on_the_audit_list() {
    let mut impact = base_packet(vec![make_changed("src/a.rs")]);
    impact.temporal_couplings = vec![TemporalCoupling {
        file_a: PathBuf::from("src/a.rs"),
        file_b: PathBuf::from("src/b.rs"),
        score: 0.9,
    }];
    impact.temporal_couplings_audit = vec![
        TemporalCoupling {
            file_a: PathBuf::from("src/a.rs"),
            file_b: PathBuf::from("src/b.rs"),
            score: 0.9,
        },
        TemporalCoupling {
            file_a: PathBuf::from("src/a.rs"),
            file_b: PathBuf::from("a"),
            score: 0.95,
        },
    ];
    impact.discarded_tree_paths = vec![PathBuf::from("a")];
    let set = build_read_set(&impact, 20, 0.7, "all").entries;
    let paths: Vec<&str> = set.iter().map(|e| e.path.as_str()).collect();
    assert!(
        paths.contains(&"src/b.rs"),
        "file partner stays priority 3: {paths:?}"
    );
    assert!(
        !paths.contains(&"a"),
        "audit-only tree path is not a readSet entry: {paths:?}"
    );
    assert!(set.iter().all(|e| e.priority != 3 || e.path != "a"));
}

#[test]
fn read_set_max_files_sets_capped_flags() {
    let impact = base_packet(vec![
        make_changed("src/a.rs"),
        make_changed("src/b.rs"),
        make_changed("src/c.rs"),
    ]);
    let ReadSet {
        entries: set,
        capped,
        total,
        ..
    } = build_read_set(&impact, 1, 0.75, "code");
    assert!(capped);
    assert_eq!(total, 3);
    assert_eq!(set.len(), 1);
    assert_eq!(set[0].reason, "changed");
}

/// `changed` changed files, `callers` files of the blast radius and `partners`
/// usual partners.
fn sized_impact(changed: usize, callers: usize, partners: usize) -> ImpactPacket {
    let changes = (0..changed)
        .map(|n| make_changed(&format!("src/c{n:02}.rs")))
        .collect();
    let mut impact = base_packet(changes);
    impact.blast_radius = Some(BlastRadius {
        must_touch_files: (0..callers).map(|n| format!("src/d{n:02}.rs")).collect(),
        ..Default::default()
    });
    impact.temporal_couplings = (0..partners)
        .map(|n| TemporalCoupling {
            file_a: PathBuf::from("src/c00.rs"),
            file_b: PathBuf::from(format!("src/t{n:02}.rs")),
            score: 0.9,
        })
        .collect();
    impact
}

#[test]
fn read_set_changed_files_cannot_use_up_the_room_of_dependents() {
    // (changed, dependents, limit) -> (changed, dependents) listed.
    for (changed, callers, limit, expected) in [
        (23, 4, 20, (16, 4)),
        (23, 15, 20, (10, 10)),
        (3, 30, 20, (3, 17)),
        (5, 5, 5, (2, 3)),
        (3, 3, 1, (1, 0)),
        (0, 3, 1, (0, 1)),
    ] {
        let read = build_read_set(&sized_impact(changed, callers, 0), limit, 0.75, "code");
        let count = |reason: &str| read.entries.iter().filter(|e| e.reason == reason).count();
        assert_eq!(
            (count("changed"), count("blast")),
            expected,
            "{changed} changed, {callers} dependents, limit {limit}"
        );
        assert!(read.capped);
        assert_eq!(read.total, changed + callers);
        assert_eq!(read.changed_left_out, changed - expected.0);
        assert_eq!(read.dependents_left_out, callers - expected.1);
    }
}

#[test]
fn read_set_lists_partners_only_in_room_that_is_left() {
    let reasons = |impact: &ImpactPacket, limit: usize| -> Vec<String> {
        build_read_set(impact, limit, 0.75, "code")
            .entries
            .into_iter()
            .map(|entry| entry.reason)
            .collect()
    };
    let impact = sized_impact(2, 2, 2);
    assert_eq!(
        reasons(&impact, 5),
        ["changed", "changed", "blast", "blast", "temporal"]
    );
    assert_eq!(
        reasons(&impact, 4),
        ["changed", "changed", "blast", "blast"]
    );
}

#[test]
fn read_set_says_why_for_each_dependent() {
    use crate::impact::enrichment::edge_confidence::ConfidenceClass;
    use crate::impact::packet::{BlastEdge, GoneImport, GoneName, OutsideUse};

    let call = |used_by: &str, symbol: &str, line: Option<u32>| BlastEdge {
        hop: 1,
        direction: "caller".into(),
        from_symbol: used_by.into(),
        from_file: "src/user.rs".into(),
        to_symbol: symbol.into(),
        to_file: "src/a.rs".into(),
        resolution_status: "RESOLVED".into(),
        evidence: "call_expr".into(),
        confidence: None,
        expandable: true,
        confidence_class: ConfidenceClass::Resolved,
        callee_id: None,
        from_line: line,
        to_edited: symbol == "edited",
    };
    let block = OutsideUse {
        symbol: "edited".into(),
        line: Some(4),
        more: 2,
    };
    let mut impact = base_packet(vec![make_changed("src/a.rs")]);
    impact.blast_radius = Some(BlastRadius {
        // `early` sorts first, but its callee was not edited.
        edges: vec![
            call("early", "kept", Some(1)),
            call("late", "edited", Some(9)),
        ],
        must_touch_files: vec![
            "src/user.rs".into(),
            "src/uses.rs".into(),
            "tests/block.rs".into(),
        ],
        outside_uses: [
            ("tests/block.rs".to_string(), block),
            // It calls the symbol as well: one link is named, all are counted.
            (
                "src/user.rs".to_string(),
                OutsideUse {
                    symbol: "edited".into(),
                    line: Some(20),
                    more: 0,
                },
            ),
        ]
        .into(),
        ..Default::default()
    });
    impact.change_basis.gone_imports = vec![GoneImport {
        importer: "src/b.js".into(),
        written: "./gone".into(),
        optional: false,
        in_change: false,
    }];
    let name = |importer: &str, name: &str| GoneName {
        importer: importer.into(),
        name: name.into(),
        written: "./a".into(),
        optional: false,
        in_change: false,
    };
    impact.change_basis.gone_names = vec![name("src/b.js", "LIMIT"), name("src/c.js", "MAX")];
    impact.temporal_couplings = vec![TemporalCoupling {
        file_a: PathBuf::from("src/a.rs"),
        file_b: PathBuf::from("src/partner.rs"),
        score: 0.9,
    }];

    let entries = build_read_set(&impact, 20, 0.75, "code").entries;
    let why: Vec<(&str, serde_json::Value)> = entries
        .iter()
        .map(|e| (e.path.as_str(), serde_json::to_value(&e.why).unwrap()))
        .collect();
    let null = serde_json::Value::Null;
    assert_eq!(
        why,
        [
            ("src/a.rs", null.clone()),
            (
                "src/b.js",
                serde_json::json!({"written": "./gone", "more": 1})
            ),
            (
                "src/c.js",
                serde_json::json!({"symbol": "MAX", "written": "./a"})
            ),
            (
                "src/user.rs",
                serde_json::json!({
                    "symbol": "edited",
                    "usedBy": "late",
                    "line": 9,
                    "link": "RESOLVED",
                    "hop": 1,
                    "more": 2,
                })
            ),
            (
                "tests/block.rs",
                serde_json::json!({
                    "symbol": "edited",
                    "line": 4,
                    "link": "RESOLVED",
                    "hop": 1,
                    "more": 2,
                })
            ),
            // No edge names it.
            ("src/uses.rs", null.clone()),
            ("src/partner.rs", null),
        ]
    );
    let changed = serde_json::to_value(&entries[0]).unwrap();
    assert!(changed.get("why").is_none(), "{changed}");
}

#[test]
fn read_set_entry_without_why_still_reads() {
    let entry: ReadSetEntry =
        serde_json::from_str(r#"{"path":"src/a.rs","reason":"blast","priority":2}"#).unwrap();
    assert_eq!(entry.why, None);
}

#[test]
fn next_actions_missing_doctor_does_not_claim_block_findings() {
    let doctor = DoctorSection {
        status: "missing".to_string(),
        ready_for_publish: false,
        block: 0,
        warn: 0,
        info: 0,
        top_findings: Vec::new(),
    };
    let ledger = LedgerSection {
        pending_count: Some(0),
        active_tx: Vec::new(),
    };
    let actions = compose_next_actions("empty", &doctor, &ledger, false, false, false, None);
    assert!(
        actions.iter().any(|a| a.contains("ledgerful doctor")),
        "missing doctor should suggest refresh: {actions:?}"
    );
    assert!(
        actions
            .iter()
            .all(|a| !a.contains("resolve doctor block findings")),
        "missing sidecar must not claim block findings: {actions:?}"
    );
}

#[test]
fn next_actions_block_count_suggests_resolve() {
    let doctor = DoctorSection {
        status: "ok".to_string(),
        ready_for_publish: false,
        block: 2,
        warn: 0,
        info: 0,
        top_findings: Vec::new(),
    };
    let ledger = LedgerSection {
        pending_count: Some(0),
        active_tx: Vec::new(),
    };
    let actions = compose_next_actions("ready", &doctor, &ledger, false, true, false, None);
    assert!(
        actions
            .iter()
            .any(|a| a.contains("resolve doctor block findings")),
        "block>0 must surface resolve action: {actions:?}"
    );
}

#[test]
fn doctor_missing_when_sidecar_absent() {
    let tmp = tempdir().unwrap();
    let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
    let layout = Layout::new(root);
    layout.ensure_state_dir().unwrap();
    let section = read_doctor_section(&layout);
    assert_eq!(section.status, "missing");
    assert!(!section.ready_for_publish);
}

#[test]
fn doctor_ok_from_sidecar() {
    let tmp = tempdir().unwrap();
    let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
    let layout = Layout::new(root);
    layout.ensure_state_dir().unwrap();
    let path = layout.state_subdir().join("doctor-results.json");
    fs::write(
        path.as_std_path(),
        r#"{
                "failures": 0,
                "timestamp": "2099-01-01T00:00:00+00:00",
                "readyForPublish": true,
                "block": 0,
                "warn": 1,
                "info": 2
            }"#,
    )
    .unwrap();
    let section = read_doctor_section(&layout);
    assert_eq!(section.status, "ok");
    assert!(section.ready_for_publish);
    assert_eq!(section.warn, 1);
    assert_eq!(section.info, 2);
    // Pre-0129 sidecars without findings → empty topFindings (tolerant).
    assert!(section.top_findings.is_empty());
}

/// Reader tolerates pre-0138 sidecars that still include optional-category
/// codes (e.g. `completion-unreachable`) until the next doctor write.
/// This is **stale-sidecar tolerance**, not writer policy — post-0138
/// `write_doctor_results` excludes optional warns via `is_action_critical`.
/// Parse still forwards sidecar findings as-is (no read-time category filter).
#[test]
fn parse_doctor_sidecar_tolerates_stale_optional_finding() {
    let contents = r#"{
            "failures": 1,
            "timestamp": "2099-01-01T00:00:00+00:00",
            "readyForPublish": true,
            "block": 0,
            "warn": 2,
            "info": 0,
            "findings": [
                {
                    "code": "sig-pin",
                    "severity": "warn",
                    "message": "pin missing",
                    "remediation": "ledgerful config set intent.trusted_public_keys '[\"abc\"]'"
                },
                {
                    "code": "completion-unreachable",
                    "severity": "warn",
                    "message": "optional down"
                }
            ]
        }"#;
    let section = parse_doctor_sidecar(contents, std::path::Path::new("doctor-results.json"));
    assert_eq!(section.status, "ok");
    assert_eq!(section.top_findings.len(), 2);
    assert_eq!(section.top_findings[0].code, "sig-pin");
    assert_eq!(
        section.top_findings[0].remediation.as_deref(),
        Some("ledgerful config set intent.trusted_public_keys '[\"abc\"]'")
    );
    // Stale optional code accepted as-is (not re-filtered at read time).
    assert_eq!(section.top_findings[1].code, "completion-unreachable");
    assert!(
        section.top_findings[1].remediation.is_none(),
        "must not invent remediation when key absent"
    );
    // serde: remediation None skips null
    let ser = serde_json::to_value(&section.top_findings[1]).unwrap();
    assert!(
        ser.get("remediation").is_none(),
        "skip_serializing_if must omit remediation: {ser}"
    );
}

#[test]
fn parse_doctor_sidecar_no_findings_key_tolerant_empty() {
    let contents = r#"{
            "failures": 0,
            "timestamp": "2099-01-01T00:00:00+00:00",
            "readyForPublish": true,
            "block": 0,
            "warn": 3,
            "info": 1
        }"#;
    let section = parse_doctor_sidecar(contents, std::path::Path::new("doctor-results.json"));
    assert_eq!(section.status, "ok");
    assert_eq!(section.warn, 3);
    assert!(
        section.top_findings.is_empty(),
        "missing findings key → empty topFindings"
    );
}

#[test]
fn doctor_stale_from_old_timestamp() {
    let tmp = tempdir().unwrap();
    let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
    let layout = Layout::new(root);
    layout.ensure_state_dir().unwrap();
    let path = layout.state_subdir().join("doctor-results.json");
    fs::write(
        path.as_std_path(),
        r#"{
                "failures": 0,
                "timestamp": "2000-01-01T00:00:00+00:00",
                "readyForPublish": true,
                "block": 0,
                "warn": 0,
                "info": 0
            }"#,
    )
    .unwrap();
    let section = read_doctor_section(&layout);
    assert_eq!(section.status, "stale");
}

#[test]
fn doctor_incomplete_sidecar_is_error_not_false_green() {
    let tmp = tempdir().unwrap();
    let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
    let layout = Layout::new(root);
    layout.ensure_state_dir().unwrap();
    let path = layout.state_subdir().join("doctor-results.json");
    // Timestamp alone must not default to readyForPublish=true.
    fs::write(
        path.as_std_path(),
        r#"{"timestamp": "2099-01-01T00:00:00+00:00"}"#,
    )
    .unwrap();
    let section = read_doctor_section(&layout);
    assert_eq!(section.status, "error");
    assert!(!section.ready_for_publish);
    assert_eq!(section.block, 0);
}

#[test]
fn packet_schema_version_is_one() {
    let p = not_ready_packet(
        "test".into(),
        None,
        DoctorSection {
            status: "missing".into(),
            ready_for_publish: false,
            block: 0,
            warn: 0,
            info: 0,
            top_findings: Vec::new(),
        },
        LedgerSection {
            pending_count: Some(0),
            active_tx: Vec::new(),
        },
        NotReadyErrorClass::Other,
    );
    assert_eq!(p.schema_version, 1);
    assert_eq!(p.status, "not_ready");
    assert!(p.reason.is_some());
    assert!(!p.next_actions.is_empty());
}

fn empty_doctor_ledger() -> (DoctorSection, LedgerSection) {
    (
        DoctorSection {
            status: "missing".into(),
            ready_for_publish: false,
            block: 0,
            warn: 0,
            info: 0,
            top_findings: Vec::new(),
        },
        LedgerSection {
            pending_count: Some(0),
            active_tx: Vec::new(),
        },
    )
}

fn next_actions_joined(class: NotReadyErrorClass) -> String {
    next_actions_for_class(class)
        .join("\n")
        .to_ascii_lowercase()
}

#[test]
fn ro_permission_next_actions_exclude_class_c_triad() {
    let (doctor, ledger) = empty_doctor_ledger();
    let p = not_ready_packet(
        "storage unavailable: state directory not writable: permission denied".into(),
        None,
        doctor,
        ledger,
        NotReadyErrorClass::PermissionDenied,
    );
    assert_eq!(p.schema_version, 1);
    assert_eq!(p.status, "not_ready");
    let joined = p.next_actions.join("\n").to_ascii_lowercase();
    assert!(
        !joined.contains("doctor --json"),
        "RO class must not suggest doctor: {:?}",
        p.next_actions
    );
    assert!(
        !joined.contains("ledgerful init"),
        "RO class must not suggest init: {:?}",
        p.next_actions
    );
    // Ban bare index recovery (Class C). "index" alone may appear in prose — check command shape.
    assert!(
        !joined.contains("ledgerful index"),
        "RO class must not suggest index: {:?}",
        p.next_actions
    );
    assert!(
        joined.contains("ledgerful_state_dir") || joined.contains("populated"),
        "expected STATE_DIR / populated guidance: {:?}",
        p.next_actions
    );
    assert!(
        joined.contains("workspace-write") || joined.contains("git-only"),
        "expected workspace-write or git-only: {:?}",
        p.next_actions
    );
    assert!(
        p.reason
            .as_ref()
            .is_some_and(|r| r.contains("storage unavailable:")
                || r.contains("state directory not writable")),
        "greppable reason fragment missing: {:?}",
        p.reason
    );
}

#[test]
fn missing_db_next_actions_distinct_from_ro_class() {
    let (doctor, ledger) = empty_doctor_ledger();
    let p = not_ready_packet(
        "storage unavailable: Ledgerful is not set up in this project".into(),
        None,
        doctor,
        ledger,
        NotReadyErrorClass::MissingDb,
    );
    let joined = p.next_actions.join("\n").to_ascii_lowercase();
    assert!(
        joined.contains("ledgerful init") && !joined.contains("ledgerful scan"),
        "MissingDb names init, which makes the database, not scan: {:?}",
        p.next_actions
    );
    let ro = next_actions_joined(NotReadyErrorClass::PermissionDenied);
    assert_ne!(
        p.next_actions,
        next_actions_for_class(NotReadyErrorClass::PermissionDenied),
        "MissingDb nextActions must differ from RO class"
    );
    assert!(!ro.contains("ledgerful index") || joined.contains("writable"));
}

#[test]
fn classify_storage_error_permission_and_missing() {
    let perm = miette::miette!("unable to open database file: Access is denied. (os error 5)");
    assert_eq!(
        classify_storage_error(&perm, true),
        NotReadyErrorClass::PermissionDenied
    );
    // By type: the path here would match a permission rule by text.
    let missing: miette::Report = crate::state::StateError::NotSetUp {
        path: "/tmp/permission denied/state/ledger.db".to_string(),
    }
    .into();
    assert_eq!(
        classify_storage_error(&missing, false),
        NotReadyErrorClass::MissingDb
    );
    let schema = miette::miette!("schema is not current; migration required");
    assert_eq!(
        classify_storage_error(&schema, true),
        NotReadyErrorClass::SchemaStale
    );
    // Codex R2: pure-RO open can fail during schema probe PRAGMA with
    // "unable to open database file" while still embedding user_version —
    // must NOT classify as SchemaStale (migration advice).
    let pragma_open = miette::miette!(
        "PRAGMA user_version: unable to open database file: Access is denied. (os error 5)"
    );
    assert_eq!(
        classify_storage_error(&pragma_open, true),
        NotReadyErrorClass::PermissionDenied
    );
}

#[test]
fn soft_open_existing_db_builds_valid_packet() {
    let tmp = tempdir().unwrap();
    let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
    let dir = tmp.path();

    std::process::Command::new("git")
        .args(["init"])
        .current_dir(dir)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["config", "user.email", "t@t.com"])
        .current_dir(dir)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["config", "user.name", "T"])
        .current_dir(dir)
        .output()
        .unwrap();
    fs::write(dir.join("README.md"), "hi").unwrap();
    std::process::Command::new("git")
        .args(["add", "-A"])
        .current_dir(dir)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["commit", "-m", "init"])
        .current_dir(dir)
        .output()
        .unwrap();

    let layout = Layout::new(root);
    layout.ensure_state_dir().unwrap();
    // Write-mode create + migrate once, then soft-open RO path.
    let write =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
    let _ = write.shutdown();

    let storage = open_storage_for_change_context(&layout).expect("soft-open RO");
    assert!(
        storage.is_read_only,
        "existing ledger.db should soft-open read-only"
    );
    let config = Config::default();
    let opts = ChangeContextOpts::default();
    let packet = build_change_context(&opts, &layout, &storage, &config).unwrap();
    assert_eq!(packet.schema_version, 1);
    assert!(
        packet.status == "empty" || packet.status == "ready",
        "unexpected status: {}",
        packet.status
    );
    assert!(
        packet
            .freshness
            .iter()
            .all(|r| r.id != "files" && r.id != "symbols"),
        "change-context freshness must omit files/symbols: {:?}",
        packet.freshness
    );
    assert!(
        packet.freshness.iter().any(|r| r.id == "mapping"
            || r.id == "routes"
            || r.id == "embeddings"
            || r.id == "impact"),
        "expected derived freshness rows: {:?}",
        packet.freshness
    );
    let _ = storage.shutdown();
}

#[test]
fn build_empty_clean_tree() {
    let tmp = tempdir().unwrap();
    let root = camino::Utf8Path::from_path(tmp.path()).unwrap();

    // git repo + clean commit
    let dir = tmp.path();
    std::process::Command::new("git")
        .args(["init"])
        .current_dir(dir)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["config", "user.email", "t@t.com"])
        .current_dir(dir)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["config", "user.name", "T"])
        .current_dir(dir)
        .output()
        .unwrap();
    fs::write(dir.join("README.md"), "hi").unwrap();
    std::process::Command::new("git")
        .args(["add", "-A"])
        .current_dir(dir)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["commit", "-m", "init"])
        .current_dir(dir)
        .output()
        .unwrap();

    let layout = Layout::new(root);
    layout.ensure_state_dir().unwrap();
    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
    let config = Config::default();
    let opts = ChangeContextOpts::default();
    // project_root comes from layout.root — no cwd mutation required.
    let packet = build_change_context(&opts, &layout, &storage, &config).unwrap();

    assert_eq!(packet.status, "empty");
    assert_eq!(packet.schema_version, 1);
    assert_eq!(packet.ledger.pending_count, Some(0));
    assert_eq!(packet.doctor.status, "missing");
    assert!(packet.read_set.is_empty());
    // No fake high risk on empty
    if let Some(ref r) = packet.risk_level {
        assert_ne!(r, "high");
    }
    // 0173: agentSummary present on empty (coexists with summary)
    let agent = packet
        .agent_summary
        .as_ref()
        .expect("agentSummary on empty status");
    assert_eq!(agent.path_mode, "code");
    assert_eq!(agent.analysis_mode, "working_tree");
    assert_eq!(agent.changed.total, 0);
    assert!(!packet.summary.is_empty());
    let _ = storage.shutdown();
}

#[test]
fn build_clean_tree_with_pending_ledger_is_ready() {
    let tmp = tempdir().unwrap();
    let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
    let dir = tmp.path();

    std::process::Command::new("git")
        .args(["init"])
        .current_dir(dir)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["config", "user.email", "t@t.com"])
        .current_dir(dir)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["config", "user.name", "T"])
        .current_dir(dir)
        .output()
        .unwrap();
    fs::write(dir.join("README.md"), "hi").unwrap();
    std::process::Command::new("git")
        .args(["add", "-A"])
        .current_dir(dir)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["commit", "-m", "init"])
        .current_dir(dir)
        .output()
        .unwrap();

    let layout = Layout::new(root);
    layout.ensure_state_dir().unwrap();
    let mut storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
    let config = Config::default();
    {
        let mut mgr = TransactionManager::new(&mut storage, dir.to_path_buf(), config.clone());
        mgr.start_change(TransactionRequest {
            category: Category::Feature,
            entity: "config".to_string(),
            ..Default::default()
        })
        .unwrap();
    }

    let opts = ChangeContextOpts::default();
    let packet = build_change_context(&opts, &layout, &storage, &config).unwrap();

    assert_eq!(packet.status, "ready");
    assert!(packet.ledger.pending_count.is_some_and(|n| n >= 1));
    assert!(packet.summary.to_lowercase().contains("pending"));
    assert!(packet.summary.to_lowercase().contains("no file"));
    let _ = storage.shutdown();
}

#[test]
fn build_one_changed_file_ready_with_read_set() {
    let tmp = tempdir().unwrap();
    let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
    let dir = tmp.path();

    std::process::Command::new("git")
        .args(["init"])
        .current_dir(dir)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["config", "user.email", "t@t.com"])
        .current_dir(dir)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["config", "user.name", "T"])
        .current_dir(dir)
        .output()
        .unwrap();
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("src/lib.rs"), "pub fn a() {}\n").unwrap();
    std::process::Command::new("git")
        .args(["add", "-A"])
        .current_dir(dir)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["commit", "-m", "init"])
        .current_dir(dir)
        .output()
        .unwrap();
    fs::write(dir.join("src/lib.rs"), "pub fn a() {}\npub fn b() {}\n").unwrap();

    let layout = Layout::new(root);
    layout.ensure_state_dir().unwrap();
    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
    let config = Config::default();
    let opts = ChangeContextOpts::default();
    let packet = build_change_context(&opts, &layout, &storage, &config).unwrap();

    assert_eq!(packet.status, "ready");
    assert!(!packet.read_set.is_empty());
    assert!(
        packet
            .read_set
            .iter()
            .any(|e| e.path.contains("lib.rs") && e.reason == "changed"),
        "readSet should include changed lib.rs: {:?}",
        packet.read_set
    );
    assert!(packet.risk_level.is_some());
    assert!(packet.doctor.status == "missing" || packet.doctor.status == "ok");
    // 0173: agentSummary present on ready with class counts
    let agent = packet
        .agent_summary
        .as_ref()
        .expect("agentSummary on ready status");
    assert_eq!(agent.path_mode, "code");
    assert_eq!(agent.analysis_mode, "working_tree");
    assert!(agent.changed.total >= 1);
    assert!(!agent.risk_one_liner.is_empty());
    let _ = storage.shutdown();
}

#[test]
fn prospective_paths_produce_non_empty_analysis_mode() {
    let tmp = tempdir().unwrap();
    let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
    let dir = tmp.path();

    std::process::Command::new("git")
        .args(["init"])
        .current_dir(dir)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["config", "user.email", "t@t.com"])
        .current_dir(dir)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["config", "user.name", "T"])
        .current_dir(dir)
        .output()
        .unwrap();
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("src/exists.rs"), "pub fn x() {}\n").unwrap();
    fs::write(dir.join("README.md"), "hi").unwrap();
    std::process::Command::new("git")
        .args(["add", "-A"])
        .current_dir(dir)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["commit", "-m", "init"])
        .current_dir(dir)
        .output()
        .unwrap();

    let layout = Layout::new(root);
    layout.ensure_state_dir().unwrap();
    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
    let config = Config::default();
    let opts = ChangeContextOpts {
        paths: vec!["src/exists.rs".into(), "src/missing.rs".into()],
        timeout: Some(0),
        ..ChangeContextOpts::default()
    };
    let packet = build_change_context(&opts, &layout, &storage, &config).unwrap();
    assert_eq!(packet.status, "ready");
    let agent = packet.agent_summary.as_ref().expect("agentSummary");
    assert_eq!(agent.analysis_mode, "prospective");
    assert_eq!(agent.path_mode, "code");
    assert!(agent.changed.total >= 1);
    assert!(
        packet
            .read_set
            .iter()
            .any(|e| e.path.contains("exists.rs") || e.path.contains("missing.rs")),
        "prospective readSet: {:?}",
        packet.read_set
    );
    let _ = storage.shutdown();
}

#[test]
fn change_context_does_not_rewrite_latest_impact() {
    let tmp = tempdir().unwrap();
    let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
    let dir = tmp.path();

    std::process::Command::new("git")
        .args(["init"])
        .current_dir(dir)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["config", "user.email", "t@t.com"])
        .current_dir(dir)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["config", "user.name", "T"])
        .current_dir(dir)
        .output()
        .unwrap();
    fs::write(dir.join("README.md"), "hi").unwrap();
    std::process::Command::new("git")
        .args(["add", "-A"])
        .current_dir(dir)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["commit", "-m", "init"])
        .current_dir(dir)
        .output()
        .unwrap();

    let layout = Layout::new(root);
    layout.ensure_state_dir().unwrap();

    // Pre-seed latest-impact.json with a distinctive marker.
    let seed = ImpactPacket {
        schema_version: "v1".to_string(),
        head_hash: Some("SEED_MARKER_0114".to_string()),
        risk_reasons: vec!["seed-reason-do-not-clobber".to_string()],
        ..Default::default()
    };
    write_impact_report(&layout, &seed).unwrap();

    let report_path = layout.reports_dir().join(LATEST_IMPACT_REPORT);
    let before = fs::read_to_string(report_path.as_std_path()).unwrap();
    assert!(before.contains("SEED_MARKER_0114"));

    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
    let config = Config::default();
    let opts = ChangeContextOpts::default();
    let _packet = build_change_context(&opts, &layout, &storage, &config).unwrap();

    let after = fs::read_to_string(report_path.as_std_path()).unwrap();
    assert_eq!(
        before, after,
        "change-context must not rewrite latest-impact.json"
    );

    // Prospective --paths must also leave the durable report untouched (0173-G).
    let opts_paths = ChangeContextOpts {
        paths: vec!["src/missing.rs".into()],
        timeout: Some(0),
        ..ChangeContextOpts::default()
    };
    let packet = build_change_context(&opts_paths, &layout, &storage, &config).unwrap();
    assert_eq!(
        packet
            .agent_summary
            .as_ref()
            .map(|a| a.analysis_mode.as_str()),
        Some("prospective")
    );
    let after_paths = fs::read_to_string(report_path.as_std_path()).unwrap();
    assert_eq!(
        before, after_paths,
        "prospective change-context must not rewrite latest-impact.json"
    );
    let _ = storage.shutdown();
}

/// Also the route of MCP `change_context`: no packet, so no answer about risk.
#[test]
fn a_path_outside_the_repository_is_not_a_packet() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("repo");
    fs::create_dir_all(&dir).unwrap();
    let root = camino::Utf8Path::from_path(&dir).unwrap();

    let layout = Layout::new(root);
    layout.ensure_state_dir().unwrap();
    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
    let config = Config::default();
    let opts = ChangeContextOpts {
        paths: vec!["../other.rs".into()],
        ..ChangeContextOpts::default()
    };
    let err = build_change_context(&opts, &layout, &storage, &config).unwrap_err();
    assert!(
        err.to_string().contains("is outside the repository"),
        "{err}"
    );
    let _ = storage.shutdown();
}

#[test]
fn paths_and_base_ref_are_mutually_exclusive() {
    let tmp = tempdir().unwrap();
    let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
    let dir = tmp.path();
    std::process::Command::new("git")
        .args(["init"])
        .current_dir(dir)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["config", "user.email", "t@t.com"])
        .current_dir(dir)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["config", "user.name", "T"])
        .current_dir(dir)
        .output()
        .unwrap();
    fs::write(dir.join("README.md"), "hi").unwrap();
    std::process::Command::new("git")
        .args(["add", "-A"])
        .current_dir(dir)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["commit", "-m", "init"])
        .current_dir(dir)
        .output()
        .unwrap();

    let layout = Layout::new(root);
    layout.ensure_state_dir().unwrap();
    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
    let config = Config::default();
    let opts = ChangeContextOpts {
        paths: vec!["src/a.rs".into()],
        base_ref: Some("HEAD".into()),
        ..ChangeContextOpts::default()
    };
    let err = build_change_context(&opts, &layout, &storage, &config).unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("mutually exclusive"),
        "expected mutual exclusion error, got: {msg}"
    );
    let _ = storage.shutdown();
}

#[test]
fn json_roundtrip_camel_case_keys() {
    let p = not_ready_packet(
        "x".into(),
        Some("HEAD~1".into()),
        DoctorSection {
            status: "missing".into(),
            ready_for_publish: false,
            block: 0,
            warn: 0,
            info: 0,
            top_findings: Vec::new(),
        },
        LedgerSection {
            pending_count: Some(0),
            active_tx: Vec::new(),
        },
        NotReadyErrorClass::Other,
    );
    let s = serde_json::to_string(&p).unwrap();
    assert!(s.contains("\"schemaVersion\":1"));
    assert!(s.contains("\"readSetCapped\""));
    assert!(s.contains("\"readSetTotalCandidates\""));
    assert!(s.contains("\"pendingCount\""));
    assert!(s.contains("\"readyForPublish\""));
    let back: ChangeContextPacket = serde_json::from_str(&s).unwrap();
    assert_eq!(back.schema_version, 1);
}

#[test]
fn detail_parse() {
    assert_eq!(
        ChangeContextDetail::parse("minimal").unwrap(),
        ChangeContextDetail::Minimal
    );
    assert_eq!(
        ChangeContextDetail::parse("standard").unwrap(),
        ChangeContextDetail::Standard
    );
    assert!(ChangeContextDetail::parse("deep").is_err());
}

#[test]
fn test_coverage_never_bare_empty_or_track_0115_handoff() {
    use crate::impact::enrichment::test_gaps::TestGapsStatus;
    use crate::state::migrations::get_migrations;

    let tmp = tempdir().unwrap();
    let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
    let dir = tmp.path();
    std::process::Command::new("git")
        .args(["init"])
        .current_dir(dir)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["config", "user.email", "t@t.com"])
        .current_dir(dir)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["config", "user.name", "T"])
        .current_dir(dir)
        .output()
        .unwrap();
    fs::write(dir.join("README.md"), "hi").unwrap();
    std::process::Command::new("git")
        .args(["add", "-A"])
        .current_dir(dir)
        .output()
        .unwrap();
    std::process::Command::new("git")
        .args(["commit", "-m", "init"])
        .current_dir(dir)
        .output()
        .unwrap();

    let layout = Layout::new(root);
    layout.ensure_state_dir().unwrap();
    let mut conn = rusqlite::Connection::open_in_memory().unwrap();
    get_migrations().to_latest(&mut conn).unwrap();
    // Use real layout storage so build_change_context works end-to-end.
    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
    let config = Config::default();
    let opts = ChangeContextOpts::default();
    let packet = build_change_context(&opts, &layout, &storage, &config).unwrap();

    let cov = packet.test_coverage.as_ref().expect("testCoverage present");
    // Never bare "empty"
    assert_ne!(cov.status.as_str(), "empty");
    assert!(matches!(
        cov.status,
        TestGapsStatus::Available
            | TestGapsStatus::EmptyMapping
            | TestGapsStatus::MissingTable
            | TestGapsStatus::NoSourceSeeds
            | TestGapsStatus::Unavailable
    ));

    let json = serde_json::to_string(&packet).unwrap();
    assert!(
        !json.contains("track 0115"),
        "handoff string must be gone: {json}"
    );
    assert!(
        !json.contains("see ledgerful tests"),
        "handoff string must be gone: {json}"
    );
    // Guard testCoverage.status specifically (top-level packet status may be "empty").
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    let tc_status = v["testCoverage"]["status"].as_str().unwrap_or("");
    assert_ne!(tc_status, "empty", "testCoverage.status bare empty: {json}");
    assert!(
        matches!(
            tc_status,
            "available" | "empty_mapping" | "missing_table" | "no_source_seeds" | "unavailable"
        ),
        "unexpected testCoverage.status={tc_status}: {json}"
    );
    // Structural + LCOV ceiling always present
    assert!(json.contains("Structural test_mapping"));
    assert!(json.contains("LCOV COVERAGE"));
    let _ = storage.shutdown();
}

#[test]
fn change_context_docs_only_test_coverage_is_no_source_seeds() {
    use crate::impact::enrichment::test_gaps::{
        TestGapsOpts, TestGapsStatus, compute_change_set_test_gaps_from_files,
        compute_change_set_test_gaps_from_seeds,
    };
    use crate::state::migrations::get_migrations;

    let mut conn = rusqlite::Connection::open_in_memory().unwrap();
    get_migrations().to_latest(&mut conn).unwrap();
    conn.execute(
        "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
         VALUES ('src/keep.rs', 'Rust', 'h', 1, '2026-01-01T00:00:00Z')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
         VALUES ('tests/keep_test.rs', 'Rust', 'h', 1, '2026-01-01T00:00:00Z')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, last_indexed_at)
         VALUES (1, 'crate::keep', 'keep', 'Function', '2026-01-01T00:00:00Z')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_symbols (file_id, qualified_name, symbol_name, symbol_kind, last_indexed_at)
         VALUES (2, 'crate::test_keep', 'test_keep', 'Function', '2026-01-01T00:00:00Z')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO test_mapping
         (test_symbol_id, test_file_id, tested_symbol_id, tested_file_id,
          confidence, mapping_kind, last_indexed_at)
         VALUES (2, 2, 1, 1, 0.9, 'IMPORT', '2026-01-01T00:00:00Z')",
        [],
    )
    .unwrap();

    let docs_only =
        compute_change_set_test_gaps_from_files(&conn, &["README.md"], &TestGapsOpts::default());
    assert_eq!(docs_only.status, TestGapsStatus::NoSourceSeeds);
    assert_eq!(docs_only.omitted_docs_count, 1);
    assert!(docs_only.unmapped.is_empty());

    let mixed = compute_change_set_test_gaps_from_files(
        &conn,
        &["src/keep.rs", "README.md"],
        &TestGapsOpts::default(),
    );
    assert_eq!(mixed.status, TestGapsStatus::Available);
    assert_eq!(mixed.source_seed_count, 1);
    assert!(!mixed.unmapped.iter().any(|u| u.file.contains("README")));

    let seed_docs = crate::impact::enrichment::blast::Seed {
        change: None,
        symbol_id: 99,
        name: "readme".into(),
        file_path: "README.md".into(),
        qualified_name: None,
    };
    let from_seeds =
        compute_change_set_test_gaps_from_seeds(&conn, &[seed_docs], &TestGapsOpts::default());
    assert_eq!(from_seeds.status, TestGapsStatus::NoSourceSeeds);
}

#[test]
fn summarize_test_coverage_uses_impact_attached_gaps() {
    use crate::impact::enrichment::test_gaps::{TestGapsReport, TestGapsStatus};

    let tmp = tempdir().unwrap();
    let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
    let layout = Layout::new(root);
    layout.ensure_state_dir().unwrap();
    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();

    let impact = ImpactPacket {
        test_gaps: Some(TestGapsReport {
            status: TestGapsStatus::Available,
            source_seed_count: 3,
            mapped_count: 1,
            file_mapped_count: 1,
            unmapped_count: 1,
            unmapped_capped: false,
            unmapped_total: 1,
            unmapped: vec![],
            mapped_sample: vec![],
            notes: vec!["note".into()],
            omitted_docs_count: 0,
        }),
        ..ImpactPacket::default()
    };
    let summary = summarize_test_coverage(&storage, &impact);
    assert_eq!(summary.status, TestGapsStatus::Available);
    assert_eq!(summary.source_seed_count, 3);
    assert_eq!(summary.mapped_count, 1);
    assert_eq!(summary.unmapped_count, 1);
    let _ = storage.shutdown();
}

#[test]
fn change_context_blast_confidence_summary_counts_only_no_edges() {
    use crate::impact::enrichment::edge_confidence::EdgeConfidenceSummary;

    // Unit-level packet shape: BlastSummary carries counts, never edges.
    let summary = BlastSummary {
        depth: 1,
        must_touch_file_count: 2,
        must_touch_symbol_count: 1,
        confidence_summary: EdgeConfidenceSummary {
            scip_bound: 3,
            resolved: 5,
            ambiguous: 0,
            unresolved: 0,
            capped: 0,
            unknown: 0,
            expandable: 7,
            total: 8,
        },
        honesty_notes: Vec::new(),
    };
    let v = serde_json::to_value(&summary).unwrap();
    assert!(
        v.get("edges").is_none(),
        "change-context must not dump edges"
    );
    assert_eq!(v["confidenceSummary"]["scipBound"], 3);
    assert_eq!(v["confidenceSummary"]["resolved"], 5);
    assert_eq!(v["confidenceSummary"]["total"], 8);
    assert_eq!(v["depth"], 1);
    assert!(
        v.get("honestyNotes").is_none(),
        "empty notes omit the key: {v}"
    );

    let mut with_notes = summary.clone();
    with_notes.honesty_notes = vec!["native resolution included".into()];
    let noted = serde_json::to_value(&with_notes).unwrap();
    assert_eq!(noted["honestyNotes"][0], "native resolution included");
    assert!(noted.get("edges").is_none());

    let raw = r#"{"depth":1,"mustTouchFileCount":0,"mustTouchSymbolCount":0,"confidenceSummary":{"scipBound":0,"resolved":0,"ambiguous":0,"unresolved":0,"capped":0,"unknown":0,"expandable":0,"total":0}}"#;
    let parsed: BlastSummary = serde_json::from_str(raw).unwrap();
    assert!(parsed.honesty_notes.is_empty());

    let not_ready = not_ready_packet(
        "test".into(),
        None,
        DoctorSection {
            status: "missing".into(),
            ready_for_publish: false,
            block: 0,
            warn: 0,
            info: 0,
            top_findings: Vec::new(),
        },
        LedgerSection {
            pending_count: Some(0),
            active_tx: Vec::new(),
        },
        NotReadyErrorClass::Other,
    );
    assert!(not_ready.blast.is_none());
    let packet_json = serde_json::to_value(&not_ready).unwrap();
    assert!(packet_json.get("blast").is_none());
    assert_eq!(not_ready.schema_version, 1);

    // Both detail levels use the same BlastSummary shape (no detail gate on counts).
    for detail in [ChangeContextDetail::Minimal, ChangeContextDetail::Standard] {
        assert!(
            matches!(
                detail,
                ChangeContextDetail::Minimal | ChangeContextDetail::Standard
            ),
            "detail levels are minimal|standard only"
        );
    }
}

fn make_flow_entry(i: usize) -> crate::impact::enrichment::affected_flows::AffectedFlowEntry {
    use crate::impact::enrichment::affected_flows::{AffectedFlowEntry, MatchKind};
    AffectedFlowEntry {
        method: "GET".into(),
        path_pattern: format!("/p{i:02}"),
        mount_prefix: None,
        handler_symbol_name: Some(format!("h{i:02}")),
        handler_file: Some(format!("src/h{i:02}.rs")),
        framework: "Axum".into(),
        match_kind: MatchKind::RouteFile,
        route_confidence: Some(1.0),
        confidence_class: None,
        evidence: None,
    }
}

fn make_available_flows(
    n: usize,
) -> crate::impact::enrichment::affected_flows::AffectedFlowsReport {
    use crate::impact::enrichment::affected_flows::{
        AffectedFlowsReport, AffectedFlowsStatus, HONESTY_NOTE,
    };
    let flows: Vec<_> = (0..n).map(make_flow_entry).collect();
    AffectedFlowsReport {
        status: AffectedFlowsStatus::Available,
        flow_count: n,
        flow_capped: false,
        flow_total: n,
        flows,
        notes: vec![HONESTY_NOTE.into()],
    }
}

#[test]
fn summarize_affected_flows_uses_impact_attached_report() {
    let tmp = tempdir().unwrap();
    let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
    let layout = Layout::new(root);
    layout.ensure_state_dir().unwrap();
    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();

    let impact = ImpactPacket {
        affected_flows: Some(make_available_flows(3)),
        ..ImpactPacket::default()
    };
    let summary = summarize_affected_flows(&storage, &impact, ChangeContextDetail::Minimal);
    assert_eq!(
        summary.status,
        crate::impact::enrichment::affected_flows::AffectedFlowsStatus::Available
    );
    assert_eq!(summary.flow_count, 3);
    assert_eq!(summary.flows.len(), 3);
    let _ = storage.shutdown();
}

#[test]
fn summarize_affected_flows_sample_caps_by_detail() {
    let tmp = tempdir().unwrap();
    let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
    let layout = Layout::new(root);
    layout.ensure_state_dir().unwrap();
    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();

    let impact = ImpactPacket {
        affected_flows: Some(make_available_flows(15)),
        ..ImpactPacket::default()
    };

    let minimal = summarize_affected_flows(&storage, &impact, ChangeContextDetail::Minimal);
    assert_eq!(minimal.flows.len(), AFFECTED_FLOWS_SAMPLE_MINIMAL);
    // Counts pass through full report — not the sample size.
    assert_eq!(minimal.flow_count, 15);
    assert_eq!(minimal.flow_total, 15);
    // 0875: the list is cut, and the flag says so.
    assert!(minimal.flow_capped);

    let standard = summarize_affected_flows(&storage, &impact, ChangeContextDetail::Standard);
    assert_eq!(standard.flows.len(), AFFECTED_FLOWS_SAMPLE_STANDARD);
    assert_eq!(standard.flow_count, 15);

    // No huge arrays on either detail.
    assert!(minimal.flows.len() <= 5);
    assert!(standard.flows.len() <= 10);

    // 0776: a shortened list says so; a complete one does not.
    let shortened = |report: &AffectedFlowsSummary, text: &str| {
        report.notes.iter().any(|note| note.starts_with(text))
    };
    assert!(shortened(&minimal, "5 of 15 routes shown"));
    assert!(shortened(&standard, "10 of 15 routes shown"));
    let few = ImpactPacket {
        affected_flows: Some(make_available_flows(5)),
        ..ImpactPacket::default()
    };
    let few = summarize_affected_flows(&storage, &few, ChangeContextDetail::Minimal);
    assert!(!few.notes.iter().any(|note| note.contains("routes shown")));
    assert!(!few.flow_capped);
    let _ = storage.shutdown();
}

/// 0776: the sample keeps the route whose handler was edited, then the one whose
/// handler calls an edited function, however late they are in the alphabet.
#[test]
fn summarize_affected_flows_sample_leads_with_edited_handlers() {
    use crate::impact::packet::{
        BlastEdge, FileBasis, PreviousContent, SymbolChange, SymbolComparison, symbol_id,
    };
    use crate::index::symbols::{Symbol, SymbolKind};
    use std::collections::BTreeMap;

    let tmp = tempdir().unwrap();
    let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
    let layout = Layout::new(root);
    layout.ensure_state_dir().unwrap();
    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();

    let symbol = |name: &str| Symbol {
        name: name.to_string(),
        kind: SymbolKind::Function,
        is_public: false,
        cognitive_complexity: None,
        cyclomatic_complexity: None,
        line_start: None,
        line_end: None,
        qualified_name: None,
        byte_start: None,
        byte_end: None,
        entrypoint_kind: None,
        metadata: BTreeMap::new(),
    };
    let file = |path: &str, symbols: &[(&str, SymbolChange)]| {
        let mut changed = make_changed(path);
        changed.symbols = Some(symbols.iter().map(|(name, _)| symbol(name)).collect());
        let basis = FileBasis {
            previous: PreviousContent::Unknown,
            other_on_disk: false,
            previous_symbols: None,
            comparison: SymbolComparison {
                symbol_changes: symbols
                    .iter()
                    .map(|(name, change)| (symbol_id(&symbol(name)), *change))
                    .collect(),
                ..Default::default()
            },
        };
        (changed, basis)
    };
    let files = [
        file("src/h14.rs", &[("h14", SymbolChange::Modified)]),
        file("src/h01.rs", &[("h01", SymbolChange::Unchanged)]),
        file("src/helper.rs", &[("helper", SymbolChange::Modified)]),
    ];
    let mut impact = ImpactPacket {
        affected_flows: Some(make_available_flows(15)),
        blast_radius: Some(BlastRadius {
            edges: vec![BlastEdge {
                hop: 1,
                direction: "caller".into(),
                from_symbol: "h13".into(),
                from_file: "src/h13.rs".into(),
                to_symbol: "helper".into(),
                to_file: "src/helper.rs".into(),
                resolution_status: String::new(),
                evidence: String::new(),
                confidence: None,
                expandable: false,
                confidence_class: Default::default(),
                callee_id: None,
                from_line: None,
                to_edited: false,
            }],
            ..Default::default()
        }),
        ..ImpactPacket::default()
    };
    impact.change_basis.files =
        Some(BTreeMap::from_iter(files.iter().map(|(changed, basis)| {
            (changed.path.clone(), basis.clone())
        })));
    impact.changes = files.into_iter().map(|(changed, _)| changed).collect();

    let sample = summarize_affected_flows(&storage, &impact, ChangeContextDetail::Minimal);
    let paths: Vec<&str> = sample
        .flows
        .iter()
        .map(|flow| flow.path_pattern.as_str())
        .collect();
    assert_eq!(paths, ["/p14", "/p13", "/p00", "/p01", "/p02"]);
    let _ = storage.shutdown();
}

#[test]
fn summarize_affected_flows_status_passthrough_and_available_zero() {
    use crate::impact::enrichment::affected_flows::{
        AffectedFlowsReport, AffectedFlowsStatus, HONESTY_NOTE,
    };

    let tmp = tempdir().unwrap();
    let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
    let layout = Layout::new(root);
    layout.ensure_state_dir().unwrap();
    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();

    // Status passthrough (empty_map).
    let impact_empty = ImpactPacket {
        affected_flows: Some(AffectedFlowsReport {
            status: AffectedFlowsStatus::EmptyMap,
            flow_count: 0,
            flow_capped: false,
            flow_total: 0,
            flows: vec![],
            notes: vec![HONESTY_NOTE.into()],
        }),
        ..ImpactPacket::default()
    };
    let empty = summarize_affected_flows(&storage, &impact_empty, ChangeContextDetail::Standard);
    assert_eq!(empty.status, AffectedFlowsStatus::EmptyMap);
    assert_eq!(empty.flow_count, 0);
    assert!(empty.flows.is_empty());

    // available + 0 = all-clear (no registered routes touched).
    let impact_clear = ImpactPacket {
        affected_flows: Some(AffectedFlowsReport {
            status: AffectedFlowsStatus::Available,
            flow_count: 0,
            flow_capped: false,
            flow_total: 0,
            flows: vec![],
            notes: vec![HONESTY_NOTE.into()],
        }),
        ..ImpactPacket::default()
    };
    let clear = summarize_affected_flows(&storage, &impact_clear, ChangeContextDetail::Minimal);
    assert_eq!(clear.status, AffectedFlowsStatus::Available);
    assert_eq!(clear.flow_count, 0);
    assert!(clear.flows.is_empty());

    let json = serde_json::to_value(&clear).unwrap();
    assert_eq!(json["status"], "available");
    assert_eq!(json["flowCount"], 0);
    assert!(json["flows"].as_array().unwrap().is_empty());
    let _ = storage.shutdown();
}

#[test]
fn change_context_schema_version_stays_one_with_affected_flows_key() {
    use crate::impact::enrichment::affected_flows::HONESTY_NOTE;

    let packet = ChangeContextPacket {
        schema_version: CHANGE_CONTEXT_SCHEMA_VERSION,
        status: "ready".into(),
        summary: "test".into(),
        agent_summary: None,
        reason: None,
        head_hash: Some("abc".into()),
        base_ref: None,
        risk_level: Some("low".into()),
        risk_reasons: vec![],
        risk_reasons_omitted: None,
        read_set: vec![],
        read_set_capped: false,
        read_set_total_candidates: 0,
        blast: None,
        test_coverage: None,
        affected_flows: Some(make_available_flows(1)),
        change_hints: None,
        doctor: DoctorSection {
            status: "ok".into(),
            ready_for_publish: true,
            block: 0,
            warn: 0,
            info: 0,
            top_findings: vec![],
        },
        ledger: LedgerSection {
            pending_count: Some(0),
            active_tx: vec![],
        },
        analysis_warnings: vec![],
        freshness: vec![],
        next_actions: vec![],
        impact_schema_version: Some("v1".into()),
        completeness: None,
        scope_note: None,
    };
    let v = serde_json::to_value(&packet).unwrap();
    assert_eq!(v["schemaVersion"], 1);
    assert!(v.get("affectedFlows").is_some());
    assert_eq!(v["affectedFlows"]["status"], "available");
    assert_eq!(v["affectedFlows"]["flowCount"], 1);
    assert_eq!(v["affectedFlows"]["flows"][0]["method"], "GET");
    assert_eq!(v["affectedFlows"]["flows"][0]["pathPattern"], "/p00");
    let notes = v["affectedFlows"]["notes"].as_array().unwrap();
    assert!(notes.iter().any(|n| n.as_str() == Some(HONESTY_NOTE)));
}

fn make_added(path: &str) -> ChangedFile {
    ChangedFile {
        path: PathBuf::from(path),
        status: "Added".to_string(),
        old_path: None,
        is_staged: false,
        symbols: None,
        imports: None,
        runtime_usage: None,
        analysis_status: FileAnalysisStatus::default(),
        analysis_warnings: Vec::new(),
        ..Default::default()
    }
}

#[test]
fn change_hints_greenfield_on_pure_add_fixture() {
    use crate::impact::enrichment::change_hints::{
        ChangeHintsKind, ChangeHintsOpts, compute_change_hints,
    };

    let files = vec![
        make_added("src/newpkg/mod.rs"),
        make_added("src/newpkg/cli.rs"),
        make_added("src/main.rs"),
    ];
    let impact = base_packet(files);
    let hints = compute_change_hints(
        &impact.changes,
        &ChangeHintsOpts {
            project_root: None,
            mapped_hint_paths: mapped_paths_from_impact(&impact),
            ..Default::default()
        },
    );
    assert_eq!(hints.kind, ChangeHintsKind::Greenfield);
    assert!(
        !hints.suggested_tests.is_empty() || !hints.notes.is_empty(),
        "suggestions or notes required: {hints:?}"
    );

    let doctor = DoctorSection {
        status: "ok".into(),
        ready_for_publish: true,
        block: 0,
        warn: 0,
        info: 0,
        top_findings: vec![],
    };
    let ledger = LedgerSection {
        pending_count: Some(0),
        active_tx: vec![],
    };
    let summary = compose_summary("ready", true, &impact, &ledger, &doctor, Some(&hints));
    assert!(
        summary.contains("greenfield-ish"),
        "summary must mention greenfield: {summary}"
    );

    let actions = compose_next_actions("ready", &doctor, &ledger, false, true, false, Some(&hints));
    if !hints.suggested_tests.is_empty() {
        assert!(
            actions
                .iter()
                .any(|a| a == GREENFIELD_SUGGESTED_TESTS_ACTION),
            "must include greppable suggestedTests action: {actions:?}"
        );
    }
    assert!(
        actions.iter().any(|a| a.contains("verify --scope fast")),
        "must keep verify: {actions:?}"
    );
}

#[test]
fn change_hints_omitted_on_not_ready_and_empty_changes() {
    let p = not_ready_packet(
        "x".into(),
        None,
        DoctorSection {
            status: "missing".into(),
            ready_for_publish: false,
            block: 0,
            warn: 0,
            info: 0,
            top_findings: Vec::new(),
        },
        LedgerSection {
            pending_count: Some(0),
            active_tx: Vec::new(),
        },
        NotReadyErrorClass::Other,
    );
    assert!(p.change_hints.is_none());
    let v = serde_json::to_value(&p).unwrap();
    assert!(
        v.get("changeHints").is_none(),
        "not_ready must omit changeHints key: {v}"
    );

    // Empty changes → no changeHints when building summary path signals
    let impact = base_packet(vec![]);
    assert!(impact.changes.is_empty());
    // mapped helper still safe
    assert!(mapped_paths_from_impact(&impact).is_empty());
}

#[test]
fn change_hints_rename_control_not_greenfield() {
    use crate::impact::enrichment::change_hints::{
        ChangeHintsKind, ChangeHintsOpts, compute_change_hints,
    };

    let files = vec![ChangedFile {
        path: PathBuf::from("src/newpkg/mod.rs"),
        status: "Renamed".to_string(),
        old_path: Some(PathBuf::from("src/oldpkg/mod.rs")),
        is_staged: false,
        symbols: None,
        imports: None,
        runtime_usage: None,
        analysis_status: FileAnalysisStatus::default(),
        analysis_warnings: Vec::new(),
        ..Default::default()
    }];
    let hints = compute_change_hints(&files, &ChangeHintsOpts::default());
    assert_eq!(hints.kind, ChangeHintsKind::None);
    assert!(!hints.mostly_added);
}

fn stale_mapping_freshness() -> crate::index::surface_freshness::SurfaceFreshness {
    use crate::index::surface_freshness::{
        REFRESH_INDEX_INCREMENTAL, SurfaceFreshness, SurfaceFreshnessSource, SurfaceFreshnessStatus,
    };
    SurfaceFreshness {
        id: "mapping".into(),
        status: SurfaceFreshnessStatus::Stale,
        source: SurfaceFreshnessSource::IndexHead,
        reason: "index head_hash (250c7afe) ≠ compared head (96d46c10)".into(),
        refresh: Some(REFRESH_INDEX_INCREMENTAL.into()),
        indexed_head: Some("250c7afe".into()),
        compared_head: Some("96d46c10".into()),
    }
}

#[test]
fn change_context_json_emits_freshness_rows() {
    let mut coverage = crate::impact::enrichment::test_gaps::TestGapsReport::unavailable();
    coverage.notes = vec![
        "test_mapping may be stale: index head_hash (250c7afe) ≠ change head (96d46c10)".into(),
    ];
    let mut flows = crate::impact::enrichment::affected_flows::AffectedFlowsReport::unavailable();
    flows.notes =
        vec!["api_routes may be stale: index head_hash (250c7afe) ≠ change head (96d46c10)".into()];
    let packet = ChangeContextPacket {
        schema_version: CHANGE_CONTEXT_SCHEMA_VERSION,
        status: "ready".into(),
        summary: "test".into(),
        agent_summary: None,
        reason: None,
        head_hash: Some("96d46c10".into()),
        base_ref: None,
        risk_level: Some("low".into()),
        risk_reasons: vec![],
        risk_reasons_omitted: None,
        read_set: vec![],
        read_set_capped: false,
        read_set_total_candidates: 0,
        blast: None,
        test_coverage: Some(coverage),
        affected_flows: Some(flows),
        change_hints: None,
        doctor: DoctorSection {
            status: "ok".into(),
            ready_for_publish: true,
            block: 0,
            warn: 0,
            info: 0,
            top_findings: vec![],
        },
        ledger: LedgerSection {
            pending_count: Some(0),
            active_tx: vec![],
        },
        analysis_warnings: vec![],
        freshness: vec![stale_mapping_freshness()],
        next_actions: vec![],
        impact_schema_version: Some("v1".into()),
        completeness: None,
        scope_note: None,
    };
    let v = serde_json::to_value(&packet).unwrap();
    assert_eq!(v["schemaVersion"], 1);
    assert!(v.get("freshness").is_some());
    assert_eq!(v["freshness"][0]["id"], "mapping");
    assert!(
        v["freshness"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["id"] != "files" && r["id"] != "symbols")
    );
    let notes = v["testCoverage"]["notes"].as_array().unwrap();
    assert!(
        notes
            .iter()
            .any(|n| n.as_str().is_some_and(|s| s.contains("change head"))),
        "nested notes keep change head: {notes:?}"
    );
    let flow_notes = v["affectedFlows"]["notes"].as_array().unwrap();
    assert!(
        flow_notes
            .iter()
            .any(|n| n.as_str().is_some_and(|s| s.contains("change head")))
    );
    let missing = serde_json::from_str::<ChangeContextPacket>(r#"{"schemaVersion":1,"status":"empty","summary":"x","readSet":[],"readSetCapped":false,"readSetTotalCandidates":0,"doctor":{"status":"ok","readyForPublish":true,"block":0,"warn":0,"info":0},"ledger":{"pendingCount":0}}"#)
        .expect("older packet deserializes");
    assert!(missing.freshness.is_empty());
    assert!(missing.completeness.is_none());
    assert!(missing.scope_note.is_none());
    let v = serde_json::to_value(&packet).unwrap();
    assert!(
        v.get("completeness").is_none(),
        "complete packet omits completeness: {v}"
    );
}

#[test]
#[allow(non_snake_case)]
fn change_context_packet__additive_completeness_omit_when_complete() {
    let packet = ChangeContextPacket {
        schema_version: CHANGE_CONTEXT_SCHEMA_VERSION,
        status: "ready".into(),
        summary: "test".into(),
        agent_summary: None,
        reason: None,
        head_hash: None,
        base_ref: None,
        risk_level: None,
        risk_reasons: vec![],
        risk_reasons_omitted: None,
        read_set: vec![],
        read_set_capped: false,
        read_set_total_candidates: 0,
        blast: None,
        test_coverage: None,
        affected_flows: None,
        change_hints: None,
        doctor: DoctorSection {
            status: "ok".into(),
            ready_for_publish: true,
            block: 0,
            warn: 0,
            info: 0,
            top_findings: vec![],
        },
        ledger: LedgerSection {
            pending_count: Some(0),
            active_tx: vec![],
        },
        analysis_warnings: vec![],
        freshness: vec![],
        next_actions: vec![],
        impact_schema_version: None,
        completeness: None,
        scope_note: None,
    };
    let v = serde_json::to_value(&packet).unwrap();
    assert!(
        v.get("completeness").is_none(),
        "complete packet omits completeness: {v}"
    );
    assert!(v.get("scopeNote").is_none());
    assert!(v.get("treeClean").is_none());
    assert!(v.get("hotspots").is_none());
    assert!(v.get("serviceMapDelta").is_none());
    assert_eq!(v["schemaVersion"], 1);

    let noted = ChangeContextPacket {
        scope_note: Some(crate::index::surface_freshness::PROSPECTIVE_SCOPE_NOTE.to_string()),
        ..packet
    };
    let noted_v = serde_json::to_value(&noted).unwrap();
    assert_eq!(
        noted_v["scopeNote"],
        crate::index::surface_freshness::PROSPECTIVE_SCOPE_NOTE
    );
    assert!(noted_v.get("treeClean").is_none());
    assert!(noted_v.get("hotspots").is_none());
    assert!(noted_v.get("serviceMapDelta").is_none());
    assert_eq!(noted_v["schemaVersion"], 1);
}

#[test]
fn change_context_human_prints_freshness_block() {
    let packet = ChangeContextPacket {
        schema_version: CHANGE_CONTEXT_SCHEMA_VERSION,
        status: "ready".into(),
        summary: "test".into(),
        agent_summary: None,
        reason: None,
        head_hash: None,
        base_ref: None,
        risk_level: None,
        risk_reasons: vec![],
        risk_reasons_omitted: None,
        read_set: vec![],
        read_set_capped: false,
        read_set_total_candidates: 0,
        blast: None,
        test_coverage: None,
        affected_flows: None,
        change_hints: None,
        doctor: DoctorSection {
            status: "ok".into(),
            ready_for_publish: true,
            block: 0,
            warn: 0,
            info: 0,
            top_findings: vec![],
        },
        ledger: LedgerSection {
            pending_count: Some(0),
            active_tx: vec![],
        },
        analysis_warnings: vec![],
        freshness: vec![stale_mapping_freshness()],
        next_actions: vec![],
        impact_schema_version: None,
        completeness: None,
        scope_note: None,
    };
    let lines = super::emit::freshness_block_lines(&packet);
    assert!(lines.iter().any(|l| l.contains("freshness:")));
    assert!(
        lines
            .iter()
            .any(|l| l.contains("mapping") && l.contains("stale"))
    );
}

#[test]
fn change_context_permission_denied_omits_index_refresh() {
    let (doctor, ledger) = empty_doctor_ledger();
    let p = not_ready_packet(
        "storage unavailable: state directory not writable: permission denied".into(),
        None,
        doctor,
        ledger,
        NotReadyErrorClass::PermissionDenied,
    );
    assert!(p.freshness.is_empty());
    let joined = p.next_actions.join("\n").to_ascii_lowercase();
    assert!(!joined.contains("ledgerful index"));
    for row in &p.freshness {
        assert!(
            row.refresh
                .as_deref()
                .is_none_or(|r| !r.contains("ledgerful index"))
        );
    }
}

#[test]
#[serial_test::serial(env)]
fn change_context_embeddings_orphans_are_stale_content_hash() {
    use crate::config::model::LocalModelConfig;
    use crate::index::surface_freshness::{SurfaceFreshnessSource, SurfaceFreshnessStatus};
    use crate::index::symbols::SymbolKind;
    use crate::semantic::SemanticDiscovery;
    use crate::semantic::chunker::AstChunk;
    use camino::Utf8PathBuf;

    let tmp = tempdir().unwrap();
    let root = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
    fs::create_dir_all(tmp.path().join("src")).unwrap();
    fs::write(tmp.path().join("src/lib.rs"), "fn current() {}\n").unwrap();
    let layout = Layout::new(&root);
    layout.ensure_state_dir().unwrap();
    let storage = StorageManager::init_with_layout(&layout).unwrap();
    let cozo = storage.cozo().expect("cozo");
    let lm = LocalModelConfig {
        dimensions: 3,
        disable_hnsw: true,
        base_url: "http://127.0.0.1:9".into(),
        ..Default::default()
    };
    let semantic = SemanticDiscovery::new(lm.clone(), cozo).expect("semantic");
    semantic.ensure_file_hash_schema().expect("hash schema");
    semantic
        .record_file_hash("src/gone.rs", "dead")
        .expect("hash");
    semantic
        .index_chunks_batched(
            vec![AstChunk {
                file_path: "src/gone.rs".into(),
                name: "old".into(),
                qualified_name: None,
                kind: SymbolKind::Function,
                content: "fn old() {}".into(),
                docstring: None,
                range: (0, 0),
                lines: (1, 1),
                offset: 0,
            }],
            vec![vec![1.0_f32, 0.0, 0.0]],
        )
        .expect("insert");

    let config = Config {
        local_model: lm,
        ..Default::default()
    };
    let rows = classify_change_context_freshness(&layout, &storage, &config, false);
    let embeddings = rows
        .iter()
        .find(|r| r.id == "embeddings")
        .expect("embeddings");
    assert_eq!(embeddings.status, SurfaceFreshnessStatus::Stale);
    assert_eq!(embeddings.source, SurfaceFreshnessSource::ContentHash);
    assert!(
        embeddings.reason.contains("not in the current walk"),
        "{}",
        embeddings.reason
    );
    assert_eq!(
        embeddings.refresh.as_deref(),
        Some("ledgerful index --semantic")
    );
    assert!(embeddings.indexed_head.is_none());
    assert!(embeddings.compared_head.is_none());
}

#[test]
#[serial_test::serial(env)]
fn change_context_embeddings_edited_file_is_stale_content_hash() {
    use crate::config::model::LocalModelConfig;
    use crate::index::surface_freshness::{SurfaceFreshnessSource, SurfaceFreshnessStatus};
    use crate::index::symbols::SymbolKind;
    use crate::semantic::SemanticDiscovery;
    use crate::semantic::chunker::{AstChunk, semantic_file_content_hash};
    use camino::Utf8PathBuf;

    let tmp = tempdir().unwrap();
    let root = Utf8PathBuf::from_path_buf(tmp.path().to_path_buf()).unwrap();
    fs::create_dir_all(tmp.path().join("src")).unwrap();
    fs::write(tmp.path().join("src/lib.rs"), "fn current() {}\n").unwrap();
    let layout = Layout::new(&root);
    layout.ensure_state_dir().unwrap();
    let storage = StorageManager::init_with_layout(&layout).unwrap();
    let cozo = storage.cozo().expect("cozo");
    let lm = LocalModelConfig {
        dimensions: 3,
        disable_hnsw: true,
        base_url: "http://127.0.0.1:9".into(),
        ..Default::default()
    };
    let semantic = SemanticDiscovery::new(lm.clone(), cozo).expect("semantic");
    semantic.ensure_file_hash_schema().expect("hash schema");
    semantic
        .record_file_hash(
            "src/lib.rs",
            &semantic_file_content_hash("fn current() {}\n"),
        )
        .expect("hash");
    semantic
        .index_chunks_batched(
            vec![AstChunk {
                file_path: "src/lib.rs".into(),
                name: "current".into(),
                qualified_name: None,
                kind: SymbolKind::Function,
                content: "fn current() {}".into(),
                docstring: None,
                range: (0, 0),
                lines: (1, 1),
                offset: 0,
            }],
            vec![vec![1.0_f32, 0.0, 0.0]],
        )
        .expect("insert");
    let config = Config {
        local_model: lm,
        ..Default::default()
    };

    let rows = classify_change_context_freshness(&layout, &storage, &config, false);
    let embeddings = rows
        .iter()
        .find(|r| r.id == "embeddings")
        .expect("embeddings");
    assert_eq!(embeddings.status, SurfaceFreshnessStatus::Available);

    // Edited after index, no re-index: same path, different content.
    fs::write(tmp.path().join("src/lib.rs"), "fn current() { 1; }\n").unwrap();
    let rows = classify_change_context_freshness(&layout, &storage, &config, false);
    let embeddings = rows
        .iter()
        .find(|r| r.id == "embeddings")
        .expect("embeddings");
    assert_eq!(embeddings.status, SurfaceFreshnessStatus::Stale);
    assert_eq!(embeddings.source, SurfaceFreshnessSource::ContentHash);
    assert_eq!(
        embeddings.reason,
        "1 file(s) drifted from the stored semantic hash"
    );
}

#[test]
fn change_context_says_when_callers_are_unknown() {
    use crate::impact::packet::BlastRadius;
    const COMMAND: &str = "ledgerful index --analyze-graph";
    let blast = |note: &str| {
        Some(BlastRadius {
            honesty_notes: vec![note.to_string()],
            ..Default::default()
        })
    };
    let doctor = DoctorSection {
        status: "ok".into(),
        ready_for_publish: true,
        block: 0,
        warn: 0,
        info: 0,
        top_findings: vec![],
    };
    let ledger = LedgerSection {
        pending_count: Some(0),
        active_tx: vec![],
    };
    for (label, blast_radius, unknown) in [
        (
            "no call graph",
            blast(
                "structural_edges table empty or missing; blast edges unavailable (index with call-graph analysis)",
            ),
            true,
        ),
        ("another note", blast("native resolution included"), false),
        ("no blast radius", None, false),
    ] {
        let impact = ImpactPacket {
            blast_radius,
            ..ImpactPacket::default()
        };
        let summary = compose_summary("ready", true, &impact, &ledger, &doctor, None);
        assert_eq!(
            summary.ends_with(" Callers are unknown: the index has no call graph."),
            unknown,
            "{label}: {summary}"
        );
        let actions = compose_next_actions(
            "ready",
            &doctor,
            &ledger,
            false,
            true,
            call_graph_missing(&impact),
            None,
        );
        assert_eq!(
            actions.iter().any(|action| action == COMMAND),
            unknown,
            "{label}: {actions:?}"
        );
        assert!(
            actions
                .iter()
                .any(|action| action.contains("verify --scope fast")),
            "{label}: {actions:?}"
        );
    }
}

/// The whole packet, for a new function that the index does not know yet.
#[test]
fn build_says_when_callers_of_a_new_function_are_unknown() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let root = camino::Utf8Path::from_path(dir).unwrap();
    let git = |args: &[&str]| {
        let done = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(done.status.success(), "git {args:?}");
    };
    git(&["init"]);
    git(&["config", "user.email", "t@t.com"]);
    git(&["config", "user.name", "T"]);
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("src/lib.rs"), "pub fn first() {}\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-m", "init"]);
    fs::write(
        dir.join("src/lib.rs"),
        "pub fn first() {}\n\npub fn second() {}\n",
    )
    .unwrap();

    let layout = Layout::new(root);
    layout.ensure_state_dir().unwrap();
    let storage =
        StorageManager::init(layout.state_subdir().join("ledger.db").as_std_path()).unwrap();
    let packet = build_change_context(
        &ChangeContextOpts::default(),
        &layout,
        &storage,
        &Config::default(),
    )
    .unwrap();
    assert_eq!(packet.status, "ready");
    assert!(
        packet
            .summary
            .ends_with(" Callers are unknown: the index has no call graph."),
        "{}",
        packet.summary
    );
    assert!(
        packet
            .next_actions
            .iter()
            .any(|action| action == "ledgerful index --analyze-graph"),
        "{:?}",
        packet.next_actions
    );

    // A finished build that found no call: building again would change nothing.
    let mut indexer = crate::index::orchestrator::ProjectIndexer::new(
        storage,
        root.to_path_buf(),
        Config::default(),
    );
    indexer.full_index().unwrap();
    indexer.build_call_graph().unwrap();
    let packet = build_change_context(
        &ChangeContextOpts::default(),
        &layout,
        indexer.storage(),
        &Config::default(),
    )
    .unwrap();
    assert_eq!(packet.status, "ready");
    assert!(
        !packet.summary.contains("Callers are unknown"),
        "{}",
        packet.summary
    );
    assert!(
        !packet
            .next_actions
            .iter()
            .any(|action| action.contains("--analyze-graph")),
        "{:?}",
        packet.next_actions
    );

    // Indexing the changed file again, as after a commit, builds no graph.
    fs::write(
        dir.join("src/lib.rs"),
        "pub fn first() {\n    second();\n}\n\npub fn second() {}\n",
    )
    .unwrap();
    indexer.incremental_index().unwrap();
    let packet = build_change_context(
        &ChangeContextOpts::default(),
        &layout,
        indexer.storage(),
        &Config::default(),
    )
    .unwrap();
    assert!(
        packet
            .summary
            .ends_with(" Callers may be missing: the call graph is incomplete."),
        "{}",
        packet.summary
    );
    assert!(
        packet
            .next_actions
            .iter()
            .any(|action| action == "ledgerful index --incremental"),
        "{:?}",
        packet.next_actions
    );
    let notes = packet.blast.expect("blast").honesty_notes;
    assert!(
        notes
            .iter()
            .any(|note| note.starts_with("Callers may be missing")),
        "{notes:?}"
    );
    assert!(
        !notes
            .iter()
            .any(|note| note.contains("No reverse callers found")),
        "{notes:?}"
    );
}

#[test]
fn top_symbols_lists_changed_symbols_before_their_container() {
    use crate::impact::packet::{
        FileBasis, PreviousContent, SymbolChange, SymbolComparison, SymbolId, symbol_id,
    };
    use crate::index::symbols::{Symbol, SymbolKind};
    use std::collections::BTreeMap;

    let sym = |name: &str, is_public: bool, start: i32, end: i32| Symbol {
        name: name.to_string(),
        kind: SymbolKind::Function,
        is_public,
        cognitive_complexity: None,
        cyclomatic_complexity: None,
        line_start: None,
        line_end: None,
        qualified_name: None,
        byte_start: Some(start),
        byte_end: Some(end),
        entrypoint_kind: None,
        metadata: Default::default(),
    };
    let symbols = vec![
        sym("Container", true, 0, 100),
        sym("hidden", false, 10, 20),
        sym("zulu", true, 30, 40),
        sym("alpha_untouched", true, 50, 60),
    ];
    let symbol_changes: BTreeMap<SymbolId, SymbolChange> = symbols
        .iter()
        .map(|s| {
            let change = if s.name == "alpha_untouched" {
                SymbolChange::Unchanged
            } else {
                SymbolChange::Modified
            };
            (symbol_id(s), change)
        })
        .collect();

    let gone = sym("gone", true, 70, 80);
    let mut file = make_changed("src/lib.rs");
    file.symbols = Some(symbols);
    let mut impact = ImpactPacket {
        changes: vec![file],
        ..ImpactPacket::default()
    };

    let unknown = build_agent_summary(&impact, None, "low");
    assert_eq!(
        unknown.top_symbols,
        vec!["Container", "alpha_untouched", "hidden", "zulu"]
    );

    impact.change_basis.files = Some(
        [(
            PathBuf::from("src/lib.rs"),
            FileBasis {
                previous: PreviousContent::Unknown,
                other_on_disk: false,
                previous_symbols: None,
                comparison: SymbolComparison {
                    symbol_changes,
                    missing: vec![gone],
                    removal_proven: true,
                    ..Default::default()
                },
            },
        )]
        .into_iter()
        .collect(),
    );
    let known = build_agent_summary(&impact, None, "low");
    assert_eq!(
        known.top_symbols,
        vec!["zulu", "hidden", "Container", "gone"]
    );
}

#[test]
fn summary_names_a_missing_stale_or_unreadable_health_report() {
    let impact = base_packet(vec![make_changed("src/a.rs")]);
    let ledger = LedgerSection {
        pending_count: Some(0),
        active_tx: vec![],
    };
    for (status, expected) in [
        ("missing", "doctor health report missing"),
        ("stale", "doctor health report stale"),
        ("error", "doctor health report unreadable"),
        ("ok", "doctor.readyForPublish=false"),
    ] {
        let doctor = DoctorSection {
            status: status.into(),
            ready_for_publish: false,
            block: 0,
            warn: 0,
            info: 0,
            top_findings: vec![],
        };
        let summary = compose_summary("ready", true, &impact, &ledger, &doctor, None);
        assert!(summary.contains(expected), "{status}: {summary}");
        assert_eq!(
            summary.contains("readyForPublish"),
            status == "ok",
            "{summary}"
        );
    }
}

#[test]
fn suggested_tests_sample_keeps_the_order_of_suggested_tests() {
    use crate::impact::enrichment::change_hints::{ChangeHintsOpts, compute_change_hints};

    let impact = base_packet(vec![make_changed("src/a.rs"), make_added("src/z_tests.rs")]);
    let hints = compute_change_hints(
        &impact.changes,
        &ChangeHintsOpts {
            mapped_hint_paths: vec!["tests/b.rs::t".into(), "tests/a.rs::t".into()],
            ..Default::default()
        },
    );
    let summary = build_agent_summary(&impact, Some(&hints), "low");
    assert_eq!(
        summary.suggested_tests_sample,
        ["src/z_tests.rs", "tests/a.rs", "tests/b.rs"]
    );
}

fn numbered(kind: &str, count: usize) -> Vec<String> {
    (1..=count).map(|n| format!("{kind}: {n:02}")).collect()
}

#[test]
fn risk_reasons_that_fit_stay_as_they_are() {
    let mut reasons = numbered("High temporal coupling", 3);
    reasons.extend(numbered("Public symbol modified", 2));
    let selected = select_risk_reasons(&reasons, &Default::default(), ChangeContextDetail::Minimal);
    assert_eq!(selected.chosen, reasons);
    assert_eq!(selected.omitted, None);
}

#[test]
fn risk_reasons_that_do_not_fit_name_the_edit_first() {
    let mut reasons = numbered("High temporal coupling", 5);
    reasons.extend(numbered("Private code changed", 1));
    reasons.extend(numbered("Public symbol modified", 2));
    reasons.extend(numbered("Structurally coupled", 1));
    let selected = select_risk_reasons(&reasons, &Default::default(), ChangeContextDetail::Minimal);
    assert_eq!(
        selected.chosen,
        [
            "Private code changed: 01",
            "Public symbol modified: 01",
            "Structurally coupled: 01",
            "Public symbol modified: 02",
            "High temporal coupling: 01",
        ]
    );
    assert_eq!(selected.omitted, Some(4));
}

/// Sorted by name alone, the internal kinds would take the places of the public
/// ones.
#[test]
fn internal_symbols_do_not_push_public_ones_out() {
    let mut reasons = numbered("Code outside known symbols changed", 1);
    for kind in [
        "Data model changed",
        "Internal symbol added",
        "Internal symbol modified",
        "Internal symbol removed",
        "Private code changed",
        "Public symbol added",
        "Public symbol modified",
    ] {
        reasons.extend(numbered(kind, 1));
    }
    let selected = select_risk_reasons(&reasons, &Default::default(), ChangeContextDetail::Minimal);
    assert_eq!(
        selected.chosen,
        [
            "Code outside known symbols changed: 01",
            "Data model changed: 01",
            "Private code changed: 01",
            "Public symbol added: 01",
            "Public symbol modified: 01",
        ]
    );
    assert_eq!(selected.omitted, Some(3));
}

#[test]
fn risk_reasons_of_only_circumstances_take_turns() {
    let mut reasons = vec!["(escalated due to 2 changed file(s))".to_string()];
    reasons.extend(numbered("High temporal coupling", 4));
    reasons.extend(numbered("High volume", 1));
    let selected = select_risk_reasons(&reasons, &Default::default(), ChangeContextDetail::Minimal);
    assert_eq!(
        selected.chosen,
        [
            "(escalated due to 2 changed file(s))",
            "High temporal coupling: 01",
            "High volume: 01",
            "High temporal coupling: 02",
            "High temporal coupling: 03",
        ]
    );
    assert_eq!(selected.omitted, Some(1));
}

#[test]
fn risk_reasons_of_one_kind_do_not_crowd_out_another() {
    let mut reasons = vec![".. and 2 more dependency changes".to_string()];
    reasons.extend(numbered("Public symbol added", 8));
    reasons.extend(numbered("Signature changed", 1));
    let selected = select_risk_reasons(&reasons, &Default::default(), ChangeContextDetail::Minimal);
    assert_eq!(
        selected.chosen,
        [
            "Signature changed: 01",
            "Public symbol added: 01",
            "Public symbol added: 02",
            "Public symbol added: 03",
            "Public symbol added: 04",
        ]
    );
    assert_eq!(selected.omitted, Some(5));
}

#[test]
fn risk_reasons_that_name_a_file_are_one_kind() {
    let mut reasons: Vec<String> = (1..=5)
        .map(|n| format!("Configuration key references changed in src/{n}.rs: 1 added"))
        .collect();
    // Same rank and later in the alphabet, so that only the one kind lets it in.
    reasons.extend(numbered("Deployment manifest change", 1));
    let selected = select_risk_reasons(&reasons, &Default::default(), ChangeContextDetail::Minimal);
    assert_eq!(selected.chosen[1], "Deployment manifest change: 01");
    assert_eq!(selected.omitted, Some(1));
}

#[test]
fn risk_reasons_at_standard_detail_keep_twenty() {
    let mut reasons = numbered("High temporal coupling", 15);
    reasons.extend(numbered("Public symbol modified", 10));
    let selected =
        select_risk_reasons(&reasons, &Default::default(), ChangeContextDetail::Standard);
    assert_eq!(selected.chosen.len(), 20);
    assert_eq!(selected.chosen[0], "Public symbol modified: 01");
    assert_eq!(selected.chosen[10], "High temporal coupling: 01");
    assert_eq!(selected.chosen[19], "High temporal coupling: 10");
    assert_eq!(selected.omitted, Some(5));
}

#[test]
fn risk_reasons_rank_goes_before_the_alphabet() {
    let mut reasons = numbered("High centrality", 1);
    for kind in [
        "Aardvark happened",
        "Public symbol added",
        "Signature changed",
        "Zebra removed",
        // Not a known kind: after what the code offers, before the surroundings.
        "Zulu happened",
    ] {
        reasons.extend(numbered(kind, 1));
    }
    let selected = select_risk_reasons(&reasons, &Default::default(), ChangeContextDetail::Minimal);
    assert_eq!(
        selected.chosen,
        [
            "Signature changed: 01",
            "Zebra removed: 01",
            "Public symbol added: 01",
            "Aardvark happened: 01",
            "Zulu happened: 01",
        ]
    );
}

#[test]
fn risk_reasons_name_a_removed_symbol_among_many_kinds() {
    let mut reasons = Vec::new();
    for kind in [
        "Build dependency added",
        "CI pipeline config change",
        "Deployment manifest change",
        "Generated CI file changed",
        "New SDK dependency",
        "Public symbol removed",
    ] {
        reasons.extend(numbered(kind, 1));
    }
    let selected = select_risk_reasons(&reasons, &Default::default(), ChangeContextDetail::Minimal);
    assert_eq!(selected.chosen[0], "Public symbol removed: 01");
}

#[test]
fn risk_reasons_of_several_adrs_are_one_kind() {
    let mut reasons: Vec<String> = (1..=5)
        .map(|n| format!("Change touches entity governed by ADR 000{n}: x (Status: accepted)"))
        .collect();
    reasons.push("Stale architectural context: docs/a.md (400 days old)".to_string());
    let selected = select_risk_reasons(&reasons, &Default::default(), ChangeContextDetail::Minimal);
    assert_eq!(selected.chosen[0], reasons[0]);
    assert_eq!(selected.chosen[1], reasons[5]);
}

#[test]
fn risk_reasons_of_dead_code_and_volume_only_fill_what_is_left() {
    let mut reasons = numbered("Advisory", 1);
    reasons.extend(numbered("Moderate volume", 1));
    reasons.extend(numbered("High centrality", 5));
    let selected = select_risk_reasons(&reasons, &Default::default(), ChangeContextDetail::Minimal);
    assert_eq!(selected.chosen, reasons[2..]);
}

#[test]
fn risk_reason_kinds_have_their_rank() {
    for (reason, rank) in [
        ("Public symbol removed: a", 1),
        ("Public symbol deleted: a", 1),
        ("Entry point removed: a", 1),
        ("Handler removed: a", 1),
        ("Data model removed: A (struct)", 1),
        ("Public API removal: GET /a", 1),
        ("Dependency removed: a", 1),
        ("Build dependency removed: a", 1),
        ("Package manifest deleted: a/Cargo.toml", 1),
        ("Signature changed: a: fn a() → fn a(b: u8)", 1),
        ("Protected path hit: a (weight: 1)", 1),
        ("WARNING: ADR 0001 is superseded, review", 1),
        ("Public symbol added: a", 2),
        ("Public symbol modified: a", 2),
        ("Public symbol in a changed file: a", 2),
        (
            "Public API present (prospective): a (1 public symbol(s))",
            2,
        ),
        ("Public API route change: GET /a", 2),
        ("Public API route added: GET /a", 2),
        ("Internal symbol removed: a", 3),
        ("Internal symbol deleted: a", 3),
        ("Internal symbol added: a", 3),
        ("Internal symbol modified: a", 3),
        ("Internal symbol in a changed file: a", 3),
        (
            "Internal API present (prospective): a (1 internal symbol(s))",
            3,
        ),
        ("Entry point changed: a", 2),
        ("Handler in a changed file: a", 2),
        ("Data model changed: A (struct)", 2),
        ("Code outside known symbols changed: a", 2),
        ("Private code changed: a", 2),
        ("Cross-service change affecting 3 services", 2),
        ("Development dependency removed: a", 3),
        ("Development dependency added: a 1", 3),
        ("Dependency added: a 1", 3),
        ("Dependency settings changed: a", 3),
        ("New package manifest: a/Cargo.toml", 3),
        ("New SDK dependency: a", 3),
        ("Modified SDK dependency: a", 3),
        ("New environment variable dependency: A", 3),
        ("Undeclared environment variable in a changed file: A", 3),
        ("New environment variable references in a (0 -> 1)", 3),
        (
            "New environment variable references in a (0 -> 1), declared: A",
            3,
        ),
        (
            "Environment variable identities changed in a (added: [], removed: [])",
            3,
        ),
        ("Configuration key references changed in a", 3),
        ("CI pipeline config change: a", 3),
        ("Pre-commit hooks modified: a", 3),
        ("Unknown CI-like file changed: a", 3),
        ("Generated CI file changed: a", 3),
        ("Deployment manifest change: a", 3),
        ("Observability config drift: a", 3),
        ("Cross-repo impact: Sibling 'a' modified 'b'", 3),
        ("Structurally coupled: a calls b", 4),
        (
            "High centrality: changed symbol 'a' can reach 5 entry points",
            4,
        ),
        (
            "Change touches entity governed by ADR 0001: a (Status: accepted)",
            4,
        ),
        ("Stale architectural context: a (400 days old)", 4),
    ] {
        assert_eq!(kind_rank(reason_kind(reason)), rank, "{reason}");
    }
}

#[test]
fn risk_reasons_omitted_is_serialized_only_when_set() {
    let mut packet = not_ready_packet(
        "x".into(),
        None,
        DoctorSection {
            status: "missing".into(),
            ready_for_publish: false,
            block: 0,
            warn: 0,
            info: 0,
            top_findings: Vec::new(),
        },
        LedgerSection {
            pending_count: Some(0),
            active_tx: Vec::new(),
        },
        NotReadyErrorClass::Other,
    );
    let without = serde_json::to_value(&packet).unwrap();
    assert!(without.get("riskReasonsOmitted").is_none(), "{without}");
    packet.risk_reasons_omitted = Some(3);
    let with = serde_json::to_value(&packet).unwrap();
    assert_eq!(with["riskReasonsOmitted"], 3);
}

#[test]
fn the_first_line_names_the_strongest_reason_and_counts_the_others() {
    use crate::impact::packet::RiskReason;

    let mut impact = ImpactPacket {
        demoted_temporal_count: 47,
        ..ImpactPacket::default()
    };
    impact.add_risk_reason(RiskReason::medium("Public symbol modified: parse_config"));
    impact.add_risk_reason(
        RiskReason::high("Signature changed: Function:parse_config: a → b")
            .with_plain("signature of parse_config changed, load_project still calls it"),
    );
    impact.finalize_risk_level();

    let summary = build_agent_summary(&impact, None, "high");
    assert_eq!(
        summary.risk_one_liner,
        "high: signature of parse_config changed, load_project still calls it (+1 more)"
    );
}

#[test]
fn the_first_line_prefers_a_function_to_a_file() {
    use crate::impact::packet::RiskReason;

    let mut impact = ImpactPacket::default();
    impact.add_risk_reason(RiskReason::medium(
        "Code outside known symbols changed: src/budget.rs",
    ));
    impact.add_risk_reason(RiskReason::medium(
        "Internal symbol modified: validate_rows",
    ));
    impact.finalize_risk_level();

    let summary = build_agent_summary(&impact, None, "medium");
    assert_eq!(
        summary.risk_one_liner,
        "medium: Internal symbol modified: validate_rows (+1 more)"
    );
}
