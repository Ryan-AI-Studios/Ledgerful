//! Pending-sidecar GC for the commit-msg hook.
//!
//! Amend-reuse and observe-orphan must not fall through to `start_change`
//! (duplicate TXs / clobbered sidecars). [`GcOutcome::EarlyReturnOk`] is
//! that contract; a `Result<()>` helper cannot express it.

use crate::commands::hook_sidecar::{
    CODE_PROMOTE_ORPHAN, GcContext, PendingHookTx, RECOVER_HINT, head_message_hash,
    head_predates_sidecar, is_gc_eligible, mark_promote_failed, message_hash, record_pending_entry,
    rollback_hook_row,
};
use crate::config::model::Config;
use crate::ledger::TransactionManager;
use crate::state::layout::Layout;
use crate::state::storage::StorageManager;
use miette::Result;
use std::fs;
use std::path::Path;

/// Result of sidecar GC. `Ok(())` on the helper is not enough: amend-reuse
/// and observe-orphan are successful early returns from execute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum GcOutcome {
    /// No sidecar, a finished commit's entry was recorded, or a true-stale
    /// sidecar was removed. Continue execute.
    Proceed,
    /// Amend-reuse or observe-orphan retained. Caller must `return Ok(())`.
    EarlyReturnOk,
}

pub(super) struct GcArgs<'a> {
    pub layout: &'a Layout,
    pub config: &'a Config,
    pub msg_file: &'a Path,
}

pub(super) fn gc_pending_sidecar(args: GcArgs<'_>) -> Result<GcOutcome> {
    let layout = args.layout;
    let config = args.config;
    let repo_root = layout.root.as_std_path();

    // Proactive GC: clean up true-stale sidecars only (shared policy with 0035/0074).
    // Promote-failed and HEAD-matching orphans are GC-ineligible.
    let sidecar_path = layout.state_subdir().join("pending_hook_tx");
    if sidecar_path.exists() {
        match fs::read_to_string(&sidecar_path) {
            Ok(content) => match serde_json::from_str::<PendingHookTx>(&content) {
                Ok(mut pending) => {
                    // Nothing is left to record, and it would stop every later entry.
                    if config.gate.is_observe() && row_is_closed(layout, config, &pending) {
                        if let Err(e) = fs::remove_file(&sidecar_path) {
                            tracing::warn!("Failed to remove leftover sidecar: {}", e);
                        }
                        return Ok(GcOutcome::Proceed);
                    }

                    let mut head_hash = head_message_hash(repo_root);
                    // A merge never reuses a sidecar: its parents bind it.
                    let edit_hash = (!args.msg_file.ends_with("MERGE_MSG"))
                        .then(|| fs::read_to_string(args.msg_file).ok())
                        .flatten()
                        .map(|message| message_hash(repo_root, &message));

                    let matches_editmsg = edit_hash
                        .as_deref()
                        .is_some_and(|h| h == pending.commit_msg_hash);

                    if matches_editmsg && !pending.is_promote_failed() {
                        // Sidecar matches the active commit-msg (amend/re-run). Keep it.
                        return Ok(GcOutcome::EarlyReturnOk);
                    }

                    // Observe: HEAD has its commit, but post-commit did not run.
                    if config.gate.is_observe()
                        && !pending.is_promote_failed()
                        && head_hash.as_deref() == Some(pending.commit_msg_hash.as_str())
                    {
                        if head_predates_sidecar(repo_root, &pending) {
                            // HEAD only has the message of a commit that failed.
                            head_hash = None;
                        } else {
                            match record_finished_commit(layout, config, &pending) {
                                Ok(()) => {
                                    tracing::info!(
                                        target: "cli_summary",
                                        "[Ledgerful] Recorded the entry of the previous commit (tx {}).",
                                        pending.tx_id
                                    );
                                    if let Err(e) = fs::remove_file(&sidecar_path) {
                                        tracing::warn!("Failed to remove recorded sidecar: {}", e);
                                    }
                                    return Ok(GcOutcome::Proceed);
                                }
                                Err(error) => {
                                    if let Err(e) = mark_promote_failed(
                                        sidecar_path.as_std_path(),
                                        &mut pending,
                                        &error,
                                    ) {
                                        tracing::warn!("Failed to mark promote_failed: {}", e);
                                    }
                                }
                            }
                        }
                    }

                    let ctx = GcContext {
                        head_msg_hash: head_hash.as_deref(),
                        editmsg_hash: edit_hash.as_deref(),
                    };
                    let matches_head = head_hash
                        .as_deref()
                        .is_some_and(|h| h == pending.commit_msg_hash);
                    let promote_failed = pending.is_promote_failed();

                    if promote_failed || matches_head {
                        // Orphan: previous commit succeeded but promote failed/skipped.
                        let detail = if promote_failed {
                            pending.promote_error.as_deref().unwrap_or("promote failed")
                        } else {
                            "HEAD-matching pending without successful promote"
                        };
                        if config.gate.is_enforce() {
                            return Err(miette::miette!(
                                "[{}] Promote orphan retained (tx {}): {}. \
                                 Next commit blocked under enforce until recovery. \
                                 Recover with: {}",
                                CODE_PROMOTE_ORPHAN,
                                pending.tx_id,
                                detail,
                                RECOVER_HINT
                            ));
                        }
                        // Single emission via cli_summary (0093 DoD-9); warn! → stderr.
                        tracing::warn!(
                            target: "cli_summary",
                            "[Ledgerful] WARNING [{}]: promote orphan retained (tx {}): {}. \
                             This commit gets no ledger entry until it is recovered. \
                             Recover with: {}",
                            CODE_PROMOTE_ORPHAN,
                            pending.tx_id,
                            detail,
                            RECOVER_HINT
                        );
                        // Observe: do not GC; continue so the new commit can proceed with a banner.
                        // Still block writing a second concurrent sidecar — hard-fail only under enforce.
                        // Under observe we return Ok early so we don't clobber the orphan.
                        return Ok(GcOutcome::EarlyReturnOk);
                    }

                    if is_gc_eligible(&pending, &ctx) {
                        tracing::warn!(
                            "Found stale pending sidecar (does not match HEAD). Cleaning up."
                        );

                        if let Err(e) = discard_stale_row(layout, config, &pending.tx_id) {
                            if config.gate.is_enforce() {
                                return Err(miette::miette!(
                                    "Failed to rollback stale pending transaction {}: {}",
                                    pending.tx_id,
                                    e
                                ));
                            }
                            tracing::warn!(
                                target: "cli_summary",
                                "[Ledgerful] WARNING: could not roll back the stale pending transaction {}: {}. This commit gets no ledger entry.",
                                pending.tx_id,
                                e
                            );
                            return Ok(GcOutcome::EarlyReturnOk);
                        }

                        if let Err(e) = fs::remove_file(&sidecar_path) {
                            tracing::warn!("Failed to remove stale sidecar file: {}", e);
                        }
                    }
                }
                Err(e) => {
                    // Unparseable sidecars are still removable (cannot recover).
                    tracing::warn!("Failed to parse pending hook sidecar for GC: {}", e);
                    if let Err(e) = fs::remove_file(&sidecar_path) {
                        tracing::warn!("Failed to remove unparseable sidecar file: {}", e);
                    }
                }
            },
            Err(e) => {
                tracing::warn!("Failed to read pending hook sidecar for GC: {}", e);
                if let Err(e) = fs::remove_file(&sidecar_path) {
                    tracing::warn!("Failed to remove unreadable sidecar file: {}", e);
                }
            }
        }
    }

    Ok(GcOutcome::Proceed)
}

/// Whether the row of a sidecar is no longer open: a person closed it, or only
/// the sidecar was left behind. A promote-failed one without a row is kept.
fn row_is_closed(layout: &Layout, config: &Config, pending: &PendingHookTx) -> bool {
    let Ok(mut storage) = StorageManager::init_with_layout(layout) else {
        return false;
    };
    let tx_mgr = TransactionManager::new(&mut storage, layout.root.clone().into(), config.clone());
    match tx_mgr.get_transaction(&pending.tx_id) {
        Ok(Some(tx)) => tx.status != "PENDING",
        Ok(None) => !pending.is_promote_failed(),
        Err(_) => false,
    }
}

/// As `ledger recover-orphan --promote` records it.
fn record_finished_commit(
    layout: &Layout,
    config: &Config,
    pending: &PendingHookTx,
) -> std::result::Result<(), String> {
    let mut storage = StorageManager::init_with_layout(layout).map_err(|e| e.to_string())?;
    let mut tx_mgr =
        TransactionManager::new(&mut storage, layout.root.clone().into(), config.clone());
    record_pending_entry(&mut tx_mgr, pending).map_err(|e| e.to_string())
}

fn discard_stale_row(
    layout: &Layout,
    config: &Config,
    tx_id: &str,
) -> std::result::Result<(), String> {
    let mut storage = StorageManager::init_with_layout(layout).map_err(|e| e.to_string())?;
    let mut tx_mgr =
        TransactionManager::new(&mut storage, layout.root.clone().into(), config.clone());
    rollback_hook_row(
        &mut tx_mgr,
        tx_id,
        "Stale sidecar cleaned up by commit-msg hook",
    )
    .map_err(|e| e.to_string())
}
