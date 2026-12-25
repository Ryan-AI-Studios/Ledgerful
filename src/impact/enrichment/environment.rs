use crate::impact::enrichment::{EnrichmentContext, EnrichmentProvider, previous_version};
use crate::impact::packet::{ImpactPacket, PreviousContent, primary_changes};
use crate::index::env_schema::{EnvSchemaExtractor, EnvVarDep};
use crate::util::fs::read_to_string_with_encoding;
use miette::{IntoDiagnostic, Result};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use tracing::debug;

pub struct EnvironmentProvider;

fn compared(line: &str, python: bool) -> &str {
    if python { line.trim_end() } else { line.trim() }
}

/// Whether every line that names `var` stands in the previous version as well,
/// and as often. Otherwise the edit touches one of them: a comment that became
/// code, a write that became a read, a lost default. Indentation counts only in
/// Python, where it can take a read out of its `if`. No line at all proves
/// nothing: the extractor cuts some names, `NodeEnv` to `N`.
fn leaves_alone(path: &Path, previous: &str, current: &str, var: &str) -> bool {
    let python = path.extension().is_some_and(|e| e == "py");
    let in_word = |c: char| c.is_alphanumeric() || c == '_';
    let names_it = |line: &&str| {
        line.match_indices(var).any(|(at, _)| {
            !line[..at].ends_with(in_word) && !line[at + var.len()..].starts_with(in_word)
        })
    };
    let mut before: HashMap<&str, usize> = HashMap::new();
    for line in previous.lines().filter(names_it) {
        *before.entry(compared(line, python)).or_default() += 1;
    }
    let mut now = current.lines().filter(names_it).peekable();
    now.peek().is_some()
        && now.all(|line| {
            before
                .get_mut(compared(line, python))
                .is_some_and(|left| left.checked_sub(1).map(|n| *left = n).is_some())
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

            let current = read_to_string_with_encoding(&context.project_root.join(&change.path));
            // `None` when the previous version of this file is not known.
            let old_path = change.old_path.as_deref().unwrap_or(change.path.as_path());
            let previous_names: Option<HashSet<String>> = packet
                .change_basis
                .files
                .as_ref()
                .and_then(|files| files.get(&change.path))
                .and_then(|basis| match &basis.previous {
                    PreviousContent::Absent => Some(HashSet::new()),
                    PreviousContent::Text(content) => Some(
                        EnvSchemaExtractor::extract_references_from_source(old_path, content)
                            .into_iter()
                            .map(|r| r.var_name)
                            .collect(),
                    ),
                    PreviousContent::Unknown => None,
                });

            let previous_text = packet
                .change_basis
                .files
                .as_ref()
                .and_then(|files| files.get(&change.path))
                .and_then(|basis| match &basis.previous {
                    PreviousContent::Text(content) => Some(content.as_str()),
                    _ => None,
                });

            // One entry, and so one reason and one weight, per variable and file.
            let mut seen = HashSet::new();
            for res in refs {
                let (var_name, reference_kind) = res.into_diagnostic()?;

                if var_name == "*" || !seen.insert(var_name.clone()) {
                    continue;
                }

                if !declared_names.contains(&var_name) {
                    let was_there = previous_names
                        .as_ref()
                        .map(|names| names.contains(&var_name));
                    let untouched = match (previous_text, &current) {
                        (Some(before), Ok(now)) => {
                            leaves_alone(&change.path, before, now, &var_name)
                        }
                        _ => false,
                    };
                    let dep = EnvVarDep {
                        var_name,
                        declared: false,
                        evidence: format!(
                            "Referenced as {} in {} but not declared in any env config",
                            reference_kind,
                            change.path.display()
                        ),
                    };
                    match was_there {
                        Some(true) if untouched => {
                            packet.change_basis.kept_env_vars.insert(dep.clone())
                        }
                        Some(false) => packet.change_basis.new_env_vars.insert(dep.clone()),
                        _ => false,
                    };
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
            project_root: PathBuf::new(),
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
            project_root: PathBuf::new(),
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
        assert_eq!(impact.reasons.len(), 1);
        assert_eq!(impact.weight, 15);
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
            impact.reasons,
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

        let mut reasons = impact.reasons.clone();
        reasons.sort();
        assert_eq!(reasons, ["New environment variable dependency: NEW_VAR",]);
        assert_eq!(impact.weight, 15);
        assert_eq!(packet.env_var_deps.len(), 3);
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
                        assert_eq!(impact.reasons, expected, "{case}");
                        assert_eq!(impact.weight, 15 * expected.len() as u32, "{case}");
                        assert_eq!(packet.env_var_deps.len(), usize::from(!declared), "{case}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_line_is_left_alone_only_as_often_as_it_stood_there() {
        let read = "let a = get(\"VAR\");";
        for (previous, current, expected) in [
            (read.to_string(), format!("\n    {read}\nother();"), true),
            (read.to_string(), format!("{read}\n{read}"), false),
            (format!("{read}\n{read}"), read.to_string(), true),
            (read.to_string(), format!("{read} // now"), false),
            (
                read.to_string(),
                format!("{read}\nget(\"VAR_TWO\"); MY_VAR"),
                true,
            ),
            (
                read.to_string(),
                format!("{read}\nget(\"VAR_TWO\", \"VAR\")"),
                false,
            ),
            (
                read.to_string(),
                format!("{read}\nget(\"\u{e9}VAR\")"),
                true,
            ),
        ] {
            assert_eq!(
                leaves_alone(Path::new("a.rs"), &previous, &current, "VAR"),
                expected,
                "{previous} -> {current}"
            );
        }

        // Out of its `if`: a different program in Python only.
        let (inside, outside) = (
            "if x:\n    get(\"VAR\")  \n",
            "if x:\n    pass\nget(\"VAR\")\n",
        );
        for (path, expected) in [("a.py", false), ("a.ts", true)] {
            assert_eq!(
                leaves_alone(Path::new(path), inside, outside, "VAR"),
                expected
            );
            assert!(leaves_alone(Path::new(path), inside, inside, "VAR"));
        }
        assert!(!leaves_alone(Path::new("a.rs"), "A\nB", "A\nB", "A\nB"));
        let (old, new) = ("process.env.NodeEnv", "process.env.NextUrl");
        assert!(!leaves_alone(Path::new("a.ts"), old, new, "N"));
    }
}
