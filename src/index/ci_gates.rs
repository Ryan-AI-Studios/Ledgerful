mod circleci;
pub use circleci::parse_circleci;
mod github_actions;
pub use github_actions::parse_github_actions;
mod gitlab_ci;
pub use gitlab_ci::parse_gitlab_ci;
mod makefile;
pub use makefile::{extract_makefile_steps, parse_makefile};

use crate::impact::packet::{ChangedFile, CiConfigChange};
use crate::state::storage::StorageManager;
use miette::{IntoDiagnostic, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tracing::{info, warn};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CIGateStats {
    pub total_gates: usize,
    pub github_actions_gates: usize,
    pub gitlab_ci_gates: usize,
    pub circleci_gates: usize,
    pub makefile_gates: usize,
    pub files_processed: usize,
}

struct CIGateRow {
    platform: String,
    job_name: String,
    trigger: Option<String>,
    steps: Option<String>,
    workflow_name: Option<String>,
    environment: Option<String>,
    artifacts: Option<String>,
    release_gates: Option<String>,
    job_if: Option<String>,
    needs: Option<String>,
    uses: Option<String>,
}

pub struct CIGateExtractor<'a> {
    storage: &'a StorageManager,
    repo_path: PathBuf,
}

impl<'a> CIGateExtractor<'a> {
    pub fn new(storage: &'a StorageManager, repo_path: PathBuf) -> Self {
        Self { storage, repo_path }
    }

    pub fn extract(&self) -> Result<CIGateStats> {
        self.extract_from_listing(self.read_workflow_listing())
    }

    /// Raw `.github/workflows` directory listing, in filesystem order.
    fn read_workflow_listing(&self) -> Vec<PathBuf> {
        let workflows_dir = self.repo_path.join(".github").join("workflows");
        match std::fs::read_dir(&workflows_dir) {
            Ok(entries) => entries.flatten().map(|entry| entry.path()).collect(),
            Err(_) => Vec::new(),
        }
    }

    /// [`extract`](Self::extract) over a given workflow listing. The listing
    /// is sorted before any `project_files` row is created, so new CI file
    /// ids do not depend on directory enumeration order (0619).
    pub(crate) fn extract_from_listing(
        &self,
        workflow_listing: Vec<PathBuf>,
    ) -> Result<CIGateStats> {
        // 1. Ensure all CI config files are registered in project_files
        let ci_files = self.discover_ci_files(workflow_listing);

        if ci_files.is_empty() {
            info!("CI gates extraction: no CI config files found");
            return Ok(CIGateStats {
                total_gates: 0,
                github_actions_gates: 0,
                gitlab_ci_gates: 0,
                circleci_gates: 0,
                makefile_gates: 0,
                files_processed: 0,
            });
        }

        // 2. Clear existing ci_gates data before re-indexing
        {
            let conn = self.storage.get_connection();
            conn.execute("DELETE FROM ci_gates", []).into_diagnostic()?;
        }

        let now = chrono::Utc::now().to_rfc3339();
        let mut total_gates = 0usize;
        let mut github_actions_gates = 0usize;
        let mut gitlab_ci_gates = 0usize;
        let mut circleci_gates = 0usize;
        let mut makefile_gates = 0usize;
        let mut files_processed = 0usize;

        for (relative_path, platform) in &ci_files {
            let full_path = self.repo_path.join(relative_path);
            let content = match std::fs::read_to_string(&full_path) {
                Ok(c) => c,
                Err(e) => {
                    warn!("Failed to read CI config file {}: {}", relative_path, e);
                    continue;
                }
            };

            // Parse based on platform
            let gates = match platform.as_str() {
                "github_actions" => parse_github_actions(&content, Some(relative_path.as_str())),
                "gitlab_ci" => parse_gitlab_ci(&content),
                "circleci" => parse_circleci(&content),
                "makefile" => parse_makefile(&content),
                _ => Vec::new(),
            };

            let mut rows = Vec::with_capacity(gates.len());
            for gate in &gates {
                rows.push(CIGateRow {
                    platform: platform.clone(),
                    job_name: gate.job_name.clone(),
                    trigger: gate.trigger.clone(),
                    steps: gate.steps.clone(),
                    workflow_name: gate.workflow_name.clone(),
                    environment: gate.environment.clone(),
                    artifacts: gate
                        .artifacts
                        .as_ref()
                        .map(|a| serde_json::to_string(a).unwrap_or_default()),
                    release_gates: gate
                        .release_gates
                        .as_ref()
                        .map(|a| serde_json::to_string(a).unwrap_or_default()),
                    job_if: gate.job_if.clone(),
                    needs: gate.needs.clone(),
                    uses: gate.uses.clone(),
                });

                match platform.as_str() {
                    "github_actions" => github_actions_gates += 1,
                    "gitlab_ci" => gitlab_ci_gates += 1,
                    "circleci" => circleci_gates += 1,
                    "makefile" => makefile_gates += 1,
                    _ => {}
                }

                total_gates += 1;
            }

            self.write_file_gates(relative_path, &content, &now, &rows)?;
            files_processed += 1;
        }

        info!(
            "CI gates extraction complete: {} gates from {} files ({} GitHub Actions, {} GitLab CI, {} CircleCI, {} Makefile)",
            total_gates,
            files_processed,
            github_actions_gates,
            gitlab_ci_gates,
            circleci_gates,
            makefile_gates
        );

        Ok(CIGateStats {
            total_gates,
            github_actions_gates,
            gitlab_ci_gates,
            circleci_gates,
            makefile_gates,
            files_processed,
        })
    }

    fn discover_ci_files(&self, workflow_listing: Vec<PathBuf>) -> Vec<(String, String)> {
        // GitHub Actions: .github/workflows/*.yml and *.yaml, in byte order of
        // the normalized relative path.
        let mut workflows: Vec<String> = workflow_listing
            .iter()
            .filter(|path| {
                path.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| ext == "yml" || ext == "yaml")
            })
            .filter_map(|path| path.strip_prefix(&self.repo_path).ok())
            .map(|relative| relative.to_string_lossy().replace('\\', "/"))
            .collect();
        workflows.sort();
        workflows.dedup();
        let mut ci_files: Vec<(String, String)> = workflows
            .into_iter()
            .map(|relative| (relative, "github_actions".to_string()))
            .collect();

        // GitLab CI: .gitlab-ci.yml
        let gitlab_ci_path = self.repo_path.join(".gitlab-ci.yml");
        if gitlab_ci_path.exists() {
            ci_files.push((".gitlab-ci.yml".to_string(), "gitlab_ci".to_string()));
        }

        // CircleCI: .circleci/config.yml
        let circleci_path = self.repo_path.join(".circleci").join("config.yml");
        if circleci_path.exists() {
            ci_files.push((".circleci/config.yml".to_string(), "circleci".to_string()));
        }

        // Makefiles
        for makefile_name in &["Makefile", "makefile", "GNUmakefile"] {
            let makefile_path = self.repo_path.join(makefile_name);
            if makefile_path.exists() {
                ci_files.push((makefile_name.to_string(), "makefile".to_string()));
            }
        }

        ci_files
    }

    /// Resolve or create the CI file's `project_files` record and write its
    /// gates in one `IMMEDIATE` transaction (0620), so a concurrent full index
    /// cannot clear the record and reuse its id between the two. Returns the id.
    fn write_file_gates(
        &self,
        relative_path: &str,
        content: &str,
        now: &str,
        rows: &[CIGateRow],
    ) -> Result<i64> {
        let conn = self.storage.get_connection();
        let tx =
            rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)
                .into_diagnostic()?;
        let file_id = Self::ensure_file_entry(&tx, relative_path, content, now)?;
        #[cfg(test)]
        crate::index::rows::enrichment_write_gap();
        Self::insert_gates(&tx, file_id, rows, now)?;
        tx.commit().into_diagnostic()?;
        Ok(file_id)
    }

    /// The CI file's record id inside the caller's transaction: an existing
    /// record under any slash variant of the path is reused as is, a new one
    /// takes an allocator id.
    fn ensure_file_entry(
        tx: &rusqlite::Transaction<'_>,
        relative_path: &str,
        content: &str,
        now: &str,
    ) -> Result<i64> {
        let content_hash = blake3::hash(content.as_bytes()).to_hex().to_string();
        if let Some(id) = crate::index::rows::find_file_id_by_path_variants(tx, relative_path)? {
            return Ok(id);
        }
        let id = crate::index::rows::FileIdAllocator::begin(tx)?.allocate()?;
        tx.execute(
            "INSERT INTO project_files (id, file_path, language, content_hash, file_size, parser_version, parse_status, last_indexed_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                id,
                relative_path,
                "YAML", // Most CI configs are YAML
                content_hash,
                content.len() as i64,
                "1",
                "OK",
                now,
            ],
        )
        .into_diagnostic()?;
        Ok(id)
    }

    fn insert_gates(
        tx: &rusqlite::Transaction<'_>,
        ci_file_id: i64,
        rows: &[CIGateRow],
        now: &str,
    ) -> Result<()> {
        for row in rows {
            tx.execute(
                "INSERT INTO ci_gates (ci_file_id, platform, job_name, trigger, steps, workflow_name, environment, artifacts, release_gates, job_if, needs, uses, last_indexed_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                rusqlite::params![
                    ci_file_id,
                    row.platform,
                    row.job_name,
                    row.trigger,
                    row.steps,
                    row.workflow_name,
                    row.environment,
                    row.artifacts,
                    row.release_gates,
                    row.job_if,
                    row.needs,
                    row.uses,
                    now,
                ],
            )
            .into_diagnostic()?;
        }
        Ok(())
    }
}

// --- Parsed CI gate struct (used internally during extraction) ---

#[derive(Default)]
pub struct ParsedCIGate {
    job_name: String,
    trigger: Option<String>,
    steps: Option<String>,
    workflow_name: Option<String>,
    environment: Option<String>,
    artifacts: Option<Vec<String>>,
    release_gates: Option<Vec<String>>,
    job_if: Option<String>,
    needs: Option<String>,
    uses: Option<String>,
}

// --- GitHub Actions Parser (delegated to ci_gates::github_actions) ---

// --- GitLab CI Parser (delegated to ci_gates::gitlab_ci) ---

// --- CircleCI Parser (delegated to ci_gates::circleci) ---

// --- Makefile Parser (delegated to ci_gates::makefile) ---

// --- CI Self-Awareness Detection ---

pub fn is_ci_config_changed(changed_files: &[ChangedFile]) -> Option<CiConfigChange> {
    let mut result = CiConfigChange::default();
    for file in changed_files {
        let path_str = file.path.to_string_lossy().replace('\\', "/");
        if is_pre_commit_path(&path_str) {
            result.pre_commit_files.push(path_str.clone());
            continue;
        }
        if is_generated_ci_path(&path_str) {
            result.generated_ci_files.push(path_str.clone());
            continue;
        }
        if is_known_ci_path(&path_str) {
            if is_root_makefile(&path_str) {
                let has_ci_targets = file.ci_gates.iter().any(|g| {
                    g.platform == "makefile"
                        && ["test", "build", "deploy", "lint", "ci"].contains(&g.job_name.as_str())
                });
                if has_ci_targets {
                    result.known_ci_files.push(path_str.clone());
                } else if file.ci_gates.is_empty()
                    && let Ok(content) = std::fs::read_to_string(&file.path)
                    && makefile_has_ci_targets(&content)
                {
                    result.known_ci_files.push(path_str.clone());
                }
            } else {
                result.known_ci_files.push(path_str.clone());
            }
            continue;
        }
        if is_unknown_ci_path(&path_str) {
            result.unknown_ci_files.push(path_str.clone());
        }
    }
    result.source_changed = changed_files
        .iter()
        .any(|c| c.symbols.is_some() || c.imports.is_some());
    result.known_ci_files.sort();
    result.unknown_ci_files.sort();
    result.pre_commit_files.sort();
    result.generated_ci_files.sort();
    if !result.known_ci_files.is_empty()
        || !result.unknown_ci_files.is_empty()
        || !result.pre_commit_files.is_empty()
        || !result.generated_ci_files.is_empty()
    {
        Some(result)
    } else {
        None
    }
}

pub fn detect_pre_commit_changes(changed_files: &[ChangedFile]) -> Vec<String> {
    let mut result = Vec::new();
    for file in changed_files {
        let path_str = file.path.to_string_lossy().replace('\\', "/");
        if is_pre_commit_path(&path_str) {
            result.push(path_str);
        }
    }
    result.sort();
    result
}

pub fn is_generated_ci_file(content: &str) -> bool {
    for line in content.lines().take(10) {
        let trimmed = line.trim();
        if trimmed.starts_with("# auto-generated")
            || trimmed.starts_with("# generated")
            || trimmed.contains("@generated")
        {
            return true;
        }
    }
    false
}

pub fn makefile_has_ci_targets(content: &str) -> bool {
    let ci_targets: &[&str] = &["test", "build", "deploy", "lint", "ci"];
    let gates = parse_makefile(content);
    gates
        .iter()
        .any(|g| ci_targets.contains(&g.job_name.as_str()))
}

// --- Path matching helpers ---

fn is_known_ci_path(path: &str) -> bool {
    if path.starts_with(".github/workflows/") && (path.ends_with(".yml") || path.ends_with(".yaml"))
    {
        return true;
    }
    if path == ".gitlab-ci.yml"
        || path.starts_with("Jenkinsfile")
        || path == ".circleci/config.yml"
        || path == ".travis.yml"
        || path == "azure-pipelines.yml"
        || is_root_makefile(path)
    {
        return true;
    }
    false
}

fn is_root_makefile(path: &str) -> bool {
    path == "Makefile" || path == "makefile" || path == "GNUmakefile"
}
fn is_unknown_ci_path(path: &str) -> bool {
    if path.starts_with(".github/") && !path.starts_with(".github/workflows/") {
        return true;
    }
    path.starts_with(".ci/") || path.starts_with("ci/")
}
fn is_pre_commit_path(path: &str) -> bool {
    path == ".pre-commit-config.yaml" || path == "lefthook.yml" || path.starts_with(".husky/")
}
fn is_generated_ci_path(path: &str) -> bool {
    path.starts_with(".github/workflows/generated-")
        && (path.ends_with(".yml") || path.ends_with(".yaml"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 0620 (D7): the per-file write begins `IMMEDIATE`: with another
    /// connection holding the write lock it waits (busy handler observed),
    /// then inserts. Called directly: `extract` deletes `ci_gates` first.
    #[test]
    #[allow(non_snake_case)]
    fn ci_gates_ensure_file_entry__competing_writer__waits_then_inserts() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("ledger.db");
        let root = camino::Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).unwrap();
        let mut storage = StorageManager::init_staging(&db_path, root).unwrap();
        let (committer, calls) =
            crate::index::rows::hold_write_lock_until_busy(&db_path, storage.get_connection_mut());
        let extractor = CIGateExtractor::new(&storage, dir.path().to_path_buf());
        let result =
            extractor.write_file_gates(".github/workflows/ci.yml", "name: ci\n", "now", &[]);
        let seen = committer.join().unwrap();
        let id = result.expect("waits, then inserts");
        assert!(
            seen && calls.load(std::sync::atomic::Ordering::SeqCst) >= 1,
            "the busy handler was not called (not an IMMEDIATE begin?)"
        );
        let stored: String = storage
            .get_connection()
            .query_row(
                "SELECT file_path FROM project_files WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stored, ".github/workflows/ci.yml");
    }

    #[test]
    fn test_parse_github_actions_basic() {
        let content = r#"
name: CI
on:
  push:
    branches: [main]
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - name: Build
        run: cargo build
"#;
        let gates = parse_github_actions(content, Some("ci.yml"));
        assert!(!gates.is_empty());
        assert_eq!(gates[0].job_name, "build");
        assert_eq!(gates[0].workflow_name, Some("CI".to_string()));
        assert_eq!(gates[0].trigger.as_deref(), Some("push"));
    }

    #[test]
    fn parse_github_actions_branches_and_cron_are_not_triggers() {
        let content = r#"
name: CI
on:
  push:
    branches:
      - main
      - feat/**
  pull_request:
  schedule:
    - cron: '0 4 * * *'
jobs:
  build:
    runs-on: ubuntu-latest
"#;
        let gates = parse_github_actions(content, Some("ci.yml"));
        assert_eq!(gates.len(), 1);
        assert_eq!(
            gates[0].trigger.as_deref(),
            Some("pull_request, push, schedule")
        );
        let t = gates[0].trigger.as_deref().unwrap_or("");
        assert!(!t.contains("main"));
        assert!(!t.contains("feat"));
        assert!(!t.contains("cron"));
    }

    #[test]
    fn parse_github_actions_inline_comment_keeps_event_name() {
        let content = r#"
on:
  push: # trigger on commits
jobs:
  build:
    runs-on: ubuntu-latest
"#;
        let gates = parse_github_actions(content, Some("ci.yml"));
        assert_eq!(gates[0].trigger.as_deref(), Some("push"));
    }

    #[test]
    fn parse_github_actions_scalar_needs() {
        let content = r#"
on: push
jobs:
  clippy:
    needs: web-build
    runs-on: ubuntu-latest
"#;
        let gates = parse_github_actions(content, Some("ci.yml"));
        assert_eq!(gates[0].needs.as_deref(), Some("web-build"));
    }

    #[test]
    fn parse_github_actions_inline_on_list_strips_brackets() {
        let content = r#"
on: [push, pull_request]
jobs:
  build:
    runs-on: ubuntu-latest
"#;
        let gates = parse_github_actions(content, Some("ci.yml"));
        assert_eq!(gates[0].trigger.as_deref(), Some("pull_request, push"));
    }

    #[test]
    fn parse_github_actions_dispatch_and_call_are_triggers() {
        let content = r#"
on:
  workflow_dispatch:
  workflow_call:
jobs:
  build:
    runs-on: ubuntu-latest
"#;
        let gates = parse_github_actions(content, Some("ci.yml"));
        assert_eq!(
            gates[0].trigger.as_deref(),
            Some("workflow_call, workflow_dispatch")
        );
    }

    #[test]
    fn parse_github_actions_inline_flow_push_is_trigger() {
        let content = r#"
on:
  push: {branches: [main]}
jobs:
  build:
    runs-on: ubuntu-latest
"#;
        let gates = parse_github_actions(content, Some("ci.yml"));
        assert_eq!(gates.len(), 1);
        assert_eq!(gates[0].trigger.as_deref(), Some("push"));
        let t = gates[0].trigger.as_deref().unwrap_or("");
        assert!(!t.contains("branches"));
        assert!(!t.contains("main"));
    }

    #[test]
    fn parse_github_actions_inline_null_push_is_trigger() {
        let content = r#"
on:
  push: null
jobs:
  build:
    runs-on: ubuntu-latest
"#;
        let gates = parse_github_actions(content, Some("ci.yml"));
        assert_eq!(gates[0].trigger.as_deref(), Some("push"));
    }

    #[test]
    fn parse_github_actions_inline_empty_dispatch_is_trigger() {
        let content = r#"
on:
  workflow_dispatch: {}
jobs:
  build:
    runs-on: ubuntu-latest
"#;
        let gates = parse_github_actions(content, Some("ci.yml"));
        assert_eq!(gates[0].trigger.as_deref(), Some("workflow_dispatch"));
    }

    #[test]
    fn parse_github_actions_space_before_colon_is_trigger() {
        let content = r#"
on:
  push : {branches: [main]}
jobs:
  build:
    runs-on: ubuntu-latest
"#;
        let gates = parse_github_actions(content, Some("ci.yml"));
        assert_eq!(gates[0].trigger.as_deref(), Some("push"));
        let t = gates[0].trigger.as_deref().unwrap_or("");
        assert!(!t.contains("branches"));
    }

    #[test]
    fn parse_github_actions_job_if_needs_after_steps() {
        let content = r#"
on: push
jobs:
  scan:
    runs-on: ubuntu-latest
    steps:
      - run: echo hi
    if: github.event_name == 'push'
    needs: build
    environment: production
"#;
        let gates = parse_github_actions(content, Some("ci.yml"));
        assert_eq!(gates.len(), 1);
        assert_eq!(
            gates[0].job_if.as_deref(),
            Some("github.event_name == 'push'")
        );
        assert_eq!(gates[0].needs.as_deref(), Some("build"));
        assert_eq!(gates[0].environment.as_deref(), Some("production"));
        assert_eq!(gates[0].steps.as_deref(), Some("echo hi"));
    }

    #[test]
    fn parse_github_actions_on_flow_map_is_not_name_list() {
        let content = r#"
on: {push: {branches: [main]}}
jobs:
  build:
    runs-on: ubuntu-latest
"#;
        let gates = parse_github_actions(content, Some("ci.yml"));
        assert_eq!(gates.len(), 1);
        assert_eq!(gates[0].job_name, "build");
        assert!(gates[0].trigger.is_none());
    }

    #[test]
    fn parse_github_actions_four_space_on_child_is_not_trigger() {
        let content =
            "on:\n    push: {branches: [main]}\njobs:\n  build:\n    runs-on: ubuntu-latest\n";
        let gates = parse_github_actions(content, Some("ci.yml"));
        assert_eq!(gates.len(), 1);
        assert_eq!(gates[0].job_name, "build");
        assert!(gates[0].trigger.is_none());
    }

    #[test]
    fn parse_github_actions_quoted_push_key_is_known_limit() {
        let content = r#"
on:
  "push": {branches: [main]}
jobs:
  build:
    runs-on: ubuntu-latest
"#;
        let gates = parse_github_actions(content, Some("ci.yml"));
        assert_eq!(gates.len(), 1);
        assert_eq!(gates[0].trigger.as_deref(), Some("\"push\""));
    }

    #[test]
    fn parse_github_actions_job_if_needs_uses() {
        let content = r#"
on: push
jobs:
  call:
    uses: org/repo/.github/workflows/ci.yml@main
  clippy:
    needs: [web-build, fmt]
    if: github.event_name == 'push'
    runs-on: ubuntu-latest
    steps:
      - run: cargo clippy
"#;
        let gates = parse_github_actions(content, Some("ci.yml"));
        let call = gates.iter().find(|g| g.job_name == "call").expect("call");
        assert_eq!(
            call.uses.as_deref(),
            Some("org/repo/.github/workflows/ci.yml@main")
        );
        let clippy = gates
            .iter()
            .find(|g| g.job_name == "clippy")
            .expect("clippy");
        assert_eq!(clippy.needs.as_deref(), Some("fmt, web-build"));
        assert_eq!(
            clippy.job_if.as_deref(),
            Some("github.event_name == 'push'")
        );
        assert!(clippy.uses.is_none());
    }

    #[test]
    fn parse_github_actions_step_if_uses_do_not_leak() {
        let content = r#"
on: push
jobs:
  scan:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - name: Archive
        if: matrix.archive == 'tar'
        uses: actions/upload-artifact@v4
"#;
        let gates = parse_github_actions(content, Some("ci.yml"));
        assert_eq!(gates.len(), 1);
        assert!(gates[0].uses.is_none());
        assert!(gates[0].job_if.is_none());
    }

    #[test]
    fn parse_github_actions_folded_if_joins_continuation() {
        let content = r#"
on: pull_request
jobs:
  tag:
    if: >
      github.event_name == 'pull_request' &&
      github.event.pull_request.merged == true
    runs-on: ubuntu-latest
    steps:
      - run: echo tag
"#;
        let gates = parse_github_actions(content, Some("ci.yml"));
        let ifs = gates[0].job_if.as_deref().unwrap_or("");
        assert_ne!(ifs, ">");
        assert!(ifs.contains("github.event_name == 'pull_request'"));
        assert!(ifs.contains("github.event.pull_request.merged == true"));
    }

    #[test]
    fn parse_github_actions_block_sequence_needs() {
        let content = r#"
on: push
jobs:
  publish:
    needs:
      - build
      - sbom
    runs-on: ubuntu-latest
    steps:
      - run: echo ok
"#;
        let gates = parse_github_actions(content, Some("ci.yml"));
        assert_eq!(gates[0].needs.as_deref(), Some("build, sbom"));
    }

    #[test]
    fn parse_github_actions_no_jobs_yields_empty() {
        let content = "name: Empty\non:\n  push:\n";
        let gates = parse_github_actions(content, Some("empty.yml"));
        assert!(gates.is_empty());
    }

    #[test]
    fn parse_makefile_still_compiles_and_parses() {
        let gates = parse_makefile("all:\n\techo hi\n");
        assert_eq!(gates[0].job_name, "all");
        assert_eq!(gates[0].trigger.as_deref(), Some("manual"));
        assert!(gates[0].job_if.is_none());
    }

    #[test]
    fn test_parse_github_actions_filename_fallback_when_name_missing() {
        let content = r#"
on:
  push:
    branches: [main]
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - run: cargo build
"#;
        let gates = parse_github_actions(content, Some("deploy.yml"));
        assert!(!gates.is_empty());
        assert_eq!(gates[0].workflow_name, Some("deploy".to_string()));
    }

    #[test]
    fn test_parse_github_actions_step_name_does_not_override_workflow_name() {
        let content = r#"
name: CI
on:
  push:
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - name: Build
      - name: Upload
"#;
        let gates = parse_github_actions(content, Some("ci.yml"));
        assert!(!gates.is_empty());
        assert_eq!(gates[0].workflow_name, Some("CI".to_string()));
    }

    #[test]
    fn test_parse_github_actions_job_name_does_not_override_workflow_name() {
        let content = r#"
name: CI
on:
  push:
jobs:
  build:
    name: Run CI
    runs-on: ubuntu-latest
"#;
        let gates = parse_github_actions(content, Some("ci.yml"));
        assert!(!gates.is_empty());
        assert_eq!(gates[0].workflow_name, Some("CI".to_string()));
    }
    #[test]
    fn test_parse_gitlab_ci_basic() {
        let content = r#"
stages:
  - build
build_job:
  stage: build
  script:
    - cargo build
"#;
        let gates = parse_gitlab_ci(content);
        assert!(!gates.is_empty());
        assert_eq!(gates[0].job_name, "build_job");
    }

    #[test]
    fn test_parse_circleci_basic() {
        let content = r#"
version: 2.1
jobs:
  build:
    steps:
      - run: cargo build
"#;
        let gates = parse_circleci(content);
        assert!(!gates.is_empty());
        assert_eq!(gates[0].job_name, "build");
    }

    #[test]
    fn test_parse_makefile_basic() {
        let content = "test:\n\tcargo test\n";
        let gates = parse_makefile(content);
        assert!(!gates.is_empty());
        assert_eq!(gates[0].job_name, "test");
    }

    type GateRow = Vec<Option<String>>;

    /// 0619: runs the production extraction on a fresh DB with the raw
    /// workflow listing in ascending or descending order. Returns the
    /// `file_path → id` map and the `ci_gates` rows (every column except
    /// `id` and `last_indexed_at`, joined to `file_path`).
    fn ci_extract_with_listing(
        repo: &std::path::Path,
        descending: bool,
    ) -> (Vec<(String, i64)>, Vec<GateRow>) {
        let mut conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::state::migrations::get_migrations()
            .to_latest(&mut conn)
            .unwrap();
        let storage = StorageManager::init_from_conn(conn);
        let extractor = CIGateExtractor::new(&storage, repo.to_path_buf());
        let mut listing = extractor.read_workflow_listing();
        listing.sort();
        if descending {
            listing.reverse();
        }
        let stats = extractor.extract_from_listing(listing).expect("extract");
        assert_eq!(stats.files_processed, 4);
        let conn = storage.get_connection();
        let mut stmt = conn
            .prepare("SELECT file_path, id FROM project_files ORDER BY id")
            .unwrap();
        let ids = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let mut stmt = conn
            .prepare(
                "SELECT pf.file_path, g.platform, g.job_name, g.trigger, g.steps, g.workflow_name, \
                 g.environment, g.artifacts, g.release_gates, g.job_if, g.needs, g.uses \
                 FROM ci_gates g JOIN project_files pf ON pf.id = g.ci_file_id \
                 ORDER BY pf.file_path, g.platform, g.job_name",
            )
            .unwrap();
        let rows = stmt
            .query_map([], |r| {
                (0..12)
                    .map(|i| r.get::<_, Option<String>>(i))
                    .collect::<Result<GateRow, _>>()
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        (ids, rows)
    }

    /// 0619 DoD-3: new CI `project_files` ids follow the sorted workflow path,
    /// not directory enumeration order.
    #[test]
    fn ci_file_ids_independent_of_workflow_listing_order() {
        let dir = tempfile::tempdir().unwrap();
        let workflows = dir.path().join(".github").join("workflows");
        std::fs::create_dir_all(&workflows).unwrap();
        for name in ["z", "a", "m"] {
            std::fs::write(
                workflows.join(format!("{name}.yml")),
                format!(
                    "name: {name}\non: push\njobs:\n  build_{name}:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo {name}\n"
                ),
            )
            .unwrap();
        }
        // `GNUmakefile`, not `Makefile`: on a case-insensitive filesystem
        // `Makefile` also matches the `makefile` probe (reported, out of scope).
        std::fs::write(dir.path().join("GNUmakefile"), "test:\n\tcargo test\n").unwrap();

        let (ids_up, rows_up) = ci_extract_with_listing(dir.path(), false);
        let (ids_down, rows_down) = ci_extract_with_listing(dir.path(), true);
        let expected = vec![
            (".github/workflows/a.yml".to_string(), 1),
            (".github/workflows/m.yml".to_string(), 2),
            (".github/workflows/z.yml".to_string(), 3),
            ("GNUmakefile".to_string(), 4),
        ];
        assert_eq!(ids_up, expected, "ascending listing");
        assert_eq!(ids_down, expected, "descending listing gives the same ids");
        assert!(!rows_up.is_empty(), "ci_gates rows were written");
        assert_eq!(rows_up, rows_down, "same ci_gates rows");
    }
}
