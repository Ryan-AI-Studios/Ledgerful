use crate::commands::helpers::{get_layout, load_ledger_config};
use crate::git::commit::{DEFAULT_COMMIT_MESSAGE_TEMPLATE, format_commit_message, git_commit};
use crate::ledger::*;
use crate::state::storage::StorageManager;
use miette::Result;
use owo_colors::{OwoColorize, Stream, Style};

/// Resolve a free-form category token for ledger write paths (start/atomic/adopt).
///
/// Exact canonical (case-insensitive) or frozen alias → Ok. Interactive TTY may
/// offer a Select over fuzzy suggestions. Non-interactive unknown input **fails
/// closed** (no silent closest-match).
pub(crate) fn resolve_start_category(input: &str) -> Result<Category> {
    if let Ok(category) = Category::parse_input(input) {
        return Ok(category);
    }

    let suggestions = Category::suggestions_for(input);
    if crate::util::term::is_interactive() && !suggestions.is_empty() {
        let choice = inquire::Select::new(
            &format!("Unknown ledger category '{input}'. Select a category:"),
            suggestions,
        )
        .prompt()
        .map_err(|e| miette::miette!("Category selection failed: {e}"))?;
        return Ok(choice);
    }

    Err(miette::miette!("{}", Category::format_parse_error(input)))
}

/// Reject an absolute entity before any ledger storage is opened.
///
/// A transaction signs a repository-relative entity: commit normalizes the
/// entity against the real repository root, while verification re-derives it
/// against a synthetic root (`crypto::derive_entity_normalized`). An absolute
/// entity can be normalized at commit but cannot be re-derived at verify, so
/// the entry is signed and then permanently reported as an invalid signature.
/// The documented form is a repository-relative path, with `.` for the
/// complete checkout.
fn reject_absolute_entity(entity: &str) -> Result<()> {
    ledgerful_ledger::path::ensure_repo_relative_entity(entity)
        .map_err(|offending| miette::miette!("{}", LedgerError::AbsoluteEntity(offending)))
}

#[derive(Debug, Clone, Default)]
pub struct LedgerCommitGitOptions {
    pub with_git: bool,
    pub git_message: Option<String>,
    pub signoff: bool,
    pub dry_run: bool,
}

pub fn execute_ledger_start(
    entity: String,
    category: &str,
    message: &str,
    force: bool,
) -> Result<()> {
    reject_absolute_entity(&entity)?;
    let category = resolve_start_category(category)?;
    let layout = get_layout()?;
    let mut storage = StorageManager::init_with_layout(&layout)?;
    let config = load_ledger_config(&layout)?;
    let work_root = layout.root.clone();
    let mut tx_mgr = TransactionManager::new(&mut storage, layout.root.into(), config);

    if !force {
        refuse_overlapping_start(&tx_mgr, &work_root, &entity)?;
    }
    let missing_note = missing_entity_note(work_root.as_std_path(), &entity);

    let tx_id = tx_mgr
        .start_change(TransactionRequest {
            category,
            entity,
            planned_action: Some(message.to_string()),
            ..Default::default()
        })
        .map_err(|e| miette::miette!("{}", e))?;

    println!(
        "Transaction started: {} @ {}",
        tx_id.if_supports_color(Stream::Stdout, |s| s.cyan()),
        work_root
    );
    if let Some(note) = missing_note {
        eprintln!("{note}");
    }
    Ok(())
}

/// A note for an entity that reads as a path and is not in the project. A plain
/// word such as `feature-x` is a valid entity and gets none.
fn missing_entity_note(root: &std::path::Path, entity: &str) -> Option<String> {
    let has_extension = std::path::Path::new(entity)
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|ext| {
            // `v1.2` is a version, not a file name.
            ext.chars().all(|c| c.is_ascii_alphanumeric())
                && ext.chars().any(|c| c.is_ascii_alphabetic())
        });
    if !has_extension && !entity.contains(['/', '\\']) {
        return None;
    }
    // From the root and not from the current folder, as the record is.
    let relative = crate::util::path::normalize_relative_path(root, entity).ok()?;
    if root.join(relative).symlink_metadata().is_ok() {
        return None;
    }
    Some(format!(
        "note: no file or folder {entity} in this project; the transaction is recorded under that name"
    ))
}

/// Refuse `ledger start` when any PENDING entity overlaps the new entity or
/// current dirty paths (0223). Requests exit 2 (would-block class).
fn refuse_overlapping_start(
    tx_mgr: &TransactionManager<'_>,
    work_root: &camino::Utf8Path,
    new_entity: &str,
) -> Result<()> {
    let pending = tx_mgr
        .get_all_pending()
        .map_err(|e| miette::miette!("{}", e))?;
    if pending.is_empty() {
        return Ok(());
    }

    let dirty = collect_dirty_paths_for_collision(work_root)?;
    let hits = crate::ledger::find_start_collisions(&pending, new_entity, &dirty);
    if hits.is_empty() {
        return Ok(());
    }

    // `--force` passes this check, but one entity has one open transaction.
    let same_entity = tx_mgr
        .entity_normalized(new_entity)
        .is_ok_and(|new| pending.iter().any(|tx| tx.entity_normalized == new));
    let help = if same_entity {
        "One entity can have one open transaction, and --force does not change that. Finish the open one first with `ledgerful ledger commit <tx-id> --summary '...' --reason '...'` or `ledgerful ledger rollback <tx-id> --reason '...'`."
    } else {
        "Finish the open transaction first with `ledgerful ledger commit <tx-id> --summary '...' --reason '...'` or `ledgerful ledger rollback <tx-id> --reason '...'`, or pass --force on `ledger start` to open this one beside it."
    };

    crate::output::requested_exit::request_exit(2);
    Err(crate::ledger::PendingEntityCollision {
        message: crate::ledger::format_collision_report(&hits),
        help: help.to_string(),
    }
    .into())
}

/// Dirty paths via `get_repo_status` at `layout.root` (0200 workRoot). No git spawn.
fn collect_dirty_paths_for_collision(work_root: &camino::Utf8Path) -> Result<Vec<String>> {
    let repo = crate::git::repo::open_repo(work_root.as_std_path())
        .map_err(|e| miette::miette!("Failed to open repository for collision check: {e}"))?;
    let changes = crate::git::status::get_repo_status(&repo)
        .map_err(|e| miette::miette!("Failed to read git status for collision check: {e}"))?;
    let mut paths: Vec<String> = changes
        .into_iter()
        .map(|c| c.path.to_string_lossy().into_owned())
        .collect();
    paths.sort();
    paths.dedup();
    Ok(paths)
}

pub fn execute_ledger_commit(
    tx_id: Option<String>,
    summary: &str,
    reason: &str,
    breaking: bool,
    force: bool,
    git_options: LedgerCommitGitOptions,
) -> Result<()> {
    let layout = get_layout()?;
    let mut storage = StorageManager::init_with_layout(&layout)?;
    let config = load_ledger_config(&layout)?;

    let mut tx_mgr =
        TransactionManager::new(&mut storage, layout.root.clone().into(), config.clone());

    let resolved_id = if let Some(id) = tx_id {
        tx_mgr
            .resolve_tx_id(&id)
            .map_err(|e| miette::miette!("{}", e))?
    } else {
        tx_mgr
            .get_all_pending()
            .map_err(|e| miette::miette!("{}", e))?
            .first()
            .map(|t| t.tx_id.clone())
            .ok_or_else(|| miette::miette!("No active transaction found to commit"))?
    };

    let tx_category = tx_mgr
        .get_transaction(&resolved_id)
        .map_err(|e| miette::miette!("{}", e))?
        .ok_or_else(|| miette::miette!("Transaction not found: {resolved_id}"))?
        .category
        .to_string();

    let observed = {
        let sidecar_path = layout.state_subdir().join("pending_hook_tx");
        match crate::commands::hook_post_commit::read_pending_sidecar(sidecar_path.as_std_path()) {
            Ok(Some(pending)) if pending.tx_id == resolved_id => pending.observed,
            _ => None,
        }
    };

    tx_mgr
        .commit_change(
            resolved_id.clone(),
            CommitRequest {
                change_type: ChangeType::Modify,
                summary: summary.to_string(),
                reason: reason.to_string(),
                is_breaking: breaking,
                observed,
                ..Default::default()
            },
            force,
        )
        .map_err(|e| miette::miette!("{}", e))?;

    let sidecar_path = layout.state_subdir().join("pending_hook_tx");
    if sidecar_path.exists()
        && let Ok(Some(pending)) =
            crate::commands::hook_post_commit::read_pending_sidecar(sidecar_path.as_std_path())
        && pending.tx_id == resolved_id
    {
        let _ = std::fs::remove_file(&sidecar_path);
    }

    println!(
        "{} @ {}",
        "Transaction committed"
            .if_supports_color(Stream::Stdout, |s| s.style(Style::new().green().bold())),
        layout.root
    );

    if git_options.with_git {
        execute_git_commit(
            &config.ledger.git_commit_template,
            &tx_category,
            summary,
            &resolved_id,
            git_options,
        );
    }

    Ok(())
}

fn execute_git_commit(
    configured_template: &Option<String>,
    category: &str,
    summary: &str,
    tx_id: &str,
    options: LedgerCommitGitOptions,
) {
    let message = options.git_message.unwrap_or_else(|| {
        let template = configured_template
            .as_deref()
            .unwrap_or(DEFAULT_COMMIT_MESSAGE_TEMPLATE);
        format_commit_message(template, category, summary, tx_id)
    });

    if options.dry_run {
        println!(
            "Dry run: {}",
            display_git_commit_command(&message, options.signoff)
        );
        return;
    }

    match crate::git::commit::can_commit() {
        Ok(true) => {}
        Ok(false) => {
            eprintln!(
                "{}",
                "Warning: Git commit skipped because no files are staged. Ledger commit is complete. Stage files and retry git manually.".if_supports_color(Stream::Stderr, |s| s.yellow())
            );
            return;
        }
        Err(err) => {
            eprintln!(
                "{}",
                format!(
                    "Warning: Git commit skipped: {err}. Ledger commit is complete. Resolve git state and retry manually."
                ).if_supports_color(Stream::Stderr, |s| s.yellow())

            );
            return;
        }
    }

    match git_commit(&message, options.signoff) {
        Ok(()) => println!(
            "{}",
            "Git commit created."
                .if_supports_color(Stream::Stdout, |s| s.style(Style::new().green().bold()))
        ),
        Err(err) => {
            eprintln!(
                "{}",
                format!(
                    "Warning: Git commit failed: {err}. Ledger commit is complete. Retry with: {}",
                    display_git_commit_command(&message, options.signoff)
                )
                .if_supports_color(Stream::Stderr, |s| s.yellow())
            );
        }
    }
}

fn display_git_commit_command(message: &str, signoff: bool) -> String {
    let escaped_message = message.replace('"', "\\\"");
    let mut command = format!("git commit -m \"{escaped_message}\"");
    if signoff {
        command.push_str(" --signoff");
    }
    command
}

pub fn execute_ledger_rollback(tx_id: Option<String>, reason: String) -> Result<()> {
    let layout = get_layout()?;
    let mut storage = StorageManager::init_with_layout(&layout)?;
    let config = load_ledger_config(&layout)?;
    let mut tx_mgr = TransactionManager::new(&mut storage, layout.root.into(), config);

    let resolved_id = if let Some(id) = tx_id {
        tx_mgr
            .resolve_tx_id(&id)
            .map_err(|e| miette::miette!("{}", e))?
    } else {
        tx_mgr
            .get_all_pending()
            .map_err(|e| miette::miette!("{}", e))?
            .first()
            .map(|t| t.tx_id.clone())
            .ok_or_else(|| miette::miette!("No active transaction found to rollback"))?
    };

    tx_mgr
        .rollback_change(resolved_id, reason)
        .map_err(|e| miette::miette!("{}", e))?;

    println!("Transaction rolled back.");
    Ok(())
}

/// Recover a promote-failed / HEAD-matching orphan sidecar.
///
/// `--promote`: commit the PENDING row as COMMITTED with `Unverified` status,
/// then drop the sidecar.
/// `--abandon --reason`: write a durable MAINTENANCE entry with the reason,
/// rollback the pending tx, drop the sidecar. Never silent delete without reason.
pub fn execute_ledger_recover_orphan(
    promote: bool,
    abandon: bool,
    reason: Option<String>,
) -> Result<()> {
    use crate::commands::hook_sidecar::{RECOVER_HINT, read_pending_sidecar, record_pending_entry};
    use owo_colors::{OwoColorize, Stream, Style};

    if promote == abandon {
        return Err(miette::miette!(
            "Specify exactly one of --promote or --abandon. {}",
            RECOVER_HINT
        ));
    }
    if abandon && reason.as_ref().is_none_or(|r| r.trim().is_empty()) {
        return Err(miette::miette!(
            "--abandon requires a non-empty --reason (never silent delete of promote-fail trail)"
        ));
    }

    let layout = get_layout()?;
    let sidecar_path = layout.state_subdir().join("pending_hook_tx");
    let pending = match read_pending_sidecar(sidecar_path.as_std_path())? {
        Some(p) => p,
        None => {
            return Err(miette::miette!(
                "No pending hook sidecar found — nothing to recover."
            ));
        }
    };

    // --promote must only commit a recoverable orphan for *current* HEAD
    // (message-hash heuristic). Stale sidecars must use --abandon --reason.
    if promote {
        use crate::commands::hook_sidecar::head_message_hash;
        let head_hash = head_message_hash(layout.root.as_std_path()).ok_or_else(|| {
            miette::miette!(
                "Cannot read HEAD commit message for recover-orphan --promote (message-hash bind)."
            )
        })?;
        let matches_head = pending.commit_msg_hash == head_hash;
        let is_orphan = pending.is_promote_failed() || matches_head;
        if !is_orphan {
            return Err(miette::miette!(
                "Sidecar {} is not a recoverable orphan for current HEAD (hash mismatch and not promote_failed). Use --abandon --reason \"...\" for true-stale trails. {}",
                pending.tx_id,
                RECOVER_HINT
            ));
        }
        if !matches_head {
            return Err(miette::miette!(
                "Sidecar {} is promote_failed but does not match current HEAD message-hash. Re-checkout/recreate the bind or use --abandon --reason \"...\". {}",
                pending.tx_id,
                RECOVER_HINT
            ));
        }
    }

    let mut storage = StorageManager::init_with_layout(&layout)?;
    let config = load_ledger_config(&layout)?;
    let mut tx_mgr =
        TransactionManager::new(&mut storage, layout.root.clone().into(), config.clone());

    if promote {
        record_pending_entry(&mut tx_mgr, &pending)
            .map_err(|e| miette::miette!("recover-orphan --promote failed: {}", e))?;

        let _ = std::fs::remove_file(&sidecar_path);
        println!(
            "{} Promote orphan {} committed as Unverified (coverage restored).",
            "SUCCESS:".if_supports_color(Stream::Stdout, |s| s.style(Style::new().green().bold())),
            pending
                .tx_id
                .if_supports_color(Stream::Stdout, |s| s.cyan())
        );
        return Ok(());
    }

    // abandon path
    let abandon_reason = reason.unwrap_or_default();
    let abandon_summary = format!(
        "[ABANDONED] promote orphan {} — {}",
        pending.tx_id, abandon_reason
    );

    // Durable MAINTENANCE row via atomic path so the abandon is on the chain.
    let abandon_tx = tx_mgr
        .start_change(TransactionRequest {
            category: Category::Chore,
            entity: "ledger-recovery".to_string(),
            planned_action: Some(abandon_summary.clone()),
            ..Default::default()
        })
        .map_err(|e| miette::miette!("{}", e))?;

    tx_mgr
        .commit_change(
            abandon_tx.clone(),
            CommitRequest {
                change_type: ChangeType::Modify,
                summary: abandon_summary,
                reason: abandon_reason.clone(),
                is_breaking: false,
                entry_type: Some(EntryType::Maintenance),
                verification_status: Some(VerificationStatus::Unverified),
                verification_basis: None,
                outcome_notes: Some(format!(
                    "Abandoned promote orphan pending tx {}; original summary: {}",
                    pending.tx_id, pending.summary
                )),
                ..Default::default()
            },
            true, // force: abandon must not be blocked by verify_to_commit
        )
        .map_err(|e| miette::miette!("failed to write abandon MAINTENANCE entry: {}", e))?;

    // Rollback the original pending (best-effort if already gone).
    if let Err(e) = tx_mgr.rollback_change(
        pending.tx_id.clone(),
        format!("Abandoned via recover-orphan: {abandon_reason}"),
    ) {
        tracing::warn!(
            "recover-orphan: rollback of pending {} returned: {} (continuing to drop sidecar)",
            pending.tx_id,
            e
        );
    }

    let _ = std::fs::remove_file(&sidecar_path);
    println!(
        "{} Promote orphan {} abandoned with MAINTENANCE entry {}.",
        "SUCCESS:".if_supports_color(Stream::Stdout, |s| s.style(Style::new().green().bold())),
        pending
            .tx_id
            .if_supports_color(Stream::Stdout, |s| s.cyan()),
        abandon_tx.if_supports_color(Stream::Stdout, |s| s.cyan())
    );
    Ok(())
}

pub fn execute_ledger_atomic(
    entity: &str,
    category: &str,
    summary: &str,
    reason: &str,
    force: bool,
) -> Result<()> {
    reject_absolute_entity(entity)?;
    let category = resolve_start_category(category)?;
    let layout = get_layout()?;
    let mut storage = StorageManager::init_with_layout(&layout)?;
    let config = load_ledger_config(&layout)?;
    let work_root = layout.root.clone();
    let mut tx_mgr = TransactionManager::new(&mut storage, layout.root.into(), config);

    tx_mgr
        .atomic_change(
            TransactionRequest {
                category,
                entity: entity.to_string(),
                ..Default::default()
            },
            CommitRequest {
                change_type: ChangeType::Modify,
                summary: summary.to_string(),
                reason: reason.to_string(),
                ..Default::default()
            },
            force,
        )
        .map_err(|e| miette::miette!("{}", e))?;

    println!(
        "{} @ {}",
        "Atomic change committed"
            .if_supports_color(Stream::Stdout, |s| s.style(Style::new().green().bold())),
        work_root
    );
    Ok(())
}

pub fn execute_ledger_resume(tx_id: Option<String>) -> Result<()> {
    let layout = get_layout()?;
    let mut storage = StorageManager::init_with_layout(&layout)?;
    let config = load_ledger_config(&layout)?;
    let tx_mgr = TransactionManager::new(&mut storage, layout.root.into(), config);

    if let Some(id) = tx_id {
        let full_id = tx_mgr
            .resolve_tx_id(&id)
            .map_err(|e| miette::miette!("{}", e))?;
        println!(
            "Resumed transaction: {}",
            full_id.if_supports_color(Stream::Stdout, |s| s.yellow())
        );
    } else {
        println!("Searching for most recent pending transaction in current context...");
        let pending = tx_mgr
            .get_all_pending()
            .map_err(|e| miette::miette!("{}", e))?;
        if let Some(latest) = pending.first() {
            println!(
                "Resumed most recent: {} ({})",
                latest
                    .tx_id
                    .if_supports_color(Stream::Stdout, |s| s.yellow()),
                latest
                    .entity
                    .if_supports_color(Stream::Stdout, |s| s.cyan())
            );
        } else {
            println!("No pending transactions found to resume.");
        }
    }
    Ok(())
}

pub fn execute_ledger_note(
    entity: &str,
    note: Option<String>,
    message: Option<String>,
) -> Result<()> {
    reject_absolute_entity(entity)?;
    let final_message = resolve_note_message(note, message)?;

    let layout = get_layout()?;
    let mut storage = StorageManager::init_with_layout(&layout)?;
    let config = load_ledger_config(&layout)?;
    let mut tx_mgr = TransactionManager::new(&mut storage, layout.root.into(), config);

    tx_mgr
        .atomic_change(
            TransactionRequest {
                category: Category::Chore,
                entity: entity.to_string(),
                ..Default::default()
            },
            CommitRequest {
                change_type: ChangeType::Modify,
                summary: final_message,
                reason: "Lightweight note".to_string(),
                ..Default::default()
            },
            false,
        )
        .map_err(|e| miette::miette!("{}", e))?;

    println!(
        "{}",
        "Note recorded."
            .if_supports_color(Stream::Stdout, |s| s.style(Style::new().green().bold()))
    );
    Ok(())
}

fn resolve_note_message(note: Option<String>, message: Option<String>) -> Result<String> {
    message
        .or(note)
        .ok_or_else(|| miette::miette!("A note or message must be provided."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::Category;

    #[test]
    fn test_note_precedence_behavior() {
        // Both provided -> message (flag) wins
        let res = resolve_note_message(Some("note".into()), Some("message".into())).unwrap();
        assert_eq!(res, "message");

        // Only note provided -> note wins
        let res = resolve_note_message(Some("note".into()), None).unwrap();
        assert_eq!(res, "note");

        // Only message provided -> message wins
        let res = resolve_note_message(None, Some("message".into())).unwrap();
        assert_eq!(res, "message");

        // Neither provided -> error
        let res = resolve_note_message(None, None);
        assert!(res.is_err());
    }

    #[test]
    fn a_note_only_for_a_missing_path() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        std::fs::create_dir_all(root.join("lib")).expect("mkdir");
        std::fs::write(root.join("lib/app.js"), "x").expect("write");

        for entity in ["lib/nope.js", "lib\\nope.js", "nope.js", "nope/"] {
            let note = missing_entity_note(root, entity).expect(entity);
            assert!(
                note.starts_with(&format!(
                    "note: no file or folder {entity} in this project;"
                )),
                "{note}"
            );
        }
        for entity in [
            ".",
            "lib",
            "lib/",
            "lib/app.js",
            "lib\\app.js",
            "feature-x",
            "v1.2",
            "Fix it. Then ship",
        ] {
            assert_eq!(missing_entity_note(root, entity), None, "{entity}");
        }
    }

    #[test]
    fn test_resolve_start_category_valid() {
        let result = resolve_start_category("REFACTOR");
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), Category::Refactor);

        let result = resolve_start_category("FEATURE");
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), Category::Feature);

        let result = resolve_start_category("BUGFIX");
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), Category::Bugfix);

        let result = resolve_start_category("ARCHITECTURE");
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), Category::Architecture);

        let result = resolve_start_category("INFRA");
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), Category::Infra);

        let result = resolve_start_category("TOOLING");
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), Category::Tooling);

        let result = resolve_start_category("DOCS");
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), Category::Docs);

        let result = resolve_start_category("CHORE");
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), Category::Chore);

        let result = resolve_start_category("SECURITY");
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), Category::Security);
    }

    #[test]
    fn test_resolve_start_category_aliases() {
        // 0175-C: track-language + conventional-commit aliases
        assert_eq!(resolve_start_category("UX").unwrap(), Category::Feature);
        assert_eq!(resolve_start_category("feat").unwrap(), Category::Feature);
        assert_eq!(resolve_start_category("doc").unwrap(), Category::Docs);
        assert_eq!(
            resolve_start_category("feature").unwrap(),
            Category::Feature
        );
    }

    #[test]
    fn test_resolve_start_category_invalid() {
        // Non-interactive: fail closed with full list (incl. SECURITY) + alias hint
        let result = resolve_start_category("NOT_A_CATEGORY");
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("Unknown ledger category"),
            "expected unknown-category phrasing: {err}"
        );
        assert!(err.contains("SECURITY"), "error must list SECURITY: {err}");
        assert!(
            err.contains("feat") || err.contains("alias"),
            "error must mention aliases: {err}"
        );

        // Near-miss must not silently succeed non-interactively
        let near = resolve_start_category("infr");
        assert!(
            near.is_err(),
            "non-interactive near-miss must fail closed, got {near:?}"
        );
    }

    #[test]
    fn test_display_git_commit_command_without_signoff() {
        let result = display_git_commit_command("feat: add new feature", false);
        assert_eq!(result, "git commit -m \"feat: add new feature\"");
    }

    #[test]
    fn test_display_git_commit_command_with_signoff() {
        let result = display_git_commit_command("fix: resolve bug", true);
        assert_eq!(result, "git commit -m \"fix: resolve bug\" --signoff");
    }

    #[test]
    fn test_display_git_commit_command_escapes_double_quotes() {
        let result = display_git_commit_command("feat: add \"important\" feature", false);
        assert_eq!(
            result,
            "git commit -m \"feat: add \\\"important\\\" feature\""
        );
    }

    #[serial_test::serial(cwd)]
    #[test]
    fn execute_ledger_resume_none_prints_no_pending_message() {
        execute_ledger_resume_with_test_context(|| {
            let result = execute_ledger_resume(None);
            assert!(result.is_ok());
            // The function prints to stdout; we can't capture it portably here
            // without global redirection. The test exercises the None path and
            // relies on `is_ok()` to guard a later explicit observation layer.
        });
    }

    #[serial_test::serial(cwd)]
    #[test]
    fn execute_ledger_resume_some_unknown_tx_id_returns_not_found() {
        execute_ledger_resume_with_test_context(|| {
            let result =
                execute_ledger_resume(Some("00000000-0000-0000-0000-000000000001".to_string()));
            let err = result.unwrap_err().to_string();
            assert!(
                err.contains("not found") || err.contains("'00000000-0000-0000-0000-000000000001'"),
                "unexpected error: {err}"
            );
        });
    }

    #[serial_test::serial(cwd)]
    #[test]
    fn execute_ledger_start_owner_self_collision_refuses_without_force() {
        let _ = crate::output::requested_exit::take_requested_exit_code();
        execute_ledger_resume_with_test_context(|| {
            execute_ledger_start(
                "crates/dedupe-chrome".into(),
                "FEATURE",
                "chrome work",
                false,
            )
            .expect("first start");

            std::fs::create_dir_all("crates/dedupe-chrome").expect("mkdir chrome");
            std::fs::write("crates/dedupe-chrome/foo.rs", "fn x() {}\n").expect("dirty chrome");

            let err = execute_ledger_start("crates/other".into(), "FEATURE", "adjacent", false)
                .expect_err("owner self-collision must refuse")
                .to_string();
            assert!(
                err.contains("[Ledgerful] Collision: pending tx")
                    && err.contains("owns crates/dedupe-chrome"),
                "expected grep line, got {err}"
            );
            assert!(
                err.contains("category: FEATURE") && err.contains("message: chrome work"),
                "collision report must include category and message: {err}"
            );
            assert!(
                err.contains("crates/dedupe-chrome/foo.rs")
                    || err.contains("crates\\dedupe-chrome\\foo.rs"),
                "overlapping dirty path must be listed: {err}"
            );
            assert_eq!(
                crate::output::requested_exit::take_requested_exit_code(),
                Some(2)
            );
        });
    }

    #[serial_test::serial(cwd)]
    #[test]
    fn execute_ledger_start_force_bypasses_collision() {
        let _ = crate::output::requested_exit::take_requested_exit_code();
        execute_ledger_resume_with_test_context(|| {
            execute_ledger_start(
                "crates/dedupe-chrome".into(),
                "FEATURE",
                "chrome work",
                false,
            )
            .expect("first start");

            std::fs::create_dir_all("crates/dedupe-chrome").expect("mkdir chrome");
            std::fs::write("crates/dedupe-chrome/foo.rs", "fn x() {}\n").expect("dirty chrome");

            execute_ledger_start("crates/other".into(), "FEATURE", "adjacent", true)
                .expect("--force must start anyway");
            assert_eq!(
                crate::output::requested_exit::take_requested_exit_code(),
                None
            );
        });
    }

    #[serial_test::serial(cwd)]
    #[test]
    fn execute_ledger_start_overlapping_entity_refuses() {
        let _ = crate::output::requested_exit::take_requested_exit_code();
        execute_ledger_resume_with_test_context(|| {
            execute_ledger_start(
                "crates/dedupe-chrome".into(),
                "FEATURE",
                "chrome work",
                false,
            )
            .expect("first start");

            let err = execute_ledger_start(
                "crates/dedupe-chrome/nested".into(),
                "FEATURE",
                "nested",
                false,
            )
            .expect_err("overlapping entity must refuse")
            .to_string();
            assert!(
                err.contains("[Ledgerful] Collision: pending tx")
                    && err.contains("owns crates/dedupe-chrome"),
                "expected grep line, got {err}"
            );
            assert_eq!(
                crate::output::requested_exit::take_requested_exit_code(),
                Some(2)
            );
        });
    }

    #[serial_test::serial(cwd)]
    #[test]
    fn execute_ledger_start_disjoint_dirty_and_entity_succeeds() {
        let _ = crate::output::requested_exit::take_requested_exit_code();
        execute_ledger_resume_with_test_context(|| {
            execute_ledger_start(
                "crates/dedupe-chrome".into(),
                "FEATURE",
                "chrome work",
                false,
            )
            .expect("first start");

            std::fs::create_dir_all("crates/other/src").expect("mkdir other");
            std::fs::write("crates/other/src/lib.rs", "fn y() {}\n").expect("dirty other");

            execute_ledger_start("crates/other".into(), "FEATURE", "other crate", false)
                .expect("disjoint dirty+entity must start");
            assert_eq!(
                crate::output::requested_exit::take_requested_exit_code(),
                None
            );
        });
    }

    fn execute_ledger_resume_with_test_context<F>(test: F)
    where
        F: FnOnce(),
    {
        use std::io::Write as _;

        let tmp = tempfile::tempdir().unwrap();
        let root = camino::Utf8Path::from_path(tmp.path()).unwrap();
        let _guard = CwdGuard::enter(root.as_std_path());

        let out = std::process::Command::new("git")
            .args(["init"])
            .current_dir(root.as_std_path())
            .output()
            .expect("git init failed");
        assert!(out.status.success(), "git init failed: {:?}", out);

        for (key, value) in [("user.name", "Test"), ("user.email", "test@test.com")] {
            let out = std::process::Command::new("git")
                .args(["config", key, value])
                .current_dir(root.as_std_path())
                .output()
                .unwrap_or_else(|_| panic!("git config {key} failed"));
            assert!(out.status.success(), "git config {key} failed: {:?}", out);
        }

        let mut file = std::fs::File::create(root.join(".gitignore")).unwrap();
        file.write_all(b".ledgerful/\n").unwrap();

        crate::commands::init::execute_init(true, false).unwrap();

        test();
    }

    struct CwdGuard {
        original: std::path::PathBuf,
    }

    impl CwdGuard {
        fn enter(path: &std::path::Path) -> Self {
            let original = std::env::current_dir().unwrap();
            std::env::set_current_dir(path).unwrap();
            CwdGuard { original }
        }
    }

    impl Drop for CwdGuard {
        fn drop(&mut self) {
            let _ = std::env::set_current_dir(&self.original);
        }
    }
}
