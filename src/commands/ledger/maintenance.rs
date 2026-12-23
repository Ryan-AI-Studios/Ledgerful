use crate::commands::helpers::{get_layout, load_ledger_config};
use crate::ledger::*;
use crate::state::storage::StorageManager;
use miette::{IntoDiagnostic, Result};
use owo_colors::{OwoColorize, Stream, Style};

use super::lifecycle::resolve_start_category;

pub fn execute_ledger_reconcile(
    tx_id: Option<String>,
    pattern: Option<String>,
    all: bool,
    reason: Option<String>,
) -> Result<()> {
    let layout = get_layout()?;
    let mut storage = StorageManager::init_with_layout(&layout)?;
    let config = load_ledger_config(&layout)?;
    let mut tx_mgr = TransactionManager::new(&mut storage, layout.root.into(), config);

    tx_mgr
        .reconcile_drift(tx_id, pattern, all, reason.unwrap_or_default())
        .map_err(|e| miette::miette!("{}", e))?;

    println!(
        "{}",
        "Drift reconciled.".if_supports_color(Stream::Stdout, |s| s.green())
    );
    Ok(())
}

pub fn execute_ledger_adopt(
    pattern: Option<String>,
    all: bool,
    category: &str,
    summary: &str,
    reason: &str,
) -> Result<()> {
    let category = resolve_start_category(category)?;
    let layout = get_layout()?;
    let mut storage = StorageManager::init_with_layout(&layout)?;
    let config = load_ledger_config(&layout)?;
    let mut tx_mgr = TransactionManager::new(&mut storage, layout.root.into(), config);

    // Collect unaudited drift entities *before* adopt to derive real file set for KG edges.
    // adopt_drift returns the tx_ids it promoted; we then gather files from each.
    let adopted_tx_ids = tx_mgr
        .adopt_drift(None, pattern, all, Some(reason.to_string()))
        .map_err(|e| miette::miette!("{}", e))?;

    if adopted_tx_ids.is_empty() {
        println!("No unaudited drift found to adopt.");
        return Ok(());
    }

    // Collect all changed files from the adopted drift transactions for KG provenance.
    let mut changed_files: Vec<String> = Vec::new();
    for adopted_id in &adopted_tx_ids {
        match tx_mgr.get_transaction_files(adopted_id) {
            Ok(mut files) => changed_files.append(&mut files),
            Err(e) => tracing::warn!(
                "ledger adopt: could not discover changed files for KG edges (adopted_tx={adopted_id}): {e}"
            ),
        }
    }
    changed_files.sort_unstable();
    changed_files.dedup();

    // Use the first adopted entity (prefixed) as the ledger transaction entity for human readability.
    // For multi-entity adoption, we use the count as a synthetic label.
    // We use a prefix to avoid conflict with the now-PENDING adopted transaction's own entity name.
    let adopt_entity = if adopted_tx_ids.len() == 1 {
        let id = &adopted_tx_ids[0];
        let entity_name = tx_mgr
            .get_transaction(id)
            .ok()
            .flatten()
            .map(|tx| tx.entity)
            .unwrap_or_else(|| id.clone());
        format!("drift_adoption:{}", entity_name)
    } else {
        format!("drift_adoption:{}_items", adopted_tx_ids.len())
    };

    let tx_id = tx_mgr
        .start_change(TransactionRequest {
            category,
            entity: adopt_entity,
            planned_action: Some(summary.to_string()),
            ..Default::default()
        })
        .map_err(|e| miette::miette!("{}", e))?;

    tx_mgr
        .commit_change(
            tx_id.clone(),
            CommitRequest {
                change_type: ChangeType::Modify,
                summary: summary.to_string(),
                reason: reason.to_string(),
                changed_files: Some(changed_files),
                ..Default::default()
            },
            false,
        )
        .map_err(|e| miette::miette!("{}", e))?;

    drop(tx_mgr);

    println!(
        "{}",
        "Drift adopted and committed.".if_supports_color(Stream::Stdout, |s| s.green())
    );
    Ok(())
}

/// Tx IDs protected by the pending_hook_tx sidecar GC policy (promote_failed
/// and/or HEAD-matching orphan). Shared with commit-msg via `is_gc_eligible`.
fn gc_protected_sidecar_tx(
    layout: &crate::state::layout::Layout,
) -> Option<(String, &'static str)> {
    use crate::commands::hook_sidecar::{
        GcContext, head_message_hash, is_gc_eligible, read_pending_sidecar,
    };

    let sidecar_path = layout.state_subdir().join("pending_hook_tx");
    let pending = read_pending_sidecar(sidecar_path.as_std_path())
        .ok()
        .flatten()?;
    let head_hash = head_message_hash(layout.root.as_std_path());
    let ctx = GcContext {
        head_msg_hash: head_hash.as_deref(),
        editmsg_hash: None,
    };
    if is_gc_eligible(&pending, &ctx) {
        return None;
    }
    let reason = if pending.is_promote_failed() {
        "promote_failed"
    } else {
        "HEAD-matching orphan"
    };
    Some((pending.tx_id, reason))
}

/// Locked no-selector `--dry-run` plan. Does not scan layout, sidecars, or TTL.
pub(crate) fn format_gc_no_selector_preview() -> &'static str {
    "No selector specified: pass --stale and/or --orphans. Nothing was scanned.\n\
     Dry-run completed. No transactions were modified.\n"
}

/// Locked `--dry-run` preview. `stale` / `orphans` `None` omits that class.
/// Class `{n}` is the candidate count (protected already subtracted).
/// Protected is always printed (empty → `(none)`). Footer is unconditional.
pub(crate) fn format_gc_preview(
    stale: Option<&[String]>,
    orphans: Option<&[String]>,
    protected: &[(String, &'static str)],
    ttl_hours: u64,
) -> String {
    let mut out = String::new();
    if let Some(ids) = stale {
        let mut sorted = ids.to_vec();
        sorted.sort();
        out.push_str(&format!(
            "Stale PENDING (older than {ttl_hours} hours): {}\n",
            sorted.len()
        ));
        push_preview_ids(&mut out, &sorted);
    }
    if let Some(ids) = orphans {
        let mut sorted = ids.to_vec();
        sorted.sort();
        out.push_str(&format!(
            "Orphans (TTL PENDING scan; same selector as --stale): {}\n",
            sorted.len()
        ));
        push_preview_ids(&mut out, &sorted);
    }
    let mut prot = protected.to_vec();
    prot.sort_by(|a, b| a.0.cmp(&b.0));
    out.push_str(&format!(
        "Protected (recover-orphan; not candidates): {}\n",
        prot.len()
    ));
    if prot.is_empty() {
        out.push_str("  (none)\n");
    } else {
        for (id, reason) in prot {
            out.push_str(&format!("  {id} ({reason})\n"));
        }
    }
    out.push_str("Dry-run completed. No transactions were modified.\n");
    out
}

fn push_preview_ids(out: &mut String, ids: &[String]) {
    if ids.is_empty() {
        out.push_str("  (none)\n");
    } else {
        for id in ids {
            out.push_str("  ");
            out.push_str(id);
            out.push('\n');
        }
    }
}

fn refuse_gc_protected(
    id: &str,
    protected: &Option<(String, &'static str)>,
    dry_run: bool,
) -> bool {
    use crate::commands::hook_sidecar::{CODE_PROMOTE_ORPHAN, RECOVER_HINT};

    let Some((prot_id, reason)) = protected else {
        return false;
    };
    if id != prot_id {
        return false;
    }
    let verb = if dry_run { "Would refuse" } else { "Refusing" };
    let msg = format!(
        "[Ledgerful] CRITICAL [{CODE_PROMOTE_ORPHAN}]: {verb} to GC {reason} orphan tx {id}. \
         Use recover-orphan — never silent-delete promote-fail trails. {RECOVER_HINT}"
    );
    // Single emission via cli_summary (0093 DoD-9); error! → stderr via level-split.
    tracing::error!(target: "cli_summary", "{msg}");
    true
}

pub fn execute_ledger_gc(
    stale: bool,
    orphans: bool,
    ttl_hours: u64,
    force: bool,
    dry_run: bool,
) -> Result<()> {
    if !stale && !orphans {
        if dry_run {
            print!("{}", format_gc_no_selector_preview());
            return Ok(());
        }
        println!(
            "{}",
            "Usage: ledgerful ledger gc [--stale] [--orphans] [--ttl-hours <N>] [--force] [--dry-run]"
                .if_supports_color(Stream::Stdout, |s| s.cyan())
        );
        println!();
        println!(
            "  {}  Remove PENDING transactions older than TTL (default: 72h)",
            "--stale".if_supports_color(Stream::Stdout, |s| s.bold())
        );
        println!(
            "  {}  Remove PENDING transactions older than TTL (same selector as --stale)",
            "--orphans".if_supports_color(Stream::Stdout, |s| s.bold())
        );
        return Ok(());
    }

    let layout = get_layout()?;
    let protected = gc_protected_sidecar_tx(&layout);
    let mut storage = StorageManager::init_with_layout(&layout)?;
    let config = load_ledger_config(&layout)?;

    let mut tx_mgr = TransactionManager::new(&mut storage, layout.root.into(), config);

    let ttl_days = ttl_hours.div_ceil(24);
    let mut scanned = {
        let db = LedgerDb::new(tx_mgr.get_connection());
        db.get_stale_pending_transactions(ttl_days)
            .map_err(|e| miette::miette!("Failed to scan for stale transactions: {}", e))?
    };
    scanned.sort();

    let mut protected_hits: Vec<(String, &'static str)> = Vec::new();
    let mut candidates: Vec<String> = Vec::new();
    for id in scanned {
        if let Some((prot_id, reason)) = &protected
            && &id == prot_id
        {
            protected_hits.push((id, *reason));
            continue;
        }
        candidates.push(id);
    }

    if dry_run {
        for (id, _) in &protected_hits {
            let _ = refuse_gc_protected(id, &protected, true);
        }
        print!(
            "{}",
            format_gc_preview(
                stale.then_some(candidates.as_slice()),
                orphans.then_some(candidates.as_slice()),
                &protected_hits,
                ttl_hours,
            )
        );
        return Ok(());
    }

    for (id, _) in &protected_hits {
        let _ = refuse_gc_protected(id, &protected, false);
    }

    if candidates.is_empty() {
        if !protected_hits.is_empty() {
            return Err(miette::miette!(
                "GC refused to clean {} promote-fail/HEAD-matching orphan(s). Use: ledgerful ledger recover-orphan --promote  OR  --abandon --reason \"...\"",
                protected_hits.len()
            ));
        }
        if stale && !orphans {
            println!("No stale PENDING transactions found.");
        } else {
            println!("No PENDING transactions older than TTL found.");
        }
        return Ok(());
    }

    let n = candidates.len();
    if stale && !orphans {
        println!("Found {n} stale PENDING transaction(s) (older than {ttl_hours} hours).");
    } else {
        println!("Found {n} PENDING transaction(s) (older than {ttl_hours} hours).");
    }

    if !force {
        println!(
            "{} This will mark them as ROLLED_BACK in the ledger history.",
            "WARNING".if_supports_color(Stream::Stdout, |s| s.style(Style::new().yellow().bold()))
        );
        if !crate::util::term::is_interactive() {
            return Err(miette::miette!(
                "Use --force to run GC in non-interactive shells."
            ));
        }

        print!("Proceed with cleanup? (y/N): ");
        use std::io::Write;
        std::io::stdout().flush().into_diagnostic()?;
        let mut input = String::new();
        std::io::stdin().read_line(&mut input).into_diagnostic()?;
        if !input.trim().eq_ignore_ascii_case("y") {
            println!("Aborted.");
            return Ok(());
        }
    }

    let rollback_reason = if stale && !orphans {
        "Garbage collection of stale PENDING transaction"
    } else {
        "Garbage collection of PENDING transaction"
    };
    let mut count = 0;
    let mut failures = 0;
    for id in candidates {
        if let Err(e) = tx_mgr.rollback_change(id.clone(), rollback_reason.to_string()) {
            tracing::warn!("Failed to rollback tx {}: {}", id, e);
            failures += 1;
        } else {
            count += 1;
        }
    }

    if count > 0 {
        if stale && !orphans {
            println!(
                "{} Successfully cleaned up {count} stale transaction(s).",
                "DONE".if_supports_color(Stream::Stdout, |s| s.style(Style::new().green().bold()))
            );
        } else {
            println!(
                "{} Successfully cleaned up {count} transaction(s).",
                "DONE".if_supports_color(Stream::Stdout, |s| s.style(Style::new().green().bold()))
            );
        }
    }

    if failures > 0 {
        if count == 0 {
            return Err(miette::miette!(
                "GC failed to clean up any of the {failures} transaction(s). Check logs."
            ));
        }
        println!(
            "{} Failed to clean up {failures} transaction(s). Check logs for details.",
            "WARN:".if_supports_color(Stream::Stdout, |s| s.style(Style::new().yellow().bold()))
        );
    }

    Ok(())
}

pub fn execute_ledger_hook_repair(force: bool) -> Result<()> {
    let layout = get_layout()?;
    let sidecar_path = layout.state_subdir().join("pending_hook_tx");

    println!(
        "{}",
        "Ledgerful Hook Repair"
            .if_supports_color(Stream::Stdout, |s| s.style(Style::new().bold().cyan()))
    );

    if !sidecar_path.exists() {
        println!("No pending hook sidecar found. Lifecycle is consistent.");
        return Ok(());
    }

    let sidecar_content = std::fs::read_to_string(&sidecar_path).into_diagnostic()?;
    let pending: crate::commands::hook_post_commit::PendingHookTx =
        serde_json::from_str(&sidecar_content).into_diagnostic()?;

    // Fetch HEAD commit msg
    let repo_root = layout.root.clone();
    let config = load_ledger_config(&layout)?;
    let git_out = crate::git::git_command_with_policy(&config.verify.effective_process_policy())?
        .args(["log", "-1", "--format=%B"])
        .current_dir(repo_root)
        .output()
        .into_diagnostic()?;

    let current_commit_msg = String::from_utf8_lossy(&git_out.stdout).to_string();
    let cleaned_msg = crate::util::text::clean_commit_msg(&current_commit_msg);

    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(cleaned_msg.as_bytes());
    let current_hash = hex::encode(hasher.finalize());

    if pending.commit_msg_hash == current_hash {
        println!("Hook sidecar is matching HEAD commit hash. No repair needed.");
        return Ok(());
    }

    println!(
        "{} Hook sidecar mismatch detected!",
        "WARNING:".if_supports_color(Stream::Stdout, |s| s.style(Style::new().yellow().bold()))
    );
    println!("  Pending Tx ID: {}", pending.tx_id);
    println!(
        "  Expected commit message hash: {}",
        pending.commit_msg_hash
    );
    println!("  Current HEAD commit message hash: {}", current_hash);

    // Shared GC policy: promote_failed (and HEAD-match) orphans must not be
    // destroyed via hook-repair — recovery owns the trail.
    use crate::commands::hook_sidecar::{
        CODE_PROMOTE_ORPHAN, GcContext, RECOVER_HINT, is_gc_eligible,
    };
    let ctx = GcContext {
        head_msg_hash: Some(current_hash.as_str()),
        editmsg_hash: None,
    };
    if !is_gc_eligible(&pending, &ctx) {
        let reason = if pending.is_promote_failed() {
            "promote_failed"
        } else {
            "HEAD-matching / GC-ineligible"
        };
        return Err(miette::miette!(
            "[{}] Refusing hook-repair of {} orphan (tx {}). Use recover-orphan — never silent-delete promote-fail trails. {}",
            CODE_PROMOTE_ORPHAN,
            reason,
            pending.tx_id,
            RECOVER_HINT
        ));
    }

    if force {
        println!("Repairing hook state (force)...");
        let storage = StorageManager::init_with_layout(&layout)?;
        let db = LedgerDb::new(storage.get_connection());
        let now = chrono::Utc::now().to_rfc3339();
        let _ = db.update_transaction_status(&pending.tx_id, "ROLLBACK", Some(&now));
        let _ = std::fs::remove_file(&sidecar_path);
        println!(
            "{} Stale sidecar removed and transaction rolled back in DB.",
            "SUCCESS:".if_supports_color(Stream::Stdout, |s| s.style(Style::new().green().bold()))
        );
    } else {
        println!(
            "\nRun with --force to repair the hook state by rolling back the stale transaction and removing the sidecar."
        );
    }

    Ok(())
}

#[cfg(test)]
#[allow(non_snake_case)]
mod tests {
    use super::*;
    use camino::Utf8Path;
    use tempfile::tempdir;

    #[test]
    fn format_gc_no_selector_preview_pins_plan_and_omits_usage() {
        let out = format_gc_no_selector_preview();
        assert_eq!(
            out,
            "No selector specified: pass --stale and/or --orphans. Nothing was scanned.\n\
             Dry-run completed. No transactions were modified.\n"
        );
        assert!(!out.contains("Usage:"), "{out}");
        assert!(!out.contains("Protected"), "{out}");
    }

    #[test]
    fn format_gc_preview__empty_stale_still_emits_orphans() {
        let out = format_gc_preview(Some(&[]), Some(&["tx-1".to_string()]), &[], 72);
        assert!(
            out.contains("Stale PENDING (older than 72 hours): 0"),
            "{out}"
        );
        assert!(out.contains("  (none)"), "{out}");
        assert!(
            out.contains("Orphans (TTL PENDING scan; same selector as --stale): 1"),
            "{out}"
        );
        assert!(out.contains("  tx-1"), "{out}");
        assert!(
            out.contains("Protected (recover-orphan; not candidates): 0"),
            "{out}"
        );
        assert!(
            out.contains("Dry-run completed. No transactions were modified."),
            "{out}"
        );
        assert!(!out.contains("no corresponding git commit"), "{out}");
    }

    #[test]
    fn format_gc_preview__sorts_ids_lexically() {
        let ids = ["tx-b".to_string(), "tx-a".to_string()];
        let out = format_gc_preview(Some(&ids), None, &[], 1);
        let a = out.find("  tx-a").expect("tx-a");
        let b = out.find("  tx-b").expect("tx-b");
        assert!(a < b, "{out}");
        assert!(
            !out.contains("Orphans (TTL PENDING scan"),
            "orphans omitted when not requested: {out}"
        );
    }

    #[test]
    fn format_gc_preview__protected_excluded_from_class_count() {
        let candidates = ["tx-keep".to_string()];
        let protected = [("tx-prot".to_string(), "promote_failed")];
        let out = format_gc_preview(Some(&candidates), Some(&candidates), &protected, 24);
        assert!(
            out.contains("Stale PENDING (older than 24 hours): 1"),
            "{out}"
        );
        assert!(out.contains("  tx-keep"), "{out}");
        assert!(
            out.contains("Protected (recover-orphan; not candidates): 1"),
            "{out}"
        );
        assert!(out.contains("  tx-prot (promote_failed)"), "{out}");
        assert!(!out.contains("  tx-prot\n"), "{out}");
    }

    #[test]
    fn format_gc_preview__both_empty_prints_footer_and_protected_none() {
        let out = format_gc_preview(Some(&[]), Some(&[]), &[], 72);
        assert!(
            out.contains("Stale PENDING (older than 72 hours): 0"),
            "{out}"
        );
        assert!(
            out.contains("Orphans (TTL PENDING scan; same selector as --stale): 0"),
            "{out}"
        );
        assert!(
            out.contains("Protected (recover-orphan; not candidates): 0\n  (none)\n"),
            "{out}"
        );
        assert!(
            out.ends_with("Dry-run completed. No transactions were modified.\n"),
            "{out}"
        );
    }

    #[test]
    fn format_gc_preview__quotes_live_head_matching_token() {
        let protected = [("tx-1".to_string(), "HEAD-matching orphan")];
        let out = format_gc_preview(None, Some(&[]), &protected, 72);
        assert!(out.contains("  tx-1 (HEAD-matching orphan)"), "{out}");
        assert!(!out.contains("Stale PENDING"), "{out}");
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

    fn setup_repo(root: &Utf8Path) {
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
        std::io::Write::write_all(&mut file, b".ledgerful/\n").unwrap();
        crate::commands::init::execute_init(true, false).unwrap();

        // Remove auto-installed git hooks so `git commit` does not invoke a
        // potentially stale `ledgerful` binary from PATH. These unit tests drive
        // the hook code paths in-process.
        let hooks_dir = root.join(".git").join("hooks");
        for hook in ["pre-commit", "pre-push", "commit-msg", "post-commit"] {
            let _ = std::fs::remove_file(hooks_dir.join(hook));
        }
    }

    #[serial_test::serial(cwd)]
    #[test]
    fn execute_ledger_hook_repair_no_sidecar_reports_consistent() {
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let _guard = CwdGuard::enter(root.as_std_path());
        setup_repo(root);

        let result = execute_ledger_hook_repair(false);
        assert!(result.is_ok());
    }

    #[serial_test::serial(cwd)]
    #[test]
    fn execute_ledger_hook_repair_force_no_sidecar_returns_ok() {
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let _guard = CwdGuard::enter(root.as_std_path());
        setup_repo(root);

        let result = execute_ledger_hook_repair(true);
        assert!(result.is_ok());
    }

    #[serial_test::serial(cwd)]
    #[test]
    fn execute_ledger_hook_repair_matching_sidecar_reports_no_repair_needed() {
        let tmp = tempdir().unwrap();
        let root = Utf8Path::from_path(tmp.path()).unwrap();
        let _guard = CwdGuard::enter(root.as_std_path());
        setup_repo(root);

        // Commit a file so HEAD has a stable message hash.
        std::fs::File::create(root.join("file.txt")).unwrap();
        let out = std::process::Command::new("git")
            .args(["add", "-A"])
            .current_dir(root.as_std_path())
            .output()
            .expect("git add failed");
        assert!(out.status.success(), "git add failed: {:?}", out);
        let out = std::process::Command::new("git")
            .args(["commit", "-m", "init"])
            .current_dir(root.as_std_path())
            .output()
            .expect("git commit failed");
        assert!(out.status.success(), "git commit failed: {:?}", out);

        let output = std::process::Command::new("git")
            .args(["log", "-1", "--format=%B"])
            .current_dir(root.as_std_path())
            .output()
            .expect("git log failed");
        assert!(output.status.success(), "git log failed: {:?}", output);
        let current_commit_msg = String::from_utf8_lossy(&output.stdout).to_string();
        let cleaned_msg = crate::util::text::clean_commit_msg(&current_commit_msg);

        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(cleaned_msg.as_bytes());
        let current_hash = hex::encode(hasher.finalize());

        let sidecar = crate::commands::hook_post_commit::PendingHookTx {
            tx_id: "00000000-0000-0000-0000-000000000001".to_string(),
            commit_msg_hash: current_hash,
            summary: "init".to_string(),
            reason: "test".to_string(),
            committed_at: None,
            risk: None,
            related_tickets: None,
            signature: None,
            public_key: None,
            snapshot_id: None,
            observed: None,
            promote_failed: None,
            promote_error: None,
            merge_parents: None,
        };
        let sidecar_path = root
            .join(".ledgerful")
            .join("state")
            .join("pending_hook_tx");
        std::fs::write(
            &sidecar_path,
            serde_json::to_string(&sidecar).expect("serialize sidecar"),
        )
        .unwrap();

        let result = execute_ledger_hook_repair(false);
        assert!(result.is_ok());
    }
}
