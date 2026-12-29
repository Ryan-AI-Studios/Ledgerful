use crate::impact::enrichment::{EnrichmentContext, EnrichmentProvider, previous_version};
use crate::impact::packet::{ImpactPacket, PreviousContent, primary_changes};
use crate::index::env_schema::{EnvSchemaExtractor, EnvVarDep};
use crate::util::fs::read_to_string_with_encoding;
use miette::{IntoDiagnostic, Result};
use std::collections::{BTreeMap, HashSet};
use tracing::debug;

pub struct EnvironmentProvider;

/// Whether each of these lines stood there before, and as often. Otherwise the
/// edit adds or touches one: a comment that became code, a write that became a
/// read, a lost default.
fn stood_there(before: &[String], now: &[String]) -> bool {
    let mut left: Vec<&String> = before.iter().collect();
    now.iter().all(|line| {
        let found = left.iter().position(|old| *old == line);
        found.map(|at| left.swap_remove(at)).is_some()
    })
}

impl EnrichmentProvider for EnvironmentProvider {
    fn name(&self) -> &'static str {
        "Environment Enrichment Provider"
    }

    fn enrich(&self, context: &EnrichmentContext, packet: &mut ImpactPacket) -> Result<()> {
        if !context
            .storage
            .table_exists_and_has_data("env_references")?
        {
            debug!("Skipping environment enrichment: env_references table is empty or missing.");
            return Ok(());
        }

        let conn = context.storage.get_connection();

        // 1. Collect all declared var names
        let mut decl_stmt = conn
            .prepare("SELECT var_name FROM env_declarations")
            .into_diagnostic()?;

        let declared_names: HashSet<String> = decl_stmt
            .query_map([], |row| row.get::<_, String>(0))
            .into_diagnostic()?
            .collect::<rusqlite::Result<HashSet<_>>>()
            .into_diagnostic()?;

        // 2. For each changed file, find env var references and check if declared
        previous_version::load(&context.project_root, packet);
        for change in primary_changes(&packet.changes) {
            let Some(&file_id) = context.file_id_map.get(&change.path) else {
                continue;
            };

            // Ordered, so that the kind named in the evidence is always the same.
            let mut ref_stmt = conn
                .prepare(
                    "SELECT var_name, reference_kind FROM env_references WHERE file_id = ?1
                     ORDER BY var_name, reference_kind",
                )
                .into_diagnostic()?;

            let refs = ref_stmt
                .query_map([file_id], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .into_diagnostic()?;

            let old_path = change.old_path.as_deref().unwrap_or(change.path.as_path());
            // In Python the indentation can take a read out of its `if`.
            let python = [old_path, &change.path]
                .iter()
                .any(|path| path.extension().is_some_and(|e| e == "py"));
            let previous = packet
                .change_basis
                .files
                .as_ref()
                .and_then(|files| files.get(&change.path))
                .map(|basis| &basis.previous);
            // `None` when the previous version of this file is not known.
            let lines_before = match previous {
                Some(PreviousContent::Absent) => Some(BTreeMap::new()),
                Some(PreviousContent::Text(content)) => Some(EnvSchemaExtractor::reference_lines(
                    old_path, content, python,
                )),
                Some(PreviousContent::Unknown) | None => None,
            };
            let lines_now = match &lines_before {
                Some(_) => read_to_string_with_encoding(&context.project_root.join(&change.path))
                    .map(|now| EnvSchemaExtractor::reference_lines(&change.path, &now, python))
                    .ok(),
                None => None,
            };

            // One entry, and so one reason and one weight, per variable and file.
            let mut seen = HashSet::new();
            for res in refs {
                let (var_name, reference_kind) = res.into_diagnostic()?;

                if var_name == "*" || !seen.insert(var_name.clone()) {
                    continue;
                }

                if !declared_names.contains(&var_name) {
                    let before = lines_before.as_ref().map(|lines| lines.get(&var_name));
                    let is_new = before.is_some_and(|lines| lines.is_none());
                    // An index behind the file, or one of an older version, can
                    // hold a reference that the file does not have.
                    let untouched = lines_now.as_ref().is_some_and(|now| {
                        now.get(&var_name).is_none_or(|now| {
                            before
                                .flatten()
                                .is_some_and(|before| stood_there(before, now))
                        })
                    });
                    let dep = EnvVarDep {
                        var_name,
                        declared: false,
                        evidence: format!(
                            "Referenced as {} in {} but not declared in any env config",
                            reference_kind,
                            change.path.display()
                        ),
                    };
                    if packet.is_test_code(change) {
                        packet.change_basis.test_env_vars.insert(dep.clone());
                    }
                    if untouched {
                        packet.change_basis.kept_env_vars.insert(dep.clone());
                    } else if is_new {
                        packet.change_basis.new_env_vars.insert(dep.clone());
                    }
                    packet.env_var_deps.push(dep);
                }
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::impact::packet::{ChangedFile, FileAnalysisStatus};
    use crate::state::migrations::get_migrations;
    use crate::state::storage::StorageManager;
    use rusqlite::Connection;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    #[test]
    fn enrich_detects_undeclared_env_var() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = Connection::open_in_memory().unwrap();
        get_migrations().to_latest(&mut conn).unwrap();
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
             VALUES ('src/main.rs', 'Rust', 'hash', 1, '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        let file_id = conn.last_insert_rowid();

        conn.execute(
            "INSERT INTO env_references (file_id, var_name, reference_kind, last_indexed_at)
             VALUES (?1, 'UNDECLARED_VAR', 'READ', '2026-01-01T00:00:00Z')",
            [file_id],
        )
        .unwrap();

        let storage = StorageManager::init_from_conn(conn);
        let mut file_id_map = HashMap::new();
        file_id_map.insert(PathBuf::from("src/main.rs"), file_id);
        let config = crate::config::model::Config::default();
        let context = EnrichmentContext {
            storage: &storage,
            config: &config,
            file_id_map,
            project_root: dir.path().to_path_buf(),
            warnings: Arc::new(Mutex::new(Vec::new())),
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(120),
            skip_git_history_enrichment: false,
            history_budget: None,
            overall_deadline: None,
        };
        let mut packet = ImpactPacket {
            changes: vec![ChangedFile {
                path: PathBuf::from("src/main.rs"),
                status: "Modified".to_string(),
                old_path: None,
                is_staged: false,
                symbols: None,
                imports: None,
                runtime_usage: None,
                analysis_status: FileAnalysisStatus::default(),
                analysis_warnings: Vec::new(),
                api_routes: Vec::new(),
                data_models: Vec::new(),
                ci_gates: Vec::new(),
            }],
            ..Default::default()
        };

        EnvironmentProvider.enrich(&context, &mut packet).unwrap();

        assert_eq!(packet.env_var_deps.len(), 1);
        assert_eq!(packet.env_var_deps[0].var_name, "UNDECLARED_VAR");
        assert!(!packet.env_var_deps[0].declared);
    }

    #[test]
    fn a_variable_read_several_times_in_one_file_counts_once() {
        use crate::impact::analysis::ImpactProvider;
        use crate::impact::analysis::environment::EnvironmentImpactProvider;

        // Not this repository, whose own src/main.rs would be read.
        let dir = tempfile::tempdir().unwrap();
        let mut conn = Connection::open_in_memory().unwrap();
        get_migrations().to_latest(&mut conn).unwrap();
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
             VALUES ('src/main.rs', 'Rust', 'hash', 1, '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        let file_id = conn.last_insert_rowid();
        for kind in ["READ_WITH_DEFAULT", "READ", "READ"] {
            conn.execute(
                "INSERT INTO env_references (file_id, var_name, reference_kind, last_indexed_at)
                 VALUES (?1, 'THRICE', ?2, '2026-01-01T00:00:00Z')",
                rusqlite::params![file_id, kind],
            )
            .unwrap();
        }

        let storage = StorageManager::init_from_conn(conn);
        let config = crate::config::model::Config::default();
        let context = EnrichmentContext {
            storage: &storage,
            config: &config,
            file_id_map: HashMap::from([(PathBuf::from("src/main.rs"), file_id)]),
            project_root: dir.path().to_path_buf(),
            warnings: Arc::new(Mutex::new(Vec::new())),
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(120),
            skip_git_history_enrichment: false,
            history_budget: None,
            overall_deadline: None,
        };
        let mut packet = ImpactPacket {
            changes: vec![ChangedFile {
                path: PathBuf::from("src/main.rs"),
                status: "Modified".to_string(),
                ..ChangedFile::default()
            }],
            ..Default::default()
        };

        EnvironmentProvider.enrich(&context, &mut packet).unwrap();
        let impact = EnvironmentImpactProvider
            .analyze(&packet, &Default::default(), &config)
            .unwrap();

        assert_eq!(packet.env_var_deps.len(), 1);
        assert!(
            packet.env_var_deps[0]
                .evidence
                .starts_with("Referenced as READ in ")
        );
        assert_eq!(impact.texts().len(), 1);
        assert_eq!(
            impact.level(),
            Some(crate::impact::packet::RiskLevel::Medium)
        );
    }

    #[test]
    fn a_variable_read_by_a_test_is_judged_by_a_production_reader() {
        use crate::impact::analysis::ImpactProvider;
        use crate::impact::analysis::environment::EnvironmentImpactProvider;
        use crate::impact::packet::RiskLevel;

        let cases: [(&[&str], RiskLevel); 3] = [
            (&["tests.py"], RiskLevel::Low),
            (&["app.py"], RiskLevel::Medium),
            (&["app.py", "tests.py"], RiskLevel::Medium),
        ];
        for (files, expected) in cases {
            let dir = tempfile::tempdir().unwrap();
            let mut conn = Connection::open_in_memory().unwrap();
            get_migrations().to_latest(&mut conn).unwrap();
            let mut file_id_map = HashMap::new();
            for file in files {
                conn.execute(
                    "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
                     VALUES (?1, 'Python', 'hash', 1, '2026-01-01T00:00:00Z')",
                    [file],
                )
                .unwrap();
                let file_id = conn.last_insert_rowid();
                conn.execute(
                    "INSERT INTO env_references (file_id, var_name, reference_kind, last_indexed_at)
                     VALUES (?1, 'TOKEN', 'READ', '2026-01-01T00:00:00Z')",
                    [file_id],
                )
                .unwrap();
                file_id_map.insert(PathBuf::from(file), file_id);
            }
            let storage = StorageManager::init_from_conn(conn);
            let config = crate::config::model::Config::default();
            let context = EnrichmentContext {
                storage: &storage,
                config: &config,
                file_id_map,
                project_root: dir.path().to_path_buf(),
                warnings: Arc::new(Mutex::new(Vec::new())),
                deadline: std::time::Instant::now() + std::time::Duration::from_secs(120),
                skip_git_history_enrichment: false,
                history_budget: None,
                overall_deadline: None,
            };
            let mut packet = ImpactPacket {
                changes: files
                    .iter()
                    .map(|file| ChangedFile {
                        path: PathBuf::from(file),
                        status: "Modified".to_string(),
                        ..ChangedFile::default()
                    })
                    .collect(),
                ..Default::default()
            };

            EnvironmentProvider.enrich(&context, &mut packet).unwrap();
            let impact = EnvironmentImpactProvider
                .analyze(&packet, &Default::default(), &config)
                .unwrap();

            assert_eq!(impact.level(), Some(expected), "{files:?}");
        }
    }

    #[test]
    fn prospective_run_never_calls_a_variable_new() {
        use crate::impact::analysis::ImpactProvider;
        use crate::impact::analysis::environment::EnvironmentImpactProvider;

        let packet = ImpactPacket {
            analysis_mode: "prospective".to_string(),
            env_var_deps: vec![EnvVarDep {
                var_name: "OLD_VAR".to_string(),
                declared: false,
                evidence: "lib.rs".to_string(),
            }],
            ..Default::default()
        };
        let impact = EnvironmentImpactProvider
            .analyze(
                &packet,
                &Default::default(),
                &crate::config::model::Config::default(),
            )
            .unwrap();
        assert_eq!(
            impact.texts(),
            vec!["Undeclared environment variable: OLD_VAR"]
        );
    }

    #[test]
    fn only_a_reference_the_previous_version_lacks_is_new() {
        use crate::impact::analysis::ImpactProvider;
        use crate::impact::analysis::environment::EnvironmentImpactProvider;

        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .env("GIT_AUTHOR_NAME", "test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        git(&["init", "-b", "main"]);
        std::fs::write(
            dir.path().join("lib.rs"),
            "fn a() { std::env::var(\"OLD_VAR\").ok(); }\n",
        )
        .unwrap();
        // Another changed file that has always used the variable new in lib.rs.
        std::fs::write(
            dir.path().join("other.rs"),
            "fn b() { std::env::var(\"NEW_VAR\").ok(); }\n",
        )
        .unwrap();
        git(&["add", "lib.rs", "other.rs"]);
        git(&["commit", "-m", "base", "--no-gpg-sign"]);
        std::fs::write(
            dir.path().join("lib.rs"),
            "fn a() { std::env::var(\"OLD_VAR\").ok(); }\nfn c() { std::env::var(\"NEW_VAR\").ok(); }\n",
        )
        .unwrap();

        let mut conn = Connection::open_in_memory().unwrap();
        get_migrations().to_latest(&mut conn).unwrap();
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
             VALUES ('lib.rs', 'Rust', 'hash', 1, '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        let file_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
             VALUES ('other.rs', 'Rust', 'hash', 1, '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        let other_id = conn.last_insert_rowid();
        for (file_id, name) in [
            (file_id, "OLD_VAR"),
            (file_id, "NEW_VAR"),
            // From an older index: the file never named it.
            (file_id, "NEW"),
            (other_id, "NEW_VAR"),
        ] {
            conn.execute(
                "INSERT INTO env_references (file_id, var_name, reference_kind, last_indexed_at)
                 VALUES (?1, ?2, 'READ', '2026-01-01T00:00:00Z')",
                rusqlite::params![file_id, name],
            )
            .unwrap();
        }

        let storage = StorageManager::init_from_conn(conn);
        let config = crate::config::model::Config::default();
        let context = EnrichmentContext {
            storage: &storage,
            config: &config,
            file_id_map: HashMap::from([
                (PathBuf::from("lib.rs"), file_id),
                (PathBuf::from("other.rs"), other_id),
            ]),
            project_root: dir.path().to_path_buf(),
            warnings: Arc::new(Mutex::new(Vec::new())),
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(120),
            skip_git_history_enrichment: false,
            history_budget: None,
            overall_deadline: None,
        };
        let mut packet = ImpactPacket {
            changes: ["lib.rs", "other.rs"]
                .map(|path| ChangedFile {
                    path: PathBuf::from(path),
                    status: "Modified".to_string(),
                    ..ChangedFile::default()
                })
                .to_vec(),
            ..Default::default()
        };

        EnvironmentProvider.enrich(&context, &mut packet).unwrap();
        let impact = EnvironmentImpactProvider
            .analyze(&packet, &Default::default(), &config)
            .unwrap();

        let mut reasons = impact.texts();
        reasons.sort();
        assert_eq!(reasons, ["New environment variable dependency: NEW_VAR",]);
        assert_eq!(
            impact.level(),
            Some(crate::impact::packet::RiskLevel::Medium)
        );
        assert_eq!(packet.env_var_deps.len(), 4);
    }

    /// Every way to refer to a variable, before and now, declared or not, with
    /// each kind of previous version and mode.
    #[test]
    fn only_a_reference_that_is_not_proven_old_is_a_reason() {
        use crate::impact::analysis::ImpactProvider;
        use crate::impact::analysis::environment::EnvironmentImpactProvider;
        use crate::impact::packet::{FileBasis, SymbolComparison};
        use std::collections::BTreeMap;

        let uses = [
            r#"env!("VAR")"#,
            r#"option_env!("VAR")"#,
            r#"std::env::var("VAR")"#,
            r#"std::env::var_os("VAR")"#,
            r#"std::env::var("VAR").unwrap_or_default()"#,
            r#"std::env::var("VAR").unwrap_or("x".into())"#,
            r#"std::env::set_var("VAR", "1")"#,
        ];
        let source = |used: &str| format!("fn f() {{ let _ = {used}; }}\n");
        let path = PathBuf::from("lib.rs");
        let dir = tempfile::tempdir().unwrap();
        let config = crate::config::model::Config::default();

        for now in uses {
            std::fs::write(dir.path().join(&path), source(now)).unwrap();
            let mut previous = vec![
                (PreviousContent::Absent, "new"),
                (PreviousContent::Unknown, "unknown"),
                (PreviousContent::Text(source("1")), "new"),
                (
                    PreviousContent::Text(source(r#"std::env::var("OTHER_VAR")"#)),
                    "new",
                ),
                (
                    PreviousContent::Text(format!("// old: {}", source(now))),
                    "touched",
                ),
                (
                    PreviousContent::Text(format!("\r\n   {}\r\n", source(now).trim())),
                    "old",
                ),
            ];
            previous.extend(uses.map(|used| {
                let truth = if used == now { "old" } else { "touched" };
                (PreviousContent::Text(source(used)), truth)
            }));

            for (previous, truth) in previous {
                for declared in [false, true] {
                    for mode in ["working_tree", "base_ref", "range", "prospective"] {
                        let case = format!("{now} after {previous:?}, {declared}, {mode}");
                        let mut conn = Connection::open_in_memory().unwrap();
                        get_migrations().to_latest(&mut conn).unwrap();
                        conn.execute(
                            "INSERT INTO project_files (file_path, language, content_hash, file_size, last_indexed_at)
                             VALUES ('lib.rs', 'Rust', 'hash', 1, '2026-01-01T00:00:00Z')",
                            [],
                        )
                        .unwrap();
                        let file_id = conn.last_insert_rowid();
                        for found in
                            EnvSchemaExtractor::extract_references_from_source(&path, &source(now))
                        {
                            conn.execute(
                                "INSERT INTO env_references (file_id, var_name, reference_kind, last_indexed_at)
                                 VALUES (?1, ?2, ?3, '2026-01-01T00:00:00Z')",
                                rusqlite::params![
                                    file_id,
                                    found.var_name,
                                    found.reference_kind.to_string()
                                ],
                            )
                            .unwrap();
                        }
                        if declared {
                            conn.execute(
                                "INSERT INTO env_declarations (source_file_id, var_name, source_kind, last_indexed_at)
                                 VALUES (?1, 'VAR', 'DOTENV_EXAMPLE', '2026-01-01T00:00:00Z')",
                                [file_id],
                            )
                            .unwrap();
                        }
                        let storage = StorageManager::init_from_conn(conn);
                        let context = EnrichmentContext {
                            storage: &storage,
                            config: &config,
                            file_id_map: HashMap::from([(path.clone(), file_id)]),
                            project_root: dir.path().to_path_buf(),
                            warnings: Arc::new(Mutex::new(Vec::new())),
                            deadline: std::time::Instant::now()
                                + std::time::Duration::from_secs(120),
                            skip_git_history_enrichment: false,
                            history_budget: None,
                            overall_deadline: None,
                        };
                        let mut packet = ImpactPacket {
                            analysis_mode: mode.to_string(),
                            changes: vec![ChangedFile {
                                path: path.clone(),
                                status: "Modified".to_string(),
                                ..ChangedFile::default()
                            }],
                            ..Default::default()
                        };
                        packet.change_basis.files = Some(BTreeMap::from([(
                            path.clone(),
                            FileBasis {
                                previous: previous.clone(),
                                previous_symbols: None,
                                comparison: SymbolComparison::default(),
                            },
                        )]));

                        EnvironmentProvider.enrich(&context, &mut packet).unwrap();
                        let impact = EnvironmentImpactProvider
                            .analyze(&packet, &Default::default(), &config)
                            .unwrap();

                        let label = match (declared, mode, truth) {
                            (true, ..) => None,
                            (_, "prospective", _) => Some("Undeclared environment variable"),
                            (_, _, "old") => None,
                            (_, _, "new") => Some("New environment variable dependency"),
                            _ => Some("Undeclared environment variable in a changed file"),
                        };
                        let expected: Vec<String> =
                            label.iter().map(|label| format!("{label}: VAR")).collect();
                        assert_eq!(impact.texts(), expected, "{case}");
                        assert_eq!(
                            impact.level(),
                            (!expected.is_empty())
                                .then_some(crate::impact::packet::RiskLevel::Medium),
                            "{case}"
                        );
                        assert_eq!(packet.env_var_deps.len(), usize::from(!declared), "{case}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_line_is_left_alone_only_when_it_stood_there_as_often() {
        let left_alone = |file: &str, before: &str, now: &str, var: &str| {
            let lines = |text: &str| {
                let path = std::path::Path::new(file);
                EnvSchemaExtractor::reference_lines(path, text, file.ends_with(".py"))
            };
            let (before, now) = (lines(before), lines(now));
            let none = Vec::new();
            stood_there(
                before.get(var).unwrap_or(&none),
                now.get(var).unwrap_or(&none),
            )
        };
        let read = r#"let a = std::env::var("VAR");"#;
        let test_mod = format!("#[cfg(test)]\nmod tests {{\n    {read}\n}}\n");
        for (before, now, expected) in [
            (
                read.to_string(),
                format!("\r\n    {read}  \r\nother();"),
                true,
            ),
            (read.to_string(), format!("{read}\n{read}"), false),
            (format!("{read}\n{read}"), read.to_string(), true),
            (read.to_string(), format!("{read} // now"), false),
            (format!("// {read}"), read.to_string(), false),
            // Lines that only mention the name are no references.
            (
                format!("{read}\n// VAR one"),
                format!("{read}\n// VAR two"),
                true,
            ),
            // A test module is not read, so its line does not stand for another.
            (
                format!("{read}\n{test_mod}"),
                format!("{read}\n{read}"),
                false,
            ),
            (read.to_string(), format!("{read}\n{test_mod}"), true),
            (read.to_string(), String::new(), true),
        ] {
            assert_eq!(
                left_alone("a.rs", &before, &now, "VAR"),
                expected,
                "{before} -> {now}"
            );
        }

        // Out of its `if`: a different program in Python only.
        let inside = "if x:\n    a = os.getenv(\"VAR\")  \n";
        let outside = "if x:\n    pass\na = os.getenv(\"VAR\")\n";
        assert!(!left_alone("a.py", inside, outside, "VAR"));
        assert!(left_alone(
            "a.py",
            inside,
            &format!("b = 1\n{inside}"),
            "VAR"
        ));

        // A list of names: the line of the name counts.
        let list = |names: &str| format!("const {{\n{names}\n}} = process.env;\n");
        assert!(left_alone(
            "a.ts",
            &list("VAR,"),
            &list("VAR,\nNEW,"),
            "VAR"
        ));
        assert!(!left_alone("a.ts", &list("VAR,"), &list("VAR: b,"), "VAR"));

        // A match over two lines has the text of both.
        let or = |other: &str| format!("const a = process.env.VAR\n  || {other};\n");
        assert!(left_alone("a.ts", &or("1"), &or("1"), "VAR"));
        assert!(!left_alone("a.ts", &or("1"), &or("2"), "VAR"));
    }
}
